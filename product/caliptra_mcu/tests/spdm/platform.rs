// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The platform of this test's SPDM responder: a `SpdmPal`.
//!
//! The transport is the MCTP binding. The hash and the random number generator
//! use the Caliptra core through its mailbox.
//!
//! The certificate store has one slot, which holds one ECDSA P-384 chain.
//! The chain is the certificate chain of Caliptra's DPE (the LDevID, FMC
//! alias and runtime alias certificates), followed by a leaf certificate
//! that the DPE issues with `CertifyKey`. The chain has no root CA
//! certificate and no IDevID certificate, so the root hash of the SPDM
//! certificate chain is the hash of the LDevID certificate. caliptra-mcu-sw
//! builds the same chain for a slot that has no endorsement certificates
//! (`set_dpe_only_slot` in
//! `runtime/userspace/api/spdm-lib/pal/src/cert/store.rs`).
//!
//! The store signs with the key of the leaf certificate, through the `Sign`
//! command of the DPE.
//!
//! The responder has one measurement, whose value is a quote of Caliptra's
//! PCRs. The nonce of the quote is the nonce of the `GET_MEASUREMENTS`
//! request, or zero for a request that has none.
//!
//! TODO: replace the quote with EAT evidence (OpenPRoT/openprot#850).
//!
//! The session cryptography uses the Caliptra core: ECDH, HKDF, HMAC and
//! AES-256-GCM through its cryptographic mailbox. A key is a `Cmk`, so the
//! secrets of a session do not cross the mailbox in the clear. A secured
//! message is 24 bytes longer than its SPDM message and is built in a
//! scratch slot, so a session carries SPDM responses of at most
//! `SLOT_SIZE - 24` bytes. A chunk of a large response has
//! `DataTransferSize` bytes, which is more.
//!
//! There is no heap: scratch comes from a small fixed pool, and a persistent
//! allocation holds its value inline.
//!
//! The nonces of `CHALLENGE_AUTH` and `MEASUREMENTS` come from the Caliptra
//! random number generator.

use core::cell::{Cell, RefCell, RefMut};
use core::convert::Infallible;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};

use openprot_hal_blocking::certificate::{self, CertificateChain, CertificateStore, KeyAlgorithm};
use openprot_hal_blocking::digest::owned::{DigestInit, DigestOp};
use openprot_hal_blocking::digest::{Digest, Sha2_384};
use openprot_hal_blocking::dpe::{CertificateFormat, CertifyKey, ContextHandle, Sign};
use openprot_hal_blocking::ecdsa::{P384PublicKey, P384Signature};
use openprot_hal_blocking::rng::CryptoRng;
use openprot_mctp_api::MctpClient;
use openprot_spdm_transport_mctp::pal::{MctpPalIo, MctpPalTransport};
use spdm_crypto::ApiAlloc;
use spdm_errors::codes::{INVARIANT, NOT_IMPLEMENTED, OUT_OF_MEMORY};
use spdm_errors::PalResult;
use spdm_traits::{
    MeasurementInfo, Milliseconds, SigningInput, SpdmPal, SpdmPalAlloc, SpdmPalAsymAlgo,
    SpdmPalCertStore, SpdmPalHash, SpdmPalHashAlgo, SpdmPalIo, SpdmPalIoKind, SpdmPalIoTransport,
    SpdmPalMeasurements, SpdmPalRng, SpdmPalSessionCrypto, SPDM_NONCE_LEN,
};
use userspace::time::{Clock, Instant, SystemClock};
use veer_cmk::{CaliptraKeys, Cmk};
use veer_dpe::CaliptraDpe;
use veer_ecdh::{CaliptraEcdh, EcdhContext, CONTEXT_WORDS, EXCHANGE_DATA_SIZE};
use veer_hkdf::CaliptraHkdf;
use veer_hmac::CaliptraHmac;
use veer_mailbox::Mailbox;
use veer_pcr_quote::{CaliptraPcrQuote, PcrQuoteEcdsaP384, NONCE_SIZE};
use veer_rng::CaliptraRng;
use veer_sha::{CaliptraSha, Sha384State};
use veer_spdm_aes_gcm::{CaliptraSpdmAesGcm, MessageKey, TAG_SIZE};

