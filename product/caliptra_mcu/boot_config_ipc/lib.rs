// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0
#![cfg_attr(not(test), no_std)]

//! The partition table's boot configuration operations over IPC.
//!
//! The partition service owns the flash devices, and the partition table has
//! no window, so a client cannot read or write the table's bytes. It calls the
//! operations of [`BootConfig`] on a channel instead, and the service runs them
//! on its own devices.
//!
//! [`BootConfigServer`] is the service side, a [`Dispatch`] for one channel.
//! It decodes a request, checks it against the channel's [`Permission`], and
//! runs it on a [`BootConfig`]. [`BootConfigClient`] is the client side. It
//! implements [`BootConfig`] by sending requests over a [`Transport`]. Neither
//! side depends on the kernel: `util_ipc::ChannelTransport` carries the
//! requests over a kernel channel.
//!
//! A request is a four-byte opcode followed by zero to two little-endian `u32`
//! words. A reply is a `u32` status word followed, if the status is zero, by at
//! most one `u32` word. A nonzero status is an [`ErrorCode`]: one in the
//! [`BOOT_CONFIG_VEER`] module, or [`BAD_LEN`] or [`UNKNOWN_OP`] in the IPC
//! error module. See [`wire`] for the words of each operation.
//!
//! [`BAD_LEN`]: wire::BAD_LEN
//! [`BOOT_CONFIG_VEER`]: wire::BOOT_CONFIG_VEER
//! [`BootConfig`]: veer_flash_layout::BootConfig
//! [`Dispatch`]: util_transport::Dispatch
//! [`ErrorCode`]: util_error::ErrorCode
//! [`Transport`]: util_transport::Transport
//! [`UNKNOWN_OP`]: wire::UNKNOWN_OP

mod client;
mod server;
pub mod wire;

pub use client::BootConfigClient;
pub use server::{BootConfigServer, Permission};

#[cfg(test)]
mod tests;
