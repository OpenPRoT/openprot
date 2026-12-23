// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Caliptra mailbox server process of the Caliptra firmware test. Its
//! client may verify and load a Caliptra firmware bundle that is in the
//! staging memory.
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
use veer_caliptra_mailbox_server::serve;
use veer_caliptra_mailbox_service::Policy;

/// The first 512 KiB of the staging memory, as Caliptra has it on its AXI
/// bus: what the test maps as "staging".
const STAGING: core::ops::Range<u64> = 0xb00c_0000..0xb014_0000;

const UPDATE: Policy<'_> = Policy {
    external: &[CommandId::FIRMWARE_VERIFY.0, CommandId::FIRMWARE_LOAD.0],
    external_memory: STAGING,
    ..Policy::NONE
};

/// Size in bytes of the request buffer and of the response buffer. The
/// client sends only the external mailbox command, whose request and
/// responses are shorter.
const BUFFER_SIZE: usize = 64;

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
