// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0
#![cfg_attr(not(test), no_std)]

//! Serves windows of flash devices, one window per IPC channel, for the veer
//! targets.
//!
//! A window is a range of one device, such as a partition. A client on a
//! window's channel sees a flash that starts at address 0 and is as large as
//! the window. [`PartitionServer`] checks every request against the window
//! before the request reaches the device, so a client cannot reach outside its
//! window.
//!
//! Each request runs through the flash service's [`Server`], over a [`Flash`]
//! that borrows the device for that request and adds the window's offset. The
//! server's checks of erase size, erase alignment and range then apply to the
//! window.
//!
//! Each window has an [`Access`]. Erase and program on a read-only window
//! fail before they reach the device.
//!
//! [`PartitionServer::new`] rejects windows that partly overlap. Two channels
//! may have windows on the same range, with the same or different access: they
//! share that range, which is how two processes can share a partition, for
//! example one that only reads it and one that writes it. Channels with
//! windows on different ranges cannot reach each other's data.

use core::num::NonZero;

use hal_flash::{Flash, FlashAddress};
use openprot_flash_server::Server;
use pw_status::Error;
use util_error::{self as error, ErrorCode, ErrorModule};
use util_types::PowerOf2Usize;

/// The error module of the veer partition service.
pub const FLASH_PARTITION_VEER: ErrorModule = ErrorModule::new(0x4650); // ascii `FP`.
/// A window names a device that was not given to [`PartitionServer::new`].
pub const FLASH_PARTITION_VEER_NO_DEVICE: ErrorCode =
    FLASH_PARTITION_VEER.from_pw(0, Error::InvalidArgument);
/// Two windows on the same device partly overlap.
pub const FLASH_PARTITION_VEER_OVERLAP: ErrorCode =
    FLASH_PARTITION_VEER.from_pw(1, Error::InvalidArgument);
/// An erase or program on a read-only window.
pub const FLASH_PARTITION_VEER_READ_ONLY: ErrorCode =
    FLASH_PARTITION_VEER.from_pw(2, Error::PermissionDenied);

/// What a client may do with a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Read only.
    ///
    /// A well-formed erase or program fails with
    /// [`FLASH_PARTITION_VEER_READ_ONLY`]. The flash service's [`Server`]
    /// checks a request before the window does, so an erase or program that
    /// is malformed, not aligned, or outside the window fails with the
    /// server's error. Either way the device is not accessed. The geometry a
    /// client reads does not show the access: it lists the device's erase
    /// sizes for every window.
    ReadOnly,
    /// Read, erase and program.
    ReadWrite,
}

/// A range of one device, served on one channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// Index of the device in the devices given to [`PartitionServer::new`].
    pub device: usize,
    /// Start of the window on the device, in bytes.
    pub offset: usize,
    /// Size of the window, in bytes.
    pub size: usize,
    /// What a client on the window's channel may do.
    pub access: Access,
}

/// Serves `windows[i]` on channel `i`, over devices it owns.
///
/// Each request waits for the device's [`Flash`] call to return. The server
/// adds no other wait.
pub struct PartitionServer<'w, F, const D: usize> {
    devices: [F; D],
    windows: &'w [Window],
}

impl<'w, F: Flash<Error = ErrorCode>, const D: usize> PartitionServer<'w, F, D> {
    /// Creates a server that owns `devices` and serves `windows[i]` on
    /// channel `i`.
    ///
    /// Each window must name a device in `devices`, be non-empty, fit in its
    /// device, start at a multiple of the device's largest erase size, and be
    /// a multiple of the device's smallest erase size. The offset rule makes an
    /// erase that is aligned in the window also aligned on the device. The size
    /// rule lets a client erase the whole window. Two windows on one device
    /// must either cover the same range or not overlap. Windows on the same
    /// range may have different access.
    ///
    /// # Errors
    ///
    /// - [`FLASH_PARTITION_VEER_NO_DEVICE`] if a window names a device that is
    ///   not in `devices`.
    /// - [`error::FLASH_GENERIC_ADDR_OUT_OF_BOUNDS`] if a window is empty or
    ///   does not fit in its device.
    /// - [`error::FLASH_GENERIC_ERASE_INVALID_SIZE`] if a device reports no
    ///   erase size.
    /// - [`error::FLASH_GENERIC_BAD_ALIGNMENT`] if a window's offset is not a
    ///   multiple of its device's largest erase size.
    /// - [`error::FLASH_GENERIC_INVALID_SIZE`] if a window's size is not a
    ///   multiple of its device's smallest erase size.
    /// - [`FLASH_PARTITION_VEER_OVERLAP`] if two windows on one device partly
    ///   overlap.
    /// - The device's error if its geometry cannot be read.
    pub fn new(mut devices: [F; D], windows: &'w [Window]) -> Result<Self, ErrorCode> {
        for window in windows {
            let device = devices
                .get_mut(window.device)
                .ok_or(FLASH_PARTITION_VEER_NO_DEVICE)?;
            let (total, _, erase_sizes) = device.geometry()?;
            let end = window
                .offset
                .checked_add(window.size)
                .ok_or(error::FLASH_GENERIC_ADDR_OUT_OF_BOUNDS)?;
            if window.size == 0 || end > total.get() {
                return Err(error::FLASH_GENERIC_ADDR_OUT_OF_BOUNDS);
            }
            let largest =
                largest_erase_size(erase_sizes).ok_or(error::FLASH_GENERIC_ERASE_INVALID_SIZE)?;
            if window.offset.checked_rem(largest) != Some(0) {
                return Err(error::FLASH_GENERIC_BAD_ALIGNMENT);
            }
            let smallest =
                smallest_erase_size(erase_sizes).ok_or(error::FLASH_GENERIC_ERASE_INVALID_SIZE)?;
            if window.size.checked_rem(smallest) != Some(0) {
                return Err(error::FLASH_GENERIC_INVALID_SIZE);
            }
        }
        check_overlaps(windows)?;
        Ok(Self { devices, windows })
    }

