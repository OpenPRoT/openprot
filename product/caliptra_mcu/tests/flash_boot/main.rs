// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The firmware of the flash-boot tests. It does nothing but report `PASS`,
//! and it never touches the flash. The tests boot it from flash with the
//! caliptra-mcu-sw flash-boot MCU ROM, so the flash that a run leaves behind
//! is the flash that the test wrote.

#![no_main]
#![no_std]

use pw_status::Error;
use userspace::{entry, syscall};

#[entry]
fn entry() -> pw_status::Result<()> {
    pw_log::info!("flash_boot: up");
    // The kernel logs PASS, which the test runner looks for.
    let _ = syscall::debug_shutdown(Ok(()));
    Ok(())
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("FAIL: panic in flash_boot");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    #[expect(clippy::empty_loop)]
    loop {}
}
