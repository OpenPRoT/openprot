// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! `SpdmPal` for the SPDM auth stress test responder.
//!
//! Throwaway mock, kept behaviourally identical to the legacy
//! `mock_platform.rs` that the requester image still links: the same XOR
//! "hash", the same constant cert chain / root hash / signature. Both images
//! must keep computing the same fake digests.
//!
//! The transport is the real MCTP binding; everything else is a mock. There is
//! no heap: scratch comes from a small fixed pool, and the large-buffer and
//! persistent allocators are unsupported (the test stops at CHALLENGE, so
//! neither chunking nor sessions are exercised).

use core::cell::{Cell, RefCell};
use core::cell::RefMut;
use core::convert::Infallible;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};

use openprot_mctp_api::MctpClient;
use openprot_spdm_transport_mctp::pal::{MctpPalIo, MctpPalTransport};
use spdm_crypto::ApiAlloc;
use spdm_errors::codes::{INVARIANT, NOT_IMPLEMENTED, OUT_OF_MEMORY};
use spdm_errors::{domain, PalErrorCode, PalResult};
use spdm_traits::{
    MeasurementInfo, Milliseconds, SigningInput, SpdmPal, SpdmPalAlloc, SpdmPalAsymAlgo,
    SpdmPalCertStore, SpdmPalHash, SpdmPalHashAlgo, SpdmPalIo, SpdmPalIoKind, SpdmPalIoTransport,
    SpdmPalMeasurements, SpdmPalRng, SpdmPalSessionCrypto, SPDM_NONCE_LEN,
};

/// Returned by `recv_request` once `MAX_ROUNDS` CHALLENGE_AUTHs have been sent,
/// which makes `SpdmStack::run` return so the responder can finish the test.
pub const DONE: PalErrorCode = PalErrorCode::new(domain::INTERNAL, 0x7F, 0x0001);

/// SPDM response code for CHALLENGE_AUTH (the last message of each round).
const RSP_CHALLENGE_AUTH: u8 = 0x03;

// ---------------------------------------------------------------------------
// Allocator: fixed scratch slots, no heap
// ---------------------------------------------------------------------------

const SLOTS: usize = 4;
/// Matches the MCTP MTU, the largest response the stack builds in one buffer.
const SLOT_SIZE: usize = 2048;
/// Largest single response the mock can build (matches the MCTP MTU).
const LARGE_SIZE: usize = 2048;

/// Scratch buffer borrowed from one pool slot; returned to the pool on drop.
pub struct SlotBuf<'a> {
    slot: RefMut<'a, [u8; SLOT_SIZE]>,
    len: usize,
}

impl Deref for SlotBuf<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.slot[..self.len]
    }
}

impl DerefMut for SlotBuf<'_> {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.slot[..self.len]
    }
}

/// An allocation that can never exist (unsupported allocator entry points).
pub struct Never<'a, T: ?Sized>(Infallible, PhantomData<&'a T>);

impl<T: ?Sized> Deref for Never<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        match self.0 {}
    }
}

impl<T: ?Sized> DerefMut for Never<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        match self.0 {}
    }
}

/// Owned response buffer. `SpdmPalAlloc::LargeBuf` has no borrow of the PAL, so
/// the storage lives inline in the value. CHALLENGE_AUTH always builds its
/// response in one, even when it is small.
// ponytail: inline 2 KiB array, moved by value; swap for a pooled static buffer
// if chunked transfers (responses over one MTU) are ever enabled.
pub struct LargeBuf {
    data: [u8; LARGE_SIZE],
    len: usize,
}

impl Deref for LargeBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.data[..self.len]
    }
}

impl DerefMut for LargeBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.data[..self.len]
    }
}

/// `SpdmPalAlloc::Bytes`: either a pool slot or a large buffer that was
/// trimmed to its final length by `large_buf_into_bytes`.
pub enum Bytes<'a> {
    Slot(SlotBuf<'a>),
    Large(LargeBuf),
}

impl Deref for Bytes<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Bytes::Slot(b) => b,
            Bytes::Large(b) => b,
        }
    }
}

impl DerefMut for Bytes<'_> {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Bytes::Slot(b) => b,
            Bytes::Large(b) => b,
        }
    }
}

// ---------------------------------------------------------------------------
// Hash: same 4 KiB XOR mock as before
// ---------------------------------------------------------------------------

const HASH_BUF_SIZE: usize = 4096;

/// Running state of the mock hash.
#[derive(Clone)]
pub struct MockHashState {
    buffer: [u8; HASH_BUF_SIZE],
    len: usize,
}

