// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Asks the kernel to shut down with an OpenPRoT error code.
//!
//! A process that cannot go on calls [`shutdown`]. The kernel passes the
//! code to the `shutdown` function of the image's target, which decides what
//! the image does. `userspace::syscall::debug_shutdown` makes the same
//! syscall but takes a `pw_status` code only.

#![no_std]

use syscall_user::{SysCall, SysCallInterface as _};
use util_error::ErrorCode;

/// Asks the kernel to shut down with `code`.
///
/// Returns only if the `shutdown` function of the target returns, with the
/// value of `code`, which the caller can use as the exit code of its
/// process.
pub fn shutdown(code: ErrorCode) -> u32 {
    let code = u32::from(code);
    let _ = SysCall::debug_shutdown(code);
    code
}
