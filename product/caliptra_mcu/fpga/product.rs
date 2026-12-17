// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Caliptra MCU test FPGA (VCK190): the values and the hardware access
//! that the chip code and the system config take from a product.
//! `//product/caliptra_mcu:product.bzl` lists what a product crate exports.
#![no_std]

pub use caliptra_mcu_config_fpga::{
    FPGA_MCU_STRAPS as MCU_STRAPS, FPGA_MEMORY_MAP as MCU_MEMORY_MAP,
};
pub use caliptra_mcu_fpga_flash::FpgaFlashCtrl as FlashCtrl;
use caliptra_mcu_fpga_flash::{FPGA_PRIMARY_FLASH_CTRL_ADDR, FPGA_SECONDARY_FLASH_CTRL_ADDR};
pub use caliptra_mcu_fpga_flash_layout::{
    CERT_STORE_PARTITION, EXT_OTP_PARTITION, IMAGE_A_PARTITION, IMAGE_B_PARTITION, PARTITION_TABLE,
    STAGING_PARTITION,
};

/// Rate of the system clock, which is also the rate of `mtime`. Matches
/// `TIMER_FREQUENCY_HZ` in
/// third_party/caliptra/caliptra-mcu-sw/platforms/fpga/runtime/src/main.rs,
/// the confirmed clock rate for this core on the VCK190 build.
pub const SYSTEM_CLOCK_HZ: u64 = 20_000_000;

/// Address of the registers of the primary flash controller.
pub const PRIMARY_FLASH_CTRL_ADDR: u32 = FPGA_PRIMARY_FLASH_CTRL_ADDR as u32;

/// Address of the registers of the secondary flash controller.
pub const SECONDARY_FLASH_CTRL_ADDR: Option<u32> = Some(FPGA_SECONDARY_FLASH_CTRL_ADDR as u32);

/// Sizes in bytes of the SRAMs of MCU mailbox 0 and 1 of the VCK190
/// bitstream, which `HW_CONFIG0` of its MCI reports.
pub const MCU_MBOX_SRAM_SIZES: [u32; 2] = [16 * 1024; 2];

/// The PIC line on which the kernel wakes the MCU mailbox service. The
/// subsystem wrapper of the VCK190 bitstream drives lines 1 to 5 and ties the
/// others to 0.
pub const MCU_MBOX_IRQ: u32 = 31;

/// The MCU's address of the staging memory.
pub const STAGING_BASE: u32 = MCU_MEMORY_MAP.staging_sram_offset;

/// Whether [`report_exit`] reports to a host.
pub const REPORTS_EXIT: bool = true;

/// FPGA wrapper debug FIFO push register (`dbg_fifo_push`). Writing a byte
/// with bit 8 set pushes it into the FIFO the ARM PS host drains for console
/// output. Matches
/// `caliptra-mcu-sw/platforms/fpga/rom/src/io.rs::FPGA_UART_OUTPUT`, which
/// uses the identical mechanism on the same board.
#[cfg(target_os = "none")]
const DBG_FIFO_PUSH: *mut u32 = core::ptr::without_provenance_mut(0xA401_1014);

#[cfg(target_os = "none")]
const CHAR_VALID: u32 = 0x100;

/// Writes `buf` to the console.
///
/// It writes to the debug FIFO register, so the caller needs access to that
/// address. It takes no lock. [`report_exit`] writes the exit code of a test
/// to the same register, as the byte 0xff or 0x01.
#[cfg(target_os = "none")]
pub fn console_write_all(buf: &[u8]) {
    for &byte in buf {
        // SAFETY: `DBG_FIFO_PUSH` is the debug FIFO register of the FPGA
        // wrapper.
        unsafe { DBG_FIFO_PUSH.write_volatile(byte as u32 | CHAR_VALID) };
    }
}

/// Reports the exit code of a test to the host. 0 is a pass.
#[cfg(target_os = "none")]
pub fn report_exit(code: u32) {
    let byte: u32 = if code == 0 { 0xff } else { 0x01 };
    // SAFETY: `DBG_FIFO_PUSH` is also the exit register of the FPGA wrapper.
    // Writing 0xff (pass) or 0x01 (fail) with the valid bit set signals the
    // result to the host, as
    // caliptra-mcu-sw/platforms/fpga/rom/src/io.rs::exit_fpga does.
    unsafe { DBG_FIFO_PUSH.write_volatile(byte | CHAR_VALID) };
}