/// The largest SPDM message that the responder sends or receives, which
/// fits in the 1032 bytes that the MCTP server accepts.
pub const MAX_SPDM_MESSAGE: u32 = 1024;

const SHA384_SIZE: usize = 48;
const SIGNATURE_SIZE: usize = 96;

// ---------------------------------------------------------------------------
// Allocator: fixed scratch slots, no heap
// ---------------------------------------------------------------------------

const SLOTS: usize = 4;
/// The largest SPDM message: `MAX_SPDM_MESSAGE`, which fits in the 1032 bytes
/// that the MCTP server accepts.
const SLOT_SIZE: usize = MAX_SPDM_MESSAGE as usize;
/// The largest SPDM message that the responder sends in chunks. The signed
/// `MEASUREMENTS` response with the quote is 1985 bytes.
const LARGE_SIZE: usize = 2048;

/// Index of the measurement whose value is the quote.
const QUOTE_INDEX: u8 = 0xfd;

/// The measurements: the quote, a raw freeform manifest that is not part of
/// the TCB.
const MEASUREMENTS: [MeasurementInfo; 1] = [MeasurementInfo {
    index: QUOTE_INDEX,
    value_size: size_of::<PcrQuoteEcdsaP384>() as u16,
    value_type: 4,
    is_raw: true,
    is_tcb: false,
}];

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

/// A persistent allocation: the value, held inline.
pub struct Inline<T>(T);

impl<T> Deref for Inline<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Inline<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

/// Owned response buffer. `SpdmPalAlloc::LargeBuf` has no borrow of the PAL, so
/// the storage lives inline in the value. CHALLENGE_AUTH always builds its
/// response in one, even when it is small.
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

/// The slot of the certificate store.
const SLOT: u8 = 0;

/// Selects the key of the leaf certificate. caliptra-mcu-sw uses the same
/// label for the key of its SPDM responder (`DPE_LEAF_LABEL`).
const LEAF_LABEL: [u8; 48] = {
    let mut label = [0; 48];
    let mut i = 0;
    while i < label.len() {
        label[i] = i as u8;
        i += 1;
    }
    label
};

/// The leaf key: the key that the default context of Caliptra's DPE derives
/// for [`LEAF_LABEL`].
pub struct LeafKey<'m> {
    mailbox: &'m Mailbox,
    /// The handle of the context for the next command.
    handle: Cell<ContextHandle>,
}

impl<'m> LeafKey<'m> {
    pub fn new(mailbox: &'m Mailbox) -> Self {
        Self {
            mailbox,
            handle: Cell::new(ContextHandle::DEFAULT),
        }
    }

    /// Asks the DPE for an X.509 certificate of the key and stores the
    /// certificate in `buf`.
    ///
    /// Returns the certificate, or `None` when the command fails or `buf` is
    /// too small.
    pub fn certify<'a>(&self, buf: &'a mut [u8]) -> Option<&'a [u8]> {
        let mut public_key = P384PublicKey::new([0; 48], [0; 48]);
        let output = CaliptraDpe::new(self.mailbox)
            .certify_key(
                &self.handle.get(),
                &LEAF_LABEL,
                CertificateFormat::X509,
                &mut public_key,
                buf,
            )
            .ok()?;
        self.handle.set(output.handle);
        buf.get(..output.certificate_len)
    }

    /// Signs `hash` with the key. Returns the signature as `r` then `s`, or
    /// `None` when the command fails.
    fn sign(&self, hash: &[u8; SHA384_SIZE]) -> Option<[u8; SIGNATURE_SIZE]> {
        let digest = Digest::new(zerocopy::transmute!(*hash));
        let mut signature = P384Signature::new([0; 48], [0; 48]);
        let handle = CaliptraDpe::new(self.mailbox)
            .sign(&self.handle.get(), &LEAF_LABEL, &digest, &mut signature)
            .ok()?;
        self.handle.set(handle);
        Some(zerocopy::transmute!(signature))
    }
}

/// Errors from [`OneSlot`].
#[derive(Debug)]
pub enum OneSlotError<E> {
    /// The slot is not slot 0.
    InvalidSlot,
    /// The slot has no chain for the key algorithm.
    NotProvisioned,
    /// The chain could not be read.
    Chain(E),
}

