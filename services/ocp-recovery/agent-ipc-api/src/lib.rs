// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The frames between the orchestrator and the Recovery Agent process.
//!
//! The Recovery Agent process starts a new sequence on a `Start` [`Request`]
//! and drops the sequence on a `Stop` request, and a `QueryStatus` request only
//! reads the status. The `Applied` [`Response`] to each request carries the
//! [`StatusPayload`] after the request. The Recovery Agent process keeps the
//! user signal of the channel raised while the status differs from the status
//! of the last `Applied` response, and the orchestrator sends a `QueryStatus`
//! request when the Recovery Agent process raises the signal.
//!
//! The frames use the `Opcode` and the status word that the other IPC
//! services use. A request is the opcode of the operation. A response opens
//! with the status word. The status word is 0, and the status follows, when
//! the Recovery Agent process applied the request. The status word is an
//! `ErrorCode`, and no status follows, when the request frame did not decode.
//! Each decode refuses a frame of another length. All multi-byte fields are
//! little-endian.
//!
//! ```text
//! request          (4 bytes):  opcode u32
//! applied response (13 bytes): status word u32 = 0 | status (9 bytes)
//! refused response (4 bytes):  status word u32 = ErrorCode
//! status           (9 bytes):  activated u32 | reason u16 | tag u8 | detail u8 | image u8
//! ```
//!
//! The status tag names the [`AgentStatus`] variant, with the [`EndState`]
//! variant for `Ended`, and sets which of `detail`, `image` and `reason` the
//! status uses:
//!
//! | tag | status                 | detail                 | image                | reason               |
//! | --- | ---------------------- | ---------------------- | -------------------- | -------------------- |
//! | 1   | `NoSequence`           |                        |                      |                      |
//! | 2   | `Running`              |                        |                      |                      |
//! | 3   | `Repeating`            | [`ErrorCause`]         |                      |                      |
//! | 4   | `RepeatLimit`          | [`ErrorCause`]         |                      |                      |
//! | 5   | `Ended(DeviceHealthy)` |                        |                      |                      |
//! | 6   | `Ended(Recovered)`     |                        |                      |                      |
//! | 7   | `Ended(Failed)`        | `DeviceRecoveryStatus` | `RecoveryImageIndex` |                      |
//! | 8   | `Ended(DeviceFailed)`  | `DeviceState`          |                      | `RecoveryReasonCode` |
//! | 9   | `Ended(Error)`         | [`ErrorCause`]         |                      |                      |
//!
//! The `StatusTag` enum in the `status` module lists the tag values, and the
//! test `each_status_encodes_the_tag_of_the_table` checks the table against
//! the enum. The encoder writes each status field the tag does not use as 0,
//! and the decoder ignores those fields.
//!
//! The status tag and [`ErrorCause`] start at 1, so a decode refuses a zeroed
//! status, and a zeroed response frame of [`Response::WIRE_LEN`] bytes does
//! not decode. [`Request::decode`] returns `IPC_ERROR_UNKNOWN_OP` for a
//! zeroed request frame.
//!
//! The crate defines the bytes of each frame and no transport, so the crate
//! builds on the host.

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

mod error;
mod frame;
mod request;
mod response;
mod status;

pub use error::MalformedFrame;
pub use frame::MAX_FRAME;
pub use request::{
    Op, Request, IPC_OP_RECOVERY_AGENT_QUERY_STATUS, IPC_OP_RECOVERY_AGENT_START,
    IPC_OP_RECOVERY_AGENT_STOP,
};
pub use response::Response;
pub use status::{ActivatedImages, AgentStatus, EndState, ErrorCause, StatusPayload};
