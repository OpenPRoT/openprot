// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! `DEVICE_STATUS`, the device state, the protocol error and the recovery
//! reason code.
//!
//! The register on the wire, with the struct field that holds each part.
//! Multi-byte fields are little endian. The `offset_of!` asserts below
//! [`DeviceStatus`] check the byte numbers.
//!
//! ```text
//! DEVICE_STATUS (DeviceStatus)
//!          +-------------------------+
//! byte 0   | device_status           |  DeviceState
//!          +-------------------------+
//! byte 1   | protocol_error          |  ProtocolError, cleared on read
//!          +-------------------------+
//! 2 to 3   | recovery_reason_code    |  RecoveryReasonCode: a RecoveryReason or
//!          |                         |  a vendor code
//!          +-------------------------+
//! 4 to 5   | heartbeat               |  Heartbeat
//!          +-------------------------+
//! byte 6   | vendor_status_len       |  length of the vendor status
//!          +-------------------------+
//! byte 7   | (not in DeviceStatus)   |  vendor status:
//! onward   |                         |  vendor_status_len bytes
//!          +-------------------------+
//! ```

use core::mem::offset_of;

use zerocopy::little_endian::U16;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, TryFromBytes};

use super::{decode_byte, struct_matches_command_table, ProtocolError, RecoveryRegister};
use crate::command::RecoveryCommand;

// ============================================================================
// Field types of DEVICE_STATUS
// ============================================================================

/// The device states of the `DEVICE_STATUS` state field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(u8)]
pub enum DeviceState {
    /// The device has not determined its state yet.
    StatusPending = 0x0,
    /// The device is running its operational firmware.
    DeviceHealthy = 0x1,
    /// The device reports a soft error or another error state.
    DeviceError = 0x2,
    /// The device is in recovery mode and will accept an image.
    RecoveryMode = 0x3,
    /// The device holds an image and waits for the Recovery Agent to activate
    /// it.
    RecoveryPending = 0x4,
    /// The device is running the image it recovered.
    RunningRecoveryImage = 0x5,
    /// The boot halted, and the reason code says why.
    BootFailure = 0xe,
    /// The device reports a fatal error.
    FatalError = 0xf,
}

impl DeviceState {
    /// Whether the device serves the commands of [`Scope::InterfaceActive`]
    /// in this state. Every state but `StatusPending` marks an active
    /// recovery interface.
    ///
    /// [`Scope::InterfaceActive`]: crate::command::Scope::InterfaceActive
    pub const fn interface_active(self) -> bool {
        // The match names every state and has no `_` arm, so a patch that adds
        // a state does not build until the match names the state.
        match self {
            Self::StatusPending => false,
            Self::DeviceHealthy
            | Self::DeviceError
            | Self::RecoveryMode
            | Self::RecoveryPending
            | Self::RunningRecoveryImage
            | Self::BootFailure
            | Self::FatalError => true,
        }
    }
}

