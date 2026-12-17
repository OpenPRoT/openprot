// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The reads of `PROT_CAP`, `DEVICE_STATUS` and `RECOVERY_STATUS`.

use openprot_ocp_recovery_api::regs::{
    DeviceRecoveryStatus, DeviceStatus, ProtCap, RecoveryImageIndex, RecoveryStatus,
};
// The read functions return `ResponseError` only through `?`, so only the
// doc links and the tests name the type.
#[cfg(any(doc, test))]
use openprot_ocp_recovery_api::ResponseError;

use crate::register_access::read_register;
use crate::{AgentError, RegisterAccess};

/// Reads `PROT_CAP`.
///
/// # Errors
///
/// `read_prot_cap` returns [`AgentError::Response`] with:
///
/// - [`ResponseError::LengthMismatch`]: the response has a length other
///   than [`ProtCap::SIZE`].
/// - [`ResponseError::ProtCapMagicMismatch`]: the response does not open
///   with [`PROT_CAP_MAGIC`](openprot_ocp_recovery_api::regs::PROT_CAP_MAGIC).
/// - [`ResponseError::ProtCapMajorVersionMismatch`]: the major version
///   differs from
///   [`PROT_CAP_MAJOR_VERSION`](openprot_ocp_recovery_api::regs::PROT_CAP_MAJOR_VERSION).
///   A response with another minor version parses.
///
/// When the transport does not complete the read of `PROT_CAP`,
/// `read_prot_cap` returns [`AgentError::Access`].
pub fn read_prot_cap<R: RegisterAccess>(regs: &mut R) -> Result<ProtCap, AgentError<R::Error>> {
    read_register(regs)
}

/// Reads `DEVICE_STATUS` bytes 0 to 6 and skips the vendor status.
///
/// The read clears the protocol error in byte 1 on the device, so the
/// returned `DeviceStatus` holds the only copy of the error.
///
/// # Errors
///
/// `read_device_status` returns [`AgentError::Response`] with:
///
/// - [`ResponseError::LengthMismatch`]: the response is shorter than
///   [`DeviceStatus::SIZE`] or longer than the command table allows.
/// - [`ResponseError::UndefinedValue`]: byte 0 holds a device state that
///   [`DeviceState`](openprot_ocp_recovery_api::regs::DeviceState) does not
///   define.
/// - [`ResponseError::UndefinedValue`]: byte 1 holds a protocol error code
///   that [`ProtocolError`](openprot_ocp_recovery_api::regs::ProtocolError)
///   does not define.
///
/// The device clears byte 1 when `read_device_status` refuses the response,
/// so the caller then holds no copy of the protocol error.
///
/// When the transport does not complete the read of `DEVICE_STATUS`,
/// `read_device_status` returns [`AgentError::Access`], and the caller
/// cannot tell whether the device cleared byte 1.
pub fn read_device_status<R: RegisterAccess>(
    regs: &mut R,
) -> Result<DeviceStatus, AgentError<R::Error>> {
    read_register(regs)
}

