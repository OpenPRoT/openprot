// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! # MLDSA Digital Signature HAL Traits
//!
//! This module provides blocking Hardware Abstraction Layer (HAL) traits for
//! the Module-Lattice-Based Digital Signature Algorithm (MLDSA) of FIPS 204.
//!
//! ## Key Components
//!
//! - `ParameterSet` - The types that an MLDSA parameter set defines
//! - `Mldsa87` - The MLDSA-87 parameter set
//! - `Mldsa87PublicKey`, `Mldsa87Signature` - Encoded MLDSA-87 values, stored
//!   as 32-bit words
//! - `MldsaVerify` - Trait for signature verification
//! - `public_key_hash` - Computes the hash `tr` of a public key
//! - `message_representative` - Computes the message representative `mu`
//!
//! ## Scope
//!
//! The traits cover the pure variant of MLDSA (`ML-DSA.Sign` and
//! `ML-DSA.Verify` of FIPS 204), which signs a message and a context string.
//!
//! Signing is in the DPE module: [`dpe::Sign`](crate::dpe::Sign) with the
//! [`Mldsa87ExternalMu`](crate::dpe::Mldsa87ExternalMu) profile signs a
//! message representative with a key that a DICE Protection Environment
//! holds. This module has no trait for signing with a private key that the
//! caller holds.
//!
//! ## Message Representative
//!
//! MLDSA signs the message representative `mu`, a 64-byte SHAKE256 hash of
//! the public key hash `tr`, the context string and the message. FIPS 204
//! lets a caller compute `mu` and pass it to a signer that holds the private
//! key ("external mu"). The caller then needs the public key and a SHAKE256
//! implementation.
//!
//! ## Example Usage
//!
//! ```rust
//! use openprot_hal_blocking::digest::scoped::DigestInit;
//! use openprot_hal_blocking::digest::Shake256_512;
//! use openprot_hal_blocking::mldsa::{
//!     message_representative, public_key_hash, MessageRepresentativeError, Mldsa87PublicKey, Mu,
//! };
//!
//! /// Computes the value that a signer with external `mu` signs.
//! fn mu_for<H: DigestInit<Shake256_512>>(
//!     hasher: &mut H,
//!     public_key: &Mldsa87PublicKey,
//!     context: &[u8],
//!     message: &[u8],
//! ) -> Result<Mu, MessageRepresentativeError> {
//!     let tr = public_key_hash(hasher, public_key.as_ref())
//!         .map_err(MessageRepresentativeError::Digest)?;
//!     message_representative(hasher, &tr, context, &[message])
//! }
//! ```

use core::fmt;

use zerocopy::IntoBytes;

use crate::digest::scoped::{DigestInit, DigestOp};
use crate::digest::{self, DigestAlgorithm, Error as _, Shake256_512};

/// The largest length in bytes of a context string.
pub const MAX_CONTEXT_LEN: usize = 255;

/// Error kind.
///
/// A common set of MLDSA errors. Generic code can act on these kinds without
/// knowing the error type of an implementation.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The implementation is in use and cannot serve the operation.
    Busy,

    /// The signature is not a signature of the message and context string by
    /// the public key.
    InvalidSignature,

    /// The context string is longer than [`MAX_CONTEXT_LEN`] bytes.
    InvalidContext,

    /// The implementation does not support the context string or the length
    /// of the message.
    NotSupported,

    /// Another error.
    Other,
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => write!(f, "MLDSA implementation is busy"),
            Self::InvalidSignature => write!(f, "invalid MLDSA signature"),
            Self::InvalidContext => write!(f, "MLDSA context string too long"),
            Self::NotSupported => write!(f, "MLDSA operation not supported"),
            Self::Other => write!(f, "MLDSA operation failed"),
        }
    }
}

/// Trait for MLDSA errors.
///
/// Implementations define their own error types and map them to an
/// [`ErrorKind`], on which generic code can act.
pub trait Error: fmt::Debug {
    /// Converts the error to a generic error kind.
    fn kind(&self) -> ErrorKind;
}

impl Error for core::convert::Infallible {
    fn kind(&self) -> ErrorKind {
        match *self {}
    }
}

/// Trait for types that have an associated error type.
pub trait ErrorType {
    /// Error type.
    type Error: Error;
}

impl<T: ErrorType + ?Sized> ErrorType for &mut T {
    type Error = T::Error;
}