/// The recovery reason codes of the `DEVICE_STATUS` reason code field.
///
/// The names spell out the abbreviations of Table 3 (Recovery Reason Codes),
/// which each variant doc gives in parentheses. Vendor codes from
/// [`RecoveryReasonCode::VENDOR_UNIQUE_FIRST`] to `u8::MAX` are legal and
/// `RecoveryReason` does not name them, see
/// [`RecoveryReasonCode::vendor_unique`].
///
/// Every code `RecoveryReason` names fits in the low byte of the reason code
/// field, and the high byte is 0, so `RecoveryReason` is 1 byte and has no
/// byte order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, Immutable, KnownLayout)]
#[repr(u8)]
pub enum RecoveryReason {
    /// No boot failure detected (BFNF).
    NoBootFailureDetected = 0x0,
    /// Generic hardware error (BFGHWE).
    GenericHardwareError = 0x1,
    /// Generic hardware soft error, which may be recoverable (BFGSE).
    GenericHardwareSoftError = 0x2,
    /// A self-test failed (BFSTF).
    SelfTestFailure = 0x3,
    /// Critical data is missing or corrupt (BFCD).
    CorruptedOrMissingCriticalData = 0x4,
    /// The key manifest is missing or corrupt (BFKMMC).
    MissingOrCorruptKeyManifest = 0x5,
    /// The key manifest failed authentication (BFKMAF).
    AuthenticationFailureKeyManifest = 0x6,
    /// The key manifest failed the anti-rollback check (BFKIAR, as Table 3
    /// prints it).
    AntiRollbackFailureKeyManifest = 0x7,
    /// The boot loader image is missing or corrupt (BFFIMC).
    MissingOrCorruptBootLoader = 0x8,
    /// The boot loader image failed authentication (BFFIAF).
    AuthenticationFailureBootLoader = 0x9,
    /// The boot loader image failed the anti-rollback check (BFFIAR).
    AntiRollbackFailureBootLoader = 0xa,
    /// The main firmware image is missing or corrupt (BFMFMC).
    MissingOrCorruptMainFirmware = 0xb,
    /// The main firmware image failed authentication (BFMFAF).
    AuthenticationFailureMainFirmware = 0xc,
    /// The main firmware image failed the anti-rollback check (BFMFAR).
    AntiRollbackFailureMainFirmware = 0xd,
    /// The recovery firmware is missing or corrupt (BFRFMC).
    MissingOrCorruptRecoveryFirmware = 0xe,
    /// The recovery firmware failed authentication (BFRFAF).
    AuthenticationFailureRecoveryFirmware = 0xf,
    /// The recovery firmware failed the anti-rollback check (BFRFAR).
    AntiRollbackFailureRecoveryFirmware = 0x10,
    /// The Recovery Agent commanded forced recovery (FR).
    ForcedRecovery = 0x11,
    /// The device boots with no local image and streams one over the
    /// recovery interface (FSB).
    FlashlessStreamingBoot = 0x12,
}

/// The reason code field of `DEVICE_STATUS`, the recovery reason code.
///
/// [`RecoveryReasonCode::spec`] and [`RecoveryReasonCode::vendor_unique`] build
/// only the codes [`RecoveryReason`] names and vendor codes. A code parsed from
/// a device can hold any value, which [`RecoveryReasonCode::decode`] returns as
/// `Spec`, `VendorUnique` or `Reserved`.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct RecoveryReasonCode(U16);

/// A [`RecoveryReasonCode`] classified as a code [`RecoveryReason`] names, a
/// vendor code or a reserved code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodedReason {
    /// A code [`RecoveryReason`] names.
    Spec(RecoveryReason),
    /// A vendor code, from [`RecoveryReasonCode::VENDOR_UNIQUE_FIRST`] to
    /// `u8::MAX`.
    VendorUnique(u8),
    /// A code Table 3 marks "Reserved" and gives no meaning: a code between
    /// [`RecoveryReason::FlashlessStreamingBoot`] and
    /// [`RecoveryReasonCode::VENDOR_UNIQUE_FIRST`], or a code above `u8::MAX`.
    Reserved(u16),
}

impl RecoveryReasonCode {
    /// The first vendor code of Table 3. The vendor codes run to `u8::MAX`.
    pub const VENDOR_UNIQUE_FIRST: u8 = 0x80;

    /// Code 0, which a state without a reason code reports.
    pub const NO_BOOT_FAILURE_DETECTED: Self = Self::spec(RecoveryReason::NoBootFailureDetected);

    /// Every `RecoveryReason` variant is a code Table 3 defines, so `spec`
    /// returns `Self` where [`RecoveryReasonCode::vendor_unique`] returns an
    /// `Option`.
    pub const fn spec(reason: RecoveryReason) -> Self {
        Self(U16::new(reason as u16))
    }

