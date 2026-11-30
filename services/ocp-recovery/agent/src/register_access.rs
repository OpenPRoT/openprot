// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The register access that the transport implements for the Recovery Agent.

use openprot_ocp_recovery_api::regs::RecoveryRegister;
use openprot_ocp_recovery_api::RecoveryCommand;

use crate::AgentError;

/// The register accesses the Recovery Agent makes to the device.
///
/// The transport implements `RegisterAccess` and adds its framing, such as
/// the SMBus PEC.
pub trait RegisterAccess {
    /// Why an access did not complete, for example a bus fault.
    type Error;

    /// Reads `command`. When the access completes, `read` calls `parse`
    /// once with the register bytes of the response, without the framing
    /// of the transport, such as the SMBus byte count or the PEC.
    ///
    /// The response stays in the receive buffer of the transport, so the
    /// Recovery Agent needs no buffer for the longest response the command
    /// table allows.
    ///
    /// # Errors
    ///
    /// When the access fails, `read` returns the error of the transport.
    fn read<T>(
        &mut self,
        command: RecoveryCommand,
        parse: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, Self::Error>;
}

/// Reads the register `T`. When the access fails, `read_register` returns
/// [`AgentError::Access`] with [`RecoveryRegister::COMMAND`] of `T`, so the
/// error names the command whose access failed. For a response that
/// [`RecoveryRegister::parse`] refuses, `read_register` returns
/// [`AgentError::Response`] with the error of `parse`.
pub(crate) fn read_register<T: RecoveryRegister, R: RegisterAccess>(
    regs: &mut R,
) -> Result<T, AgentError<R::Error>> {
    // The transport error does not carry the command, so `map_err` adds it.
    let parse_result = regs
        .read(T::COMMAND, T::parse)
        .map_err(|error| AgentError::Access {
            command: T::COMMAND,
            error,
        })?;
    Ok(parse_result?)
}
