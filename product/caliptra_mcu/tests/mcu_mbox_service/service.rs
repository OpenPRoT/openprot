// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The MCU mailbox service of the test image. It serves both MCU mailboxes:
//! `MC_FIRMWARE_VERSION` in both and `MC_DEVICE_CAPABILITIES` in mailbox 1
//! only. `host_test.rs` checks the routes.

#![no_main]
#![no_std]

use caliptra_mcu_config::capabilities::McuRuntimeCapabilities;
use caliptra_mcu_mbox_common::messages::CommandId;
use mcu_mbox_service_test_codegen::{constants, handle, mapping, signals};
use openprot_mcu_mbox_server::{Error, MailboxId, Mailboxes, Requesters, Route, Server};
use userspace::process_entry;
use userspace::syscall;
use userspace::time::Instant;
use veer_caliptra_mailbox::Mailbox;
use veer_handoff::Handoff;
use veer_mci::{Mci, Milestones, MmioBlock, Reg, Register};
use veer_mcu_mbox::McuMailbox;
use veer_mcu_mbox_service::{error_name, serve_pending, Caliptra, Commands};

/// The commands that the service answers, and where.
const ROUTES: [Route<'static>; 2] = [
    Route {
        command: CommandId::MC_FIRMWARE_VERSION,
        mailboxes: Mailboxes::BOTH,
        requesters: Requesters::Any,
    },
    Route {
        command: CommandId::MC_DEVICE_CAPABILITIES,
        mailboxes: Mailboxes::MBOX1,
        requesters: Requesters::Any,
    },
];

/// The version that the service reports for the MCU runtime, 1.2.3.
/// `host_test.rs` has the same version.
const RUNTIME_VERSION: u32 = 0x0102_0003;

/// Size in words of the buffers for a request and a response.
const BUFFER_WORDS: usize = 32;

fn log_failure(mailbox: u32) -> impl FnMut(u32, Error) {
    move |command, error| {
        pw_log::warn!(
            "MCU mailbox {}: command 0x{:08x} failed: {}",
            mailbox as u32,
            command as u32,
            error_name(error) as &str
        );
    }
}

#[process_entry("mcu_mbox_service")]
fn entry() {
    // SAFETY: the system config maps the SRAM and the registers of mailbox 0
    // into this process, and the size is that of the SRAM. No other code in
    // the image uses mailbox 0.
    let mut mbox0 = unsafe {
        McuMailbox::new(
            mapping::MCU_MBOX0_SRAM_START_ADDRESS,
            constants::MCU_MBOX0_SRAM_SIZE as usize,
        )
    };
    // SAFETY: as for mailbox 0.
    let mut mbox1 = unsafe {
        McuMailbox::new(
            mapping::MCU_MBOX1_SRAM_START_ADDRESS,
            constants::MCU_MBOX1_SRAM_SIZE as usize,
        )
    };
    // SAFETY: the system config maps the Caliptra mailbox and the SoC
    // interface registers into this process. No other code in the image
    // sends Caliptra commands.
    let caliptra =
        unsafe { Mailbox::new(mapping::MBOX_START_ADDRESS, mapping::SOC_IFC_START_ADDRESS) };
    // SAFETY: the system config maps the first 64 bytes of the handoff region
    // into this process, and the image only reads the region.
    let mcu_rom_capabilities = match unsafe { Handoff::at(mapping::HANDOFF_START_ADDRESS) } {
        Ok(handoff) => handoff.rom_capabilities().map_or(0, |caps| caps.bits()),
        Err(_) => 0,
    };

    let commands = Commands::new(
        Caliptra(&caliptra),
        mcu_rom_capabilities,
        RUNTIME_VERSION,
        McuRuntimeCapabilities::MCI_MAILBOX_SERVICE,
    );
    let mut server: Server<'_, _, BUFFER_WORDS> = Server::new(&ROUTES, commands);

    mbox0.clear();
    mbox1.clear();
    let Some(mci_base) =
        mapping::MCI_FW_FLOW_STATUS_START_ADDRESS.checked_sub(Reg::FwFlowStatus.offset())
    else {
        pw_log::error!("MCU mailbox service: FW_FLOW_STATUS is below the MCI");
        return;
    };
    // SAFETY: the system config maps the `FW_FLOW_STATUS` register of the MCI
    // into this process, and `set_milestones` accesses only that register.
    // No other code in the image writes it.
    let mut mci = Mci::with_mmio(unsafe { MmioBlock::new(mci_base) });
    mci.set_milestones(Milestones::FIRMWARE_MAILBOX_READY);
    pw_log::info!("MCU mailbox service ready");

    loop {
        serve_pending(&mut server, MailboxId::Mbox0, &mut mbox0, log_failure(0));
        serve_pending(&mut server, MailboxId::Mbox1, &mut mbox1, log_failure(1));
        // A command that arrives after `serve_pending` returns raises the
        // interrupt, so the wait returns at once.
        if syscall::object_wait(handle::MCU_MBOX_IRQ, signals::MCU_MBOX, Instant::MAX).is_err() {
            pw_log::error!("MCU mailbox service: wait failed");
        }
        if syscall::interrupt_ack(handle::MCU_MBOX_IRQ, signals::MCU_MBOX).is_err() {
            pw_log::error!("MCU mailbox service: interrupt_ack failed");
        }
    }
}