    /// A vendor code, or `None` if `code` is below
    /// [`Self::VENDOR_UNIQUE_FIRST`].
    pub const fn vendor_unique(code: u8) -> Option<Self> {
        if code < Self::VENDOR_UNIQUE_FIRST {
            return None;
        }
        Some(Self(U16::new(code as u16)))
    }

    /// A device can write any 16-bit value to the reason code field, so
    /// `decode` returns `Reserved` for a code Table 3 marks "Reserved".
    pub fn decode(self) -> DecodedReason {
        let raw = self.0.get();
        let Ok(code) = u8::try_from(raw) else {
            return DecodedReason::Reserved(raw);
        };
        if let Some(reason) = decode_byte::<RecoveryReason>(code) {
            return DecodedReason::Spec(reason);
        }
        if code >= Self::VENDOR_UNIQUE_FIRST {
            return DecodedReason::VendorUnique(code);
        }
        DecodedReason::Reserved(raw)
    }
}

/// The heartbeat field of `DEVICE_STATUS`, a counter.
///
/// Section 9.2 gives the heartbeat a range of 0 to [`Heartbeat::MAX`], and
/// [`Heartbeat::next`] wraps from `Heartbeat::MAX` to 0. A Recovery Agent can
/// still parse a larger value from a device that breaks the range.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct Heartbeat(U16);

impl Heartbeat {
    /// The counter value at init, before the first tick.
    pub const ZERO: Self = Self(U16::ZERO);

    /// Largest value section 9.2 allows.
    pub const MAX: Self = Self(U16::new(4095));

    /// The counter in the byte order of the CPU.
    pub const fn get(self) -> u16 {
        self.0.get()
    }

    /// The value after 1 tick, 0 after [`Self::MAX`].
    pub const fn next(self) -> Self {
        if self.get() >= Self::MAX.get() {
            return Self::ZERO;
        }
        Self(U16::new(self.get() + 1))
    }
}

/// A [`DeviceState`] the device reports, with the reason code for the states
/// that section 9.2 and Table 2 (Recovery Reason Code Population) give a
/// reason code: [`ReportedState::RecoveryMode`],
/// [`ReportedState::RecoveryPending`] and [`ReportedState::BootFailure`].
///
/// The other states hold no reason code, so a caller cannot pair a reason
/// code with `DeviceHealthy`. [`DeviceStatus::set_device_status`] writes
/// [`RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED`] for a state without a
/// reason code, which replaces the code of an earlier state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    missing_docs,
    reason = "`DeviceState` documents each state under the same variant name"
)]
pub enum ReportedState {
    StatusPending,
    DeviceHealthy,
    DeviceError,
    RecoveryMode(RecoveryReasonCode),
    RecoveryPending(RecoveryReasonCode),
    RunningRecoveryImage,
    BootFailure(RecoveryReasonCode),
    FatalError,
}

impl ReportedState {
    /// The [`DeviceState`] that [`DeviceStatus::set_device_status`] writes into
    /// the state field, without the reason code.
    pub const fn device_status(self) -> DeviceState {
        use DeviceState as D;
        match self {
            Self::StatusPending => D::StatusPending,
            Self::DeviceHealthy => D::DeviceHealthy,
            Self::DeviceError => D::DeviceError,
            Self::RecoveryMode(_) => D::RecoveryMode,
            Self::RecoveryPending(_) => D::RecoveryPending,
            Self::RunningRecoveryImage => D::RunningRecoveryImage,
            Self::BootFailure(_) => D::BootFailure,
            Self::FatalError => D::FatalError,
        }
    }

    /// The reason code the state carries: the code that
    /// [`DeviceStatus::reported`] reads from the register and that
    /// [`DeviceStatus::set_device_status`] writes, or
    /// [`RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED`] for a state without a
    /// reason code.
    pub const fn recovery_reason_code(self) -> RecoveryReasonCode {
        match self {
            Self::RecoveryMode(code) | Self::RecoveryPending(code) | Self::BootFailure(code) => {
                code
            }
            Self::StatusPending
            | Self::DeviceHealthy
            | Self::DeviceError
            | Self::RunningRecoveryImage
            | Self::FatalError => RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
        }
    }
}