impl<E: certificate::Error> certificate::Error for OneSlotError<E> {
    fn kind(&self) -> certificate::ErrorKind {
        match self {
            Self::InvalidSlot => certificate::ErrorKind::InvalidSlot,
            Self::NotProvisioned => certificate::ErrorKind::NotProvisioned,
            Self::Chain(error) => error.kind(),
        }
    }
}

/// Certificate store with one slot, which holds one ECDSA P-384 chain.
pub struct OneSlot<C> {
    chain: C,
}

impl<C: CertificateChain> OneSlot<C> {
    pub fn new(chain: C) -> Self {
        Self { chain }
    }

    fn chain(
        &mut self,
        slot: u8,
        algorithm: KeyAlgorithm,
    ) -> Result<&mut C, OneSlotError<C::Error>> {
        match (slot, algorithm) {
            (SLOT, KeyAlgorithm::EcdsaP384) => Ok(&mut self.chain),
            (SLOT, _) => Err(OneSlotError::NotProvisioned),
            _ => Err(OneSlotError::InvalidSlot),
        }
    }
}

impl<C: CertificateChain> certificate::ErrorType for OneSlot<C> {
    type Error = OneSlotError<C::Error>;
}

impl<C: CertificateChain> CertificateStore for OneSlot<C> {
    fn slot_count(&self) -> u8 {
        1
    }

    fn chain_len(&mut self, slot: u8, algorithm: KeyAlgorithm) -> Result<usize, Self::Error> {
        self.chain(slot, algorithm)?
            .len()
            .map_err(OneSlotError::Chain)
    }

    fn read_chain(
        &mut self,
        slot: u8,
        algorithm: KeyAlgorithm,
        offset: usize,
        buf: &mut [u8],
    ) -> Result<usize, Self::Error> {
        self.chain(slot, algorithm)?
            .read(offset, buf)
            .map_err(OneSlotError::Chain)
    }
}

/// Returns the length in bytes, header included, of the DER SEQUENCE whose
/// first bytes are `start`.
fn der_sequence_len(start: &[u8]) -> Option<usize> {
    const SEQUENCE: u8 = 0x30;
    let (&tag, rest) = start.split_first()?;
    let (&first, rest) = rest.split_first()?;
    if tag != SEQUENCE {
        return None;
    }
    // Short form: the byte is the length of the content.
    if first < 0x80 {
        return Some(usize::from(first) + 2);
    }
    // Long form: the byte gives the number of length bytes that follow.
    let count = usize::from(first & 0x7f);
    if count == 0 || count > size_of::<u32>() {
        return None;
    }
    let content = rest
        .get(..count)?
        .iter()
        .fold(0u32, |len, byte| (len << 8) | u32::from(*byte));
    usize::try_from(content).ok()?.checked_add(2 + count)
}

/// The largest number of bytes of a DER header: the tag, the first length
/// byte and four more length bytes.
const DER_HEADER_MAX: usize = 6;

/// The number of bytes of a certificate that one hash command takes.
const HASH_PART: usize = 256;

/// Returns the SHA-384 hash of the first certificate of the chain that
/// [`SLOT`] of `store` holds.
fn first_certificate_hash<S: CertificateStore>(
    store: &mut S,
    mailbox: &Mailbox,
) -> Option<[u8; SHA384_SIZE]> {
    let mut read = |offset: usize, buf: &mut [u8]| {
        store
            .read_chain(SLOT, KeyAlgorithm::EcdsaP384, offset, buf)
            .ok()
    };
    let mut header = [0u8; DER_HEADER_MAX];
    let stored = read(0, &mut header)?;
    let len = der_sequence_len(header.get(..stored)?)?;

    let mut op = CaliptraSha::new(mailbox).init(Sha2_384).ok()?;
    let mut buf = [0u8; HASH_PART];
    let mut offset = 0usize;
    while offset < len {
        let part = buf.get_mut(..len.saturating_sub(offset).min(HASH_PART))?;
        if read(offset, part)? != part.len() {
            return None;
        }
        op = op.update(part).ok()?;
        offset = offset.checked_add(part.len())?;
    }
    let (digest, _) = op.finalize().ok()?;
    Some(zerocopy::transmute!(digest.value))
}

