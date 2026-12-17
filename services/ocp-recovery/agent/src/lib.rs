// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Recovery Agent side of OCP Secure Firmware Recovery, version 1.2.
//!
//! The Recovery Agent reads and writes the recovery registers of the Device
//! through [`RegisterAccess`], which the transport implements. The crate
//! decodes each response with the register layouts of
//! `openprot_ocp_recovery_api`, so a read returns the decoded register or an
//! [`AgentError`] that names the command. [`FifoImagePush`] pushes 1 image
//! through the FIFO, with 1 register access per step, and a step that fails
//! returns a [`FifoPushError`]. [`RecoverySequence`] runs the Recovery Agent
//! sequence around the push (the capability check, the status waits, the
//! `RECOVERY_CTRL` writes and the activation) and reports the end state. The
//! sequence takes from a [`RecoveryImageSource`] the image for each image index
//! the Device requests, up to a [`MaxActivationCount`] limit.
//! [`RecoveryAgent`] starts, steps and stops 1 sequence at a time and keeps
//! the status of the sequence, and the caller decides when each call runs.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![deny(clippy::unwrap_used, clippy::expect_used)]
// A test calls `expect` on a call it set up, so a panic marks a test bug.
#![cfg_attr(test, allow(clippy::expect_used))]

mod board_parameters;
mod error;
mod fifo_image_push;
mod recovery_agent;
mod recovery_image_source;
mod recovery_sequence;
mod register_access;
mod register_reads;
#[cfg(test)]
mod script;

pub use board_parameters::RecoveryAgentBoardParameters;
pub use error::AgentError;
pub use fifo_image_push::{
    FifoChunkCap, FifoImagePush, FifoPushError, FifoPushProgress, FifoPushWait, ImageSizeAlignment,
    ImageSizeError,
};
pub use recovery_agent::{AgentStep, RecoveryAgent, SequenceStatus};
pub use recovery_image_source::{ImageLookup, RecoveryImageSource};
pub use recovery_sequence::{
    ActivationCount, MaxActivationCount, RecoverySequence, SequenceError, SequenceOutcome,
    SequenceProgress, SequenceWait, StepError,
};
pub use register_access::RegisterAccess;
pub use register_reads::{read_device_status, read_prot_cap, read_recovery_status};
