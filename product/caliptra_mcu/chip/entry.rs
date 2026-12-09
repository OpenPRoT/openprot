// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0
#![no_std]
#![no_main]
use core::arch::global_asm;

use arch_riscv::Arch;
use kernel::{self as _};
use kernel_config::MCI_BASE;
use veer_wdt::Wdt;

#[unsafe(no_mangle)]
#[allow(non_snake_case)]
pub unsafe extern "C" fn pw_assert_HandleFailure() -> ! {
    if caliptra_mcu_product::REPORTS_EXIT {
        exit(1);
    }
    use kernel::Arch as _;
    Arch::panic()
}

/// Stops the MCU if the watchdog has raised its NMI. It first reports a
/// failure to the host, as [`exit`] does.
///
/// The caliptra-mcu-sw ROM points the NMI vector at its own entry and locks
/// it. After the NMI the ROM runs again and jumps to the image that is in
/// MCU SRAM. The image is not loaded again, so its `.data` section holds the
/// values of the run that the watchdog ended. The MCI has recorded the NMI in
/// `HW_ERROR_FATAL`, and it stays recorded while the MCU is stopped here.
fn stop_after_watchdog_nmi() {
    // SAFETY: this code runs in machine mode, which can access the MCI
    // registers, and no other code of the image runs before the kernel
    // starts.
    let wdt = unsafe { Wdt::new(MCI_BASE) };
    if wdt.timer2_expired() {
        exit(1);
    }
}

#[riscv_rt::entry]
fn main() -> ! {
    stop_after_watchdog_nmi();

    kernel::static_init_state!(static mut INIT_STATE: InitKernelState<Arch>);

    // SAFETY: `main` is only executed once, so we never generate more than one
    // `&mut` reference to `INIT_STATE`.
    #[allow(static_mut_refs)]
    kernel::main(Arch, unsafe { &mut INIT_STATE });
}

/// Reports `code` to the host that runs the test, on a product that has one,
/// and stops the MCU. 0 is a pass.
pub fn exit(code: u32) -> ! {
    caliptra_mcu_product::report_exit(code);
    loop {}
}

global_asm!(
    "
    .option push
    .option norvc
    .option norelax
    .balign 256
    .global _mtvec_table
_mtvec_table:
    j _start_trap /* 0: exception and user software interrupt */
    j _start_trap /* 1: supervisor software interrupt */
    j _start_trap /* 2: reserved */
    j _start_trap /* 3: machine software interrupt */
    j _start_trap /* 4: user timer interrupt */
    j _start_trap /* 5: supervisor timer interrupt */
    j _start_trap /* 6: reserved */
    j _start_trap /* 7: machine timer interrupt */
    j _start_trap /* 8: user external interrupt */
    j _start_trap /* 9: supervisor external interrupt */
    j _start_trap /* 10: reserved */
    j _start_trap /* 11: machine external interrupt */
    j _start_trap /* 12: reserved */
    j _start_trap /* 13: reserved */
    j _start_trap /* 14: reserved */
    j _start_trap /* 15: reserved */
    j _start_trap /* 16-30: On Ibex, reserved for 'fast' interrupts */
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap
    j _start_trap /* 31: reset vector */
    .size _mtvec_table, .-_mtvec_table
    .option pop
    "
);
