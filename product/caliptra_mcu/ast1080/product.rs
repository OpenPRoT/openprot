// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Caliptra MCU in the ASPEED AST1080: the values and the hardware access
//! that the chip code and the system config take from a product.
//! `//product/caliptra_mcu:product.bzl` lists what a product crate exports.
#![no_std]

mod memory_map;

pub use memory_map::{AST1080_MCU_STRAPS as MCU_STRAPS, AST1080_MEMORY_MAP as MCU_MEMORY_MAP};

/// Rate of the system clock, which is also the rate of `mtime`.
/// `TIMER_FREQUENCY_HZ` in ASPEED's platforms/ast1040/runtime/src/main.rs.
pub const SYSTEM_CLOCK_HZ: u64 = 400_000_000;

/// Address of the registers of the flash controller, the ASPEED SPI FMC.
pub const PRIMARY_FLASH_CTRL_ADDR: u32 = memory_map::AST1080_FMC_CTRL_ADDR;

/// The AST1080 has no secondary flash controller.
pub const SECONDARY_FLASH_CTRL_ADDR: Option<u32> = None;

/// Sizes in bytes of the SRAMs of MCU mailbox 0 and 1, from ASPEED's
/// caliptra-mcu-sw fork (platforms/ast1040). Mailbox 0 uses all the SRAM
/// address space the MCI reserves for it (its driver clears
/// `mcu_mbox0_csr_mbox_sram.len() * 4` bytes), and mailbox 1 is the 1 MiB
/// staging SRAM that `runtime/src/board.rs` maps.
pub const MCU_MBOX_SRAM_SIZES: [u32; 2] = [veer_mcu_mbox::MAX_SRAM_SIZE as u32, 1024 * 1024];

/// The PIC line on which the kernel wakes the MCU mailbox service. It is not
/// checked against the wiring of the AST1080.
pub const MCU_MBOX_IRQ: u32 = 31;

/// The MCU's address of the staging memory.
pub const STAGING_BASE: u32 = MCU_MEMORY_MAP.staging_sram_offset;

/// Whether [`report_exit`] reports to a host. No host runs tests on the
/// AST1080.
pub const REPORTS_EXIT: bool = false;

/// 16550 UART (ASPEED_UART_ADDR), 32-bit register stride. The ROM has already
/// set the baud rate, so only THR and LSR are touched.
#[cfg(target_os = "none")]
const UART_THR: *mut u32 = core::ptr::without_provenance_mut(0x34c3_3c00);
#[cfg(target_os = "none")]
const UART_LSR: *const u32 = core::ptr::without_provenance(0x34c3_3c14);
#[cfg(target_os = "none")]
const UART_LSR_THRE: u32 = 1 << 5;

/// Writes `buf` to the console.
///
/// It accesses the UART registers, so the caller needs access to those
/// addresses. It takes no lock. Before each byte it waits, with no bound, for
/// the UART to report an empty transmit holding register.
#[cfg(target_os = "none")]
pub fn console_write_all(buf: &[u8]) {
    for &byte in buf {
        // SAFETY: fixed MMIO addresses of the AST1080 UART.
        unsafe {
            while UART_LSR.read_volatile() & UART_LSR_THRE == 0 {}
            UART_THR.write_volatile(byte as u32);
        }
    }
}

/// Does nothing: the AST1080 has no host that takes a test's exit code.
#[cfg(target_os = "none")]
pub fn report_exit(_code: u32) {}
