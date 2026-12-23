// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Caliptra mailbox server process of the PLDM firmware update test.
//! Its client is the PLDM firmware device, which hashes the staged image,
//! gives Caliptra the staged SoC manifest and asks Caliptra to activate the
//! staged image.
//!
//! The system config gives the process a wait group `wg`, the channel
//! handler `update`, and the Caliptra mailbox and SoC interface registers.

#![no_main]
#![no_std]

use caliptra_api::mailbox::CommandId;
use kernel_config::{MBOX_BASE, SOC_IFC_BASE};
use mailbox_server_codegen::handle;
use pw_status::Result;
use userspace::process_entry;
use veer_caliptra_mailbox::Mailbox;
use veer_caliptra_mailbox_server::{cm_buffer_size, serve};
use veer_caliptra_mailbox_service::Policy;

/// The staging memory of the firmware device, as Caliptra has it on its AXI
/// bus.
const STAGING: core::ops::Range<u64> = 0xb014_0000..0xb01c_0000;

const UPDATE: Policy<'_> = Policy {
    execute: &[
        CommandId::CM_SHA_FINAL.0,
        CommandId::CM_SHA_INIT.0,
        CommandId::CM_SHA_UPDATE.0,
    ],
    external: &[
        CommandId::SET_AUTH_MANIFEST.0,
        CommandId::VERIFY_AUTH_MANIFEST.0,
    ],
    external_memory: STAGING,
    // The command that activates the staged image. Caliptra completes it
    // after the MCU reset.
    send: &[CommandId::ACTIVATE_FIRMWARE.0],
};

/// Size in bytes of the request buffer and of the response buffer. The
/// client sends at most 512 bytes of a message in a SHA command.
const BUFFER_SIZE: usize = cm_buffer_size(512);

#[process_entry("mailbox_server")]
fn entry() -> Result<()> {
    // SAFETY: the system config maps the registers for this process, and
    // no other process of the image uses the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };
    serve(
        mailbox,
        handle::WG,
        [handle::UPDATE],
        &[UPDATE],
        &mut [0; BUFFER_SIZE],
        &mut [0; BUFFER_SIZE],
    )
}
