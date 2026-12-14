// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! An OCP Recovery Device for tests, which a Recovery Agent reads and writes
//! with no transport in between.
//!
//! [`LoopbackDevice`] implements `RegisterAccess` of the agent crate and hands
//! each access to `dispatch_read` or `dispatch_write` of the server crate, as
//! a transport server would. Between 2 steps of `RecoverySequence`, the test
//! calls [`LoopbackDevice::run_firmware`], which stands in for the firmware of
//! the Device. The crate is `no_std` and returns an error where a host test
//! would panic, so a test on the target can link the crate into a binary with
//! no panic path.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
// A test unwraps the result of a call it set up, so a panic marks a test bug.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod error;
mod loopback_device;
#[cfg(test)]
mod tests;

pub use error::{FirmwareStepError, SetupError};
pub use loopback_device::{LoopbackDevice, CODE_CMS, EXPECTED_ACTIVATION};
