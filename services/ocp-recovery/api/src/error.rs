// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Errors the crate returns: [`WireError`] when the device refuses an access
//! from the Recovery Agent, and [`ResponseError`] when the Recovery Agent
//! refuses a response from the device.

use crate::command::RecoveryCommand;
use crate::regs::{ProtocolError, UndefinedDeviceRecoveryStatus, PROT_CAP_MAGIC};

/// Why the device refuses an access from the Recovery Agent.
///
/// Each variant maps to one of the protocol error codes the spec defines for
/// byte 1 of `DEVICE_STATUS`, so a handler converts with `ProtocolError::from`
/// and reports the result without a second match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// The command byte names no recovery command.
    UnknownCommand(u8),
    /// The Recovery Agent wrote a command the device serves read-only.
    WriteToReadOnly(RecoveryCommand),
    /// A command of scope R ([`Scope::InterfaceActive`]) arrived while
    /// `DEVICE_STATUS` byte 0 read 0.
    ///
    /// [`Scope::InterfaceActive`]: crate::command::Scope::InterfaceActive
    NotServedInState(RecoveryCommand),
    /// The write carried the wrong number of bytes for the command.
    LengthMismatch {
        /// The command the Recovery Agent addressed.
        command: RecoveryCommand,
        /// How many bytes arrived.
        got: usize,
    },
    /// A field held a value the spec reserves or does not define.
    UnsupportedParameter {
        /// The command the Recovery Agent addressed.
        command: RecoveryCommand,
        /// Which byte of the register carried the value.
        offset: usize,
        /// The value that arrived.
        value: u8,
    },
}

impl core::fmt::Display for WireError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnknownCommand(byte) => write!(f, "unknown recovery command 0x{byte:02x}"),
            Self::WriteToReadOnly(command) => write!(f, "{command:?} is read-only"),
            Self::NotServedInState(command) => {
                write!(f, "{command:?} is not served in the device state")
            }
            Self::LengthMismatch { command, got } => {
                write!(f, "{command:?} write carried {got} bytes")
            }
            Self::UnsupportedParameter {
                command,
                offset,
                value,
            } => write!(f, "{command:?} byte {offset} holds 0x{value:02x}"),
        }
    }
}

impl core::error::Error for WireError {}

impl From<WireError> for ProtocolError {
    fn from(e: WireError) -> Self {
        match e {
            WireError::UnknownCommand(_)
            | WireError::WriteToReadOnly(_)
            | WireError::NotServedInState(_) => Self::UnsupportedCommand,
            WireError::LengthMismatch { .. } => Self::LengthWriteError,
            WireError::UnsupportedParameter { .. } => Self::UnsupportedParameter,
        }
    }
}

/// Why the Recovery Agent refuses a response from the device.
///
/// [`RecoveryRegister::parse`](crate::regs::RecoveryRegister::parse) returns
/// every variant except [`ResponseError::UndefinedDeviceRecoveryStatus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseError {
    /// The response carried a length that the command table does not allow
    /// for the command.
    LengthMismatch {
        /// The command the Recovery Agent read.
        command: RecoveryCommand,
        /// How many bytes arrived.
        got: usize,
    },
    /// A field held a value the spec marks "Reserved" or does not define.
    /// zerocopy reports no offset when it refuses a field byte, so the
    /// variant names only the command.
    UndefinedValue(RecoveryCommand),
    /// `PROT_CAP` opened with the bytes the variant holds instead of
    /// [`PROT_CAP_MAGIC`].
    ProtCapMagicMismatch([u8; PROT_CAP_MAGIC.len()]),
    /// `PROT_CAP` carried the major version the variant holds instead of
    /// [`PROT_CAP_MAJOR_VERSION`](crate::regs::PROT_CAP_MAJOR_VERSION).
    ProtCapMajorVersionMismatch(u8),
    /// The state bits of `RECOVERY_STATUS` held the value the variant holds,
    /// which the spec does not define.
    UndefinedDeviceRecoveryStatus(UndefinedDeviceRecoveryStatus),
}

