// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The error type [`AgentError`] that the Recovery Agent returns.

use openprot_ocp_recovery_api::regs::UndefinedDeviceRecoveryStatus;
use openprot_ocp_recovery_api::{RecoveryCommand, ResponseError};

/// Why a register access of the Recovery Agent fails: the transport fails
/// the access, or the Recovery Agent refuses the response of the Device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentError<E> {
    /// The access to `command` did not complete.
    Access {
        /// The command of the access, so a caller can tell which access
        /// failed without tracking which access it made.
        command: RecoveryCommand,
        /// The error of the transport, which the Recovery Agent passes on
        /// unchanged.
        error: E,
    },
    /// The access completed, and the Recovery Agent refuses the response of
    /// the Device. The [`ResponseError`] says why, and
    /// [`ResponseError::command`] names the command.
    Response(ResponseError),
}

impl<E> From<ResponseError> for AgentError<E> {
    fn from(error: ResponseError) -> Self {
        Self::Response(error)
    }
}

/// `?` applies 1 `From` conversion, so `AgentError` needs a `From` impl for
/// the error of [`RecoveryStatus::device_recovery_status`]. `from` converts
/// through [`ResponseError`], so the api crate keeps the mapping from
/// `UndefinedDeviceRecoveryStatus` to the `ResponseError` variant.
///
/// [`RecoveryStatus::device_recovery_status`]: openprot_ocp_recovery_api::regs::RecoveryStatus::device_recovery_status
impl<E> From<UndefinedDeviceRecoveryStatus> for AgentError<E> {
    fn from(state: UndefinedDeviceRecoveryStatus) -> Self {
        Self::Response(state.into())
    }
}

impl<E: core::fmt::Display> core::fmt::Display for AgentError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Access { command, error } => write!(f, "{command:?} access failed: {error}"),
            Self::Response(error) => core::fmt::Display::fmt(error, f),
        }
    }
}

impl<E: core::fmt::Debug + core::fmt::Display> core::error::Error for AgentError<E> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::BusFault;

    #[test]
    fn agent_error_display_names_the_command_and_prints_the_response_error() {
        let access = AgentError::Access {
            command: RecoveryCommand::DeviceStatus,
            error: BusFault,
        };
        assert_eq!(access.to_string(), "DeviceStatus access failed: bus fault");
        let refused = ResponseError::UndefinedValue(RecoveryCommand::ProtCap);
        let agent_error = AgentError::<BusFault>::Response(refused);
        assert_eq!(agent_error.to_string(), refused.to_string());
    }
}
