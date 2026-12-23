// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! HMAC-SHA-384 that uses the Caliptra core.
//!
//! This driver sends the `CM_HMAC` command of the Caliptra cryptographic
//! mailbox. The request and the response are defined in the caliptra-sw
//! `caliptra-api` crate (`api/src/mailbox.rs`). This driver imports the
//! command code and the sizes from that crate.
//!
//! The key is a [`Cmk`] of HMAC usage. Caliptra's HMAC-SHA-384 takes a key
//! of 48 bytes. For a `Cmk` that holds 64 bytes, Caliptra uses the first 48
//! (`common/src/hmac_cm.rs` of caliptra-sw).
//!
//! `CM_HMAC` takes the whole message in one command, so a message is at most
//! [`MAX_DATA_SIZE`] bytes and the driver does not implement the HAL traits
//! for a MAC that is computed in parts.

#![no_std]

use caliptra_api::mailbox::{
    CmHashAlgorithm, CommandId, MailboxRespHeaderVarSize, MAX_CMB_DATA_SIZE,
};
use openprot_hal_blocking::digest::Digest;
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};
use veer_cmk::Cmk;

const CM_HMAC: u32 = CommandId::CM_HMAC.0;

/// Largest message in bytes.
pub const MAX_DATA_SIZE: usize = MAX_CMB_DATA_SIZE;

/// Size in words of an HMAC-SHA-384 output.
pub const MAC_WORDS: usize = 12;

/// Size in words of the header of a response: the checksum, the FIPS status
/// and the size of the output.
const HEADER_WORDS: usize = size_of::<MailboxRespHeaderVarSize>() / 4;

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CaliptraHmacError {
    /// The mailbox command failed. Caliptra fails the command for a key
    /// that it did not make or that is not of HMAC usage.
    Mailbox(MailboxError),
    /// The message is longer than [`MAX_DATA_SIZE`] bytes.
    DataTooLarge,
    /// The response does not have the size of an HMAC-SHA-384 output.
    InvalidResponse,
}

impl From<MailboxError> for CaliptraHmacError {
    fn from(error: MailboxError) -> Self {
        Self::Mailbox(error)
    }
}

/// HMAC that uses the Caliptra core through its mailbox.
pub struct CaliptraHmac<'m> {
    mailbox: &'m dyn CaliptraMailbox,
}

impl<'m> CaliptraHmac<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self { mailbox }
    }

    /// Computes the HMAC-SHA-384 of `data` with `key`.
    pub fn hmac_sha384(
        &self,
        key: &Cmk,
        data: &[u8],
    ) -> Result<Digest<MAC_WORDS>, CaliptraHmacError> {
        if data.len() > MAX_DATA_SIZE {
            return Err(CaliptraHmacError::DataTooLarge);
        }
        let mut header = [0u32; HEADER_WORDS];
        let mut mac = [0u32; MAC_WORDS];
        let len = self.mailbox.execute(
            CM_HMAC,
            &[
                RequestPart::Words(key.as_words()),
                RequestPart::Words(&[CmHashAlgorithm::Sha384 as u32, data.len() as u32]),
                RequestPart::Bytes(data),
            ],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Words(&mut mac),
            ],
        )?;
        let [_checksum, _fips_status, mac_len] = header;
        if len != (HEADER_WORDS + MAC_WORDS) * 4 || mac_len as usize != MAC_WORDS * 4 {
            return Err(CaliptraHmacError::InvalidResponse);
        }
        Ok(Digest::new(mac))
    }
}
