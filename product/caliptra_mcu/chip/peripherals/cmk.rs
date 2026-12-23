// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Keys of the cryptographic mailbox of the Caliptra core.
//!
//! The commands of the cryptographic mailbox do not take or return secret
//! keys in the clear. A key is a [`Cmk`]: 128 bytes that hold the key, its
//! length and its usage, encrypted with a key that only Caliptra has. A
//! command that makes a key returns a `Cmk`, and a command that uses the key
//! takes the `Cmk` back. Caliptra keeps no state for a `Cmk` of HMAC usage,
//! so one that is dropped needs no cleanup.
//!
//! This driver sends the `CM_IMPORT` command, which makes a `Cmk` from key
//! bytes. The request and the response are defined in the caliptra-sw
//! `caliptra-api` crate (`api/src/mailbox.rs`). This driver imports the
//! command code and the sizes from that crate.

#![no_std]

use caliptra_api::mailbox::{
    CmImportResp, CmKeyUsage, CommandId, MailboxRespHeader, CMK_SIZE_BYTES,
};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};

const CM_IMPORT: u32 = CommandId::CM_IMPORT.0;

/// Size in words of a [`Cmk`].
pub const CMK_WORDS: usize = CMK_SIZE_BYTES / 4;

/// Size in bytes of the HMAC keys that this driver imports.
pub const HMAC_KEY_SIZE: usize = 48;

/// Size in words of the header of a response: the checksum and the FIPS
/// status.
const HEADER_WORDS: usize = size_of::<MailboxRespHeader>() / 4;

const _: () = assert!(CMK_SIZE_BYTES.is_multiple_of(4));
const _: () = assert!(HMAC_KEY_SIZE.is_multiple_of(4));
// The response is its header and then the key.
const _: () = assert!(size_of::<CmImportResp>() == (HEADER_WORDS + CMK_WORDS) * 4);

/// An encrypted key of Caliptra's cryptographic mailbox.
///
/// The words are the words of the mailbox command that returned the key.
#[derive(Clone)]
pub struct Cmk([u32; CMK_WORDS]);

impl Cmk {
    /// A key from the words of a response.
    pub const fn from_words(words: [u32; CMK_WORDS]) -> Self {
        Self(words)
    }

    /// The words of the key, for a request.
    pub const fn as_words(&self) -> &[u32; CMK_WORDS] {
        &self.0
    }
}

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CmkError {
    /// The mailbox command failed.
    Mailbox(MailboxError),
    /// The key is longer than [`HMAC_KEY_SIZE`] bytes.
    InvalidKeyLength,
    /// The response does not have the size of a key.
    InvalidResponse,
}

impl From<MailboxError> for CmkError {
    fn from(error: MailboxError) -> Self {
        Self::Mailbox(error)
    }
}

/// Source of keys that uses the Caliptra core through its mailbox.
pub struct CaliptraKeys<'m> {
    mailbox: &'m dyn CaliptraMailbox,
}

impl<'m> CaliptraKeys<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self { mailbox }
    }

    /// Makes a key of HMAC usage from `key`.
    ///
    /// `key` is at most [`HMAC_KEY_SIZE`] bytes. A shorter key is padded
    /// with zeros to that size, which does not change the result of HMAC or
    /// of HKDF-Extract with the key as the salt.
    ///
    /// `key` crosses the mailbox in the clear, so this is for values that
    /// are not secret, such as the salt of HKDF-Extract, and for tests.
    pub fn import_hmac_key(&self, key: &[u8]) -> Result<Cmk, CmkError> {
        if key.len() > HMAC_KEY_SIZE {
            return Err(CmkError::InvalidKeyLength);
        }
        let padding = HMAC_KEY_SIZE / 4 - key.len().div_ceil(4);
        let mut header = [0u32; HEADER_WORDS];
        let mut cmk = [0u32; CMK_WORDS];
        let len = self.mailbox.execute(
            CM_IMPORT,
            &[
                RequestPart::Words(&[CmKeyUsage::Hmac as u32, HMAC_KEY_SIZE as u32]),
                RequestPart::Bytes(key),
                RequestPart::Zeros(padding),
            ],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Words(&mut cmk),
            ],
        )?;
        if len != size_of::<CmImportResp>() {
            return Err(CmkError::InvalidResponse);
        }
        Ok(Cmk(cmk))
    }
}
