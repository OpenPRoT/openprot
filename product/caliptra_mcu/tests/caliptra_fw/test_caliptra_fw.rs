// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the commands for a Caliptra firmware bundle, `FIRMWARE_VERIFY` and
//! `FIRMWARE_LOAD`, through the Caliptra mailbox service. The process has a
//! channel to the service and no mapping of the mailbox registers.
//!
//! The test app holds the bundle that the test image boots with
//! (`caliptra_fw_bundle`). It copies the bundle to the staging memory, which
//! the MCU reads and writes as memory and Caliptra reads over AXI. The
//! staging memory is the FPGA's staging SRAM and the emulator's external test
//! SRAM.
//!
//! The test checks:
//!
//! - That the service refuses a bundle that is not in the staging memory.
//! - That Caliptra accepts the bundle and rejects it with one byte changed.
//! - That loading the changed bundle fails, that Caliptra resets its core
//!   for it, and that Caliptra answers a command afterwards.
//! - That loading the bundle succeeds, and that Caliptra answers a command
//!   afterwards.

#![no_std]
#![no_main]

use core::mem::offset_of;
use core::ptr::with_exposed_provenance_mut;

use caliptra_fw_bundle::BUNDLE;
use caliptra_ss_registers::soc;
use kernel_config::SOC_IFC_BASE;
use pw_status::Error;
use test_caliptra_fw_codegen::handle;
use userspace::{process_entry, syscall};
use veer_caliptra_mailbox::{AxiAddr, CaliptraMailbox, MailboxError};
use veer_caliptra_mailbox_client::MailboxClient;
use veer_mmio::{Mmio, MmioBlock, Register};

/// Offset in the staging memory of the bundle. On the emulator, the MCU ROM
/// hides the first 64 KiB of the staging memory from the MCU.
#[cfg(feature = "fpga")]
const BUNDLE_OFFSET: usize = 0;
#[cfg(not(feature = "fpga"))]
const BUNDLE_OFFSET: usize = 0x1_0000;

/// Size in bytes of the staging memory that the test can use: the FPGA's
/// staging SRAM, and on the emulator what `system.json5.tmpl` maps as
/// "staging".
#[cfg(feature = "fpga")]
const STAGING_SIZE: usize = 0x4_0000;
#[cfg(not(feature = "fpga"))]
const STAGING_SIZE: usize = 0x8_0000;

const _: () = assert!(BUNDLE_OFFSET + BUNDLE.len() <= STAGING_SIZE);

/// Address of the staging memory on Caliptra's AXI bus.
const STAGING_AXI: u64 = 0xb00c_0000;

/// Address of the bundle on Caliptra's AXI bus.
const BUNDLE_AXI: AxiAddr = AxiAddr::new(STAGING_AXI + BUNDLE_OFFSET as u64);

/// The MCU's address of the bundle.
#[cfg(feature = "fpga")]
const BUNDLE_ADDRESS: usize = 0xb00c_0000 + BUNDLE_OFFSET;
#[cfg(not(feature = "fpga"))]
const BUNDLE_ADDRESS: usize = 0x8000_0000 + BUNDLE_OFFSET;

/// Bit of `CPTRA_RESET_REASON` that Caliptra sets when it resets its core
/// for a firmware update.
const FW_UPD_RESET: u32 = 1;

/// `CPTRA_RESET_REASON`.
#[derive(Copy, Clone)]
struct ResetReason;

impl Register for ResetReason {
    fn offset(self) -> usize {
        offset_of!(soc::regs::Soc, cptra_reset_reason)
    }
}

/// Writes `byte` at `offset` of the staged bundle.
fn write_bundle(offset: usize, byte: u8) -> Result<(), &'static str> {
    if offset >= BUNDLE.len() {
        return Err("offset is after the bundle");
    }
    let base = with_exposed_provenance_mut::<u8>(BUNDLE_ADDRESS);
    // SAFETY: the system config maps the staging memory for this process,
    // and the offset is within the bundle, which is within that memory.
    unsafe { base.add(offset).write_volatile(byte) };
    Ok(())
}

