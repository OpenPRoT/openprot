// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Caliptra MCU emulator: the values and the hardware access that the
//! chip code and the system config take from a product.
//! `//product/caliptra_mcu:product.bzl` lists what a product crate exports.
#![no_std]

pub use caliptra_mcu_config_emulator::flash::{
    CERT_STORE_PARTITION, EMULATED_EXT_OTP_PARTITION as EXT_OTP_PARTITION, IMAGE_A_PARTITION,
    IMAGE_B_PARTITION, PARTITION_TABLE, STAGING_PARTITION,
};
pub use caliptra_mcu_config_emulator::{
    EMULATOR_MCU_STRAPS as MCU_STRAPS, EMULATOR_MEMORY_MAP as MCU_MEMORY_MAP,
};
pub use caliptra_mcu_emulator_flash::EmulatorFlashCtrl as FlashCtrl;
use caliptra_ss_registers::{primary_flash_ctrl, secondary_flash_ctrl};

/// Rate of the system clock, which is also the rate of `mtime`.
pub const SYSTEM_CLOCK_HZ: u64 = 1_000_000;

/// Address of the registers of the primary flash controller.
pub const PRIMARY_FLASH_CTRL_ADDR: u32 = primary_flash_ctrl::PRIMARY_FLASH_CTRL_ADDR;

/// Address of the registers of the secondary flash controller.
pub const SECONDARY_FLASH_CTRL_ADDR: Option<u32> =
    Some(secondary_flash_ctrl::SECONDARY_FLASH_CTRL_ADDR);

/// Sizes in bytes of the SRAMs of MCU mailbox 0 and 1
/// (`MCU_MAILBOX0_SRAM_SIZE` and `MCU_MAILBOX1_SRAM_SIZE` in caliptra-mcu-sw
/// `emulator/consts`).
pub const MCU_MBOX_SRAM_SIZES: [u32; 2] = [2 * 1024 * 1024; 2];

/// The PIC line on which the kernel wakes the MCU mailbox service. The
/// emulator drives lines 1, 2, 16, 17 and 19 to 26 and ties the others to 0.
pub const MCU_MBOX_IRQ: u32 = 31;

/// The MCU's address of the staging memory: the emulator's external test
/// SRAM.
pub const STAGING_BASE: u32 = 0x8000_0000;

/// Whether [`report_exit`] reports to a host.
pub const REPORTS_EXIT: bool = true;

/// TX register of the emulator UART.
#[cfg(target_os = "none")]
const UART_TX: *mut u8 = core::ptr::without_provenance_mut(0x1000_1041);

/// Writes `buf` to the console.
///
/// It writes to the UART register, so the caller needs access to that address.
/// It takes no lock. [`report_exit`] writes the exit code of a test to the
/// same register, as the byte 0xff or 0x01.
#[cfg(target_os = "none")]
pub fn console_write_all(buf: &[u8]) {
    for &byte in buf {
        // SAFETY: `UART_TX` is the TX register of the emulator UART.
        unsafe { UART_TX.write_volatile(byte) };
    }
}

/// Reports the exit code of a test to the host. 0 is a pass.
#[cfg(target_os = "none")]
pub fn report_exit(code: u32) {
    let byte: u8 = if code == 0 { 0xff } else { 0x01 };
    // SAFETY: `UART_TX` is the TX register of the emulator UART. Writing 0xff
    // (pass) or 0x01 (fail) signals ExitStatus to ModelEmulated, as
    // caliptra-mcu-sw/platforms/emulator/rom/src/io.rs::exit_emulator does.
    unsafe { UART_TX.write_volatile(byte) };
}
