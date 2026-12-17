// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The partition server process. It owns the primary and secondary flash
//! controllers of the product and serves a window of them on each channel: the
//! A and B images, the staging partition and the certificate store, and a
//! second, read-only window on the A image. The partition table has no window.
//! Two more channels run the table's boot configuration operations, each with
//! the permission of its client.
//!
//! The system config gives the process a wait group `wg`, the channel handlers
//! listed in [`CHANNELS`], and the registers of both controllers. It does not
//! write a partition table: the host or the build tooling provides the first
//! one, as in caliptra-mcu-sw.

#![no_main]
#![no_std]

use caliptra_mcu_product::FlashCtrl;
use hal_flash::BlockingFlash;
use partition_server_codegen::handle;
use pw_status::{Error, Result};
use userspace::process_entry;
use util_service::Channel;
use veer_boot_config_ipc::Permission;
use veer_flash::{NoWait, SoftFlash};
use veer_flash_layout::{Device, Partition};
use veer_flash_partition::{Access, Window};
use veer_partition_service::{PartitionService, PRIMARY, SECONDARY};

/// Holds one request or reply, including its 4-byte opcode or status.
const BUF_SIZE: usize = 1024;

/// The window on `partition`, from its device and region.
const fn window(partition: Partition, access: Access) -> Window {
    let region = partition.region();
    Window {
        device: match partition.device() {
            Device::Primary => PRIMARY,
            Device::Secondary => SECONDARY,
        },
        offset: region.offset,
        size: region.size,
        access,
    }
}

/// `WINDOWS[i]` is served on `CHANNELS[i]`.
const WINDOWS: [Window; 5] = [
    window(Partition::ImageA, Access::ReadWrite),
    window(Partition::ImageA, Access::ReadOnly),
    window(Partition::ImageB, Access::ReadWrite),
    window(Partition::Staging, Access::ReadWrite),
    window(Partition::CertStore, Access::ReadWrite),
];

/// `PERMISSIONS[i]` is the permission of the boot configuration channel
/// `CHANNELS[WINDOWS.len() + i]`.
const PERMISSIONS: [Permission; 2] = [Permission::FIRMWARE_UPDATE, Permission::IMAGE_LOADER];

const CHANNELS: [u32; WINDOWS.len() + PERMISSIONS.len()] = [
    handle::IMAGE_A,
    handle::IMAGE_A_READ_ONLY,
    handle::IMAGE_B,
    handle::STAGING,
    handle::CERT_STORE,
    handle::BOOT_CONFIG_UPDATE,
    handle::BOOT_CONFIG_LOADER,
];

/// Returns only if the windows are rejected, or setting up or waiting on the
/// wait group fails.
fn serve() -> Result<()> {
    // SAFETY: the system config maps the controllers' registers into this
    // process, and no other process or the kernel accesses them.
    let (primary, secondary) = unsafe { (FlashCtrl::primary(), FlashCtrl::secondary()) };
    let flash = |controller| BlockingFlash {
        driver: SoftFlash::new(controller),
        blocking: NoWait,
    };
    let mut service =
        PartitionService::new(flash(primary), flash(secondary), &WINDOWS, &PERMISSIONS).map_err(
            |_| {
                pw_log::error!("Partition server: a window was rejected");
                Error::Internal
            },
        )?;
    pw_log::info!(
        "Partition server: serving {} channels",
        CHANNELS.len() as u32
    );
    let mut channels = CHANNELS.map(Channel::new);
    let mut buf = [0; BUF_SIZE];
    veer_partition_service_runtime::run(handle::WG, &mut channels, &mut service, &mut buf)
}

#[process_entry("partition_server")]
fn entry() -> Result<()> {
    let result = serve();
    if let Err(e) = result {
        pw_log::error!("Partition server stopped: {}", e as u32);
    }
    result
}