// ---------------------------------------------------------------------------
// VeerPal
// ---------------------------------------------------------------------------

/// The platform: MCTP transport, Caliptra hash/RNG/signing, one certificate
/// slot of a HAL certificate store `S`.
pub struct VeerPal<'m, 's, C: MctpClient, S> {
    transport: MctpPalTransport<'s, C>,
    mailbox: &'m Mailbox,
    slots: [RefCell<[u8; SLOT_SIZE]>; SLOTS],
    store: RefCell<S>,
    key: LeafKey<'m>,
    /// SHA-384 hash of the first certificate of the chain.
    root_hash: [u8; SHA384_SIZE],
    /// The time that `now` counts from.
    start: Instant,
}

impl<'m, 's, C: MctpClient, S: CertificateStore> VeerPal<'m, 's, C, S> {
    /// Hashes the first certificate of the chain that slot 0 of `store`
    /// holds, with the Caliptra core. `key` must be the key of the last
    /// certificate of that chain.
    ///
    /// Returns `None` when the chain cannot be read or hashed.
    pub fn new(
        transport: MctpPalTransport<'s, C>,
        mailbox: &'m Mailbox,
        mut store: S,
        key: LeafKey<'m>,
    ) -> Option<Self> {
        let root_hash = first_certificate_hash(&mut store, mailbox)?;
        Some(Self {
            transport,
            mailbox,
            slots: [const { RefCell::new([0u8; SLOT_SIZE]) }; SLOTS],
            store: RefCell::new(store),
            key,
            root_hash,
            start: SystemClock::now(),
        })
    }

    /// Returns the length in bytes of the chain.
    pub fn chain_len(&self) -> Option<usize> {
        self.store
            .try_borrow_mut()
            .ok()?
            .chain_len(SLOT, KeyAlgorithm::EcdsaP384)
            .ok()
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

impl<C: MctpClient, S: CertificateStore> SpdmPal for VeerPal<'_, '_, C, S> {
    /// The responder sends a large response in chunks. It accepts no large
    /// request.
    fn max_inbound_spdm_request_size(&self) -> usize {
        self.mtu()
    }

    fn generate_nonce(&self, io: &Self::Io<'_>, out: &mut [u8]) -> PalResult<()> {
        self.fill_random(io, out)
    }
}

// ---- transport (delegates to MCTP) ----------------------------------------

/// One received request. Wraps the MCTP one so that `VeerPal` (the `'m`
/// borrow and the store `S`) is known to outlive it.
pub struct VeerIo<'x, 'm, 's, C: MctpClient, S> {
    inner: MctpPalIo<'x, 's, C>,
    _pal: PhantomData<&'x VeerPal<'m, 's, C, S>>,
}

impl<C: MctpClient, S> SpdmPalIo for VeerIo<'_, '_, '_, C, S> {
    fn kind(&self) -> SpdmPalIoKind {
        self.inner.kind()
    }

    fn request(&self) -> &[u8] {
        self.inner.request()
    }
}

impl<'m, 's, C: MctpClient, S: CertificateStore> SpdmPalIoTransport for VeerPal<'m, 's, C, S> {
    type Io<'x>
        = VeerIo<'x, 'm, 's, C, S>
    where
        Self: 'x;

    fn secure_message_supported(&self) -> bool {
        self.transport.secure_message_supported()
    }
    fn header_size(&self) -> usize {
        self.transport.header_size()
    }
    // The stack ends a session whose handshake is not finished 5 seconds
    // after `KEY_EXCHANGE`.
    fn now(&self) -> Milliseconds {
        Milliseconds((SystemClock::now() - self.start).as_millis() as u64)
    }
    // The MCTP server accepts messages of at most 1032 bytes, less than the
    // transport's own MTU.
    fn mtu(&self) -> usize {
        MAX_SPDM_MESSAGE as usize
    }
    fn recv_request(&self) -> PalResult<Self::Io<'_>> {
        Ok(VeerIo {
            inner: self.transport.recv_request()?,
            _pal: PhantomData,
        })
    }
    fn send_response(
        &self,
        io: &Self::Io<'_>,
        kind: SpdmPalIoKind,
        msg: &mut [u8],
    ) -> PalResult<()> {
        self.transport.send_response(&io.inner, kind, msg)
    }
}

