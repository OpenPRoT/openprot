// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Owns the primary and secondary flash controllers of the emulator and serves
//! a window of them on each channel: the A and B images, the staging
//! partition and the certificate store, and a second, read-only window on the A
//! image. The partition table has no window.

#![no_main]
#![no_std]

use app_flash_partition_server::handle;
use caliptra_mcu_emulator_flash::EmulatorFlashCtrl as FlashCtrl;
use hal_flash::BlockingFlash;
use pw_status::{Error, Result};
use userspace::time::Instant;
use userspace::{entry, syscall};
use util_service::{Channel, Event, ServiceLoop};
use veer_flash::{NoWait, SoftFlash};
use veer_flash_layout::{Device, Partition};
use veer_flash_partition::{Access, PartitionServer, Window};

/// Holds one request or reply, including its 4-byte opcode or status.
const BUF_SIZE: usize = 1024;

/// The window on `partition`, from its device and region.
const fn window(partition: Partition, access: Access) -> Window {
    let region = partition.region();
    Window {
        device: match partition.device() {
            Device::Primary => 0,
            Device::Secondary => 1,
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

const CHANNELS: [u32; WINDOWS.len()] = [
    handle::IMAGE_A,
    handle::IMAGE_A_READ_ONLY,
    handle::IMAGE_B,
    handle::STAGING,
    handle::CERT_STORE,
];

#[entry]
fn entry() -> Result<()> {
    let result = serve();
    pw_log::error!("Flash partition server stopped");
    let _ = syscall::debug_shutdown(result);
    result
}

/// Returns only if the windows are rejected or setting up or waiting on the
/// wait group fails.
fn serve() -> Result<()> {
    // SAFETY: the system config maps the controllers' registers into this
    // process, and no other process or the kernel accesses them.
    let (primary, secondary) = unsafe { (FlashCtrl::primary(), FlashCtrl::secondary()) };
    let flash = |controller| BlockingFlash {
        driver: SoftFlash::new(controller),
        blocking: NoWait,
    };
    let mut server =
        PartitionServer::new([flash(primary), flash(secondary)], &WINDOWS).map_err(|_| {
            pw_log::error!("Flash partition server: a window was rejected");
            Error::Internal
        })?;
    let mut channels = CHANNELS.map(Channel::new);
    let mut service = ServiceLoop::new(handle::WG, &mut channels)?;
    let mut buf = [0; BUF_SIZE];
    loop {
        if let Event::Request { channel, len } = service.next(Instant::MAX, &mut buf)? {
            let reply_len = server.handle_frame(channel.index(), &mut buf, len);
            if service
                .reply(channel, buf.get(..reply_len).unwrap_or(&[]))
                .is_err()
            {
                pw_log::error!("Flash partition server: reply failed");
            }
        }
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    #[expect(clippy::empty_loop)]
    loop {}
}
