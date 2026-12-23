// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SHA-2 and SHAKE256 driver that uses the Caliptra core.
//!
//! The VeeR core of the MCU has no hash hardware of its own. This driver
//! sends the `CM_SHA_INIT`, `CM_SHA_UPDATE` and `CM_SHA_FINAL` commands of the
//! Caliptra cryptographic mailbox, as caliptra-mcu-sw
//! `runtime/userspace/api/caliptra-api/src/sha.rs` does, and the
//! `CM_SHAKE256_INIT`, `CM_SHAKE256_UPDATE` and `CM_SHAKE256_FINAL` commands.
//! The requests and responses are defined in the caliptra-sw `caliptra-api`
//! crate (`api/src/mailbox.rs`). This driver imports its command codes and
//! sizes from that crate.
//!
//! Implements the scoped and owned digest HAL traits for SHA-384, SHA-512
//! and SHAKE256 with a 512-bit output. The `CM_SHA` commands do not support
//! SHA-256, and the `CM_SHAKE256` commands return 64 bytes of output.
//!
//! # SHA-2
//!
//! Caliptra keeps no state for a SHA computation between commands.
//! `CM_SHA_INIT` and `CM_SHA_UPDATE` return a 200-byte context that holds the
//! state of the computation, and the next command passes it back. The driver
//! stores the context in the computation, so a computation that is dropped
//! needs no cleanup. After a method of a computation returns an error, do not
//! continue the computation: part of the input may already have been hashed.
//!
//! # SHAKE256
//!
//! Caliptra keeps the state of a SHAKE256 computation in its SHA-3 hardware,
//! so only one SHAKE256 computation can be in progress. `CM_SHAKE256_INIT`
//! and `CM_SHAKE256_UPDATE` return a 44-byte context that names the
//! computation, and the next command passes it back. Caliptra ends a
//! computation when it starts another one or when it uses the SHA-3 hardware
//! for another command, such as a DPE command of the MLDSA-87 profile that
//! makes Caliptra sign a certificate. The later commands of the computation
//! that ended then fail. A computation that is dropped needs no cleanup.
//!
//! # Speed
//!
//! Each `update` with data sends at least one command, so many small updates
//! are slow.

#![no_std]

use caliptra_api::mailbox::{
    CmHashAlgorithm, CmShaInitResp, CmShake256FinalResp, CmShake256InitResp, CommandId,
    MailboxRespHeader, CMB_SHAKE256_CONTEXT_SIZE, CMB_SHA_CONTEXT_SIZE, MAX_CMB_DATA_SIZE,
};
use openprot_hal_blocking::digest::{
    owned, scoped, Digest, Error, ErrorKind, ErrorType, Sha2_384, Sha2_512, Shake256_512,
};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};

const CM_SHA_INIT: u32 = CommandId::CM_SHA_INIT.0;
const CM_SHA_UPDATE: u32 = CommandId::CM_SHA_UPDATE.0;
const CM_SHA_FINAL: u32 = CommandId::CM_SHA_FINAL.0;
const CM_SHAKE256_INIT: u32 = CommandId::CM_SHAKE256_INIT.0;
const CM_SHAKE256_UPDATE: u32 = CommandId::CM_SHAKE256_UPDATE.0;
const CM_SHAKE256_FINAL: u32 = CommandId::CM_SHAKE256_FINAL.0;

/// Size in words of the context.
const CONTEXT_WORDS: usize = CMB_SHA_CONTEXT_SIZE / 4;

/// Size in words of the header of a response: the checksum and FIPS status.
const HEADER_WORDS: usize = size_of::<MailboxRespHeader>() / 4;

/// Size in words of the largest digest, SHA-512.
const MAX_DIGEST_WORDS: usize = 16;

/// The response to a `CM_SHA_INIT` or `CM_SHA_UPDATE` command: the header and
/// the context. A computation keeps the whole response. The driver sends
/// the context from this buffer and receives the next response into it, so
/// it needs no second buffer.
type State = [u32; HEADER_WORDS + CONTEXT_WORDS];

const _: () = assert!(size_of::<State>() == size_of::<CmShaInitResp>());

/// Size in words of the context of a SHAKE256 computation.
const SHAKE_CONTEXT_WORDS: usize = CMB_SHAKE256_CONTEXT_SIZE / 4;

/// Size in words of the output of a SHAKE256 computation.
const SHAKE_OUTPUT_WORDS: usize = 16;

/// The response to a `CM_SHAKE256_INIT` or `CM_SHAKE256_UPDATE` command: the
/// header and the context. A computation keeps the whole response, as a
/// SHA-2 computation does.
type ShakeState = [u32; HEADER_WORDS + SHAKE_CONTEXT_WORDS];

