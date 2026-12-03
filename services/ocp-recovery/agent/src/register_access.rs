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

    /// Writes `bytes` to `command`, with the framing of the transport.
    ///
    /// A device that ACKs the bytes and then refuses the write reports the
    /// refusal in `DEVICE_STATUS` byte 1, so `write` returns `Ok` for the
    /// refused write. A NACK ends the access, so `write` returns the error of
    /// the transport. Section 8.2.5 requires the device to NACK a transfer
    /// that would advance the write index to the read index.
    ///
    /// For `bytes` longer than the write limit of the transport, `write`
    /// returns the error of the transport, so the caller passes `bytes` no
    /// longer than the write limit. After a failed access the device may have
    /// stored part of `bytes`.
    ///
    /// # Errors
    ///
    /// When the access fails, `write` returns the error of the transport.
    fn write(&mut self, command: RecoveryCommand, bytes: &[u8]) -> Result<(), Self::Error>;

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

/// Writes `bytes` to `command`. When the access fails, `write_register`
/// returns [`AgentError::Access`] with `command`.
pub(crate) fn write_register<R: RegisterAccess>(
    regs: &mut R,
    command: RecoveryCommand,
    bytes: &[u8],
) -> Result<(), AgentError<R::Error>> {
    // The transport error does not carry the command, so `map_err` adds it.
    regs.write(command, bytes)
        .map_err(|error| AgentError::Access { command, error })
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
