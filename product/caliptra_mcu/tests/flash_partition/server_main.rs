// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Owns the primary and secondary flash controllers of the emulator and serves
//! a window of them on each channel: the A and B images, the staging
//! partition and the certificate store, and a second, read-only window on the A
//! image. The partition table has no window. Two more channels run the table's
//! boot configuration operations, each with the permission of its client.

#![no_main]
#![no_std]

use app_flash_partition_server::handle;
use caliptra_mcu_emulator_flash::EmulatorFlashCtrl as FlashCtrl;
use hal_flash::BlockingFlash;
use pw_status::{Error, Result};
use userspace::{entry, syscall};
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

#[entry]
fn entry() -> Result<()> {
    let result = serve();
    pw_log::error!("Flash partition server stopped");
    let _ = syscall::debug_shutdown(result);
    result
}

/// Returns only if the windows are rejected, the first table cannot be
/// written, or setting up or waiting on the wait group fails.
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
                pw_log::error!("Flash partition server: a window was rejected");
                Error::Internal
            },
        )?;
    // In the flash-boot image the host writes the table, and the ROM has
    // already read it.
    #[cfg(not(feature = "flash-boot"))]
    provision_table(&mut service)?;
    let mut channels = CHANNELS.map(Channel::new);
    let mut buf = [0; BUF_SIZE];
    veer_partition_service_runtime::run(handle::WG, &mut channels, &mut service, &mut buf)
}

/// Writes the first partition table: partition A active and valid, partition B
/// invalid, and rollback enabled.
///
/// In caliptra-mcu-sw the build tooling writes the first table, and nothing on
/// the device creates or repairs one. The emulator runner cannot preload the
/// table for this test, so the test's server writes it before it serves a
/// request.
#[cfg(not(feature = "flash-boot"))]
fn provision_table<F: hal_flash::Flash<Error = util_error::ErrorCode>>(
    service: &mut PartitionService<'_, F>,
) -> Result<()> {
    use veer_flash_layout::{PartitionId, PartitionStatus, PartitionTable, RollbackEnable};

    let mut table = PartitionTable::new(
        PartitionId::A,
        0,
        PartitionStatus::Valid,
        0,
        PartitionStatus::Invalid,
        RollbackEnable::Enabled,
    );
    service
        .table()
        .write_partition_table(&mut table)
        .map_err(|_| {
            pw_log::error!("Flash partition server: could not write the partition table");
            Error::Internal
        })
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    #[expect(clippy::empty_loop)]
    loop {}
}
