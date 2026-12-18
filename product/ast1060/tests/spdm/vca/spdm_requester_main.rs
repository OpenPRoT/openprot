// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SPDM VCA stress test — requester side.
//!
//! Repeatedly performs the full VCA handshake (GET_VERSION → GET_CAPABILITIES
//! → NEGOTIATE_ALGORITHMS) against the peer responder over real I2C/MCTP
//! transport. Runs indefinitely; the test harness observes correct cycling
//! via the TEST_RESULT sentinel on timeout or error.

#![no_main]
#![no_std]

mod mock_requester;

use app_spdm_requester::handle;
use mock_requester::{MockHash, MockRng, MockVerifier};
use openprot_mctp_api::stack::Stack;
use openprot_mctp_client_ipc::IpcMctpClient;
use openprot_spdm_transport_mctp::pal::MctpRequesterTransport;
use pw_status::Error;
use spdm_stack::requester::SpdmRequester;
use userspace::{entry, syscall};

const RESPONDER_EID: u8 = 9;

#[entry]
fn entry() {
    match run() {
        Ok(()) => {
            pw_log::info!("SPDM requester stress test completed");
            let _ = syscall::debug_shutdown(Ok(()));
        }
        Err(e) => {
            pw_log::error!("SPDM requester stress test FAILED: {}", e as u32);
            let _ = syscall::debug_shutdown(Err(Error::Internal));
        }
    }
    loop {}
}

fn run() -> Result<(), u32> {
    pw_log::info!("SPDM VCA stress test starting (requester)");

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

        // GET_VERSION → GET_CAPABILITIES → NEGOTIATE_ALGORITHMS
        SpdmRequester::new(transport, MockHash, MockRng, MockVerifier)
            .negotiate()
            .map_err(|e| {
                pw_log::error!(
                    "negotiate failed on round {}: {}",
                    round as u32,
                    e.as_u32() as u32
                );
                3u32
            })?;

        round += 1;
        pw_log::info!("VCA round {} complete", round as u32);
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("SPDM requester panic");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
