// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Elliptic curve Diffie-Hellman on the P-384 curve that uses the Caliptra
//! core.
//!
//! This driver sends the `CM_ECDH_GENERATE` and `CM_ECDH_FINISH` commands of
//! the Caliptra cryptographic mailbox. The requests and the responses are
//! defined in the caliptra-sw `caliptra-api` crate (`api/src/mailbox.rs`).
//! This driver imports the command codes and the sizes from that crate.
//!
//! `CM_ECDH_GENERATE` makes a key pair. It returns the public key and an
//! [`EcdhContext`], which holds the private key, encrypted with a key that
//! only Caliptra has. `CM_ECDH_FINISH` takes the context and the public key
//! of the peer, and returns the shared secret as a [`Cmk`]. The private key
//! and the shared secret do not cross the mailbox in the clear.
//!
//! The shared secret is the 48-byte `x` coordinate of the shared point,
//! big-endian.
//!
//! Caliptra keeps no state between the two commands, so a context that is
//! dropped needs no cleanup, and Caliptra accepts a context more than once.

#![no_std]

use caliptra_api::mailbox::{
    CmEcdhFinishReq, CmEcdhFinishResp, CmEcdhGenerateResp, CmKeyUsage, CommandId, MailboxReqHeader,
    MailboxRespHeader, CMB_ECDH_ENCRYPTED_CONTEXT_SIZE, CMB_ECDH_EXCHANGE_DATA_MAX_SIZE,
};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};
use veer_cmk::{Cmk, CMK_WORDS};

const CM_ECDH_GENERATE: u32 = CommandId::CM_ECDH_GENERATE.0;
const CM_ECDH_FINISH: u32 = CommandId::CM_ECDH_FINISH.0;

/// Size in bytes of a public key: the `x` and then the `y` coordinate of the
/// point, each 48 bytes, big-endian.
pub const EXCHANGE_DATA_SIZE: usize = CMB_ECDH_EXCHANGE_DATA_MAX_SIZE;

/// Size in words of an [`EcdhContext`].
pub const CONTEXT_WORDS: usize = CMB_ECDH_ENCRYPTED_CONTEXT_SIZE / 4;

/// Size in words of the header of a response: the checksum and the FIPS
/// status.
const HEADER_WORDS: usize = size_of::<MailboxRespHeader>() / 4;

const _: () = assert!(CMB_ECDH_ENCRYPTED_CONTEXT_SIZE.is_multiple_of(4));
// The response to `CM_ECDH_GENERATE` is its header, the context and the
// public key.
const _: () = assert!(
    size_of::<CmEcdhGenerateResp>() == (HEADER_WORDS + CONTEXT_WORDS) * 4 + EXCHANGE_DATA_SIZE
);
// The body of the request of `CM_ECDH_FINISH` is the context, the key usage
// and the public key of the peer.
const _: () = assert!(
    size_of::<CmEcdhFinishReq>()
        == size_of::<MailboxReqHeader>() + (CONTEXT_WORDS + 1) * 4 + EXCHANGE_DATA_SIZE
);
// The response to `CM_ECDH_FINISH` is its header and the key.
const _: () = assert!(size_of::<CmEcdhFinishResp>() == (HEADER_WORDS + CMK_WORDS) * 4);

/// The encrypted private key of a key pair from
/// [`CaliptraEcdh::generate`].
pub struct EcdhContext([u32; CONTEXT_WORDS]);

impl EcdhContext {
    /// A context from the words of a response.
    pub const fn from_words(words: [u32; CONTEXT_WORDS]) -> Self {
        Self(words)
    }

    /// The words of the context, for a request.
    pub const fn as_words(&self) -> &[u32; CONTEXT_WORDS] {
        &self.0
    }
}

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CaliptraEcdhError {
    /// The mailbox command failed. Caliptra fails `CM_ECDH_FINISH` for a
    /// context that it did not make.
    Mailbox(MailboxError),
    /// The response does not have the size that the command returns.
    InvalidResponse,
}

impl From<MailboxError> for CaliptraEcdhError {
    fn from(error: MailboxError) -> Self {
        Self::Mailbox(error)
    }
}

/// Diffie-Hellman key exchange that uses the Caliptra core through its
/// mailbox.
pub struct CaliptraEcdh<'m> {
    mailbox: &'m dyn CaliptraMailbox,
}

impl<'m> CaliptraEcdh<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self { mailbox }
    }

    /// Makes a key pair. Stores the public key in `exchange_data` and
    /// returns the context for [`finish`](Self::finish).
    ///
    /// After an error, `exchange_data` can hold part or all of a response.
    pub fn generate(
        &self,
        exchange_data: &mut [u8; EXCHANGE_DATA_SIZE],
    ) -> Result<EcdhContext, CaliptraEcdhError> {
        let mut header = [0u32; HEADER_WORDS];
        let mut context = [0u32; CONTEXT_WORDS];
        let len = self.mailbox.execute(
            CM_ECDH_GENERATE,
            &[],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Words(&mut context),
                ResponsePart::Bytes(exchange_data),
            ],
        )?;
        if len != size_of::<CmEcdhGenerateResp>() {
            return Err(CaliptraEcdhError::InvalidResponse);
        }
        Ok(EcdhContext(context))
    }

    /// Computes the secret that the key pair of `context` shares with the
    /// public key `peer_exchange_data`, and returns it as a key of HMAC
    /// usage.
    pub fn finish(
        &self,
        context: &EcdhContext,
        peer_exchange_data: &[u8; EXCHANGE_DATA_SIZE],
    ) -> Result<Cmk, CaliptraEcdhError> {
        let mut header = [0u32; HEADER_WORDS];
        let mut cmk = [0u32; CMK_WORDS];
        let len = self.mailbox.execute(
            CM_ECDH_FINISH,
            &[
                RequestPart::Words(&context.0),
                RequestPart::Words(&[CmKeyUsage::Hmac as u32]),
                RequestPart::Bytes(peer_exchange_data),
            ],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Words(&mut cmk),
            ],
        )?;
        if len != size_of::<CmEcdhFinishResp>() {
            return Err(CaliptraEcdhError::InvalidResponse);
        }
        Ok(Cmk::from_words(cmk))
    }
}