const _: () = assert!(size_of::<ShakeState>() == size_of::<CmShake256InitResp>());

const _: () = assert!(size_of::<CmShake256FinalResp>() == (HEADER_WORDS + SHAKE_OUTPUT_WORDS) * 4);

/// Returns the context words that are in `state`.
fn context(state: &[u32]) -> &[u32] {
    state.get(HEADER_WORDS..).unwrap_or(&[])
}

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CaliptraShaError {
    /// The mailbox command failed.
    Mailbox(MailboxError),
    /// The response did not have the expected length.
    InvalidResponse,
}

impl From<MailboxError> for CaliptraShaError {
    fn from(error: MailboxError) -> Self {
        Self::Mailbox(error)
    }
}

impl Error for CaliptraShaError {
    fn kind(&self) -> ErrorKind {
        match self {
            Self::Mailbox(MailboxError::Busy) => ErrorKind::Busy,
            _ => ErrorKind::HardwareFailure,
        }
    }
}

/// SHA-2 and SHAKE256 driver that uses the Caliptra core through its
/// mailbox.
pub struct CaliptraSha<'m> {
    mailbox: &'m dyn CaliptraMailbox,
}

impl<'m> CaliptraSha<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self { mailbox }
    }

    /// Sends a command that returns a context, the `INIT` or `UPDATE`
    /// command of `CM_SHA` or `CM_SHAKE256`, and stores its response in
    /// `state`.
    fn execute_state(
        &mut self,
        cmd: u32,
        body: &[RequestPart<'_>],
        state: &mut [u32],
    ) -> Result<(), CaliptraShaError> {
        let response = &mut [ResponsePart::Words(state)];
        let result = match self.mailbox.execute(cmd, body, response) {
            Ok(len) if len == size_of_val(state) => Ok(()),
            Ok(_) => Err(CaliptraShaError::InvalidResponse),
            Err(error) => Err(error.into()),
        };
        if result.is_err() {
            // A failed command may have overwritten part of the context,
            // so this clears it. Caliptra rejects a context of zeros, so
            // later commands of this computation fail. In a SHA-2 context
            // the hash algorithm field is then the reserved value 0. A
            // SHAKE256 context of zeros fails authenticated decryption.
            state.fill(0);
        }
        result
    }

    /// Number of message bytes that one command takes: the limit of the
    /// mailbox, and at least 1 and at most `MAX_CMB_DATA_SIZE`.
    fn chunk_size(&self) -> usize {
        self.mailbox.max_cm_data_size().clamp(1, MAX_CMB_DATA_SIZE)
    }

    /// Starts a computation with no message bytes.
    fn start(&mut self, algorithm: u32) -> Result<State, CaliptraShaError> {
        // The body of CmShaInitReq is the algorithm, the input size and the
        // input.
        let mut state = [0; HEADER_WORDS + CONTEXT_WORDS];
        self.execute_state(
            CM_SHA_INIT,
            &[RequestPart::Words(&[algorithm, 0])],
            &mut state,
        )?;
        Ok(state)
    }

    /// Appends `data` to the message.
    fn update(&mut self, state: &mut State, data: &[u8]) -> Result<(), CaliptraShaError> {
        for input in data.chunks(self.chunk_size()) {
            // The body of CmShaUpdateReq is the context, the input size and
            // the input. The mailbox driver pads the last word of the input
            // with zeros, which the input size does not count. The response
            // replaces `state`, so the request takes the context from a
            // copy.
            let previous = *state;
            self.execute_state(
                CM_SHA_UPDATE,
                &[
                    RequestPart::Words(context(&previous)),
                    RequestPart::Words(&[input.len() as u32]),
                    RequestPart::Bytes(input),
                ],
                state,
            )?;
        }
        Ok(())
    }

    /// Returns the digest of the message.
    fn finish<const N: usize>(&mut self, state: &State) -> Result<Digest<N>, CaliptraShaError> {
        // The request is a CmShaFinalReq with no input. The response is the
        // header, the digest size in bytes and the digest.
        let body = [RequestPart::Words(context(state)), RequestPart::Words(&[0])];
        let mut response = [0u32; HEADER_WORDS + 1 + MAX_DIGEST_WORDS];
        let len = self.mailbox.execute(
            CM_SHA_FINAL,
            &body,
            &mut [ResponsePart::Words(&mut response)],
        )?;
        let [_checksum, _fips_status, digest_len, digest @ ..] = response;
        if len != (HEADER_WORDS + 1 + N) * 4 || digest_len as usize != N * 4 {
            return Err(CaliptraShaError::InvalidResponse);
        }
        // Caliptra returns the digest as bytes. The mailbox puts the first
        // byte of each four in the low bits of a word, and the CPU is
        // little-endian, so the words in memory hold the digest bytes in
        // order.
        let mut value = [0u32; N];
        value
            .iter_mut()
            .zip(digest)
            .for_each(|(dst, src)| *dst = src);
        Ok(Digest::new(value))
    }
}

