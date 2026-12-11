// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The client of the partition service's flash-boot image. The host wrote a
//! partition table with A active and valid and B invalid, and the same flash
//! image into A and B, and the caliptra-mcu-sw ROM booted one of them.
//!
//! On a boot that finds A active, the client makes the table changes of a
//! firmware update and the image loader that switch to B: on the update's
//! channel it marks B invalid and then valid, and on the image loader's
//! channel it makes B active. On a boot that finds B active, it marks B boot
//! successful on the image loader's channel. The host test boots twice and
//! checks which partition the ROM booted each time.

#![no_main]
#![no_std]

use app_flash_partition_client::handle;
use pw_status::{Error, Result};
use userspace::{entry, syscall};
use util_ipc::{ChannelTransport, IpcHandle};
use veer_boot_config_ipc::BootConfigClient;
use veer_flash_layout::{BootConfig, PartitionId, PartitionStatus};

fn boot_config(channel: u32) -> BootConfigClient<ChannelTransport<IpcHandle>> {
    BootConfigClient::new(ChannelTransport::new(IpcHandle::new(channel)))
}

fn run() -> core::result::Result<(), &'static str> {
    use PartitionId::{A, B};
    let mut update = boot_config(handle::BOOT_CONFIG_UPDATE);
    let mut loader = boot_config(handle::BOOT_CONFIG_LOADER);
    match loader
        .get_active_partition()
        .map_err(|_| "reading the active partition failed")?
    {
        A => {
            update
                .set_partition_status(B, PartitionStatus::Invalid)
                .map_err(|_| "update: marking B invalid failed")?;
            update
                .set_partition_status(B, PartitionStatus::Valid)
                .map_err(|_| "update: marking B valid failed")?;
            if loader.get_pending_partition() != Ok(B) {
                return Err("B is not pending");
            }
            loader
                .set_active_partition(B)
                .map_err(|_| "loader: making B active failed")?;
            pw_log::info!("flash boot: switched the active partition to B");
            Ok(())
        }
        B => {
            loader
                .set_partition_status(B, PartitionStatus::BootSuccessful)
                .map_err(|_| "loader: marking B boot successful failed")?;
            pw_log::info!("flash boot: marked B boot successful");
            Ok(())
        }
        _ => Err("the active partition is neither A nor B"),
    }
}

#[entry]
fn entry() -> Result<()> {
    let result = run().map_err(|reason| {
        pw_log::error!("FAIL: {}", reason as &str);
        Error::Internal
    });
    let _ = syscall::debug_shutdown(result);
    result
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    #[expect(clippy::empty_loop)]
    loop {}
}
