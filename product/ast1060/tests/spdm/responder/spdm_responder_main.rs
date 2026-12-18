// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SPDM Responder test application.
//!
//! This application exercises the SPDM responder implementation using
//! spdm-stack over the MCTP transport layer.
//!
//! ## Test Flow
//!
//! 1. Initialize MCTP transport via IPC to mctp_server
//! 2. Create SPDM responder with platform implementations
//! 3. Process incoming SPDM messages
//! 4. Report pass/fail via debug_shutdown

#![no_main]
#![no_std]

use app_spdm_responder::handle;
use openprot_mctp_api::stack::Stack;
use openprot_mctp_client_ipc::IpcMctpClient;
use openprot_spdm_transport_mctp::pal::MctpPalTransport;
use pw_status::Error;
use userspace::{entry, syscall};

#[entry]
fn entry() {
    match run() {
        Ok(()) => {
            pw_log::info!("SPDM responder test PASSED");
            let _ = syscall::debug_shutdown(Ok(()));
        }
        Err(e) => {
            pw_log::error!("SPDM responder test FAILED: {}", e as u32);
            let _ = syscall::debug_shutdown(Err(Error::Internal));
        }
    }
    loop {}
}

fn run() -> Result<(), u32> {
    pw_log::info!("SPDM responder test starting");

    // Create MCTP client over IPC
    let mctp_client = IpcMctpClient::new(handle::MCTP);
    let stack = Stack::new(mctp_client);

    // Set local EID
    stack.set_eid(8).map_err(|e| {
        pw_log::error!("Stack set_eid failed: {}", e.code as u32);
        1u32
    })?;

    pw_log::info!("MCTP stack initialized with EID 8");

    // Create the SPDM responder transport (registers the SPDM listener)
    let _transport = MctpPalTransport::new(&stack).map_err(|_| {
        pw_log::error!("Transport init failed");
        2u32
    })?;

    pw_log::info!("SPDM transport initialized");

    // For now, just verify we can initialize the transport.
    // Full responder testing needs a SpdmPal implementation; see
    // ../auth/mock_pal.rs for a mock that drives `SpdmStack::run`.

    pw_log::info!("SPDM responder initialization complete");

    Ok(())
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("SPDM responder panic");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
