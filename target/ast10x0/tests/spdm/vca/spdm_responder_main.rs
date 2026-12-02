// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SPDM VCA stress test — responder side.
//!
//! Continuously processes incoming SPDM messages from the peer requester.
//! Runs indefinitely alongside the requester's VCA loop.

#![no_main]
#![no_std]

mod mock_pal;

use app_spdm_responder::handle;
use mock_pal::MockPal;
use openprot_mctp_api::stack::Stack;
use openprot_mctp_client_ipc::IpcMctpClient;
use openprot_spdm_transport_mctp::pal::MctpPalTransport;
use pw_status::Error;
use spdm_stack::SpdmStack;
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
    pw_log::info!("SPDM VCA stress test starting (responder)");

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

    let mut spdm = SpdmStack::<_, 1>::new(MockPal::new(transport));

    // Runs until a fatal transport error.
    match spdm.run() {
        Err(e) => {
            pw_log::error!("SpdmStack::run failed: {}", e.as_u32() as u32);
            Err(3u32)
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