// The asserts pin the Table 2 states that carry a reason code, and the
// `interface_active` result for StatusPending and DeviceHealthy.
const _: () = {
    let code = RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED;
    assert!(ReportedState::RecoveryMode(code).device_status() as u8 == 0x3);
    assert!(ReportedState::RecoveryPending(code).device_status() as u8 == 0x4);
    assert!(ReportedState::BootFailure(code).device_status() as u8 == 0xe);
    assert!(!DeviceState::StatusPending.interface_active());
    assert!(DeviceState::DeviceHealthy.interface_active());
};

// Section 9.2 gives the heartbeat a range of 0 to 4095.
const _: () = {
    let max = Heartbeat::MAX.get();
    assert!(max == 4095);
    assert!(Heartbeat(U16::new(max - 1)).next().get() == max);
    assert!(Heartbeat(U16::new(max)).next().get() == 0);
    // A value above `Heartbeat::MAX` can only come from a device that breaks
    // the range. `next` returns 0 for such a counter value, so 1 tick brings
    // the counter back into range.
    assert!(Heartbeat(U16::new(max + 1)).next().get() == 0);
};

// Table 3 starts the vendor codes at 0x80.
const _: () = {
    let first = RecoveryReasonCode::VENDOR_UNIQUE_FIRST;
    assert!(first == 0x80);
    assert!(RecoveryReasonCode::vendor_unique(first - 1).is_none());
    assert!(RecoveryReasonCode::vendor_unique(first).is_some());
    assert!(RecoveryReasonCode::vendor_unique(u8::MAX).is_some());
};

// ============================================================================
// DEVICE_STATUS
// ============================================================================

/// The fixed fields of `DEVICE_STATUS`, before the vendor status.
///
/// [`DeviceStatus::take_protocol_error`] reads and clears the protocol error
/// field.
#[repr(C)]
#[derive(Debug, Clone, Copy, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct DeviceStatus {
    device_status: DeviceState,
    protocol_error: ProtocolError,
    recovery_reason_code: RecoveryReasonCode,
    heartbeat: Heartbeat,
    vendor_status_len: u8,
}

/// Field reads that the device and the Recovery Agent both use.
impl DeviceStatus {
    /// Encoded size in bytes. The vendor status follows, with the length the
    /// vendor status length field gives.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// The state, with its reason code for a state that carries one. A
    /// caller classifies the code with [`RecoveryReasonCode::decode`]. For a
    /// state without a reason code, `reported` ignores the reason code field.
    pub fn reported(&self) -> ReportedState {
        use DeviceState as D;
        use ReportedState as R;
        let code = self.recovery_reason_code;
        // The match names every state and has no `_` arm, so a patch that
        // adds a state does not build until ReportedState covers it.
        match self.device_status {
            D::StatusPending => R::StatusPending,
            D::DeviceHealthy => R::DeviceHealthy,
            D::DeviceError => R::DeviceError,
            D::RecoveryMode => R::RecoveryMode(code),
            D::RecoveryPending => R::RecoveryPending(code),
            D::RunningRecoveryImage => R::RunningRecoveryImage,
            D::BootFailure => R::BootFailure(code),
            D::FatalError => R::FatalError,
        }
    }

    /// The heartbeat counter.
    pub fn heartbeat(&self) -> Heartbeat {
        self.heartbeat
    }
}

/// Operations only the device performs.
impl DeviceStatus {
    /// `DEVICE_STATUS` as the device reports it at init, before the first
    /// state change.
    pub const fn status_pending() -> Self {
        Self {
            device_status: DeviceState::StatusPending,
            protocol_error: ProtocolError::NoProtocolError,
            recovery_reason_code: RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
            heartbeat: Heartbeat::ZERO,
            vendor_status_len: 0,
        }
    }