// ---------------------------------------------------------------------------
// MockPal
// ---------------------------------------------------------------------------

/// Mock platform: real MCTP transport, everything else fake.
pub struct MockPal<'s, C: MctpClient> {
    transport: MctpPalTransport<'s, C>,
    slots: [RefCell<[u8; SLOT_SIZE]>; SLOTS],
    /// CHALLENGE_AUTH responses sent so far.
    rounds: Cell<u32>,
}

impl<'s, C: MctpClient> MockPal<'s, C> {
    pub fn new(transport: MctpPalTransport<'s, C>) -> Self {
        Self {
            transport,
            slots: [const { RefCell::new([0u8; SLOT_SIZE]) }; SLOTS],
            rounds: Cell::new(0),
        }
    }

    fn take(&self, len: usize) -> PalResult<SlotBuf<'_>> {
        if len > SLOT_SIZE {
            return Err(OUT_OF_MEMORY);
        }
        for s in &self.slots {
            if let Ok(mut slot) = s.try_borrow_mut() {
                slot[..len].fill(0);
                return Ok(SlotBuf { slot, len });
            }
        }
        Err(OUT_OF_MEMORY)
    }
}

impl<C: MctpClient> SpdmPal for MockPal<'_, C> {}

// ---- transport (delegates to MCTP) ----------------------------------------

impl<'s, C: MctpClient> SpdmPalIoTransport for MockPal<'s, C> {
    type Io<'x>
        = MctpPalIo<'x, 's, C>
    where
        Self: 'x;

    fn secure_message_supported(&self) -> bool {
        self.transport.secure_message_supported()
    }
    fn header_size(&self) -> usize {
        self.transport.header_size()
    }
    fn now(&self) -> Milliseconds {
        self.transport.now()
    }
    fn mtu(&self) -> usize {
        self.transport.mtu()
    }
    fn recv_request(&self) -> PalResult<Self::Io<'_>> {
        if self.rounds.get() >= crate::rounds::MAX_ROUNDS {
            return Err(DONE);
        }
        self.transport.recv_request()
    }
    fn send_response(
        &self,
        io: &Self::Io<'_>,
        kind: SpdmPalIoKind,
        msg: &mut [u8],
    ) -> PalResult<()> {
        self.transport.send_response(io, kind, msg)?;
        // header_size() is 0, so msg[1] is the SPDM response code.
        if msg.get(1) == Some(&RSP_CHALLENGE_AUTH) {
            self.rounds.set(self.rounds.get() + 1);
        }
        Ok(())
    }
}

// ---- allocator -------------------------------------------------------------

impl<C: MctpClient> ApiAlloc for MockPal<'_, C> {
    type Buf<'a>
        = SlotBuf<'a>
    where
        Self: 'a;

    fn alloc(&self, len: usize) -> PalResult<Self::Buf<'_>> {
        self.take(len)
    }
}

impl<C: MctpClient> SpdmPalAlloc for MockPal<'_, C> {
    type Box<'a, T>
        = Never<'a, T>
    where
        Self: 'a,
        T: 'a;
    type Bytes<'a>
        = Bytes<'a>
    where
        Self: 'a;
    type LargeBuf = LargeBuf;
    type PersistentBox<T: Sized + 'static> = Never<'static, T>;

    fn alloc<T: Sized>(&self, _io: &impl SpdmPalIo, _value: T) -> PalResult<Self::Box<'_, T>> {
        Err(NOT_IMPLEMENTED)
    }

    fn alloc_bytes(&self, _io: &impl SpdmPalIo, len: usize) -> PalResult<Self::Bytes<'_>> {
        self.take(len).map(Bytes::Slot)
    }

    // ponytail: reporting 0 (< mtu) keeps CHUNK unadvertised, as before; the
    // large buffer is still available for single-MTU responses.
    fn large_buffered_msg_capacity(&self) -> usize {
        0
    }

    fn alloc_large_buf(&self, len: usize) -> PalResult<Self::LargeBuf> {
        if len > LARGE_SIZE {
            return Err(OUT_OF_MEMORY);
        }
        Ok(LargeBuf {
            data: [0u8; LARGE_SIZE],
            len,
        })
    }

    fn large_buf_into_bytes(
        &self,
        mut buf: Self::LargeBuf,
        len: usize,
    ) -> PalResult<Self::Bytes<'_>> {
        if len > buf.len {
            return Err(INVARIANT);
        }
        buf.len = len;
        Ok(Bytes::Large(buf))
    }

    // ponytail: persistent boxes hold session state; KEY_EXCHANGE is not part
    // of this test, so it fails cleanly instead of needing a static pool.
    fn alloc_persistent<T: Sized + 'static>(&self, _value: T) -> PalResult<Self::PersistentBox<T>> {
        Err(NOT_IMPLEMENTED)
    }
}