/// The types that an MLDSA parameter set defines.
pub trait ParameterSet {
    /// A public key in the encoding of FIPS 204 (`pkEncode`).
    type PublicKey: AsRef<[u8]>;

    /// A signature in the encoding of FIPS 204 (`sigEncode`).
    type Signature: AsRef<[u8]>;
}

/// The MLDSA-87 parameter set.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Mldsa87;

impl ParameterSet for Mldsa87 {
    type PublicKey = Mldsa87PublicKey;
    type Signature = Mldsa87Signature;
}

/// An MLDSA-87 public key in the encoding of FIPS 204, stored as 32-bit
/// words.
///
/// The bytes of the words, in memory order, are the bytes of the key. Code
/// that moves a key between a device and memory can then move whole words.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Mldsa87PublicKey(pub [u32; Self::WORDS]);

impl Mldsa87PublicKey {
    /// The length of a public key in bytes.
    pub const LEN: usize = 2592;

    /// The length of a public key in words.
    pub const WORDS: usize = Self::LEN / 4;

    /// The bytes of the key, for a caller that fills them in.
    pub fn as_mut_bytes(&mut self) -> &mut [u8] {
        self.0.as_mut_bytes()
    }
}

const _: () = assert!(Mldsa87PublicKey::LEN.is_multiple_of(4));

impl AsRef<[u8]> for Mldsa87PublicKey {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// An MLDSA-87 signature in the encoding of FIPS 204, stored as 32-bit
/// words.
///
/// The bytes of the words, in memory order, are the bytes of the signature
/// and then padding. A signature is 4627 bytes, so the last word has one
/// byte of padding. Code that moves a signature between a device and memory
/// can then move whole words.
///
/// An implementation that stores a signature sets the padding to zero. An
/// implementation that reads a signature can reject one whose padding is not
/// zero.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Mldsa87Signature(pub [u32; Self::WORDS]);

impl Mldsa87Signature {
    /// The length of a signature in bytes.
    pub const LEN: usize = 4627;

    /// The length in words of a signature and its padding.
    pub const WORDS: usize = Self::LEN.div_ceil(4);

    /// The bytes of the signature, without the padding, for a caller that
    /// fills them in.
    pub fn as_mut_bytes(&mut self) -> &mut [u8] {
        self.0
            .as_mut_bytes()
            .get_mut(..Self::LEN)
            .unwrap_or(&mut [])
    }
}

impl AsRef<[u8]> for Mldsa87Signature {
    /// The bytes of the signature, without the padding.
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes().get(..Self::LEN).unwrap_or(&[])
    }
}

/// MLDSA signature verification for parameter set `P`.
pub trait MldsaVerify<P: ParameterSet>: ErrorType {
    /// Verifies that `signature` is a signature of `message` with the
    /// context string `context` by `public_key`.
    ///
    /// Returns `Ok` only when the signature verifies.
    ///
    /// # Errors
    ///
    /// - [`ErrorKind::InvalidSignature`]: the signature does not verify.
    /// - [`ErrorKind::InvalidContext`]: `context` is longer than
    ///   [`MAX_CONTEXT_LEN`] bytes.
    /// - [`ErrorKind::NotSupported`]: the implementation cannot verify with
    ///   this context string or a message of this length. An implementation
    ///   can be limited to the empty context string.
    fn verify(
        &mut self,
        public_key: &P::PublicKey,
        message: &[u8],
        context: &[u8],
        signature: &P::Signature,
    ) -> Result<(), Self::Error>;
}

impl<P: ParameterSet, T: MldsaVerify<P> + ?Sized> MldsaVerify<P> for &mut T {
    fn verify(
        &mut self,
        public_key: &P::PublicKey,
        message: &[u8],
        context: &[u8],
        signature: &P::Signature,
    ) -> Result<(), Self::Error> {
        T::verify(self, public_key, message, context, signature)
    }
}

/// The hash `tr` of a public key: the first 64 bytes of the SHAKE256 hash of
/// the encoded key.
pub type Tr = <Shake256_512 as DigestAlgorithm>::Digest;

/// The message representative `mu`, which MLDSA signs in place of the
/// message.
pub type Mu = <Shake256_512 as DigestAlgorithm>::Digest;

/// Errors from [`message_representative`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum MessageRepresentativeError {
    /// The context string is longer than [`MAX_CONTEXT_LEN`] bytes.
    ContextTooLong,

    /// The SHAKE256 computation failed.
    Digest(digest::ErrorKind),
}

