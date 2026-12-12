// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The request handler of the Recovery Agent process.
//!
//! [`AgentServer`] answers the `Start`, `Stop` and `QueryStatus` requests
//! of the orchestrator through [`Dispatch`](util_transport::Dispatch), and
//! runs 1 step of the [`RecoverySequence`] for each call to
//! [`AgentServer::step`]. The crate holds no kernel call, so the handler
//! builds and runs on the host.
//!
//! The server runtime, outside this crate, is the loop of the Recovery Agent
//! process. The loop calls `dispatch` for each request frame and
//! [`AgentServer::step`] between requests, and raises the user signal of the
//! channel while [`AgentServer::user_signal_pending`] returns `true`.
//!
//! [`RecoverySequence`]: openprot_ocp_recovery_agent::RecoverySequence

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
// A test unwraps the result of a call it set up, and the fake device panics
// on an access the test did not list, so a panic marks a test bug.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod agent;
mod status;

pub use agent::{AgentServer, MaxRepeats};
