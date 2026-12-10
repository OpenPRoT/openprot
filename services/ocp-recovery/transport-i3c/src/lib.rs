// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The I3C framing of the OCP Recovery interface on the Device side.
//!
//! The crate follows OCP Recovery 1.2, section 8.4. [`serve_private_write`]
//! takes 1 private write that the I3C target received, checks the frame
//! length, the length field and the PEC, and calls `dispatch_write` or
//! `dispatch_read` of `openprot_ocp_recovery_server` for the access the frame
//! holds. For a read select, `serve_private_write` also stages the frame that
//! the next private read returns. The process that owns the I3C target runs the
//! loop, takes the interrupt and drains the private writes from the target,
//! and calls `serve_private_write` once for each private write.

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
// A test unwraps the result of a call it set up, so a panic marks a test bug.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod address;
mod bus;
mod frame;
mod serve;

pub use address::TargetAddress;
pub use bus::{I3cTargetBus, MIN_MAX_WRITE_LENGTH};
pub use frame::{
    ReadResponseHeader, ReadSelectHeader, WriteHeader, MAX_READ_RESPONSE_FRAME, PEC_SIZE,
};
pub use serve::{serve_private_write, DiscardCause, FrameOutcome};

#[cfg(test)]
mod tests;
