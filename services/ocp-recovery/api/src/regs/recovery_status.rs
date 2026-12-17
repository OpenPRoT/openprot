// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoveryStatus`] and the types of its fields.
//!
//! The register on the wire, with the struct field that holds each part.
//! The `offset_of!` assert below [`RecoveryStatus`] checks the byte numbers.
//!
//! ```text
//! RECOVERY_STATUS (RecoveryStatus)
//!          +------------------------+
//! byte 0   | status                 |  bits 0 to 3: DeviceRecoveryStatus
//!          |                        |  bits 4 to 7: RecoveryImageIndex
//!          +------------------------+
//! byte 1   | vendor_specific_status |  vendor-defined
//!          +------------------------+
//! ```

use core::mem::offset_of;

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, TryFromBytes};

use super::{decode_byte, struct_matches_command_table, RecoveryRegister};
use crate::command::{Access, RecoveryCommand};

// ============================================================================
// Field types of RECOVERY_STATUS
// ============================================================================

/// The recovery states of `RECOVERY_STATUS`, in the lower half of the status
/// byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, Immutable, KnownLayout)]
#[repr(u8)]
pub enum DeviceRecoveryStatus {
    /// The device is not in recovery mode.
    NotInRecoveryMode = 0x0,
    /// The device waits for the Recovery Agent to push the image.
    AwaitingRecoveryImage = 0x1,
    /// The device is booting the image it received.
    BootingRecoveryImage = 0x2,
    /// The image booted.
    RecoverySuccessful = 0x3,
    /// Recovery failed for a reason the other error states do not name.
    RecoveryFailed = 0xc,
    /// The image failed authentication.
    RecoveryImageAuthenticationError = 0xd,
    /// The device could not enter recovery mode, which an administrator may
    /// have disabled.
    ErrorEnteringRecoveryMode = 0xe,
    /// The Recovery Agent named a component address space the device does not
    /// hold.
    InvalidComponentAddressSpace = 0xf,
}

/// State bits of a [`RecoveryStatus`] that the spec does not define, a value
/// between [`DeviceRecoveryStatus::RecoverySuccessful`] and
/// [`DeviceRecoveryStatus::RecoveryFailed`]. Only
/// [`RecoveryStatus::device_recovery_status`] builds an
/// `UndefinedDeviceRecoveryStatus`, from the status byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndefinedDeviceRecoveryStatus(u8);

impl UndefinedDeviceRecoveryStatus {
    /// The state bits, bits 0 to 3 of the status byte.
    pub const fn get(self) -> u8 {
        self.0
    }
}

/// Which image a [`RecoveryStatus`] refers to, bounded to the upper half of
/// the status byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryImageIndex(u8);

impl RecoveryImageIndex {
    /// Largest index the field holds.
    pub const MAX: u8 = u8::MAX >> RecoveryStatus::RECOVERY_IMAGE_INDEX_SHIFT;

    /// Names an image, or `None` if the index does not fit the field.
    pub const fn new(index: u8) -> Option<Self> {
        if index > Self::MAX {
            return None;
        }
        Some(Self(index))
    }

    /// The index as the field stores it.
    pub const fn get(self) -> u8 {
        self.0
    }
}

// `RecoveryImageIndex::new` returns `None` for an index above
// `RecoveryImageIndex::MAX` and accepts `RecoveryImageIndex::MAX`.
const _: () = assert!(RecoveryImageIndex::new(RecoveryImageIndex::MAX + 1).is_none());
const _: () = assert!(matches!(
    RecoveryImageIndex::new(RecoveryImageIndex::MAX),
    Some(index) if index.get() == RecoveryImageIndex::MAX
));

// ============================================================================
// RECOVERY_STATUS
// ============================================================================

/// `RECOVERY_STATUS`, which reports the recovery state and the image it
/// refers to.
///
/// The register is read-only to the Recovery Agent. The status byte holds the
/// index of the image the state refers to above the state, so a failure names
/// the image that failed. The state and the index share the status byte, so
/// the struct stores the raw byte.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct RecoveryStatus {
    status: u8,
    vendor_specific_status: u8,
}

