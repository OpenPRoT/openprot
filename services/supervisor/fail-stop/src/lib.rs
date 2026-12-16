// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The loop of a supervisor that stops the image when a process ends.
//!
//! The processes of an image are not meant to end. A process that detects an
//! error which it cannot handle asks for a shutdown itself. A process that
//! faults cannot: the kernel ends it and the other processes run on. The
//! supervisor is the process that sees this. It waits for any of its children
//! to end, joins it, logs how it ended and asks for a shutdown, so that the
//! `shutdown` function of the image runs. It starts no process again.
//!
//! The code that the supervisor asks for the shutdown with is in the module
//! `SUPERVISOR` of `util_error`. It has the reason and the process ID of the
//! child, so that the `shutdown` function of the image can report which
//! child ended. An error of a syscall of the supervisor is reported in the
//! module `KERNEL_ERROR`.
//!
//! The supervisor detects that a process ended. It does not detect a process
//! that runs on without making progress.

#![no_std]

use exit_status::ExitStatus;
use pw_status::Error;
use userspace::syscall::{self, Signals};
use userspace::time::{Clock, Duration, Instant, SystemClock};
use util_error::{
    supervisor_child_ended, ErrorCode, SUPERVISOR_CHILD_EXITED, SUPERVISOR_CHILD_FAULTED,
};

/// A process that the supervisor watches.
pub struct Child {
    /// The handle of the `process` object of the child.
    pub handle: u32,
    /// The name of the child in the log.
    pub name: &'static str,
    /// The process ID of the child, which the code of the shutdown carries:
    /// the position of the process in the `system.json5` of the image,
    /// counted from 0.
    pub id: u8,
}

/// Logs how `child` ended, and returns the code that the supervisor asks for
/// the shutdown with. An exit is a failure too, because the processes of the
/// image are not meant to end.
fn ended(child: &Child, status: ExitStatus) -> ErrorCode {
    let reason = match status {
        ExitStatus::Success(code) => {
            pw_log::error!(
                "supervisor: {} exited with code {}",
                child.name as &str,
                code as u32
            );
            SUPERVISOR_CHILD_EXITED
        }
        ExitStatus::UnhandledException(exception) => {
            pw_log::error!(
                "supervisor: {} ended with exception {}",
                child.name as &str,
                exception as usize
            );
            SUPERVISOR_CHILD_FAULTED
        }
        // The status type is non-exhaustive. Any other status means that the
        // kernel or a syscall terminated the child.
        _ => {
            pw_log::error!("supervisor: {} was terminated", child.name as &str);
            SUPERVISOR_CHILD_FAULTED
        }
    };
    supervisor_child_ended(reason, child.id)
}

/// Waits for one of `children` to end and returns the code that describes
/// the end, or the error of a syscall of the supervisor.
fn wait_for_end(wait_group: u32, children: &[Child], wait_interval: Duration) -> ErrorCode {
    for (index, child) in children.iter().enumerate() {
        if let Err(e) = syscall::wait_group_add(wait_group, child.handle, Signals::JOINABLE, index)
        {
            pw_log::error!(
                "supervisor: cannot watch {}: {}",
                child.name as &str,
                e as u32
            );
            return ErrorCode::kernel_error(e);
        }
    }
    let wake = loop {
        let deadline = SystemClock::now()
            .checked_add_duration(wait_interval)
            .unwrap_or(Instant::MAX);
        match syscall::object_wait(wait_group, Signals::READABLE, deadline) {
            Ok(wake) => break wake,
            // No child has ended, so the supervisor waits again.
            Err(Error::DeadlineExceeded) => {}
            Err(e) => {
                pw_log::error!("supervisor: wait failed: {}", e as u32);
                return ErrorCode::kernel_error(e);
            }
        }
    };
    let Some(child) = children.get(wake.user_data) else {
        pw_log::error!(
            "supervisor: wake with user data {}",
            wake.user_data as usize
        );
        return ErrorCode::kernel_error(Error::Internal);
    };
    match syscall::task_join(child.handle) {
        Ok(status) => ended(child, status),
        Err(e) => {
            pw_log::error!(
                "supervisor: join of {} failed: {}",
                child.name as &str,
                e as u32
            );
            ErrorCode::kernel_error(e)
        }
    }
}

/// Watches `children` through `wait_group` and asks the kernel to shut down
/// when one of them ends, or when the supervisor cannot watch them. The wait
/// has a deadline `wait_interval` from its start, and the supervisor waits
/// again when the deadline passes.
///
/// Returns only if the `shutdown` function of the image returns, with the
/// value of the code that it asked for the shutdown with.
pub fn run(wait_group: u32, children: &[Child], wait_interval: Duration) -> u32 {
    util_shutdown::shutdown(wait_for_end(wait_group, children, wait_interval))
}
