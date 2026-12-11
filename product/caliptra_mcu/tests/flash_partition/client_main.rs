// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the windows that the flash partition server serves. Each window
//! starts at address 0 and is as large as its partition, a write through one
//! window is not visible through the windows of other partitions, a window on
//! the same range as another sees the same data, a request outside a window
//! fails, and a read-only window fails an erase and a program without changing
//! the data. It also runs the partition table's boot configuration operations
//! on the channel of the firmware update and on the channel of the image
//! loader, checks that each may make only its own changes, and that the changes
//! reach the other channel and leave the windows' data alone. A table reply too
//! large for the client's receive buffer comes back empty.

#![no_main]
#![no_std]

use app_flash_partition_client::handle;
use hal_flash::{Flash, FlashAddress};
use openprot_flash_client_ipc::{ChannelTransport, FlashIpcClient};
use pw_status::{Error, Result};
use userspace::time::Instant;
use userspace::{entry, syscall};
use util_ipc::ChannelTransport as TableTransport;
use util_ipc::{IpcHandle, IpcInitiator};
use veer_boot_config_ipc::wire::IPC_OP_GET_ACTIVE_PARTITION;
use veer_boot_config_ipc::BootConfigClient;
use veer_flash::ERASE_SIZE;
use veer_flash_layout::{BootConfig, BootConfigError, Partition, PartitionId, PartitionStatus};

const DATA_LEN: usize = 48;

fn addr(offset: usize) -> FlashAddress {
    FlashAddress::new(offset as u32)
}

/// Each writable window gets its own pattern, so reading another window's data
/// fails.
fn pattern(seed: u8) -> impl Fn(usize) -> u8 {
    move |i| seed ^ i as u8
}

/// Reads `N` bytes at the start of the window and checks each against
/// `expected`.
fn check<const N: usize>(
    flash: &mut impl Flash,
    expected: impl Fn(usize) -> u8,
) -> core::result::Result<(), &'static str> {
    let mut buf = [0; N];
    flash.read(addr(0), &mut buf).map_err(|_| "read failed")?;
    if buf.iter().enumerate().all(|(i, &byte)| byte == expected(i)) {
        Ok(())
    } else {
        Err("read back the wrong data")
    }
}

fn connect(channel: u32) -> core::result::Result<impl Flash, &'static str> {
    let transport = ChannelTransport::new(IpcHandle::new(channel));
    FlashIpcClient::new(transport).map_err(|_| "geometry request failed")
}

/// A writable window: the geometry is the partition's, a write and a read back
/// work at its start, and a request past its end fails.
fn write_window(
    channel: u32,
    partition: Partition,
    seed: u8,
) -> core::result::Result<(), &'static str> {
    let mut flash = connect(channel)?;
    let (size, block, erase_sizes) = flash.geometry().map_err(|_| "geometry failed")?;
    if size.get() != partition.region().size {
        return Err("the window is not the size of the partition");
    }
    if block.get() != ERASE_SIZE || erase_sizes != ERASE_SIZE as u32 {
        return Err("wrong geometry");
    }

    // The flash can hold data from an earlier run, so erase it first.
    flash.erase(addr(0), block).map_err(|_| "erase failed")?;
    check::<DATA_LEN>(&mut flash, |_| 0xff)?;
    let mut data = [0; DATA_LEN];
    for (i, byte) in data.iter_mut().enumerate() {
        *byte = pattern(seed)(i);
    }
    flash
        .program(addr(0), &data)
        .map_err(|_| "program failed")?;
    check::<DATA_LEN>(&mut flash, pattern(seed))?;

    if flash.read(addr(size.get() - 1), &mut [0; 2]).is_ok() {
        return Err("read past the end succeeded");
    }
    if flash.erase(addr(size.get()), block).is_ok() {
        return Err("erase past the end succeeded");
    }
    if flash.program(addr(size.get() - 1), &[0; 2]).is_ok() {
        return Err("program past the end succeeded");
    }
    Ok(())
}

/// Checks that the data `write_window` programmed is still there.
fn verify(channel: u32, seed: u8) -> core::result::Result<(), &'static str> {
    check::<DATA_LEN>(&mut connect(channel)?, pattern(seed))
}

/// The read-only window on the A image sees the data written through the
/// writable one, and an erase or program through it fails and changes
/// nothing.
fn read_only_window(seed: u8) -> core::result::Result<(), &'static str> {
    let mut flash = connect(handle::IMAGE_A_READ_ONLY)?;
    let (size, block, _) = flash.geometry().map_err(|_| "geometry failed")?;
    if size.get() != Partition::ImageA.region().size {
        return Err("the window is not the size of the partition");
    }
    check::<DATA_LEN>(&mut flash, pattern(seed))?;
    if flash.erase(addr(0), block).is_ok() {
        return Err("erase on a read-only window succeeded");
    }
    if flash.program(addr(DATA_LEN), &[0; 4]).is_ok() {
        return Err("program on a read-only window succeeded");
    }
    check::<DATA_LEN>(&mut flash, pattern(seed))
}

fn boot_config(channel: u32) -> BootConfigClient<TableTransport<IpcHandle>> {
    BootConfigClient::new(TableTransport::new(IpcHandle::new(channel)))
}

/// Requires `got` is `Ok(want)` or returns `Err(what)`.
fn is<T: PartialEq>(
    got: core::result::Result<T, BootConfigError>,
    want: T,
    what: &'static str,
) -> core::result::Result<(), &'static str> {
    match got {
        Ok(value) if value == want => Ok(()),
        _ => Err(what),
    }
}

