// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Device side of the OCP Recovery interface, which the eRoT plays
//! while a Recovery Agent recovers it.
//!
//! The crate follows OCP Secure Firmware Recovery, version 1.2, and holds the
//! register values the Recovery Agent addresses ([`RecoveryInterface`]), the
//! staging memory that receives the pushed image ([`FifoSink`],
//! [`RamStaging`]) and the functions that serve 1 read or 1 write of the
//! Recovery Agent ([`dispatch_read`], [`dispatch_write`]). The firmware builds
//! a [`RecoveryDeviceServer`], which holds the interface and the FIFO sink,
//! from a [`RecoveryDeviceConfig`]. For each access it receives, a transport
//! server calls [`RecoveryDeviceServer::dispatch_read`] or
//! [`RecoveryDeviceServer::dispatch_write`], which pass the interface and the
//! sink to the free functions. A caller that holds the interface and the sink
//! as separate values calls the free functions directly. [`RecoveryFlow`]
//! sends the flow requests of the recovery flow, which runs in a second
//! context, to [`RecoveryDeviceServer::serve_flow`]. The crate does no bus
//! I/O, so the host tests run the crate without hardware, with
//! [`FlowLoopback`] as the transport of the flow requests.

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
// A test calls `expect` on a call it set up, so a panic marks a test bug.
#![cfg_attr(test, allow(clippy::expect_used))]

mod dispatch;
mod flow;
mod ram_staging;
mod recovery_device_server;
mod registers;
mod staging;

pub use dispatch::{dispatch_read, dispatch_write};
pub use flow::{FlowError, FlowLoopback, RecoveryFlow, ResetRequest, MAX_FLOW_RESPONSE_LEN};
pub use ram_staging::RamStaging;
pub use recovery_device_server::RecoveryDeviceServer;
pub use registers::{ActivationRequest, RecoveryDeviceConfig, RecoveryInterface};
pub use staging::{FifoSink, StagingError};