    /// Reports a state and its reason code, see [`ReportedState`].
    pub fn set_device_status(&mut self, reported: ReportedState) {
        self.device_status = reported.device_status();
        self.recovery_reason_code = reported.recovery_reason_code();
    }

    /// Latches a protocol error for the Recovery Agent to read.
    ///
    /// A second error before the Recovery Agent reads overwrites the first,
    /// because the spec defines a single error byte.
    pub fn set_protocol_error(&mut self, error: ProtocolError) {
        self.protocol_error = error;
    }

    /// Reads the protocol error and clears it, the clear-on-read the spec
    /// defines for the protocol error field.
    pub fn take_protocol_error(&mut self) -> ProtocolError {
        core::mem::take(&mut self.protocol_error)
    }

    /// Increments the heartbeat counter, which wraps from [`Heartbeat::MAX`]
    /// to 0.
    pub fn tick_heartbeat(&mut self) {
        self.heartbeat = self.heartbeat.next();
    }
}

/// Field reads only the Recovery Agent uses.
impl DeviceStatus {
    /// The protocol error field of a `DeviceStatus` parsed from a response.
    /// The Device cleared the field when it sent the response, so the value
    /// `protocol_error` returns is the only copy.
    pub fn protocol_error(&self) -> ProtocolError {
        self.protocol_error
    }
}

/// The command table gives `DEVICE_STATUS` a range of lengths, so the default
/// [`RecoveryRegister::parse`] reads bytes 0 to 6 and skips the vendor status.
/// `parse` does not compare the length of the vendor status with byte 6.
impl RecoveryRegister for DeviceStatus {
    const COMMAND: RecoveryCommand = RecoveryCommand::DeviceStatus;
}

const _: () = assert!(struct_matches_command_table::<DeviceStatus>(
    DeviceStatus::COMMAND
));

// The byte numbers of section 9.2 are the truth for the field order.
const _: () = {
    assert!(offset_of!(DeviceStatus, protocol_error) == 1);
    assert!(offset_of!(DeviceStatus, recovery_reason_code) == 2);
    assert!(offset_of!(DeviceStatus, heartbeat) == 4);
    assert!(offset_of!(DeviceStatus, vendor_status_len) == 6);
};

#[cfg(test)]
mod tests {
    use core::mem::size_of;

    use super::*;
    use crate::error::ResponseError;

    /// The last code Table 3 defines, stated again from Table 3 to pin the
    /// number of [`RecoveryReason::FlashlessStreamingBoot`].
    const LAST_TABLE_3_CODE: u16 = 0x12;

    /// The code of [`RecoveryReason::AuthenticationFailureMainFirmware`],
    /// stated again from Table 3 to pin the number.
    const AUTHENTICATION_FAILURE_MAIN_FIRMWARE: u16 = 0x0c;

    /// The value above [`DeviceState::RunningRecoveryImage`], which section
    /// 9.2 marks "Reserved" and gives no meaning.
    const RESERVED_STATE: u8 = DeviceState::RunningRecoveryImage as u8 + 1;

    /// A vendor code other than [`RecoveryReasonCode::VENDOR_UNIQUE_FIRST`] and
    /// `u8::MAX`.
    const VENDOR_UNIQUE_CODE: u8 = 0xa5;

    /// The lowest reason code above `u8::MAX`, which Table 3 marks
    /// "Reserved". `HIGH_BYTE_REASON` sets only the high byte of the reason
    /// code field.
    const HIGH_BYTE_REASON: u16 = u8::MAX as u16 + 1;

    /// A heartbeat count whose 2 bytes differ, so a swapped byte order shows.
    const TICKS: u16 = 0x102;

    fn reason_bytes(status: &DeviceStatus) -> &[u8] {
        &status.as_bytes()[offset_of!(DeviceStatus, recovery_reason_code)..]
            [..size_of::<RecoveryReasonCode>()]
    }