// ---- hash ------------------------------------------------------------------

impl<C: MctpClient> SpdmPalHash for MockPal<'_, C> {
    type State = MockHashState;

    // The legacy mock ignored the `init` data argument (only `update` bytes
    // counted). Keep that: the legacy requester recomputes the same digests.
    fn hash_init(
        &self,
        _io: &impl SpdmPalIo,
        algo: SpdmPalHashAlgo,
        _seed: &[u8],
    ) -> PalResult<Self::State> {
        match algo {
            SpdmPalHashAlgo::Sha384 => Ok(MockHashState {
                buffer: [0u8; HASH_BUF_SIZE],
                len: 0,
            }),
        }
    }

    fn hash_update(
        &self,
        _io: &impl SpdmPalIo,
        state: &mut Self::State,
        data: &[u8],
    ) -> PalResult<()> {
        let to_copy = data.len().min(HASH_BUF_SIZE - state.len);
        state.buffer[state.len..state.len + to_copy].copy_from_slice(&data[..to_copy]);
        state.len += to_copy;
        Ok(())
    }

    fn hash_clone(&self, _io: &impl SpdmPalIo, state: &Self::State) -> PalResult<Self::State> {
        Ok(state.clone())
    }

    fn hash_finish(
        &self,
        _io: &impl SpdmPalIo,
        state: &mut Self::State,
        out: &mut [u8],
    ) -> PalResult<()> {
        let size = SpdmPalHashAlgo::Sha384.hash_size();
        if out.len() < size {
            return Err(INVARIANT);
        }
        let x = state.buffer[..state.len].iter().fold(0u8, |a, b| a ^ b);
        out[..size].fill(x);
        Ok(())
    }
}

// ---- rng -------------------------------------------------------------------

impl<C: MctpClient> SpdmPalRng for MockPal<'_, C> {
    fn fill_random(&self, _io: &impl SpdmPalIo, out: &mut [u8]) -> PalResult<()> {
        for (i, b) in out.iter_mut().enumerate() {
            *b = (i & 0xFF) as u8;
        }
        Ok(())
    }
}

// ---- cert store ------------------------------------------------------------

const CERT_CHAIN: [u8; 32] = [0xAA; 32];
const ROOT_HASH_BYTE: u8 = 0xBB;
const SIGNATURE_BYTE: u8 = 0xCC;

fn check(slot: u8, algo: SpdmPalAsymAlgo) -> PalResult<()> {
    if slot == 0 && algo == SpdmPalAsymAlgo::EccP384 {
        Ok(())
    } else {
        Err(INVARIANT)
    }
}

impl<C: MctpClient> SpdmPalCertStore for MockPal<'_, C> {
    fn supported_slots(&self) -> u8 {
        0x01
    }

    fn provisioned_slots(&self, algo: SpdmPalAsymAlgo) -> u8 {
        (algo == SpdmPalAsymAlgo::EccP384) as u8
    }

    fn cert_chain_slot_size(
        &self,
        _io: &Self::Io<'_>,
        slot: u8,
        algo: SpdmPalAsymAlgo,
    ) -> PalResult<usize> {
        check(slot, algo).map(|_| CERT_CHAIN.len())
    }

    fn cert_chain_len(
        &self,
        _io: &Self::Io<'_>,
        slot: u8,
        algo: SpdmPalAsymAlgo,
    ) -> PalResult<usize> {
        check(slot, algo).map(|_| CERT_CHAIN.len())
    }

    fn root_cert_hash(
        &self,
        _io: &Self::Io<'_>,
        slot: u8,
        algo: SpdmPalAsymAlgo,
        hash_algo: SpdmPalHashAlgo,
        out: &mut [u8],
    ) -> PalResult<()> {
        check(slot, algo)?;
        out.get_mut(..hash_algo.hash_size())
            .ok_or(INVARIANT)?
            .fill(ROOT_HASH_BYTE);
        Ok(())
    }

    fn read_cert_chain(
        &self,
        _io: &Self::Io<'_>,
        slot: u8,
        algo: SpdmPalAsymAlgo,
        offset: usize,
        dst: &mut [u8],
    ) -> PalResult<usize> {
        check(slot, algo)?;
        // Past the end reads 0 bytes (the streaming loops stop on that).
        let src = CERT_CHAIN.get(offset..).unwrap_or(&[]);
        let n = src.len().min(dst.len());
        dst[..n].copy_from_slice(&src[..n]);
        Ok(n)
    }

    fn sign(
        &self,
        _io: &Self::Io<'_>,
        slot: u8,
        algo: SpdmPalAsymAlgo,
        signing_input: SigningInput<'_>,
        signature: &mut [u8],
    ) -> PalResult<usize> {
        check(slot, algo)?;
        match signing_input {
            SigningInput::EccP384Digest(_) => {
                let n = algo.signature_size();
                signature
                    .get_mut(..n)
                    .ok_or(INVARIANT)?
                    .fill(SIGNATURE_BYTE);
                Ok(n)
            }
            SigningInput::Mldsa87RawMessage { .. } => Err(NOT_IMPLEMENTED),
        }
    }

    fn key_pair_id(&self, _slot: u8, _algo: SpdmPalAsymAlgo) -> Option<u8> {
        None
    }

    fn cert_info(&self, _slot: u8, _algo: SpdmPalAsymAlgo) -> Option<u8> {
        None
    }

    fn key_usage_mask(&self, _slot: u8, _algo: SpdmPalAsymAlgo) -> Option<u16> {
        None
    }

    fn generate_nonce(&self, _io: &Self::Io<'_>, out: &mut [u8]) -> PalResult<()> {
        for (i, b) in out.iter_mut().enumerate() {
            *b = ((i + 0x42) & 0xFF) as u8;
        }
        Ok(())
    }
}

