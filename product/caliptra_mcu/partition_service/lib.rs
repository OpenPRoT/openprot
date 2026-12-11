// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0
#![cfg_attr(not(test), no_std)]

//! The partition service: the windows of a [`PartitionServer`] and the
//! partition table's boot configuration operations, on one set of channels.
//!
//! The service owns the primary and the secondary flash device. Channel `i`
//! for `i` below the number of windows serves window `i`. Each channel after
//! the windows is a table channel: it runs a [`BootConfigServer`] on the
//! partition table, with that channel's [`Permission`], through a
//! [`PartitionFlash`] over the two devices. No channel reaches a device
//! outside its window or the table operations its permission allows.
//!
//! This crate has no kernel code, so host tests run it on flash in RAM.
//! `veer_partition_service_runtime` serves it on kernel channels.

use hal_flash::Flash;
use pw_status::Error;
use util_error::{ErrorCode, ErrorModule};
use util_transport::Dispatch;
use veer_boot_config_ipc::wire::{
    BAD_LEN, BOOT_CONFIG_VEER_BAD_VALUE, BOOT_CONFIG_VEER_NOT_PERMITTED, MAX_REPLY_LEN, UNKNOWN_OP,
};
use veer_boot_config_ipc::{BootConfigServer, Permission};
use veer_flash_layout::{Partition, PartitionFlash};
use veer_flash_partition::{PartitionServer, Window};

/// The error module of the partition service.
pub const PARTITION_SERVICE_VEER: ErrorModule = ErrorModule::new(0x5053); // ascii `PS`.

/// A window overlaps the partition table, which only table channels reach.
pub const PARTITION_SERVICE_VEER_TABLE_WINDOW: ErrorCode =
    PARTITION_SERVICE_VEER.from_pw(0, Error::InvalidArgument);

/// Index of the primary device in the windows given to
/// [`PartitionService::new`].
pub const PRIMARY: usize = 0;

/// Index of the secondary device in the windows given to
/// [`PartitionService::new`].
pub const SECONDARY: usize = 1;

/// The windows and the table channels of the partition service, over the
/// devices it owns.
///
/// Each request runs to completion before the next one starts, so table
/// changes cannot overlap, and a long erase on one channel delays the others.
pub struct PartitionService<'a, F> {
    server: PartitionServer<'a, F, 2>,
    window_count: usize,
    permissions: &'a [Permission],
}

impl<'a, F: Flash<Error = ErrorCode>> PartitionService<'a, F> {
    /// Creates a service that owns `primary` and `secondary`, serves
    /// `windows[i]` on channel `i`, and serves a table channel with
    /// `permissions[i]` on channel `windows.len() + i`.
    ///
    /// A window's `device` is [`PRIMARY`] or [`SECONDARY`].
    ///
    /// # Errors
    ///
    /// - [`PARTITION_SERVICE_VEER_TABLE_WINDOW`] if a window overlaps the
    ///   partition table partition on the primary device. A client of such a
    ///   window could change the table's bytes without a permission check.
    /// - The errors of [`PartitionServer::new`].
    pub fn new(
        primary: F,
        secondary: F,
        windows: &'a [Window],
        permissions: &'a [Permission],
    ) -> Result<Self, ErrorCode> {
        if windows.iter().any(overlaps_table) {
            return Err(PARTITION_SERVICE_VEER_TABLE_WINDOW);
        }
        Ok(Self {
            server: PartitionServer::new([primary, secondary], windows)?,
            window_count: windows.len(),
            permissions,
        })
    }

    /// The number of channels: one for each window, then one for each
    /// permission.
    pub fn channel_count(&self) -> usize {
        self.window_count.saturating_add(self.permissions.len())
    }

    /// Handles the request frame in `buf[..len]` that came on channel
    /// `channel`, writes the reply frame to the front of `buf`, and returns
    /// its length.
    ///
    /// `buf` must hold the larger of the request and the reply. A table reply
    /// is at most [`MAX_REPLY_LEN`] bytes.
    ///
    /// Returns 0, and leaves no reply frame, if `channel` is not below
    /// [`channel_count`](Self::channel_count) or `buf` cannot hold the reply.
    /// On a table channel, only the reply of a read can outgrow its request,
    /// and a read changes nothing. For a window channel, see also
    /// [`PartitionServer::handle_frame`].
    pub fn handle_frame(&mut self, channel: usize, buf: &mut [u8], len: usize) -> usize {
        let Some(table) = channel.checked_sub(self.window_count) else {
            return self.server.handle_frame(channel, buf, len);
        };
        let Some(permission) = self.permissions.get(table) else {
            return 0;
        };
        // A length past the end of `buf` is a malformed request, which the
        // table server answers as one.
        let request = buf.get(..len).unwrap_or(&[]);
        let mut reply = [0; MAX_REPLY_LEN];
        let [primary, secondary] = self.server.devices_mut();
        let mut table_flash = PartitionFlash::new(primary, secondary);
        let Ok(reply_len) =
            BootConfigServer::new(&mut table_flash, permission).dispatch(request, &mut reply)
        else {
            return 0;
        };
        match (buf.get_mut(..reply_len), reply.get(..reply_len)) {
            (Some(out), Some(reply)) => {
                out.copy_from_slice(reply);
                reply_len
            }
            _ => 0,
        }
    }

    /// Why the request on table channel `channel` was refused, from its reply
    /// frame, or `None` if it was not refused or `channel` is a window
    /// channel.
    ///
    /// The client of a refused request sees only
    /// `BootConfigError::Unknown`, so the process that owns the service logs
    /// this.
    pub fn refusal(&self, channel: usize, reply: &[u8]) -> Option<&'static str> {
        if channel < self.window_count {
            return None;
        }
        let status = u32::from_le_bytes(*reply.first_chunk::<4>()?);
        [
            (BOOT_CONFIG_VEER_NOT_PERMITTED, "not permitted"),
            (
                BOOT_CONFIG_VEER_BAD_VALUE,
                "a word is not a value of its type",
            ),
            (BAD_LEN, "bad length"),
            (UNKNOWN_OP, "unknown opcode"),
        ]
        .into_iter()
        .find(|(code, _)| u32::from(*code) == status)
        .map(|(_, reason)| reason)
    }

    /// The partition table, read and written through the service's own
    /// devices with no permission check.
    ///
    /// This is for the process that owns the service, for example to write
    /// the first table in a test. A client must never get it.
    pub fn table(&mut self) -> PartitionFlash<&mut F> {
        let [primary, secondary] = self.server.devices_mut();
        PartitionFlash::new(primary, secondary)
    }
}

/// Whether `window` overlaps the partition table partition, which is on the
/// primary device.
fn overlaps_table(window: &Window) -> bool {
    let table = Partition::PartitionTable.region();
    window.device == PRIMARY
        && window.offset < table.offset.saturating_add(table.size)
        && table.offset < window.offset.saturating_add(window.size)
}

#[cfg(test)]
mod tests;
