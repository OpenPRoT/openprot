// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Erases, programs and reads back each of the two flash devices through the
//! flash service, checks that the devices do not affect each other, and checks
//! that the server rejects requests outside the flash or not aligned to an
//! erase block. It also checks that a reply too large for the client's receive
//! buffer comes back empty.
//!
//! On the emulator, it then runs the partition layer and the boot
//! configuration of `veer_flash_layout` on both devices. See `partitions.rs`.

#![no_main]
#![no_std]

use app_flash_client::handle;
use hal_flash::{Flash, FlashAddress};
use openprot_flash_api::IPC_OP_FLASH_GET_INFO;
use openprot_flash_client_ipc::{ChannelTransport, FlashIpcClient};
use pw_status::{Error, Result};
use userspace::time::Instant;
use userspace::{entry, syscall};
use util_ipc::{IpcHandle, IpcInitiator};
use veer_flash::{ERASE_SIZE, PAGE_SIZE};
#[cfg(feature = "partitions")]
use veer_flash_layout::Device;

#[cfg(feature = "partitions")]
mod partitions;

// The second erase block.
const BLOCK: usize = ERASE_SIZE;

// The data starts in the middle of a page and ends in the next page.
const DATA_START: usize = BLOCK + PAGE_SIZE - 20;
const DATA_LEN: usize = 48;

fn addr(offset: usize) -> FlashAddress {
    FlashAddress::new(offset as u32)
}

// Each device gets its own pattern, so reading another device's data fails.
const PRIMARY_SEED: u8 = 0x5a;
const SECONDARY_SEED: u8 = 0xa5;

fn pattern(seed: u8) -> impl Fn(usize) -> u8 {
    move |i| seed ^ i as u8
}

/// Reads `N` bytes at `offset` and checks each against `expected`.
fn check<const N: usize>(
    flash: &mut impl Flash,
    offset: usize,
    expected: impl Fn(usize) -> u8,
) -> core::result::Result<(), &'static str> {
    let mut buf = [0; N];
    flash
        .read(addr(offset), &mut buf)
        .map_err(|_| "read failed")?;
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

fn run(channel: u32, seed: u8) -> core::result::Result<(), &'static str> {
    let mut flash = connect(channel)?;
    let (size, block, erase_sizes) = flash.geometry().map_err(|_| "geometry failed")?;
    if block.get() != ERASE_SIZE || erase_sizes != ERASE_SIZE as u32 {
        return Err("wrong geometry");
    }

    // The flash can hold data from an earlier run, so erase it first.
    flash
        .erase(addr(BLOCK), block)
        .map_err(|_| "erase failed")?;
    check::<DATA_LEN>(&mut flash, DATA_START, |_| 0xff)?;

    let mut data = [0; DATA_LEN];
    for (i, byte) in data.iter_mut().enumerate() {
        *byte = pattern(seed)(i);
    }
    flash
        .program(addr(DATA_START), &data)
        .map_err(|_| "program failed")?;
    check::<DATA_LEN>(&mut flash, DATA_START, pattern(seed))?;
    // The bytes before and after the data are unchanged.
    check::<8>(&mut flash, DATA_START - 8, |_| 0xff)?;
    check::<8>(&mut flash, DATA_START + DATA_LEN, |_| 0xff)?;

    if flash.read(addr(size.get() - 1), &mut [0; 2]).is_ok() {
        return Err("read past the end succeeded");
    }
    if flash.erase(addr(BLOCK + PAGE_SIZE), block).is_ok() {
        return Err("unaligned erase succeeded");
    }
    Ok(())
}

/// Checks that the data `run` programmed on a device is still there.
fn verify(channel: u32, seed: u8) -> core::result::Result<(), &'static str> {
    let mut flash = connect(channel)?;
    check::<DATA_LEN>(&mut flash, DATA_START, pattern(seed))
}

// The devices are independent: erasing and programming the second one must not
// change the first.
/// A reply larger than the client's receive buffer cannot be delivered. The
/// server answers with an empty reply instead, so the call returns and the
/// server does not run the request again.
fn reply_that_does_not_fit() -> core::result::Result<(), &'static str> {
    let opcode = u32::from(IPC_OP_FLASH_GET_INFO).to_le_bytes();
    // The geometry reply is a status and three words, 16 bytes.
    let mut recv = [0u8; 4];
    match IpcHandle::new(handle::FLASH).transact(&opcode[..], &mut recv[..], Instant::MAX) {
        Ok(0) => Ok(()),
        Ok(_) => Err("a reply that does not fit was not replaced by an empty one"),
        Err(_) => Err("the request with a small receive buffer failed"),
    }
}

fn run_both() -> core::result::Result<(), &'static str> {
    reply_that_does_not_fit()?;
    run(handle::FLASH, PRIMARY_SEED)?;
    run(handle::FLASH_SECONDARY, SECONDARY_SEED)?;
    verify(handle::FLASH, PRIMARY_SEED)?;
    verify(handle::FLASH_SECONDARY, SECONDARY_SEED)
}

/// Runs `partitions::run`, then checks through each device's channel that the
/// data is at the partition's offset on the partition's device, and that the
/// data the device tests wrote is unchanged.
#[cfg(feature = "partitions")]
fn run_partitions() -> core::result::Result<(), &'static str> {
    partitions::run(connect(handle::FLASH)?, connect(handle::FLASH_SECONDARY)?)?;
    for (partition, seed) in partitions::ROUTED {
        let channel = match partition.device() {
            Device::Primary => handle::FLASH,
            Device::Secondary => handle::FLASH_SECONDARY,
        };
        let mut flash = connect(channel)?;
        check::<{ partitions::ROUTED_LEN }>(&mut flash, partition.region().offset, pattern(seed))?;
    }
    verify(handle::FLASH, PRIMARY_SEED)?;
    verify(handle::FLASH_SECONDARY, SECONDARY_SEED)
}

fn run_all() -> core::result::Result<(), &'static str> {
    run_both()?;
    #[cfg(feature = "partitions")]
    run_partitions()?;
    Ok(())
}

#[entry]
fn entry() -> Result<()> {
    let result = run_all().map_err(|reason| {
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
