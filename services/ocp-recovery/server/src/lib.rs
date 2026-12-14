// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Device side of the OCP Recovery interface, which the eRoT plays
//! while a Recovery Agent recovers it.
//!
//! The crate follows OCP Secure Firmware Recovery, version 1.2. It holds
//! the register values the Recovery Agent addresses ([`RecoveryInterface`]),
//! the staging memory that receives the pushed image ([`FifoSink`],
//! [`RamStaging`]) and the functions that serve 1 read or 1 write of the
//! Recovery Agent ([`dispatch_read`], [`dispatch_write`]). The crate does no
//! bus I/O, so the host tests run it without hardware, and a transport server
//! calls `dispatch_read` or `dispatch_write` for each access it receives.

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

mod dispatch;
mod registers;
mod staging;

pub use dispatch::{dispatch_read, dispatch_write};
pub use registers::{ActivationRequest, RecoveryInterface, RecoveryReport};
pub use staging::{FifoSink, RamStaging, StagingError};