/// Field reads that the device and the Recovery Agent both use.
impl RecoveryStatus {
    /// Encoded size in bytes.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// The status byte holds the state in the bits below
    /// `RECOVERY_IMAGE_INDEX_SHIFT` and the image index in the bits from
    /// `RECOVERY_IMAGE_INDEX_SHIFT` up.
    const RECOVERY_IMAGE_INDEX_SHIFT: u8 = 4;

    const DEVICE_RECOVERY_STATUS_MASK: u8 = (1 << Self::RECOVERY_IMAGE_INDEX_SHIFT) - 1;

    /// The reported state.
    ///
    /// # Errors
    ///
    /// `device_recovery_status` returns [`UndefinedDeviceRecoveryStatus`] when
    /// the state bits hold a value the spec does not define.
    pub fn device_recovery_status(
        &self,
    ) -> Result<DeviceRecoveryStatus, UndefinedDeviceRecoveryStatus> {
        let bits = self.status & Self::DEVICE_RECOVERY_STATUS_MASK;
        decode_byte(bits).ok_or(UndefinedDeviceRecoveryStatus(bits))
    }

    /// Which image the reported state refers to.
    pub fn recovery_image_index(&self) -> RecoveryImageIndex {
        RecoveryImageIndex(self.status >> Self::RECOVERY_IMAGE_INDEX_SHIFT)
    }

    /// The vendor status byte. The vendor defines the values.
    pub fn vendor_specific_status(&self) -> u8 {
        self.vendor_specific_status
    }
}

/// Operations only the device performs.
impl RecoveryStatus {
    /// Reports `device_recovery_status` for the image at index
    /// `recovery_image_index`.
    ///
    /// [`RecoveryImageIndex`] bounds the index to [`RecoveryImageIndex::MAX`],
    /// so no index truncates into the state bits and the call cannot fail. The
    /// vendor status byte keeps its value.
    pub fn set(
        &mut self,
        device_recovery_status: DeviceRecoveryStatus,
        recovery_image_index: RecoveryImageIndex,
    ) {
        self.status = (recovery_image_index.get() << Self::RECOVERY_IMAGE_INDEX_SHIFT)
            | (device_recovery_status as u8);
    }

    /// Reports `vendor_specific_status` in the vendor status byte. The status
    /// byte keeps the state and image index that [`Self::set`] wrote.
    pub fn set_vendor_specific_status(&mut self, vendor_specific_status: u8) {
        self.vendor_specific_status = vendor_specific_status;
    }
}

impl RecoveryRegister for RecoveryStatus {
    const COMMAND: RecoveryCommand = RecoveryCommand::RecoveryStatus;
}

// `RecoveryStatus` has the length the command table gives `RECOVERY_STATUS`,
// and the command table makes the register read-only to the Recovery Agent,
// so `RecoveryStatus` has no `apply_agent_write`.
const _: () = assert!(struct_matches_command_table::<RecoveryStatus>(
    RecoveryStatus::COMMAND
));
const _: () = assert!(matches!(
    RecoveryCommand::RecoveryStatus.access(),
    Access::ReadOnly
));

// The byte numbers of section 9.2 are the truth for the field order.
const _: () = assert!(offset_of!(RecoveryStatus, vendor_specific_status) == 1);

