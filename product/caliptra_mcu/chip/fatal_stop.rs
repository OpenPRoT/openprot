// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Stops the image after a process has asked the kernel to shut down.
//!
//! A process asks with the `debug_shutdown` syscall, and the kernel calls
//! the `shutdown` function of the image's target. Pigweed's default for
//! that function panics. A target calls [`stop_after_shutdown`] from its
//! `shutdown` to report a fatal firmware error to the SoC and stop, as the
//! runtime image does for a fatal hardware error.

#![no_std]

use arch_riscv::Arch;
use kernel::interrupt_controller::InterruptController as _;
use kernel::Kernel as _;
use kernel_config::MCI_BASE;
use util_error::thread_code;
use veer_mci::Mci;
use veer_wdt::Wdt;

/// The fatal firmware error that [`stop_after_shutdown`] writes to
/// `FW_ERROR_FATAL`. It is in the range that caliptra-mcu-sw keeps for vendors
/// (`McuError::new_vendor`).
pub const SHUTDOWN_REQUESTED: u32 = 0xf000_0002;

/// Reports [`SHUTDOWN_REQUESTED`] to the SoC, stops the watchdog and stops
/// the MCU. `code` is the code that the process passed to `debug_shutdown`.
///
/// The SoC reads the details of the error in `FW_EXTENDED_ERROR_INFO`. Word 0
/// is `code`, which is an error code of `util_error` when the process asked
/// through `util_shutdown`. Word 1 is the `util_error::thread_code` of the
/// thread that made the syscall, and words 2 to 7 are 0.
///
/// No other code of the image runs after the call, because the function
/// turns interrupts off and does not return.
pub fn stop_after_shutdown(code: u32) -> ! {
    // The kernel calls `shutdown` in the syscall of the thread and does not
    // hold the lock of the scheduler there.
    let name = Arch.get_scheduler().lock(Arch).current_thread_name();
    <Arch as kernel::Arch>::InterruptController::disable_interrupts();
    // SAFETY: this code runs in the kernel, which can access the MCI
    // registers. Interrupts are off and this function does not return, so no
    // thread and no interrupt handler of the image uses the registers of the
    // driver from here on.
    let mut mci = unsafe { Mci::new(MCI_BASE) };
    // SAFETY: as for the MCI driver.
    let mut wdt = unsafe { Wdt::new(MCI_BASE) };

    // The details are written first, so that they are in place when the
    // code is.
    mci.set_fw_extended_error_info(&[code, thread_code(name), 0, 0, 0, 0, 0, 0]);
    mci.set_fw_error_fatal(SHUTDOWN_REQUESTED);
    // Nothing restarts the watchdog from here on. With the watchdog stopped,
    // its NMI does not make the ROM start the image again.
    wdt.stop();
    loop {
        core::hint::spin_loop();
    }
}