    /// Builds the bytes by hand, so a test of [`DeviceStatus::reported`] does
    /// not depend on [`DeviceStatus::set_device_status`].
    fn status_bytes(state: u8, raw: u16) -> [u8; DeviceStatus::SIZE] {
        let mut bytes = [0u8; DeviceStatus::SIZE];
        bytes[offset_of!(DeviceStatus, device_status)] = state;
        bytes[offset_of!(DeviceStatus, recovery_reason_code)..][..size_of::<RecoveryReasonCode>()]
            .copy_from_slice(&raw.to_le_bytes());
        bytes
    }

    #[test]
    fn reading_the_protocol_error_clears_it() {
        let mut status = DeviceStatus::status_pending();
        status.set_protocol_error(ProtocolError::LengthWriteError);
        assert_eq!(
            status.take_protocol_error(),
            ProtocolError::LengthWriteError
        );
        assert_eq!(status.take_protocol_error(), ProtocolError::NoProtocolError);
        assert_eq!(
            status.as_bytes()[offset_of!(DeviceStatus, protocol_error)],
            ProtocolError::NoProtocolError as u8
        );
    }

    #[test]
    fn protocol_error_returns_the_field_of_a_parsed_response() {
        let mut bytes = [0u8; DeviceStatus::SIZE];
        bytes[offset_of!(DeviceStatus, protocol_error)] = ProtocolError::LengthWriteError as u8;
        let status =
            DeviceStatus::parse(&bytes).expect("the test bytes hold a DEVICE_STATUS response");
        assert_eq!(status.protocol_error(), ProtocolError::LengthWriteError);
    }

    #[test]
    fn a_state_that_carries_no_reason_code_reports_zero() {
        let mut status = DeviceStatus::status_pending();
        let reason = RecoveryReason::AuthenticationFailureMainFirmware;
        let code = RecoveryReasonCode::spec(reason);
        status.set_device_status(ReportedState::BootFailure(code));
        assert_eq!(status.reported(), ReportedState::BootFailure(code));
        assert_eq!(reason as u16, AUTHENTICATION_FAILURE_MAIN_FIRMWARE);
        assert_eq!(
            reason_bytes(&status),
            AUTHENTICATION_FAILURE_MAIN_FIRMWARE.to_le_bytes()
        );

        // DeviceHealthy carries no reason code, so set_device_status writes 0.
        status.set_device_status(ReportedState::DeviceHealthy);
        assert_eq!(
            reason_bytes(&status),
            [0u8; size_of::<RecoveryReasonCode>()]
        );
    }

    #[test]
    fn set_device_status_and_reported_agree_on_every_state() {
        let code = RecoveryReasonCode::vendor_unique(RecoveryReasonCode::VENDOR_UNIQUE_FIRST)
            .expect("`VENDOR_UNIQUE_FIRST` is a vendor code");
        // Section 9.2: each state and the value of its state field.
        let cases = [
            (ReportedState::StatusPending, 0x0),
            (ReportedState::DeviceHealthy, 0x1),
            (ReportedState::DeviceError, 0x2),
            (ReportedState::RecoveryMode(code), 0x3),
            (ReportedState::RecoveryPending(code), 0x4),
            (ReportedState::RunningRecoveryImage, 0x5),
            (ReportedState::BootFailure(code), 0xe),
            (ReportedState::FatalError, 0xf),
        ];
        for (reported, value) in cases {
            let mut status = DeviceStatus::status_pending();
            status.set_device_status(reported);
            assert_eq!(
                status.as_bytes()[offset_of!(DeviceStatus, device_status)],
                value
            );
            assert_eq!(status.reported(), reported);
        }
    }