// ---- measurements ----------------------------------------------------------

// ponytail: the legacy mock exposed a PCR quote, which has no equivalent in the
// indexed-block API; this test never sends GET_MEASUREMENTS, so expose none.
impl<C: MctpClient> SpdmPalMeasurements for MockPal<'_, C> {
    fn measurement_info(&self) -> &[MeasurementInfo] {
        &[]
    }

    fn get_measurement_value(
        &self,
        _io: &Self::Io<'_>,
        _index: u8,
        _nonce: Option<&[u8; SPDM_NONCE_LEN]>,
        _asym_algo: SpdmPalAsymAlgo,
        _out: &mut [u8],
    ) -> PalResult<usize> {
        Err(INVARIANT)
    }
}

// ---- session crypto (unsupported: no KEY_EXCHANGE in this test) ------------

impl<C: MctpClient> SpdmPalSessionCrypto for MockPal<'_, C> {
    type Key = ();

    fn ecdh_generate(&self, _: &impl SpdmPalIo, _: &mut [u8], _: &mut [u8]) -> PalResult<()> {
        Err(NOT_IMPLEMENTED)
    }

    fn ecdh_finish(&self, _: &impl SpdmPalIo, _: &[u8], _: &[u8]) -> PalResult<Self::Key> {
        Err(NOT_IMPLEMENTED)
    }

    fn hkdf_extract_bytes(
        &self,
        _: &impl SpdmPalIo,
        _: &[u8],
        _: &Self::Key,
    ) -> PalResult<Self::Key> {
        Err(NOT_IMPLEMENTED)
    }

    fn hkdf_extract_key(
        &self,
        _: &impl SpdmPalIo,
        _: &Self::Key,
        _: &Self::Key,
    ) -> PalResult<Self::Key> {
        Err(NOT_IMPLEMENTED)
    }

    fn hkdf_expand(&self, _: &impl SpdmPalIo, _: &Self::Key, _: u32, _: &[u8]) -> PalResult<Self::Key> {
        Err(NOT_IMPLEMENTED)
    }

    fn hmac(&self, _: &impl SpdmPalIo, _: &Self::Key, _: &[u8], _: &mut [u8]) -> PalResult<usize> {
        Err(NOT_IMPLEMENTED)
    }

    fn import_key(&self, _: &impl SpdmPalIo, _: &[u8]) -> PalResult<Self::Key> {
        Err(NOT_IMPLEMENTED)
    }

    fn aead_encrypt(
        &self,
        _: &impl SpdmPalIo,
        _: &Self::Key,
        _: u8,
        _: u64,
        _: &[u8],
        _: &[u8],
        _: &mut [u8],
    ) -> PalResult<(usize, [u8; 16])> {
        Err(NOT_IMPLEMENTED)
    }

    fn aead_decrypt(
        &self,
        _: &impl SpdmPalIo,
        _: &Self::Key,
        _: u8,
        _: u64,
        _: &[u8],
        _: &[u8],
        _: &[u8; 16],
        _: &mut [u8],
    ) -> PalResult<usize> {
        Err(NOT_IMPLEMENTED)
    }
}
