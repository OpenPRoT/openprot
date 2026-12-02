// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SPDM auth stress test — responder side.
//!
//! Continuously processes incoming SPDM messages from the peer requester,
//! handling VCA followed by the auth sequence (DIGESTS, CERTIFICATE, CHALLENGE_AUTH, MEASUREMENTS).

#![no_main]
#![no_std]

mod mock_pal;
mod rounds;

use app_spdm_responder::handle;
use mock_pal::MockPal;
use openprot_mctp_api::stack::Stack;
use openprot_mctp_client_ipc::IpcMctpClient;
use openprot_spdm_transport_mctp::pal::MctpPalTransport;
use pw_status::Error;
use spdm_stack::SpdmStack;
use userspace::time::{sleep_until, Clock, Duration, SystemClock};
use userspace::{entry, syscall};

#[entry]
fn entry() {
    match run() {
        Ok(()) => {
            pw_log::info!("SPDM responder stress test completed");
            let _ = syscall::debug_shutdown(Ok(()));
        }
        Err(e) => {
            pw_log::error!("SPDM responder stress test FAILED: {}", e as u32);
            let _ = syscall::debug_shutdown(Err(Error::Internal));
        }
    }
    loop {}
}

fn run() -> Result<(), u32> {
    pw_log::info!("SPDM auth stress test starting (responder)");

    let mctp_client = IpcMctpClient::new(handle::MCTP);
    let stack = Stack::new(mctp_client);

    stack.set_eid(9).map_err(|e| {
        pw_log::error!("set_eid failed: {}", e.code as u32);
        1u32
    })?;

    let transport = MctpPalTransport::new(&stack).map_err(|_| {
        pw_log::error!("MCTP listener registration failed");
        2u32
    })?;

    // One session slot; the stack owns the transcript hashes (VCA/M1/L1).
    let mut spdm = SpdmStack::<_, 1>::new(MockPal::new(transport));

    pw_log::info!("SpdmStack::run: waiting for requests");

    // Returns `DONE` after MAX_ROUNDS rounds, or a fatal transport error.
    match spdm.run() {
        Err(e) if e == mock_pal::DONE => {
            pw_log::info!("responded to {} rounds", rounds::MAX_ROUNDS as u32);
            // The last CHALLENGE_AUTH was only handed to the MCTP server; give it
            // time to reach the wire before shutdown stops this board.
            let _ = sleep_until(SystemClock::now() + Duration::from_millis(3000));
            Ok(())
        }
        Err(e) => {
            pw_log::error!("SpdmStack::run failed: {}", e.as_u32() as u32);
            Err(4u32)
        }
        Ok(()) => Ok(()),
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("SPDM responder panic");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