    #[test]
    fn reported_returns_no_reason_code_for_a_state_that_carries_none() {
        // A reason code that DeviceHealthy does not carry.
        let bytes = status_bytes(
            DeviceState::DeviceHealthy as u8,
            RecoveryReason::MissingOrCorruptKeyManifest as u16,
        );
        let status = DeviceStatus::try_read_from_bytes(&bytes)
            .expect("the test bytes hold a `DEVICE_STATUS` with a defined state");
        assert_eq!(status.reported(), ReportedState::DeviceHealthy);
    }

    #[test]
    fn tick_heartbeat_stores_the_counter_low_byte_first() {
        let mut status = DeviceStatus::status_pending();
        for _ in 0..TICKS {
            status.tick_heartbeat();
        }
        assert_eq!(status.heartbeat().get(), TICKS);
        assert_eq!(
            status.as_bytes()[offset_of!(DeviceStatus, heartbeat)..][..size_of::<Heartbeat>()],
            TICKS.to_le_bytes()
        );
    }

    #[test]
    fn only_the_spec_protocol_errors_parse() {
        // Section 9.2: the values of the protocol error field.
        const PROTOCOL_ERRORS: [u8; 6] = [0x0, 0x1, 0x2, 0x3, 0x4, 0xff];
        for value in 0..=u8::MAX {
            let mut bytes = [0u8; DeviceStatus::SIZE];
            bytes[offset_of!(DeviceStatus, protocol_error)] = value;
            assert_eq!(
                DeviceStatus::try_read_from_bytes(&bytes).is_ok(),
                PROTOCOL_ERRORS.contains(&value),
                "protocol error {value:#x}"
            );
        }
    }

    #[test]
    fn a_reserved_device_state_does_not_parse() {
        let bytes = status_bytes(RESERVED_STATE, 0);
        assert!(DeviceStatus::try_read_from_bytes(&bytes).is_err());
    }

    #[test]
    fn set_device_status_stores_a_vendor_reason_code_low_byte_first() {
        let mut status = DeviceStatus::status_pending();
        let code = RecoveryReasonCode::vendor_unique(VENDOR_UNIQUE_CODE)
            .expect("`VENDOR_UNIQUE_CODE` is a vendor code");
        status.set_device_status(ReportedState::BootFailure(code));
        assert_eq!(
            reason_bytes(&status),
            u16::from(VENDOR_UNIQUE_CODE).to_le_bytes()
        );
        assert_eq!(status.reported(), ReportedState::BootFailure(code));
        assert_eq!(
            code.decode(),
            DecodedReason::VendorUnique(VENDOR_UNIQUE_CODE)
        );
    }

    #[test]
    fn a_reserved_reason_code_parses() {
        let bytes = status_bytes(DeviceState::BootFailure as u8, HIGH_BYTE_REASON);
        let status = DeviceStatus::try_read_from_bytes(&bytes)
            .expect("the test bytes hold a `DEVICE_STATUS` with a defined state");
        assert_eq!(
            status.reported(),
            ReportedState::BootFailure(RecoveryReasonCode(U16::new(HIGH_BYTE_REASON)))
        );
    }

    #[test]
    fn every_table_3_code_decodes_to_the_variant_with_that_number() {
        for raw in 0..=LAST_TABLE_3_CODE {
            let decoded = RecoveryReasonCode(U16::new(raw)).decode();
            assert!(
                matches!(decoded, DecodedReason::Spec(reason) if reason as u16 == raw),
                "{raw:#x} decodes to {decoded:?}"
            );
        }
    }