// ---- allocator -------------------------------------------------------------

impl<C: MctpClient, S: CertificateStore> ApiAlloc for VeerPal<'_, '_, C, S> {
    type Buf<'a>
        = SlotBuf<'a>
    where
        Self: 'a;

    fn alloc(&self, len: usize) -> PalResult<Self::Buf<'_>> {
        self.take(len)
    }
}

impl<C: MctpClient, S: CertificateStore> SpdmPalAlloc for VeerPal<'_, '_, C, S> {
    type Box<'a, T>
        = Never<'a, T>
    where
        Self: 'a,
        T: 'a;
    type Bytes<'a>
        = SlotBuf<'a>
    where
        Self: 'a;
    type LargeBuf = LargeBuf;
    type PersistentBox<T: Sized + 'static> = Inline<T>;

    fn alloc<T: Sized>(&self, _io: &impl SpdmPalIo, _value: T) -> PalResult<Self::Box<'_, T>> {
        Err(NOT_IMPLEMENTED)
    }

    fn alloc_bytes(&self, _io: &impl SpdmPalIo, len: usize) -> PalResult<Self::Bytes<'_>> {
        self.take(len)
    }

    fn large_buffered_msg_capacity(&self) -> usize {
        LARGE_SIZE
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

    fn large_buf_into_bytes(&self, buf: Self::LargeBuf, len: usize) -> PalResult<Self::Bytes<'_>> {
        if len > buf.len {
            return Err(INVARIANT);
        }
        let mut bytes = self.take(len)?;
        bytes.copy_from_slice(&buf[..len]);
        Ok(bytes)
    }

    fn alloc_persistent<T: Sized + 'static>(&self, value: T) -> PalResult<Self::PersistentBox<T>> {
        Ok(Inline(value))
    }
}

// ---- hash (Caliptra core) --------------------------------------------------

impl<C: MctpClient, S: CertificateStore> SpdmPalHash for VeerPal<'_, '_, C, S> {
    type State = Sha384State;

    fn hash_init(
        &self,
        _io: &impl SpdmPalIo,
        algo: SpdmPalHashAlgo,
        seed: &[u8],
    ) -> PalResult<Self::State> {
        match algo {
            SpdmPalHashAlgo::Sha384 => {
                let mut sha = CaliptraSha::new(self.mailbox);
                let mut state = sha.sha384_begin().map_err(|_| INVARIANT)?;
                if !seed.is_empty() {
                    sha.sha384_update(&mut state, seed).map_err(|_| INVARIANT)?;
                }
                Ok(state)
            }
        }
    }

    fn hash_update(
        &self,
        _io: &impl SpdmPalIo,
        state: &mut Self::State,
        data: &[u8],
    ) -> PalResult<()> {
        CaliptraSha::new(self.mailbox)
            .sha384_update(state, data)
            .map_err(|_| INVARIANT)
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
        let digest = CaliptraSha::new(self.mailbox)
            .sha384_finish(state)
            .map_err(|_| INVARIANT)?;
        out.get_mut(..SHA384_SIZE)
            .ok_or(INVARIANT)?
            .copy_from_slice(&digest);
        Ok(())
    }
}

// ---- rng (Caliptra core) ---------------------------------------------------

impl<C: MctpClient, S: CertificateStore> SpdmPalRng for VeerPal<'_, '_, C, S> {
    fn fill_random(&self, _io: &impl SpdmPalIo, out: &mut [u8]) -> PalResult<()> {
        CaliptraRng::new(self.mailbox)
            .fill(out)
            .map_err(|_| INVARIANT)
    }
}

// ---- cert store ------------------------------------------------------------

fn check(slot: u8, algo: SpdmPalAsymAlgo) -> PalResult<()> {
    if slot == SLOT && algo == SpdmPalAsymAlgo::EccP384 {
        Ok(())
    } else {
        Err(INVARIANT)
    }
}

impl<C: MctpClient, S: CertificateStore> SpdmPalCertStore for VeerPal<'_, '_, C, S> {
    fn supported_slots(&self) -> u8 {
        0x01
    }

