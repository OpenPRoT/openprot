// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SPDM auth stress test — requester side.
//!
//! Repeatedly performs the full SPDM sequence via `SpdmRequester`:
//!   `negotiate()`: GET_VERSION → GET_CAPABILITIES → NEGOTIATE_ALGORITHMS
//!   `attest(0)`:   GET_DIGESTS → GET_CERTIFICATE → CHALLENGE → GET_MEASUREMENTS
//!
//! The mock responder returns a fixed signature and the mock verifier accepts
//! it, making this a protocol-layer stress test rather than a crypto
//! correctness test.

#![no_main]
#![no_std]

mod mock_requester;
mod rounds;

use app_spdm_requester::handle;
use mock_requester::{MockHash, MockRng, MockVerifier};
use openprot_mctp_api::stack::Stack;
use openprot_mctp_client_ipc::IpcMctpClient;
use openprot_spdm_transport_mctp::pal::MctpRequesterTransport;
use pw_status::Error;
use spdm_codec::PqcAsymAlgos;
use spdm_errors::PalResult;
use spdm_stack::requester::{RequesterConfig, RequesterTransport, SpdmRequester};
use userspace::{entry, syscall};

const RESPONDER_EID: u8 = 9;

/// Logs each SPDM message: direction, length, and the first 16 bytes as
/// big-endian hex words (byte 0 = SPDM version, byte 1 = request/response code).
struct LogTransport<T>(T);

fn log_msg(dir: &str, d: &[u8]) {
    let mut head = [0u8; 16];
    head[..d.len().min(16)].copy_from_slice(&d[..d.len().min(16)]);
    let w = |i: usize| u32::from_be_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    pw_log::info!(
        "{} len={} {:08x} {:08x} {:08x} {:08x}",
        dir as &str,
        d.len() as u32,
        w(0) as u32,
        w(4) as u32,
        w(8) as u32,
        w(12) as u32
    );
}

impl<T: RequesterTransport> RequesterTransport for LogTransport<T> {
    fn send(&mut self, msg: &[u8]) -> PalResult<()> {
        log_msg("TX", msg);
        self.0.send(msg)
    }

    fn recv(&mut self, buf: &mut [u8]) -> PalResult<usize> {
        let n = self.0.recv(buf)?;
        log_msg("RX", &buf[..n]);
        Ok(n)
    }
}

#[entry]
fn entry() {
    match run() {
        Ok(()) => {
            pw_log::info!("SPDM auth stress test completed");
            let _ = syscall::debug_shutdown(Ok(()));
        }
        Err(e) => {
            pw_log::error!("SPDM auth stress test FAILED: {}", e as u32);
            let _ = syscall::debug_shutdown(Err(Error::Internal));
        }
    }
    loop {}
}

fn run() -> Result<(), u32> {
    pw_log::info!("SPDM auth stress test starting (requester)");

    let mctp_client = IpcMctpClient::new(handle::MCTP);
    let stack = Stack::new(mctp_client);

    stack.set_eid(8).map_err(|e| {
        pw_log::error!("set_eid failed: {}", e.code as u32);
        1u32
    })?;

    let mut round: u32 = 0;
    loop {
        let transport = MctpRequesterTransport::new(&stack, RESPONDER_EID).map_err(|_| {
            pw_log::error!("request channel failed on round {}", round as u32);
            2u32
        })?;

        // SPDM 1.2 to 1.4. At 1.4 the responder would select ML-DSA-87 if it
        // were offered, but the mock responder only provisions ECDSA P-384
        // (and the MCTP MTU is too small for a 4.6 KiB PQC signature), so
        // offer no PQC algorithm.
        let config = RequesterConfig {
            pqc_asym_algo: PqcAsymAlgos::EMPTY,
            ..RequesterConfig::default()
        };
        let mut requester = SpdmRequester::with_config(
            LogTransport(transport),
            MockHash,
            MockRng,
            MockVerifier,
            config,
        );

        requester.negotiate().map_err(|e| {
            pw_log::error!(
                "negotiate failed on round {}: {}",
                round as u32,
                e.as_u32() as u32
            );
            3u32
        })?;

        requester.attest(0).map_err(|e| {
            pw_log::error!(
                "attest failed on round {}: {}",
                round as u32,
                e.as_u32() as u32
            );
            4u32
        })?;

        round += 1;
        pw_log::info!("auth round {} complete", round as u32);
        if round >= rounds::MAX_ROUNDS {
            return Ok(());
        }
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("SPDM requester panic");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