/// Computes the hash `tr` of the encoded public key `public_key`.
///
/// `tr` depends only on the public key, so a caller that signs more than
/// once with one key can keep it.
pub fn public_key_hash<H: DigestInit<Shake256_512>>(
    hasher: &mut H,
    public_key: &[u8],
) -> Result<Tr, digest::ErrorKind> {
    let mut op = hasher.init(Shake256_512).map_err(|error| error.kind())?;
    op.update(public_key).map_err(|error| error.kind())?;
    op.finalize().map_err(|error| error.kind())
}

/// Computes the message representative `mu` of the pure variant of MLDSA for
/// a message and the context string `context`.
///
/// The message is the concatenation of `message_parts`. `tr` is the hash of
/// the public key of the signer, from [`public_key_hash`].
///
/// `mu` is the first 64 bytes of the SHAKE256 hash of `tr`, a zero byte, the
/// length of `context` as one byte, `context` and the message.
pub fn message_representative<H: DigestInit<Shake256_512>>(
    hasher: &mut H,
    tr: &Tr,
    context: &[u8],
    message_parts: &[&[u8]],
) -> Result<Mu, MessageRepresentativeError> {
    let context_len =
        u8::try_from(context.len()).map_err(|_| MessageRepresentativeError::ContextTooLong)?;
    let digest_error = |kind| MessageRepresentativeError::Digest(kind);
    let mut op = hasher
        .init(Shake256_512)
        .map_err(|error| digest_error(error.kind()))?;
    // The zero byte selects the pure variant.
    let parts = [tr.as_bytes(), &[0, context_len], context];
    for part in parts.iter().chain(message_parts) {
        op.update(part)
            .map_err(|error| digest_error(error.kind()))?;
    }
    op.finalize().map_err(|error| digest_error(error.kind()))
}

#[cfg(test)]
mod tests {
    use sha3::digest::{ExtendableOutput, Update, XofReader};

    use super::*;
    use crate::digest::Digest;

    /// SHAKE256 in software.
    struct SoftShake;

    struct SoftShakeOp(sha3::Shake256);

    impl digest::ErrorType for SoftShake {
        type Error = core::convert::Infallible;
    }

    impl digest::ErrorType for SoftShakeOp {
        type Error = core::convert::Infallible;
    }

    impl DigestInit<Shake256_512> for SoftShake {
        type OpContext<'a> = SoftShakeOp;

        fn init(&mut self, _: Shake256_512) -> Result<SoftShakeOp, Self::Error> {
            Ok(SoftShakeOp(sha3::Shake256::default()))
        }
    }

    impl DigestOp for SoftShakeOp {
        type Output = Digest<16>;

        fn update(&mut self, input: &[u8]) -> Result<(), Self::Error> {
            self.0.update(input);
            Ok(())
        }

        fn finalize(self) -> Result<Digest<16>, Self::Error> {
            let mut bytes = [0u8; 64];
            self.0.finalize_xof().read(&mut bytes);
            Ok(Digest::new(zerocopy::transmute!(bytes)))
        }
    }

    /// A public key whose byte `i` is `i` modulo 251.
    fn public_key() -> Mldsa87PublicKey {
        let mut key = Mldsa87PublicKey([0; Mldsa87PublicKey::WORDS]);
        for (i, byte) in key.as_mut_bytes().iter_mut().enumerate() {
            *byte = (i % 251) as u8;
        }
        key
    }

    #[test]
    fn key_and_signature_bytes_have_the_encoded_lengths() {
        let mut key = Mldsa87PublicKey([0; Mldsa87PublicKey::WORDS]);
        assert_eq!(key.as_ref().len(), Mldsa87PublicKey::LEN);
        assert_eq!(key.as_mut_bytes().len(), Mldsa87PublicKey::LEN);

        // The last word is three bytes of the signature and the padding.
        let mut signature = Mldsa87Signature([0; Mldsa87Signature::WORDS]);
        assert_eq!(signature.as_ref().len(), Mldsa87Signature::LEN);
        signature.as_mut_bytes().fill(0xff);
        assert_eq!(signature.as_ref(), [0xff; Mldsa87Signature::LEN]);
        assert_eq!(
            signature.0.last().map(|word| word.to_ne_bytes()),
            Some([0xff, 0xff, 0xff, 0])
        );
    }

    // The expected values are from Python's `hashlib.shake_256`.

