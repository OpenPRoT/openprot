// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Mock hash, RNG and peer verifier for the SPDM auth stress test requester.
//!
//! Behaviourally identical to the responder's `mock_pal.rs`: the same XOR
//! "hash" (so both images compute the same fake digests) and a verifier that
//! accepts any chain and signature. This is a protocol-layer stress test, not a
//! crypto correctness test.

use spdm_errors::codes::INVARIANT;
use spdm_errors::PalResult;
use spdm_stack::requester::PeerVerifier;
use spdm_traits::{SpdmPalHash, SpdmPalHashAlgo, SpdmPalIo, SpdmPalRng};

const HASH_BUF_SIZE: usize = 4096;

/// Running state of the mock hash.
#[derive(Clone)]
pub struct MockHashState {
    buffer: [u8; HASH_BUF_SIZE],
    len: usize,
}

pub struct MockHash;

impl SpdmPalHash for MockHash {
    type State = MockHashState;

    // Like the responder mock, ignore the seed: only `update` bytes count.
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
        let n = data.len().min(HASH_BUF_SIZE - state.len);
        state.buffer[state.len..state.len + n].copy_from_slice(&data[..n]);
        state.len += n;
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

pub struct MockRng;

impl SpdmPalRng for MockRng {
    fn fill_random(&self, _io: &impl SpdmPalIo, out: &mut [u8]) -> PalResult<()> {
        for (i, b) in out.iter_mut().enumerate() {
            *b = (i & 0xFF) as u8;
        }
        Ok(())
    }
}

/// Accepts every chain and signature.
pub struct MockVerifier;

impl PeerVerifier for MockVerifier {
    type PubKey = ();

    fn validate_chain(&self, _der_chain: &[u8]) -> PalResult<Self::PubKey> {
        Ok(())
    }

    fn verify_p384(&self, _key: &Self::PubKey, _tbs: &[u8; 48], _sig: &[u8]) -> PalResult<()> {
        Ok(())
    }

    fn verify_mldsa87(
        &self,
        _key: &Self::PubKey,
        _context: &[u8],
        _message: &[u8],
        _sig: &[u8],
    ) -> PalResult<()> {
        Ok(())
    }
}