/// [`RecoveryStatus::device_recovery_status`](crate::regs::RecoveryStatus::device_recovery_status)
/// returns [`UndefinedDeviceRecoveryStatus`], so a function that returns
/// `ResponseError` converts the result with `?`.
impl From<UndefinedDeviceRecoveryStatus> for ResponseError {
    fn from(state: UndefinedDeviceRecoveryStatus) -> Self {
        Self::UndefinedDeviceRecoveryStatus(state)
    }
}

impl ResponseError {
    /// The command whose response the Recovery Agent refuses.
    pub fn command(&self) -> RecoveryCommand {
        match self {
            Self::LengthMismatch { command, .. } | Self::UndefinedValue(command) => *command,
            Self::ProtCapMagicMismatch(_) | Self::ProtCapMajorVersionMismatch(_) => {
                RecoveryCommand::ProtCap
            }
            Self::UndefinedDeviceRecoveryStatus(_) => RecoveryCommand::RecoveryStatus,
        }
    }
}

impl core::fmt::Display for ResponseError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let command = self.command();
        match self {
            Self::LengthMismatch { got, .. } => {
                write!(f, "{command:?} response carried {got} bytes")
            }
            Self::UndefinedValue(_) => {
                write!(
                    f,
                    "{command:?} response holds a reserved or undefined value"
                )
            }
            Self::ProtCapMagicMismatch(magic) => {
                // The `#` flag of `{magic:#04x?}` prints the 0x prefix but
                // also makes `Debug` print each byte on its own line, so the
                // loop formats each byte with `{byte:#04x}`. The width 4
                // counts the 0x prefix and 2 hex digits.
                write!(f, "{command:?} response opens with [")?;
                for (index, byte) in magic.iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{byte:#04x}")?;
                }
                write!(f, "]")
            }
            Self::ProtCapMajorVersionMismatch(major) => {
                write!(f, "{command:?} response carries major version {major}")
            }
            Self::UndefinedDeviceRecoveryStatus(state) => {
                let bits = state.get();
                write!(f, "{command:?} response holds state 0x{bits:x}")
            }
        }
    }
}

impl core::error::Error for ResponseError {}

#[cfg(test)]
mod tests {
    use zerocopy::FromBytes;

    use super::*;
    use crate::regs::RecoveryStatus;

    #[test]
    fn response_error_names_the_command_and_the_refused_bytes() {
        // `PROT_CAP_MAGIC` ("OCP RECV") with byte 0 changed to 'X' (0x58).
        // The other 7 bytes keep the ASCII codes of "OCP RECV".
        let wrong_magic = ResponseError::ProtCapMagicMismatch(*b"XCP RECV");
        assert_eq!(wrong_magic.command(), RecoveryCommand::ProtCap);
        assert_eq!(
            wrong_magic.to_string(),
            "ProtCap response opens with [0x58, 0x43, 0x50, 0x20, 0x52, 0x45, 0x43, 0x56]"
        );
        // Major version 2, which the crate does not implement.
        let next_major = ResponseError::ProtCapMajorVersionMismatch(2);
        assert_eq!(next_major.command(), RecoveryCommand::ProtCap);
        assert_eq!(
            next_major.to_string(),
            "ProtCap response carries major version 2"
        );
        // State 0x4, which section 9.2 does not define, with image index 0.
        let status = RecoveryStatus::read_from_bytes(&[0x4, 0x00])
            .expect("the test array holds `RecoveryStatus::SIZE` bytes");
        let undefined_recovery_status = status
            .device_recovery_status()
            .expect_err("`DeviceRecoveryStatus` defines no value 0x4");
        let undefined_state = ResponseError::from(undefined_recovery_status);
        assert_eq!(undefined_state.command(), RecoveryCommand::RecoveryStatus);
        assert_eq!(
            undefined_state.to_string(),
            "RecoveryStatus response holds state 0x4"
        );
    }
}
