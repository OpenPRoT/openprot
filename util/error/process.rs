// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Error codes for the end of a process that a supervisor saw. The supervisor
//! passes them to `util_shutdown::shutdown`.

use crate::{ErrorCode, ErrorModule};

/// The module of a supervisor that saw a process end.
pub const SUPERVISOR: ErrorModule = ErrorModule::new(0x5356); // ascii `SV`

/// The reason in a [`SUPERVISOR`] code: the process returned from its entry
/// or called `process_exit`.
pub const SUPERVISOR_CHILD_EXITED: u8 = 1;

/// The reason in a [`SUPERVISOR`] code: the process ended in another way,
/// which is a fault or a termination by the kernel or by a syscall.
pub const SUPERVISOR_CHILD_FAULTED: u8 = 2;

/// The code of a supervisor whose child with the process ID `id` ended for
/// `reason`. The value of the code has the reason in bits 15 to 8 and the ID
/// in bits 7 to 0.
pub const fn supervisor_child_ended(reason: u8, id: u8) -> ErrorCode {
    SUPERVISOR.error(((reason as u16) << 8) | id as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_has_the_module_the_reason_and_the_id() {
        assert_eq!(
            u32::from(supervisor_child_ended(SUPERVISOR_CHILD_FAULTED, 2)),
            0x5356_0202
        );
        assert_eq!(
            u32::from(supervisor_child_ended(SUPERVISOR_CHILD_EXITED, 0xff)),
            0x5356_01ff
        );
    }
}