    fn provisioned_slots(&self, algo: SpdmPalAsymAlgo) -> u8 {
        (algo == SpdmPalAsymAlgo::EccP384) as u8
    }

    fn cert_chain_slot_size(
        &self,
        io: &Self::Io<'_>,
        slot: u8,
        algo: SpdmPalAsymAlgo,
    ) -> PalResult<usize> {
        self.cert_chain_len(io, slot, algo)
    }

    fn cert_chain_len(
        &self,
        _io: &Self::Io<'_>,
        slot: u8,
        algo: SpdmPalAsymAlgo,
    ) -> PalResult<usize> {
        check(slot, algo)?;
        self.store
            .try_borrow_mut()
            .map_err(|_| INVARIANT)?
            .chain_len(slot, KeyAlgorithm::EcdsaP384)
            .map_err(|_| INVARIANT)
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
            .copy_from_slice(&self.root_hash);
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
        self.store
            .try_borrow_mut()
            .map_err(|_| INVARIANT)?
            .read_chain(slot, KeyAlgorithm::EcdsaP384, offset, dst)
            .map_err(|_| INVARIANT)
    }

    fn sign(
        &self,
        _io: &Self::Io<'_>,
        slot: u8,
        signing_input: SigningInput<'_>,
        signature: &mut [u8],
    ) -> PalResult<usize> {
        check(slot, SpdmPalAsymAlgo::EccP384)?;
        match signing_input {
            SigningInput::EccP384Digest(digest) => {
                let sig = self.key.sign(digest).ok_or(INVARIANT)?;
                signature
                    .get_mut(..SIGNATURE_SIZE)
                    .ok_or(INVARIANT)?
                    .copy_from_slice(&sig);
                Ok(SIGNATURE_SIZE)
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
}

// ---- measurements ----------------------------------------------------------

impl<C: MctpClient, S: CertificateStore> SpdmPalMeasurements for VeerPal<'_, '_, C, S> {
    fn measurement_info(&self) -> &[MeasurementInfo] {
        &MEASUREMENTS
    }

    fn get_measurement_value(
        &self,
        _io: &Self::Io<'_>,
        index: u8,
        nonce: Option<&[u8; SPDM_NONCE_LEN]>,
        _asym_algo: SpdmPalAsymAlgo,
        out: &mut [u8],
    ) -> PalResult<usize> {
        if index != QUOTE_INDEX {
            return Err(INVARIANT);
        }
        let mut quote = PcrQuoteEcdsaP384::new();
        CaliptraPcrQuote::new(self.mailbox)
            .quote_ecdsa_p384(nonce.unwrap_or(&[0; NONCE_SIZE]), &mut quote)
            .map_err(|_| INVARIANT)?;
        let quote = quote.as_bytes();
        out.get_mut(..quote.len())
            .ok_or(INVARIANT)?
            .copy_from_slice(quote);
        Ok(quote.len())
    }
}

// ---- session crypto (Caliptra core) ----------------------------------------

/// Size in bytes of the ECDH context that the stack keeps between
/// `ecdh_generate` and `ecdh_finish`.
const ECDH_CONTEXT_SIZE: usize = CONTEXT_WORDS * 4;

/// Size in bytes of the key that `hkdf_expand` returns.
const EXPANDED_KEY_SIZE: u32 = 48;

impl<C: MctpClient, S: CertificateStore> SpdmPalSessionCrypto for VeerPal<'_, '_, C, S> {
    type Key = Cmk;

    fn ecdh_generate(
        &self,
        _io: &impl SpdmPalIo,
        context: &mut [u8],
        exchange_data: &mut [u8],
    ) -> PalResult<()> {
        let context: &mut [u8; ECDH_CONTEXT_SIZE] = context.try_into().map_err(|_| INVARIANT)?;
        let exchange_data: &mut [u8; EXCHANGE_DATA_SIZE] =
            exchange_data.try_into().map_err(|_| INVARIANT)?;
        let generated = CaliptraEcdh::new(self.mailbox)
            .generate(exchange_data)
            .map_err(|_| INVARIANT)?;
        *context = zerocopy::transmute!(*generated.as_words());
        Ok(())
    }

    fn ecdh_finish(
        &self,
        _io: &impl SpdmPalIo,
        context: &[u8],
        peer_exchange_data: &[u8],
    ) -> PalResult<Self::Key> {
        let context: &[u8; ECDH_CONTEXT_SIZE] = context.try_into().map_err(|_| INVARIANT)?;
        let peer_exchange_data: &[u8; EXCHANGE_DATA_SIZE] =
            peer_exchange_data.try_into().map_err(|_| INVARIANT)?;
        let context = EcdhContext::from_words(zerocopy::transmute!(*context));
        CaliptraEcdh::new(self.mailbox)
            .finish(&context, peer_exchange_data)
            .map_err(|_| INVARIANT)
    }

    fn hkdf_extract_bytes(
        &self,
        io: &impl SpdmPalIo,
        salt: &[u8],
        ikm: &Self::Key,
    ) -> PalResult<Self::Key> {
        let salt = self.import_key(io, salt)?;
        self.hkdf_extract_key(io, &salt, ikm)
    }

    fn hkdf_extract_key(
        &self,
        _io: &impl SpdmPalIo,
        salt: &Self::Key,
        ikm: &Self::Key,
    ) -> PalResult<Self::Key> {
        CaliptraHkdf::new(self.mailbox)
            .extract(salt, ikm)
            .map_err(|_| INVARIANT)
    }

    fn hkdf_expand(
        &self,
        _io: &impl SpdmPalIo,
        prk: &Self::Key,
        key_size: u32,
        info: &[u8],
    ) -> PalResult<Self::Key> {
        if key_size != EXPANDED_KEY_SIZE {
            return Err(NOT_IMPLEMENTED);
        }
        CaliptraHkdf::new(self.mailbox)
            .expand(prk, info)
            .map_err(|_| INVARIANT)
    }

    fn hmac(
        &self,
        _io: &impl SpdmPalIo,
        key: &Self::Key,
        data: &[u8],
        out: &mut [u8],
    ) -> PalResult<usize> {
        let mac = CaliptraHmac::new(self.mailbox)
            .hmac_sha384(key, data)
            .map_err(|_| INVARIANT)?;
        let mac = mac.as_bytes();
        out.get_mut(..mac.len())
            .ok_or(INVARIANT)?
            .copy_from_slice(mac);
        Ok(mac.len())
    }

    // The key crosses the mailbox in the clear. The stack imports only
    // values that are not secret: the salts of HKDF-Extract.
    fn import_key(&self, _io: &impl SpdmPalIo, data: &[u8]) -> PalResult<Self::Key> {
        CaliptraKeys::new(self.mailbox)
            .import_hmac_key(data)
            .map_err(|_| INVARIANT)
    }

    fn aead_encrypt(
        &self,
        _io: &impl SpdmPalIo,
        key: &Self::Key,
        spdm_version: u8,
        seq: u64,
        aad: &[u8],
        plaintext: &[u8],
        ciphertext: &mut [u8],
    ) -> PalResult<(usize, [u8; TAG_SIZE])> {
        let ciphertext = ciphertext.get_mut(..plaintext.len()).ok_or(INVARIANT)?;
        let key = MessageKey {
            key,
            spdm_version,
            sequence_number: seq,
        };
        let tag = CaliptraSpdmAesGcm::new(self.mailbox)
            .encrypt(key, aad, plaintext, ciphertext)
            .map_err(|_| INVARIANT)?;
        Ok((plaintext.len(), tag))
    }

    fn aead_decrypt(
        &self,
        _io: &impl SpdmPalIo,
        key: &Self::Key,
        spdm_version: u8,
        seq: u64,
        aad: &[u8],
        ciphertext: &[u8],
        tag: &[u8; TAG_SIZE],
        plaintext: &mut [u8],
    ) -> PalResult<usize> {
        let plaintext = plaintext.get_mut(..ciphertext.len()).ok_or(INVARIANT)?;
        let key = MessageKey {
            key,
            spdm_version,
            sequence_number: seq,
        };
        CaliptraSpdmAesGcm::new(self.mailbox)
            .decrypt(key, aad, ciphertext, tag, plaintext)
            .map_err(|_| INVARIANT)?;
        Ok(ciphertext.len())
    }
}
