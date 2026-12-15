// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Serves the primary and secondary flash of the product the build is for, each
//! on its own channel.

#![no_main]
#![no_std]

use app_flash_server::handle;
use caliptra_mcu_product::FlashCtrl;
use flash_server_runtime::Channel;
use hal_flash::BlockingFlash;
use openprot_flash_server::Server;
use pw_status::{Error, Result};
use userspace::{entry, syscall};
use veer_flash::{NoWait, SoftFlash};

/// Holds one request or reply, including its 4-byte opcode or status.
const BUF_SIZE: usize = 1024;

#[entry]
fn entry() -> Result<()> {
    // SAFETY: the system config maps the controllers' registers into this
    // process, and no other process or the kernel accesses them.
    let (primary, secondary) = unsafe { (FlashCtrl::primary(), FlashCtrl::secondary()) };
    let flash = |controller| BlockingFlash {
        driver: SoftFlash::new(controller),
        blocking: NoWait,
    };
    let mut servers = [Server::new(flash(primary)), Server::new(flash(secondary))];
    let mut channels = [
        Channel::new(handle::FLASH),
        Channel::new(handle::FLASH_SECONDARY),
    ];
    let mut buf = [0; BUF_SIZE];
    // `run` returns only if setting up the wait group or waiting on it fails.
    let result = flash_server_runtime::run(handle::WG, &mut channels, &mut servers, &mut buf);
    pw_log::error!("Flash server stopped");
    let _ = syscall::debug_shutdown(result);
    result
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    #[expect(clippy::empty_loop)]
    loop {}
}