impl CaliptraSha<'_> {
    /// Starts a SHAKE256 computation with no message bytes.
    fn shake_start(&mut self) -> Result<ShakeState, CaliptraShaError> {
        // The body of CmShake256InitReq is the input size and the input.
        let mut state = [0; HEADER_WORDS + SHAKE_CONTEXT_WORDS];
        self.execute_state(CM_SHAKE256_INIT, &[RequestPart::Words(&[0])], &mut state)?;
        Ok(state)
    }

    /// Appends `data` to the message of a SHAKE256 computation.
    fn shake_update(
        &mut self,
        state: &mut ShakeState,
        data: &[u8],
    ) -> Result<(), CaliptraShaError> {
        for input in data.chunks(self.chunk_size()) {
            // The body of CmShake256UpdateReq is the context, the input size
            // and the input. The request takes the context from a copy,
            // as for `CM_SHA_UPDATE`.
            let previous = *state;
            self.execute_state(
                CM_SHAKE256_UPDATE,
                &[
                    RequestPart::Words(context(&previous)),
                    RequestPart::Words(&[input.len() as u32]),
                    RequestPart::Bytes(input),
                ],
                state,
            )?;
        }
        Ok(())
    }

    /// Returns the first 64 bytes of the SHAKE256 output for the message.
    fn shake_finish(
        &mut self,
        state: &ShakeState,
    ) -> Result<Digest<SHAKE_OUTPUT_WORDS>, CaliptraShaError> {
        // The request is a CmShake256FinalReq with no input. The response is
        // the header and the output.
        let body = [RequestPart::Words(context(state)), RequestPart::Words(&[0])];
        let mut response = [0u32; HEADER_WORDS + SHAKE_OUTPUT_WORDS];
        let len = self.mailbox.execute(
            CM_SHAKE256_FINAL,
            &body,
            &mut [ResponsePart::Words(&mut response)],
        )?;
        if len != size_of_val(&response) {
            return Err(CaliptraShaError::InvalidResponse);
        }
        let [_checksum, _fips_status, output @ ..] = response;
        // Caliptra returns the output as bytes. The words in memory hold
        // those bytes in order, as for a SHA-2 digest.
        Ok(Digest::new(output))
    }
}

impl ErrorType for CaliptraSha<'_> {
    type Error = CaliptraShaError;
}

impl scoped::DigestCtrlReset for CaliptraSha<'_> {
    fn reset(&mut self) -> Result<(), Self::Error> {
        // Caliptra keeps no state for a SHA computation between commands,
        // so there is nothing to reset.
        Ok(())
    }
}

/// The context of a SHA-384 computation. It holds no borrow of the driver,
/// because Caliptra keeps no state between commands, so it can be cloned
/// and kept for as long as needed.
#[derive(Clone)]
pub struct Sha384State(State);

impl CaliptraSha<'_> {
    /// Starts a SHA-384 computation with no message bytes.
    pub fn sha384_begin(&mut self) -> Result<Sha384State, CaliptraShaError> {
        self.start(CmHashAlgorithm::Sha384 as u32).map(Sha384State)
    }

    /// Appends `data` to the message of `state`.
    pub fn sha384_update(
        &mut self,
        state: &mut Sha384State,
        data: &[u8],
    ) -> Result<(), CaliptraShaError> {
        self.update(&mut state.0, data)
    }

    /// Returns the SHA-384 digest of the message of `state`. `state` stays
    /// valid, so more bytes can be appended afterwards.
    pub fn sha384_finish(&mut self, state: &Sha384State) -> Result<[u8; 48], CaliptraShaError> {
        let digest: Digest<12> = self.finish(&state.0)?;
        let mut out = [0u8; 48];
        out.copy_from_slice(digest.as_bytes());
        Ok(out)
    }
}

/// A SHA-2 computation with an `N`-word digest that borrows the driver.
pub struct Sha2Op<'a, 'm, const N: usize> {
    sha: &'a mut CaliptraSha<'m>,
    state: State,
}

impl<const N: usize> ErrorType for Sha2Op<'_, '_, N> {
    type Error = CaliptraShaError;
}

impl<const N: usize> scoped::DigestOp for Sha2Op<'_, '_, N> {
    type Output = Digest<N>;

