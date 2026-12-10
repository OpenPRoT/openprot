// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the windows that the flash partition server serves. Each window
//! starts at address 0 and is as large as its partition, a write through one
//! window is not visible through the windows of other partitions, a window on
//! the same range as another sees the same data, a request outside a window
//! fails, and a read-only window fails an erase and a program without changing
//! the data.

#![no_main]
#![no_std]

use app_flash_partition_client::handle;
use hal_flash::{Flash, FlashAddress};
use openprot_flash_client_ipc::{ChannelTransport, FlashIpcClient};
use pw_status::{Error, Result};
use userspace::{entry, syscall};
use util_ipc::IpcHandle;
use veer_flash::ERASE_SIZE;
use veer_flash_layout::Partition;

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
    // The windows do not affect each other: each still holds its own data.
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