    #[test]
    fn reason_code_decodes_the_table_3_boundaries() {
        let decode = |raw| RecoveryReasonCode(U16::new(raw)).decode();
        let first_reserved = LAST_TABLE_3_CODE + 1;
        let last_reserved = u16::from(RecoveryReasonCode::VENDOR_UNIQUE_FIRST) - 1;
        assert_eq!(
            decode(LAST_TABLE_3_CODE),
            DecodedReason::Spec(RecoveryReason::FlashlessStreamingBoot)
        );
        assert_eq!(
            decode(first_reserved),
            DecodedReason::Reserved(first_reserved)
        );
        assert_eq!(
            decode(last_reserved),
            DecodedReason::Reserved(last_reserved)
        );
        assert_eq!(
            decode(RecoveryReasonCode::VENDOR_UNIQUE_FIRST.into()),
            DecodedReason::VendorUnique(RecoveryReasonCode::VENDOR_UNIQUE_FIRST)
        );
        assert_eq!(decode(u8::MAX.into()), DecodedReason::VendorUnique(u8::MAX));
        assert_eq!(
            decode(HIGH_BYTE_REASON),
            DecodedReason::Reserved(HIGH_BYTE_REASON)
        );
    }

    #[test]
    fn parse_skips_the_vendor_status() {
        // Byte 0 holds device state 0x3, which section 9.2 defines as
        // recovery mode, ready for an image. Bytes 2 to 3 hold reason code
        // 0x12, which Table 3 defines as flashless or streaming boot. Byte 6,
        // the length of the vendor status, holds 2, so 2 bytes of vendor
        // status follow, which `parse` skips.
        let bytes = [0x03, 0x00, 0x12, 0x00, 0x00, 0x00, 0x02, 0xaa, 0xbb];
        let status =
            DeviceStatus::parse(&bytes).expect("the test bytes hold a `DEVICE_STATUS` response");
        assert_eq!(
            status.reported(),
            ReportedState::RecoveryMode(RecoveryReasonCode::spec(
                RecoveryReason::FlashlessStreamingBoot
            ))
        );
    }

    #[test]
    fn parse_refuses_a_response_without_the_vendor_status_length() {
        // Section 9.2 gives `DEVICE_STATUS` at least 7 bytes, bytes 0 to 6.
        // Byte 6 holds the length of the vendor status. A response of
        // `DeviceStatus::SIZE - 1` bytes ends before byte 6.
        let bytes = [0u8; DeviceStatus::SIZE];
        assert!(DeviceStatus::parse(&bytes).is_ok());
        assert_eq!(
            DeviceStatus::parse(&bytes[..DeviceStatus::SIZE - 1])
                .expect_err("`parse` refuses a response that ends before the vendor status length"),
            ResponseError::LengthMismatch {
                command: RecoveryCommand::DeviceStatus,
                got: DeviceStatus::SIZE - 1,
            }
        );
    }

    #[test]
    fn parse_refuses_a_response_longer_than_the_spec_maximum() {
        // Section 9.2 gives `DEVICE_STATUS` a length of 7 to 255 bytes.
        // `SPEC_MAX_LEN` states 255 again, so the test pins the maximum
        // that `RecoveryCommand::length` returns for `DeviceStatus`.
        const SPEC_MAX_LEN: usize = 255;
        let bytes = [0u8; SPEC_MAX_LEN + 1];
        assert!(DeviceStatus::parse(&bytes[..SPEC_MAX_LEN]).is_ok());
        assert_eq!(
            DeviceStatus::parse(&bytes)
                .expect_err("`parse` refuses a response above the spec maximum length"),
            ResponseError::LengthMismatch {
                command: RecoveryCommand::DeviceStatus,
                got: SPEC_MAX_LEN + 1,
            }
        );
    }

    #[test]
    fn parse_refuses_a_reserved_device_state_before_the_vendor_status() {
        // Byte 0 holds device state 0x6, which section 9.2 marks "Reserved"
        // and gives no meaning. Byte 6, the length of the vendor status,
        // holds 1, so 1 byte of vendor status follows. `DeviceState` has no
        // variant for 0x6, so zerocopy refuses byte 0.
        let bytes = [0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0xaa];
        assert_eq!(
            DeviceStatus::parse(&bytes).expect_err("`parse` refuses the reserved state 0x6"),
            ResponseError::UndefinedValue(RecoveryCommand::DeviceStatus)
        );
    }
}
