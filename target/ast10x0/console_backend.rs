// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! AST1060-EVB UART console backend.
//!
//! Implements console output using the AST10x0 peripheral USART driver.

#![no_std]

use ast1060_pac as device;
use ast10x0_peripherals::mmio::Mmio;
use ast10x0_peripherals::uart::Usart;
use embedded_io::Write;
use kernel::sync::spinlock::SpinLock;
use pw_status::{Error, Result};

/// MMIO base address of UART5 on the AST10x0 SoC (AST1060 TRM §28, Table 28-1).
const UART5_BASE: *const device::uart::RegisterBlock = 0x7e78_4000 as *const _;

// Global console lock to serialize UART register access.
static UART_LOCK: SpinLock<arch_arm_cortex_m::Arch, ()> = SpinLock::new(());

#[unsafe(no_mangle)]
pub fn console_backend_write_all(buf: &[u8]) -> Result<()> {
    let _lock = UART_LOCK.lock(arch_arm_cortex_m::Arch);
    // UART is configured by ROM/bootloader before firmware starts, so this writes no registers
    // but the transmit holding register.
    //
    // SAFETY: the kernel console is the only kernel user of UART5, and `UART_LOCK` serializes
    // access. The console is called from the kernel's logging path before and apart from any
    // owner of the UART's token, so it wraps the block's fixed address instead.
    let mut uart = Usart::from_block(unsafe { Mmio::from_ptr(UART5_BASE) });
    uart.write_all(buf).map_err(|_| Error::DataLoss)
}
