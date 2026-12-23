// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! MLDSA-87 signature verification that uses the Caliptra core.
//!
//! This driver sends the `MLDSA87_SIGNATURE_VERIFY` mailbox command. The
//! request is defined in the caliptra-sw `caliptra-api` crate
//! (`api/src/mailbox.rs`). This driver imports the command code and the sizes
//! of the request from that crate, and the error codes from the
//! `caliptra-error` crate.
//!
//! The driver implements the `MldsaVerify` HAL trait for the MLDSA-87
//! parameter set. The caller passes the message, and Caliptra computes the
//! message representative.
//!
//! # Limits
//!
//! The command verifies with the empty context string. The request has no
//! field for a context string, and Caliptra's firmware leaves the context
//! size of its MLDSA hardware at 0 (`Mldsa87::verify_var` in caliptra-sw
//! `drivers/src/mldsa87.rs`). The driver returns
//! `CaliptraMldsaError::ContextNotSupported` for a context string that is
//! not empty, and `CaliptraMldsaError::InvalidContext` for one that is longer
//! than `MAX_CONTEXT_LEN` bytes.
//!
//! A message is at most `MAX_MESSAGE_LEN` bytes.
//!
//! # Errors
//!
//! The driver reports `CaliptraMldsaError::InvalidSignature` for two error
//! codes of the mailbox command. Caliptra returns
//! `RUNTIME_MLDSA_VERIFY_FAILED` when the signature does not verify. It
//! returns `DRIVER_MLDSA87_UNSUPPORTED_SIGNATURE`, without checking the
//! signature, when the first 64 bytes of the signature are zero.
//!
//! Any other error code of the command is a `CaliptraMldsaError::Mailbox`
//! error. Caliptra fails the command with `RUNTIME_MAILBOX_INVALID_PARAMS`
//! when the byte of padding in the last word of the signature is not zero.
//!
//! The Caliptra emulator panics when it gets a public key that its MLDSA
//! library does not accept (`PublicKey::try_from_bytes(..).unwrap()` in
//! caliptra-sw `sw-emulator/lib/periph/src/abr.rs`).

#![no_std]

use caliptra_api::mailbox::{
    CommandId, MailboxReqHeader, MailboxRespHeader, MldsaVerifyReq, MAX_CMB_DATA_SIZE,
};
use caliptra_error::CaliptraError;
use openprot_hal_blocking::mldsa::{
    Error, ErrorKind, ErrorType, Mldsa87, Mldsa87PublicKey, Mldsa87Signature, MldsaVerify,
    MAX_CONTEXT_LEN,
};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};

const MLDSA87_SIGNATURE_VERIFY: u32 = CommandId::MLDSA87_SIGNATURE_VERIFY.0;

/// The signature is not a signature of the message by the key.
const VERIFY_FAILED: u32 = CaliptraError::RUNTIME_MLDSA_VERIFY_FAILED.0.get();

/// The first 64 bytes of the signature are zero.
const UNSUPPORTED_SIGNATURE: u32 = CaliptraError::DRIVER_MLDSA87_UNSUPPORTED_SIGNATURE.0.get();

/// The largest length in bytes of a message that one command verifies.
pub const MAX_MESSAGE_LEN: usize = MAX_CMB_DATA_SIZE;

/// Size in words of a response: the checksum and the FIPS status.
const RESPONSE_WORDS: usize = size_of::<MailboxRespHeader>() / 4;

// The body of the request is the words of the public key, the words of the
// signature, the size of the message and the message. The signature field
// holds the signature and one byte of padding, as an `Mldsa87Signature`
// does.
const _: () = assert!(
    size_of::<MldsaVerifyReq>()
        == size_of::<MailboxReqHeader>()
            + Mldsa87PublicKey::WORDS * 4
            + Mldsa87Signature::WORDS * 4
            + size_of::<u32>()
            + MAX_MESSAGE_LEN
);

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CaliptraMldsaError {
    /// The signature is not a signature of the message by the key.
    InvalidSignature,
    /// The context string is longer than [`MAX_CONTEXT_LEN`] bytes.
    InvalidContext,
    /// The context string is not empty.
    ContextNotSupported,
    /// The message is longer than [`MAX_MESSAGE_LEN`] bytes.
    MessageTooLong,
    /// The mailbox command failed for another reason.
    Mailbox(MailboxError),
    /// The response is shorter than a response header.
    InvalidResponse,
}

impl Error for CaliptraMldsaError {
    fn kind(&self) -> ErrorKind {
        match self {
            Self::InvalidSignature => ErrorKind::InvalidSignature,
            Self::InvalidContext => ErrorKind::InvalidContext,
            Self::ContextNotSupported | Self::MessageTooLong => ErrorKind::NotSupported,
            Self::Mailbox(MailboxError::Busy) => ErrorKind::Busy,
            _ => ErrorKind::Other,
        }
    }
}

/// MLDSA-87 verifier that uses the Caliptra core through its mailbox.
pub struct CaliptraMldsa<'m> {
    mailbox: &'m dyn CaliptraMailbox,
}

impl<'m> CaliptraMldsa<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self { mailbox }
    }
}

impl ErrorType for CaliptraMldsa<'_> {
    type Error = CaliptraMldsaError;
}

impl MldsaVerify<Mldsa87> for CaliptraMldsa<'_> {
    /// Returns `Ok` only when Caliptra reports that `signature` is a
    /// signature of `message`, with the empty context string, by
    /// `public_key`.
    fn verify(
        &mut self,
        public_key: &Mldsa87PublicKey,
        message: &[u8],
        context: &[u8],
        signature: &Mldsa87Signature,
    ) -> Result<(), Self::Error> {
        if context.len() > MAX_CONTEXT_LEN {
            return Err(CaliptraMldsaError::InvalidContext);
        }
        if !context.is_empty() {
            return Err(CaliptraMldsaError::ContextNotSupported);
        }
        if message.len() > MAX_MESSAGE_LEN {
            return Err(CaliptraMldsaError::MessageTooLong);
        }
        let mut response = [0u32; RESPONSE_WORDS];
        match self.mailbox.execute(
            MLDSA87_SIGNATURE_VERIFY,
            &[
                RequestPart::Words(&public_key.0),
                RequestPart::Words(&signature.0),
                RequestPart::Words(&[message.len() as u32]),
                RequestPart::Bytes(message),
            ],
            &mut [ResponsePart::Words(&mut response)],
        ) {
            Ok(len) if len >= size_of::<MailboxRespHeader>() => Ok(()),
            Ok(_) => Err(CaliptraMldsaError::InvalidResponse),
            Err(MailboxError::CommandFailed(VERIFY_FAILED | UNSUPPORTED_SIGNATURE)) => {
                Err(CaliptraMldsaError::InvalidSignature)
            }
            Err(error) => Err(CaliptraMldsaError::Mailbox(error)),
        }
    }
}