/// Logs `error` for the step `step`.
fn log_error(step: &'static str, error: MailboxError) {
    let (name, code) = match error {
        MailboxError::RequestTooLarge => ("RequestTooLarge", 0),
        MailboxError::Busy => ("Busy", 0),
        MailboxError::Unreadable => ("Unreadable", 0),
        MailboxError::Timeout => ("Timeout", 0),
        MailboxError::CommandFailed(code) => ("CommandFailed", code),
        MailboxError::NoResponse => ("NoResponse", 0),
        MailboxError::UnknownStatus(status) => ("UnknownStatus", status),
        MailboxError::InvalidChecksum => ("InvalidChecksum", 0),
        MailboxError::NotPermitted => ("NotPermitted", 0),
        MailboxError::ServiceFailed => ("ServiceFailed", 0),
    };
    pw_log::error!("{}: {} {:#x}", step as &str, name as &str, code as u32);
}

/// Checks that `FIRMWARE_VERIFY` for the staged bundle returns `accepted`.
fn expect_verify(
    mailbox: &dyn CaliptraMailbox,
    accepted: bool,
    step: &'static str,
) -> Result<(), &'static str> {
    match mailbox.verify_caliptra_firmware(BUNDLE_AXI, BUNDLE.len() as u32) {
        Ok(result) if result == accepted => Ok(()),
        Ok(_) => Err(step),
        Err(error) => {
            log_error(step, error);
            Err(step)
        }
    }
}

fn run(
    mailbox: &dyn CaliptraMailbox,
    reset_reason: &MmioBlock<ResetReason>,
) -> Result<(), &'static str> {
    // The word before the staging memory is not in the memory that the
    // policy of the channel has.
    let before = AxiAddr::new(STAGING_AXI - 4);
    if mailbox.verify_caliptra_firmware(before, 8) != Err(MailboxError::NotPermitted) {
        return Err("the service did not refuse a bundle outside the staging memory");
    }

    for (offset, &byte) in BUNDLE.iter().enumerate() {
        write_bundle(offset, byte)?;
    }
    expect_verify(mailbox, true, "bundle not accepted")?;

    // The byte in the middle of the bundle is in its runtime image.
    let middle = BUNDLE.len() / 2;
    let byte = *BUNDLE.get(middle).ok_or("empty bundle")?;
    write_bundle(middle, !byte)?;
    expect_verify(mailbox, false, "changed bundle accepted")?;
    pw_log::info!("verification: ok");

    if reset_reason.read(ResetReason) & FW_UPD_RESET != 0 {
        return Err("update reset before the first load");
    }
    match mailbox.load_caliptra_firmware(BUNDLE_AXI, BUNDLE.len() as u32) {
        Err(MailboxError::CommandFailed(_)) => {}
        Ok(()) => return Err("changed bundle loaded"),
        Err(error) => {
            log_error("load of the changed bundle", error);
            return Err("wrong error for the changed bundle");
        }
    }
    if reset_reason.read(ResetReason) & FW_UPD_RESET == 0 {
        return Err("no update reset for the changed bundle");
    }
    expect_verify(mailbox, false, "no answer after the failed load")?;
    pw_log::info!("load of a changed bundle: ok");

    write_bundle(middle, byte)?;
    if let Err(error) = mailbox.load_caliptra_firmware(BUNDLE_AXI, BUNDLE.len() as u32) {
        log_error("load", error);
        return Err("bundle not loaded");
    }
    expect_verify(mailbox, true, "no answer after the load")?;
    pw_log::info!("load: ok");
    Ok(())
}

#[process_entry("test_caliptra_fw")]
fn entry() -> pw_status::Result<()> {
    let mailbox = MailboxClient::new(handle::MAILBOX);
    // SAFETY: the system config maps the SoC interface registers for this
    // process. The test only reads the register, and reading it has no side
    // effect, so the mailbox driver's use of the block in the mailbox server
    // does not matter.
    let reset_reason = unsafe { MmioBlock::<ResetReason>::new(SOC_IFC_BASE) };
    let result = run(&mailbox, &reset_reason).map_err(|reason| {
        pw_log::error!("Caliptra firmware test failed: {}", reason as &str);
        Error::Internal
    });
    // The kernel logs PASS or FAIL, which the test runner looks for.
    let _ = syscall::debug_shutdown(result);
    result
}