    fn update(&mut self, input: &[u8]) -> Result<(), Self::Error> {
        self.sha.update(&mut self.state, input)
    }

    fn finalize(self) -> Result<Self::Output, Self::Error> {
        self.sha.finish(&self.state)
    }
}

/// A SHA-2 computation with an `N`-word digest that owns the driver.
pub struct OwnedSha2Op<'m, const N: usize> {
    sha: CaliptraSha<'m>,
    state: State,
}

impl<const N: usize> ErrorType for OwnedSha2Op<'_, N> {
    type Error = CaliptraShaError;
}

impl<'m, const N: usize> owned::DigestOp for OwnedSha2Op<'m, N> {
    type Output = Digest<N>;
    type Controller = CaliptraSha<'m>;

    fn update(mut self, data: &[u8]) -> Result<Self, Self::Error> {
        self.sha.update(&mut self.state, data)?;
        Ok(self)
    }

    fn finalize(mut self) -> Result<(Self::Output, Self::Controller), Self::Error> {
        let digest = self.sha.finish(&self.state)?;
        Ok((digest, self.sha))
    }

    fn cancel(self) -> Self::Controller {
        self.sha
    }
}

macro_rules! impl_sha2 {
    ($algorithm:ty, $code:expr, $words:literal) => {
        impl<'m> scoped::DigestInit<$algorithm> for CaliptraSha<'m> {
            type OpContext<'a>
                = Sha2Op<'a, 'm, $words>
            where
                Self: 'a;

            fn init(&mut self, _: $algorithm) -> Result<Self::OpContext<'_>, Self::Error> {
                let state = self.start($code)?;
                Ok(Sha2Op { sha: self, state })
            }
        }

        impl<'m> owned::DigestInit<$algorithm> for CaliptraSha<'m> {
            type Context = OwnedSha2Op<'m, $words>;

            fn init(mut self, _: $algorithm) -> Result<Self::Context, Self::Error> {
                let state = self.start($code)?;
                Ok(OwnedSha2Op { sha: self, state })
            }
        }
    };
}

impl_sha2!(Sha2_384, CmHashAlgorithm::Sha384 as u32, 12);
impl_sha2!(Sha2_512, CmHashAlgorithm::Sha512 as u32, 16);

/// A SHAKE256 computation that borrows the driver.
pub struct ShakeOp<'a, 'm> {
    sha: &'a mut CaliptraSha<'m>,
    state: ShakeState,
}

impl ErrorType for ShakeOp<'_, '_> {
    type Error = CaliptraShaError;
}

impl scoped::DigestOp for ShakeOp<'_, '_> {
    type Output = Digest<SHAKE_OUTPUT_WORDS>;

    fn update(&mut self, input: &[u8]) -> Result<(), Self::Error> {
        self.sha.shake_update(&mut self.state, input)
    }

    fn finalize(self) -> Result<Self::Output, Self::Error> {
        self.sha.shake_finish(&self.state)
    }
}

/// A SHAKE256 computation that owns the driver.
pub struct OwnedShakeOp<'m> {
    sha: CaliptraSha<'m>,
    state: ShakeState,
}

impl ErrorType for OwnedShakeOp<'_> {
    type Error = CaliptraShaError;
}

impl<'m> owned::DigestOp for OwnedShakeOp<'m> {
    type Output = Digest<SHAKE_OUTPUT_WORDS>;
    type Controller = CaliptraSha<'m>;

    fn update(mut self, data: &[u8]) -> Result<Self, Self::Error> {
        self.sha.shake_update(&mut self.state, data)?;
        Ok(self)
    }

    fn finalize(mut self) -> Result<(Self::Output, Self::Controller), Self::Error> {
        let output = self.sha.shake_finish(&self.state)?;
        Ok((output, self.sha))
    }

    fn cancel(self) -> Self::Controller {
        self.sha
    }
}

impl<'m> scoped::DigestInit<Shake256_512> for CaliptraSha<'m> {
    type OpContext<'a>
        = ShakeOp<'a, 'm>
    where
        Self: 'a;

    fn init(&mut self, _: Shake256_512) -> Result<Self::OpContext<'_>, Self::Error> {
        let state = self.shake_start()?;
        Ok(ShakeOp { sha: self, state })
    }
}

impl<'m> owned::DigestInit<Shake256_512> for CaliptraSha<'m> {
    type Context = OwnedShakeOp<'m>;

    fn init(mut self, _: Shake256_512) -> Result<Self::Context, Self::Error> {
        let state = self.shake_start()?;
        Ok(OwnedShakeOp { sha: self, state })
    }
}
