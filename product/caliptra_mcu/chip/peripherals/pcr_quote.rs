// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Quotes of the PCRs of the Caliptra core.
//!
//! This driver sends the `QUOTE_PCRS_ECC384` mailbox command. The request
//! and the response are defined in the caliptra-sw `caliptra-api` crate
//! (`api/src/mailbox.rs`). This driver imports the command code and the
//! sizes of the request and the response from that crate.
//!
//! Caliptra has 32 PCRs of 48 bytes each. For a quote it hashes the PCRs and
//! then the nonce of the request with SHA-512, and makes an ECDSA P-384
//! signature with the first 48 bytes of the hash as the digest. The signature
//! verifies with the public key of Caliptra's FMC alias certificate.
//!
//! The VCK190 FPGA hashes the eight 4-byte words of the nonce from the last
//! word to the first, with the bytes of each word in their order.
//! The Caliptra emulator hashes the words in their order, with the bytes of
//! each word reversed. The two give the same digest only for a nonce that
//! reads the same in both orders, such as one whose bytes are all equal.
//!
//! A [`PcrQuoteEcdsaP384`] is the response without its header.
//! `pcr_quote_ecc384` of caliptra-mcu-sw
//! (`runtime/userspace/api/caliptra-api/src/pcr_quote.rs`) writes the same
//! bytes to its buffer.

#![no_std]

use caliptra_api::mailbox::{
    CommandId, MailboxReqHeader, MailboxRespHeader, QuotePcrsEcc384Req, QuotePcrsEcc384Resp,
};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

const QUOTE_PCRS_ECC384: u32 = CommandId::QUOTE_PCRS_ECC384.0;

/// Number of PCRs of Caliptra.
pub const PCR_COUNT: usize = 32;

/// Size in bytes of a PCR.
pub const PCR_SIZE: usize = 48;

/// Size in bytes of the nonce of a quote.
pub const NONCE_SIZE: usize = 32;

/// Size in words of the header of a response: the checksum and the FIPS
/// status.
const HEADER_WORDS: usize = size_of::<MailboxRespHeader>() / 4;

// The body of the request is the nonce.
const _: () =
    assert!(size_of::<QuotePcrsEcc384Req>() == size_of::<MailboxReqHeader>() + NONCE_SIZE);

// The response is its header and then the quote.
const _: () = assert!(
    size_of::<QuotePcrsEcc384Resp>()
        == size_of::<MailboxRespHeader>() + size_of::<PcrQuoteEcdsaP384>()
);

/// A quote of Caliptra's PCRs with an ECDSA P-384 signature.
///
/// The fields are in the order of the response of `QUOTE_PCRS_ECC384`, so
/// the bytes of a `PcrQuoteEcdsaP384` are the bytes of the response after
/// its header.
#[repr(C)]
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct PcrQuoteEcdsaP384 {
    /// The PCRs.
    pub pcrs: [[u8; PCR_SIZE]; PCR_COUNT],
    /// The nonce of the request.
    pub nonce: [u8; NONCE_SIZE],
    /// The reset counter of each PCR, which the
    /// `INCREMENT_PCR_RESET_COUNTER` command increments. The digest does not
    /// cover the counters.
    pub reset_counters: [u32; PCR_COUNT],
    /// The first 48 bytes of the SHA-512 hash of the PCRs and then the
    /// nonce, in the order in which Caliptra hashes the bytes of the nonce.
    pub digest: [u8; 48],
    /// The `r` component of the signature of `digest`, big-endian.
    pub signature_r: [u8; 48],
    /// The `s` component of the signature of `digest`, big-endian.
    pub signature_s: [u8; 48],
}

impl PcrQuoteEcdsaP384 {
    /// A quote whose bytes are all zero.
    pub const fn new() -> Self {
        Self {
            pcrs: [[0; PCR_SIZE]; PCR_COUNT],
            nonce: [0; NONCE_SIZE],
            reset_counters: [0; PCR_COUNT],
            digest: [0; 48],
            signature_r: [0; 48],
            signature_s: [0; 48],
        }
    }

    /// The bytes of the quote.
    pub fn as_bytes(&self) -> &[u8] {
        IntoBytes::as_bytes(self)
    }
}

impl Default for PcrQuoteEcdsaP384 {
    fn default() -> Self {
        Self::new()
    }
}

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum PcrQuoteError {
    /// The mailbox command failed.
    Mailbox(MailboxError),
    /// The response has the wrong size, or its nonce is not the nonce of the
    /// request.
    InvalidResponse,
}

impl From<MailboxError> for PcrQuoteError {
    fn from(error: MailboxError) -> Self {
        Self::Mailbox(error)
    }
}

/// Source of PCR quotes that uses the Caliptra core through its mailbox.
pub struct CaliptraPcrQuote<'m> {
    mailbox: &'m dyn CaliptraMailbox,
}

impl<'m> CaliptraPcrQuote<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self { mailbox }
    }

    /// Asks Caliptra for a quote of its PCRs and `nonce`, and stores it in
    /// `quote`.
    ///
    /// After an error, `quote` can hold part or all of a response.
    pub fn quote_ecdsa_p384(
        &self,
        nonce: &[u8; NONCE_SIZE],
        quote: &mut PcrQuoteEcdsaP384,
    ) -> Result<(), PcrQuoteError> {
        let mut header = [0u32; HEADER_WORDS];
        let len = self.mailbox.execute(
            QUOTE_PCRS_ECC384,
            &[RequestPart::Bytes(nonce)],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Bytes(quote.as_mut_bytes()),
            ],
        )?;
        if len != size_of::<QuotePcrsEcc384Resp>() || quote.nonce != *nonce {
            return Err(PcrQuoteError::InvalidResponse);
        }
        Ok(())
    }
}