/// Requires `got` to be `Err(BootConfigError::Unknown)`, the error for a request
/// that is not permitted, or returns `Err(what)`.
fn refused<T>(
    got: core::result::Result<T, BootConfigError>,
    what: &'static str,
) -> core::result::Result<(), &'static str> {
    match got {
        Err(BootConfigError::Unknown) => Ok(()),
        _ => Err(what),
    }
}

/// The partition table that the server wrote has A active and valid, B invalid
/// and rollback enabled. The firmware update's channel may mark a partition
/// invalid or valid, and the image loader's channel may mark one boot successful
/// and make A or B active. A change on one channel is visible on the other, and
/// a change that is not permitted changes nothing.
/// A table reply larger than the client's receive buffer cannot be delivered.
/// The service answers with an empty reply instead, so the call returns, and
/// the service goes on to serve the next request.
fn reply_that_does_not_fit() -> core::result::Result<(), &'static str> {
    let opcode = u32::from(IPC_OP_GET_ACTIVE_PARTITION).to_le_bytes();
    // The reply is a status and the partition, 8 bytes.
    let mut recv = [0u8; 4];
    match IpcHandle::new(handle::BOOT_CONFIG_LOADER).transact(
        &opcode[..],
        &mut recv[..],
        Instant::MAX,
    ) {
        Ok(0) => Ok(()),
        Ok(_) => Err("a table reply that does not fit was not replaced by an empty one"),
        Err(_) => Err("the table request with a small receive buffer failed"),
    }
}

fn partition_table() -> core::result::Result<(), &'static str> {
    reply_that_does_not_fit()?;
    use PartitionId::{A, B};
    use PartitionStatus::{BootSuccessful, Invalid, Valid};
    let mut update = boot_config(handle::BOOT_CONFIG_UPDATE);
    let mut loader = boot_config(handle::BOOT_CONFIG_LOADER);

    is(
        loader.get_active_partition(),
        A,
        "the first table does not have A active",
    )?;
    is(
        loader.get_partition_status(A),
        Valid,
        "the first table does not have A valid",
    )?;
    is(
        loader.get_partition_status(B),
        Invalid,
        "the first table does not have B invalid",
    )?;
    is(
        update.is_rollback_enabled(),
        true,
        "the first table does not enable rollback",
    )?;
    is(
        loader.get_boot_count(A),
        0,
        "the first table has a boot count",
    )?;

    // The firmware update marks the inactive partition invalid, then valid.
    is(
        update.get_inactive_partition(),
        B,
        "the inactive partition is not B",
    )?;
    is(
        update.set_partition_status(B, Invalid),
        (),
        "update: invalid failed",
    )?;
    is(
        update.set_partition_status(B, Valid),
        (),
        "update: valid failed",
    )?;
    is(
        loader.get_pending_partition(),
        B,
        "the update is not pending",
    )?;

    refused(
        update.set_partition_status(B, BootSuccessful),
        "update marked boot successful",
    )?;
    refused(update.set_active_partition(B), "update made B active")?;
    refused(
        update.increment_boot_count(A),
        "update incremented a boot count",
    )?;
    refused(
        update.set_rollback_enable(false),
        "update disabled rollback",
    )?;
    is(
        loader.get_active_partition(),
        A,
        "a refused request changed the active partition",
    )?;
    is(
        loader.get_boot_count(A),
        0,
        "a refused request changed a boot count",
    )?;
    is(
        loader.is_rollback_enabled(),
        true,
        "a refused request changed rollback",
    )?;

    // The image loader marks B boot successful and makes it active.
    is(
        loader.set_partition_status(B, BootSuccessful),
        (),
        "loader: boot successful failed",
    )?;
    is(
        loader.set_active_partition(B),
        (),
        "loader: set active failed",
    )?;
    is(
        update.get_active_partition(),
        B,
        "update does not see B active",
    )?;
    is(
        update.get_inactive_partition(),
        A,
        "update does not see A inactive",
    )?;
    is(
        update.get_partition_status(B),
        BootSuccessful,
        "update does not see B boot successful",
    )?;

    refused(
        loader.set_partition_status(B, Valid),
        "loader marked B valid",
    )?;
    refused(
        loader.set_active_partition(PartitionId::None),
        "loader cleared the active partition",
    )?;
    refused(
        loader.set_rollback_enable(false),
        "loader disabled rollback",
    )?;
    is(
        update.get_active_partition(),
        B,
        "a refused request changed the active partition",
    )
}

const IMAGE_A_SEED: u8 = 0x11;
const IMAGE_B_SEED: u8 = 0x22;
const STAGING_SEED: u8 = 0x44;
const CERT_STORE_SEED: u8 = 0x88;

fn run() -> core::result::Result<(), &'static str> {
    write_window(handle::IMAGE_A, Partition::ImageA, IMAGE_A_SEED)?;
    read_only_window(IMAGE_A_SEED)?;
    write_window(handle::IMAGE_B, Partition::ImageB, IMAGE_B_SEED)?;
    write_window(handle::STAGING, Partition::Staging, STAGING_SEED)?;
    write_window(handle::CERT_STORE, Partition::CertStore, CERT_STORE_SEED)?;
    // The table's changes erase and program only the table's partition, so
    // each window still holds its own data.
    partition_table()?;
    verify(handle::IMAGE_A, IMAGE_A_SEED)?;
    verify(handle::IMAGE_B, IMAGE_B_SEED)?;
    verify(handle::STAGING, STAGING_SEED)?;
    verify(handle::CERT_STORE, CERT_STORE_SEED)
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
