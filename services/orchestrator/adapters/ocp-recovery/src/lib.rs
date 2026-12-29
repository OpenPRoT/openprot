// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The orchestrator side of the Recovery Agent process.
//!
//! [`RecoveryAgentBootControl`] wraps the [`BootControl`] of a downstream
//! device: a `release` requests `Start`, and a `hold_in_reset` requests
//! `Stop`.
//! [`RecoveryAgentClient`] sends each request over an [`AsyncTransport`] and
//! hands each `Applied` response to the [`RecoveryAgentLink`], which decides
//! which status to keep.
//! [`RecoveryAgentStatusReader`] maps the stored status to a [`BootStatus`]
//! for the checkpoint walk of the downstream device. The parts share a
//! [`RecoveryAgentLink`] that the caller owns and keep no reference to each
//! other, so a board can keep the boot control and the checkpoint walk in
//! separate fields.
//!
//! [`BootControl`]: orchestrator_capabilities::BootControl
//! [`AsyncTransport`]: util_transport::AsyncTransport
//! [`BootStatus`]: orchestrator_capabilities::BootStatus

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]
// A test calls `expect` on the result of a call it set up, so a panic marks a
// test bug.
#![cfg_attr(test, allow(clippy::expect_used))]

mod boot_control;
mod client;
#[cfg(test)]
mod fake_channel;
mod link;
mod reader;
#[cfg(test)]
mod tests;

pub use boot_control::RecoveryAgentBootControl;
pub use client::{ClientError, RecoveryAgentClient};
pub use link::RecoveryAgentLink;
pub use reader::RecoveryAgentStatusReader;