    const TR: [u8; 64] = [
        0xfb, 0x0f, 0xf0, 0x38, 0x84, 0xc3, 0xcd, 0x02, 0xd1, 0x7d, 0xae, 0xd8, 0x5a, 0x9f, 0xa4,
        0x1a, 0x7f, 0x5e, 0xca, 0xce, 0xc3, 0x1a, 0x6b, 0x93, 0x4a, 0xb5, 0x59, 0x42, 0xf5, 0x72,
        0x2b, 0xe2, 0xe3, 0x03, 0x0d, 0x10, 0xaf, 0x41, 0x2a, 0xb8, 0xd7, 0xd2, 0xc6, 0x78, 0x28,
        0x40, 0x02, 0x2e, 0xc9, 0x8b, 0x70, 0xe1, 0x9e, 0xd2, 0x77, 0x58, 0x26, 0x78, 0x48, 0x3f,
        0x81, 0xdc, 0xae, 0x2a,
    ];

    const MU_EMPTY_CONTEXT: [u8; 64] = [
        0x24, 0x2b, 0xdf, 0x55, 0x99, 0xfa, 0x53, 0xf1, 0x13, 0x3c, 0xd3, 0xe7, 0x1f, 0x78, 0x30,
        0x90, 0x1b, 0xae, 0x3c, 0x5c, 0x6a, 0xaf, 0x0e, 0xe1, 0x75, 0xaf, 0x0b, 0x8e, 0xb2, 0xcb,
        0x9b, 0xa1, 0xfa, 0xa7, 0xa5, 0x02, 0x8a, 0x6f, 0xee, 0x21, 0x97, 0x8f, 0xd8, 0xe0, 0xa3,
        0x7b, 0x3d, 0xdf, 0xf8, 0x95, 0xb1, 0xac, 0x2e, 0x3c, 0x08, 0xf3, 0x22, 0xc6, 0x7a, 0xb2,
        0xbd, 0x95, 0x18, 0xda,
    ];

    const MU_CONTEXT: [u8; 64] = [
        0xd9, 0x8f, 0x91, 0xf8, 0xad, 0x2a, 0xb0, 0x29, 0x90, 0x7b, 0x96, 0xcd, 0xb5, 0xde, 0x76,
        0xa7, 0x04, 0xfd, 0x50, 0x8f, 0x1d, 0xa8, 0x0e, 0x5f, 0xfb, 0x36, 0x9a, 0xef, 0x47, 0x21,
        0xf9, 0x76, 0x52, 0x2f, 0x5e, 0xc0, 0x73, 0x7a, 0xb6, 0x9a, 0x6f, 0xdf, 0x11, 0x5b, 0x5a,
        0x7b, 0x5d, 0x62, 0xfe, 0x88, 0xb3, 0x5b, 0x8d, 0x02, 0xb6, 0x8e, 0x04, 0x33, 0xe8, 0x07,
        0xa6, 0x72, 0x76, 0x2f,
    ];

    #[test]
    fn public_key_hash_is_shake256_of_the_key() {
        let tr = public_key_hash(&mut SoftShake, public_key().as_ref()).unwrap();
        assert_eq!(tr.as_bytes(), TR);
    }

    #[test]
    fn message_representative_with_empty_context() {
        let tr = public_key_hash(&mut SoftShake, public_key().as_ref()).unwrap();
        let mu = message_representative(&mut SoftShake, &tr, b"", &[b"abc"]).unwrap();
        assert_eq!(mu.as_bytes(), MU_EMPTY_CONTEXT);
    }

    #[test]
    fn message_representative_with_context_and_parts() {
        let tr = public_key_hash(&mut SoftShake, public_key().as_ref()).unwrap();
        let whole = message_representative(&mut SoftShake, &tr, b"context", &[b"message"]).unwrap();
        assert_eq!(whole.as_bytes(), MU_CONTEXT);
        let parts =
            message_representative(&mut SoftShake, &tr, b"context", &[b"mes", b"", b"sage"])
                .unwrap();
        assert_eq!(parts.as_bytes(), whole.as_bytes());
    }

    #[test]
    fn message_representative_rejects_a_long_context() {
        let tr = Digest::new([0; 16]);
        let longest = [0u8; MAX_CONTEXT_LEN];
        assert!(message_representative(&mut SoftShake, &tr, &longest, &[]).is_ok());
        let too_long = [0u8; MAX_CONTEXT_LEN + 1];
        assert_eq!(
            message_representative(&mut SoftShake, &tr, &too_long, &[]).err(),
            Some(MessageRepresentativeError::ContextTooLong)
        );
    }
}
