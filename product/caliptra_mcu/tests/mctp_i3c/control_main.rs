// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! MCTP control responder process of the test images.

#![no_main]
#![no_std]

use mctp_control_codegen::handle;
use userspace::process_entry;

#[process_entry("mctp_control")]
fn entry() -> u32 {
    // No message types: the echo app uses message type 1, which is PLDM's
    // number (DSP0239), but it is a test service, not PLDM, so Get Message Type
    // Support must not say so.
    mctp_control_app::run(handle::MCTP, &[])
}
