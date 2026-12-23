// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! HKDF (RFC 5869) with SHA-384 that uses the Caliptra core.
//!
//! This driver sends the `CM_HKDF_EXTRACT` and `CM_HKDF_EXPAND` commands of
//! the Caliptra cryptographic mailbox. The requests and the responses are
//! defined in the caliptra-sw `caliptra-api` crate (`api/src/mailbox.rs`).
//! This driver imports the command codes and the sizes from that crate.
//!
//! Every input and output key is a [`Cmk`] of HMAC usage, so the keys do
//! not cross the mailbox in the clear. A salt that is not a `Cmk` can be
//! made into one with `veer_cmk::CaliptraKeys::import_hmac_key`.
//!
//! The keys from this driver, from `import_hmac_key` and from the ECDH
//! driver are 48 bytes. Caliptra uses the first 48 bytes of a longer salt
//! or pseudorandom key.
//!
//! The output of [`CaliptraHkdf::expand`] is 48 bytes: the first block of
//! the output of HKDF-Expand, `T(1)` in RFC 5869. `CM_HKDF_EXPAND` with
//! SHA-384 makes a key of HMAC usage only with that size.

#![no_std]

use caliptra_api::mailbox::{
    CmHashAlgorithm, CmHkdfExpandReq, CmHkdfExpandResp, CmHkdfExtractReq, CmHkdfExtractResp,
    CmKeyUsage, CommandId, MailboxReqHeader, MailboxRespHeader, MAX_CMB_DATA_SIZE,
};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};
use veer_cmk::{Cmk, CMK_WORDS};

const CM_HKDF_EXTRACT: u32 = CommandId::CM_HKDF_EXTRACT.0;
const CM_HKDF_EXPAND: u32 = CommandId::CM_HKDF_EXPAND.0;

/// Largest `info` of [`CaliptraHkdf::expand`] in bytes.
pub const MAX_INFO_SIZE: usize = MAX_CMB_DATA_SIZE;

/// Size in bytes of the key that [`CaliptraHkdf::expand`] returns.
const OUTPUT_KEY_SIZE: u32 = 48;

/// Size in words of the header of a response: the checksum and the FIPS
/// status.
const HEADER_WORDS: usize = size_of::<MailboxRespHeader>() / 4;

// The body of the request of `CM_HKDF_EXTRACT` is the hash algorithm, the
// salt and the input key.
const _: () = assert!(
    size_of::<CmHkdfExtractReq>() == size_of::<MailboxReqHeader>() + (1 + 2 * CMK_WORDS) * 4
);
// The body of the request of `CM_HKDF_EXPAND` is the key, four words and
// `info`.
const _: () = assert!(
    size_of::<CmHkdfExpandReq>()
        == size_of::<MailboxReqHeader>() + (CMK_WORDS + 4) * 4 + MAX_INFO_SIZE
);
// Each response is its header and the key.
const _: () = assert!(size_of::<CmHkdfExtractResp>() == (HEADER_WORDS + CMK_WORDS) * 4);
const _: () = assert!(size_of::<CmHkdfExpandResp>() == (HEADER_WORDS + CMK_WORDS) * 4);

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CaliptraHkdfError {
    /// The mailbox command failed. Caliptra fails the command for a key
    /// that it did not make or that is not of HMAC usage.
    Mailbox(MailboxError),
    /// `info` is longer than [`MAX_INFO_SIZE`] bytes.
    InfoTooLarge,
    /// The response does not have the size of a key.
    InvalidResponse,
}

impl From<MailboxError> for CaliptraHkdfError {
    fn from(error: MailboxError) -> Self {
        Self::Mailbox(error)
    }
}

/// HKDF that uses the Caliptra core through its mailbox.
pub struct CaliptraHkdf<'m> {
    mailbox: &'m dyn CaliptraMailbox,
}

impl<'m> CaliptraHkdf<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self { mailbox }
    }

    /// HKDF-Extract: returns the pseudorandom key for the input key `ikm`
    /// and `salt`.
    ///
    /// Caliptra uses all the bytes of `ikm`. For a key from
    /// `import_hmac_key` that includes the zeros that pad it to 48 bytes.
    pub fn extract(&self, salt: &Cmk, ikm: &Cmk) -> Result<Cmk, CaliptraHkdfError> {
        let mut header = [0u32; HEADER_WORDS];
        let mut prk = [0u32; CMK_WORDS];
        let len = self.mailbox.execute(
            CM_HKDF_EXTRACT,
            &[
                RequestPart::Words(&[CmHashAlgorithm::Sha384 as u32]),
                RequestPart::Words(salt.as_words()),
                RequestPart::Words(ikm.as_words()),
            ],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Words(&mut prk),
            ],
        )?;
        if len != size_of::<CmHkdfExtractResp>() {
            return Err(CaliptraHkdfError::InvalidResponse);
        }
        Ok(Cmk::from_words(prk))
    }

    /// HKDF-Expand: returns a 48-byte key for the pseudorandom key `prk`
    /// and `info`.
    pub fn expand(&self, prk: &Cmk, info: &[u8]) -> Result<Cmk, CaliptraHkdfError> {
        if info.len() > MAX_INFO_SIZE {
            return Err(CaliptraHkdfError::InfoTooLarge);
        }
        let mut header = [0u32; HEADER_WORDS];
        let mut okm = [0u32; CMK_WORDS];
        let len = self.mailbox.execute(
            CM_HKDF_EXPAND,
            &[
                RequestPart::Words(prk.as_words()),
                RequestPart::Words(&[
                    CmHashAlgorithm::Sha384 as u32,
                    CmKeyUsage::Hmac as u32,
                    OUTPUT_KEY_SIZE,
                    info.len() as u32,
                ]),
                RequestPart::Bytes(info),
            ],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Words(&mut okm),
            ],
        )?;
        if len != size_of::<CmHkdfExpandResp>() {
            return Err(CaliptraHkdfError::InvalidResponse);
        }
        Ok(Cmk::from_words(okm))
    }
}
