// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! MCTP control responder process of the runtime image.

#![no_main]
#![no_std]

use mctp_control_codegen::handle;
use openprot_mctp_control::MsgTypeVersions;
use userspace::process_entry;

/// The message types that the image answers besides control.
///
/// The SPDM responder also answers secured messages (type 6). They are not
/// listed because they lack the sequence number that their binding, DSP0276,
/// requires.
static MSG_TYPES: [MsgTypeVersions<'static>; 1] = [MsgTypeVersions {
    msg_type: 0x05,
    versions: &SPDM_VERSIONS,
}];

/// The versions of SPDM's binding, DSP0275.
static SPDM_VERSIONS: [u8; 12] = [
    0xf1, 0xf0, 0xf0, 0x00, // 1.0.0
    0xf1, 0xf0, 0xf1, 0x00, // 1.0.1
    0xf1, 0xf0, 0xf2, 0x00, // 1.0.2
];

#[process_entry("mctp_control")]
fn entry() -> u32 {
    mctp_control_app::run(handle::MCTP, &MSG_TYPES)
}