// The spec gives the state the lower half of the status byte and the image
// index the upper half.
const _: () = assert!(RecoveryStatus::RECOVERY_IMAGE_INDEX_SHIFT as u32 == u8::BITS / 2);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ResponseError;

    /// Every bit set, so a `set_vendor_specific_status` that also wrote the
    /// status byte would show.
    const VENDOR_SPECIFIC_STATUS: u8 = u8::MAX;

    #[test]
    fn recovery_status_packs_the_image_index_above_the_state() {
        let mut status = RecoveryStatus::default();
        // `RecoveryImageIndex::MAX` sets every index bit, so a state mask that
        // includes an index bit, or an index that loses one of its bits,
        // would show.
        let image = RecoveryImageIndex::new(RecoveryImageIndex::MAX)
            .expect("`RecoveryImageIndex::MAX` is a valid image index");
        status.set(
            DeviceRecoveryStatus::RecoveryImageAuthenticationError,
            image,
        );
        assert_eq!(
            status.device_recovery_status(),
            Ok(DeviceRecoveryStatus::RecoveryImageAuthenticationError)
        );
        assert_eq!(status.recovery_image_index(), image);
        assert_eq!(
            status.as_bytes()[offset_of!(RecoveryStatus, status)],
            (RecoveryImageIndex::MAX << RecoveryStatus::RECOVERY_IMAGE_INDEX_SHIFT)
                | DeviceRecoveryStatus::RecoveryImageAuthenticationError as u8
        );
    }

    #[test]
    fn an_undefined_state_reads_as_err_with_the_state_bits_and_image_returns_the_index() {
        let image = RecoveryImageIndex::new(RecoveryImageIndex::MAX)
            .expect("`RecoveryImageIndex::MAX` is a valid image index");
        // The spec defines no state between `RecoverySuccessful` and
        // `RecoveryFailed`.
        for state in (DeviceRecoveryStatus::RecoverySuccessful as u8 + 1)
            ..(DeviceRecoveryStatus::RecoveryFailed as u8)
        {
            let status_byte = (image.get() << RecoveryStatus::RECOVERY_IMAGE_INDEX_SHIFT) | state;
            let mut bytes = [0; RecoveryStatus::SIZE];
            bytes[offset_of!(RecoveryStatus, status)] = status_byte;
            let status = RecoveryStatus::read_from_bytes(&bytes)
                .expect("the test array holds `RecoveryStatus::SIZE` bytes");
            assert_eq!(
                status.device_recovery_status(),
                Err(UndefinedDeviceRecoveryStatus(state))
            );
            assert_eq!(status.recovery_image_index(), image);
        }
    }

    #[test]
    fn set_and_set_vendor_specific_status_each_write_only_their_byte() {
        let status_offset = offset_of!(RecoveryStatus, status);
        let vendor_offset = offset_of!(RecoveryStatus, vendor_specific_status);

        let mut status = RecoveryStatus::default();
        let image = RecoveryImageIndex::new(RecoveryImageIndex::MAX)
            .expect("`RecoveryImageIndex::MAX` is a valid image index");
        status.set(DeviceRecoveryStatus::RecoveryFailed, image);
        let status_byte = status.as_bytes()[status_offset];

        status.set_vendor_specific_status(VENDOR_SPECIFIC_STATUS);
        assert_eq!(status.vendor_specific_status(), VENDOR_SPECIFIC_STATUS);
        assert_eq!(status.as_bytes()[vendor_offset], VENDOR_SPECIFIC_STATUS);
        assert_eq!(status.as_bytes()[status_offset], status_byte);

        // A later `set` keeps the vendor status byte.
        status.set(DeviceRecoveryStatus::RecoverySuccessful, image);
        assert_eq!(
            status.device_recovery_status(),
            Ok(DeviceRecoveryStatus::RecoverySuccessful)
        );
        assert_eq!(status.vendor_specific_status(), VENDOR_SPECIFIC_STATUS);
    }

    #[test]
    fn parse_refuses_a_response_shorter_or_longer_than_the_spec_length() {
        // Section 9.2 gives `RECOVERY_STATUS` exactly 2 bytes: the state and
        // image index in byte 0, and the vendor status in byte 1.
        const SPEC_LEN: usize = 2;
        let bytes = [0u8; SPEC_LEN + 1];
        assert!(RecoveryStatus::parse(&bytes[..SPEC_LEN]).is_ok());
        for len in [SPEC_LEN - 1, SPEC_LEN + 1] {
            assert_eq!(
                RecoveryStatus::parse(&bytes[..len])
                    .expect_err("`parse` refuses a length other than `RecoveryStatus::SIZE`"),
                ResponseError::LengthMismatch {
                    command: RecoveryCommand::RecoveryStatus,
                    got: len,
                }
            );
        }
    }
}