    /// Returns the devices, in the order given to [`new`](Self::new).
    ///
    /// This is for the process that owns the server and runs requests of its
    /// own on the devices, such as requests on the partition table. A request
    /// made through the devices is not checked against any window. A client
    /// must never receive a device: its channel's window is all the access it
    /// gets.
    ///
    /// Use the devices in place. [`new`](Self::new) checked each window
    /// against its device, so replacing a device, or swapping two, would
    /// send the windows' requests to a device they were not checked against.
    pub fn devices_mut(&mut self) -> &mut [F; D] {
        &mut self.devices
    }

    /// Handles the request frame in `buf[..len]` that came on channel
    /// `channel`, writes the reply frame to the front of `buf`, and returns
    /// its length. `buf` must hold the larger of the request and the reply, as
    /// for [`Server::handle_frame`].
    ///
    /// `channel` must be less than the number of windows given to
    /// [`new`](Self::new). A request loop gives it only channels that have a
    /// window, for example by checking at setup that it has as many channels
    /// as windows.
    ///
    /// Returns 0, and leaves no reply frame, if `channel` has no window or if
    /// `buf` cannot hold a status. For a channel with no window, no device is
    /// accessed.
    pub fn handle_frame(&mut self, channel: usize, buf: &mut [u8], len: usize) -> usize {
        let Some(window) = self.windows.get(channel) else {
            return 0;
        };
        let Some(device) = self.devices.get_mut(window.device) else {
            return 0;
        };
        let Some(size) = NonZero::new(window.size) else {
            return 0;
        };
        let flash = WindowFlash {
            device,
            offset: window.offset,
            size,
            access: window.access,
        };
        Server::new(flash).handle_frame(buf, len)
    }
}

/// Fails if two windows on one device partly overlap. Windows on the same range
/// are allowed, whatever their access. The caller has checked that each
/// window's end fits in `usize`.
fn check_overlaps(windows: &[Window]) -> Result<(), ErrorCode> {
    for (i, a) in windows.iter().enumerate() {
        for b in windows.iter().skip(i.saturating_add(1)) {
            let overlap = a.device == b.device
                && a.offset < b.offset.saturating_add(b.size)
                && b.offset < a.offset.saturating_add(a.size);
            let same_range = a.offset == b.offset && a.size == b.size;
            if overlap && !same_range {
                return Err(FLASH_PARTITION_VEER_OVERLAP);
            }
        }
    }
    Ok(())
}

/// The largest erase size in an erasable-size bitmap, or `None` if the bitmap
/// is empty.
fn largest_erase_size(erase_sizes: u32) -> Option<usize> {
    1usize.checked_shl(erase_sizes.checked_ilog2()?)
}

/// The smallest erase size in an erasable-size bitmap, or `None` if the bitmap
/// is empty.
fn smallest_erase_size(erase_sizes: u32) -> Option<usize> {
    if erase_sizes == 0 {
        return None;
    }
    1usize.checked_shl(erase_sizes.trailing_zeros())
}

/// A window of one device, as a [`Flash`] that starts at address 0.
struct WindowFlash<'a, F> {
    device: &'a mut F,
    offset: usize,
    size: NonZero<usize>,
    access: Access,
}

impl<F> WindowFlash<'_, F> {
    /// Fails if the window is read-only.
    fn check_writable(&self) -> Result<(), ErrorCode> {
        match self.access {
            Access::ReadOnly => Err(FLASH_PARTITION_VEER_READ_ONLY),
            Access::ReadWrite => Ok(()),
        }
    }

    /// Returns the device address of `addr` if `len` bytes from there are in
    /// the window.
    fn locate(&self, addr: FlashAddress, len: usize) -> Result<FlashAddress, ErrorCode> {
        let start = addr.offset() as usize;
        let end = start
            .checked_add(len)
            .ok_or(error::FLASH_GENERIC_ADDR_OUT_OF_BOUNDS)?;
        if end > self.size.get() {
            return Err(error::FLASH_GENERIC_ADDR_OUT_OF_BOUNDS);
        }
        let device_addr = self
            .offset
            .checked_add(start)
            .ok_or(error::FLASH_GENERIC_ADDR_OUT_OF_BOUNDS)?;
        u32::try_from(device_addr)
            .map(FlashAddress::new)
            .map_err(|_| error::FLASH_GENERIC_ADDR_OUT_OF_BOUNDS)
    }
}

impl<F: Flash<Error = ErrorCode>> Flash for WindowFlash<'_, F> {
    type Error = ErrorCode;

    fn geometry(&mut self) -> Result<(NonZero<usize>, PowerOf2Usize, u32), ErrorCode> {
        let (_, page, erase_sizes) = self.device.geometry()?;
        Ok((self.size, page, erase_sizes))
    }

    fn read(&mut self, addr: FlashAddress, buf: &mut [u8]) -> Result<(), ErrorCode> {
        let addr = self.locate(addr, buf.len())?;
        self.device.read(addr, buf)
    }

    fn erase(&mut self, addr: FlashAddress, size: PowerOf2Usize) -> Result<(), ErrorCode> {
        self.check_writable()?;
        let addr = self.locate(addr, size.get())?;
        self.device.erase(addr, size)
    }

    fn program(&mut self, addr: FlashAddress, data: &[u8]) -> Result<(), ErrorCode> {
        self.check_writable()?;
        let addr = self.locate(addr, data.len())?;
        self.device.program(addr, data)
    }
}

#[cfg(test)]
mod tests;