/// Reads `RECOVERY_STATUS` and returns the state and the image the state
/// refers to. `read_recovery_status` drops the vendor status byte.
///
/// # Errors
///
/// `read_recovery_status` returns [`AgentError::Response`] with
/// [`ResponseError::LengthMismatch`] for a response of a length other than
/// [`RecoveryStatus::SIZE`], and with
/// [`ResponseError::UndefinedDeviceRecoveryStatus`] for a state the spec does
/// not define.
///
/// When the transport does not complete the read of `RECOVERY_STATUS`,
/// `read_recovery_status` returns [`AgentError::Access`].
pub fn read_recovery_status<R: RegisterAccess>(
    regs: &mut R,
) -> Result<(DeviceRecoveryStatus, RecoveryImageIndex), AgentError<R::Error>> {
    let status: RecoveryStatus = read_register(regs)?;
    let state = status.device_recovery_status()?;
    Ok((state, status.recovery_image_index()))
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_api::regs::{RecoveryReason, RecoveryReasonCode, ReportedState};
    use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};
    use zerocopy::IntoBytes;

    use super::*;
    use crate::script::{
        prot_cap_with_test_defaults, BusFault, ExpectedRegisterAccess, ScriptedDevice,
    };

    /// Runs `read_fn` against a scripted device that expects 1 read of
    /// `command` and returns `response` for that read. The test fails if
    /// `read_fn` skips the read or makes any other access.
    fn read_scripted<T>(
        command: RecoveryCommand,
        response: &[u8],
        read_fn: impl FnOnce(&mut ScriptedDevice) -> T,
    ) -> T {
        let mut device =
            ScriptedDevice::new([ExpectedRegisterAccess::Read(command, response.to_vec())]);
        let result = read_fn(&mut device);
        device.assert_done();
        result
    }

    #[test]
    fn read_prot_cap_returns_the_capabilities_the_device_advertises() {
        let capabilities = Capabilities::DEVICE_STATUS | Capabilities::PUSH_C_IMAGE_SUPPORT;
        let cap = prot_cap_with_test_defaults(capabilities);
        let result = read_scripted(RecoveryCommand::ProtCap, cap.as_bytes(), read_prot_cap);
        let parsed = result.expect("the scripted `PROT_CAP` response parses");
        assert_eq!(parsed.capabilities(), capabilities);
    }

    #[test]
    fn read_prot_cap_refuses_another_magic_string() {
        let cap = prot_cap_with_test_defaults(Capabilities::PUSH_C_IMAGE_SUPPORT);
        // `PROT_CAP_MAGIC` ("OCP RECV") with byte 0 changed to 'X' (0x58).
        let wrong_magic = *b"XCP RECV";
        let mut response = cap.as_bytes().to_vec();
        response[..wrong_magic.len()].copy_from_slice(&wrong_magic);
        let result = read_scripted(RecoveryCommand::ProtCap, &response, read_prot_cap);
        assert_eq!(
            result.expect_err("`read_prot_cap` refuses a wrong magic string"),
            AgentError::Response(ResponseError::ProtCapMagicMismatch(wrong_magic))
        );
    }

    #[test]
    fn read_device_status_skips_the_vendor_status() {
        // Byte 0 holds device state 0x3. Section 9.2 of OCP Secure Firmware
        // Recovery, version 1.2, defines 0x3 as recovery mode, ready for an
        // image. Bytes 2 to 3 hold reason code 0x12, which Table 3 defines as
        // flashless or streaming boot. Byte 6, the length of the vendor
        // status, holds 2, so 2 bytes of vendor status follow, which
        // `read_device_status` skips.
        let response = [0x03, 0x00, 0x12, 0x00, 0x00, 0x00, 0x02, 0xaa, 0xbb];
        let result = read_scripted(RecoveryCommand::DeviceStatus, &response, read_device_status);
        let status = result.expect("the scripted `DEVICE_STATUS` response parses");
        assert_eq!(
            status.reported(),
            ReportedState::RecoveryMode(RecoveryReasonCode::spec(
                RecoveryReason::FlashlessStreamingBoot
            ))
        );
    }

    #[test]
    fn read_device_status_refuses_a_reserved_state() {
        // Section 9.2 of OCP Secure Firmware Recovery, version 1.2, marks
        // device state 0x6 "Reserved" and gives no meaning.
        let response = [0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let result = read_scripted(RecoveryCommand::DeviceStatus, &response, read_device_status);
        assert_eq!(
            result.expect_err("`read_device_status` refuses the reserved state 0x6"),
            AgentError::Response(ResponseError::UndefinedValue(RecoveryCommand::DeviceStatus))
        );
    }

    #[test]
    fn read_recovery_status_splits_the_state_and_the_image_index() {
        // Section 9.2 of OCP Secure Firmware Recovery, version 1.2, puts the
        // state in bits 0 to 3 and the image index in bits 4 to 7. The byte
        // holds state 0x1 (awaiting recovery image) and image index 2.
        let result = read_scripted(
            RecoveryCommand::RecoveryStatus,
            &[0x21, 0x00],
            read_recovery_status,
        );
        assert_eq!(
            result.expect("the scripted `RECOVERY_STATUS` response parses"),
            (
                DeviceRecoveryStatus::AwaitingRecoveryImage,
                RecoveryImageIndex::new(2)
                    .expect("image index 2 is at or below `RecoveryImageIndex::MAX`")
            )
        );
    }

    #[test]
    fn read_recovery_status_refuses_a_state_the_spec_does_not_define() {
        // Section 9.2 of OCP Secure Firmware Recovery, version 1.2, gives no
        // meaning to state 0x4. Image index 0 keeps bits 4 to 7 clear, so the
        // state equals the whole byte.
        const UNDEFINED_STATE: u8 = 0x4;
        let result = read_scripted(
            RecoveryCommand::RecoveryStatus,
            &[UNDEFINED_STATE, 0x00],
            read_recovery_status,
        );
        // Only `RecoveryStatus::device_recovery_status` builds an
        // `UndefinedDeviceRecoveryStatus`, so the test compares the state bits.
        assert!(
            matches!(
                result,
                Err(AgentError::Response(ResponseError::UndefinedDeviceRecoveryStatus(state)))
                    if state.get() == UNDEFINED_STATE
            ),
            "{result:?}"
        );
    }

    #[test]
    fn read_recovery_status_refuses_a_short_or_long_response() {
        // State 0x1 (awaiting recovery image) is valid, so the Recovery Agent
        // refuses the response for the length alone.
        let short = [0x01; RecoveryStatus::SIZE - 1];
        let long = [0x01; RecoveryStatus::SIZE + 1];
        for response in [&short[..], &long[..]] {
            let result = read_scripted(
                RecoveryCommand::RecoveryStatus,
                response,
                read_recovery_status,
            );
            assert_eq!(
                result.expect_err("`read_recovery_status` refuses the response length"),
                AgentError::Response(ResponseError::LengthMismatch {
                    command: RecoveryCommand::RecoveryStatus,
                    got: response.len(),
                }),
                "response of {} bytes",
                response.len()
            );
        }
    }

    #[test]
    fn a_bus_fault_names_the_command_of_the_access() {
        let mut device = ScriptedDevice::new([ExpectedRegisterAccess::BusFault(
            RecoveryCommand::DeviceStatus,
        )]);
        assert_eq!(
            read_device_status(&mut device)
                .expect_err("`read_device_status` returns the bus fault"),
            AgentError::Access {
                command: RecoveryCommand::DeviceStatus,
                error: BusFault,
            }
        );
        device.assert_done();
    }
}
