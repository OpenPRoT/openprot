// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoveryStatus`] and the types of its fields.
//!
//! The register on the wire, with the struct field that holds each part.
//! The `offset_of!` assert below [`RecoveryStatus`] checks the byte numbers.
//!
//! ```text
//! RECOVERY_STATUS (RecoveryStatus)
//!          +----------------------+
//! byte 0   | status               |  bits 0 to 3: RecoveryState
//!          |                      |  bits 4 to 7: ImageIndex
//!          +----------------------+
//! byte 1   | vendor_status        |  vendor-defined
//!          +----------------------+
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
pub enum RecoveryState {
    /// The device is not in recovery mode.
    NotInRecovery = 0x0,
    /// The device waits for the Recovery Agent to push the image.
    AwaitingImage = 0x1,
    /// The device is booting the image it received.
    BootingImage = 0x2,
    /// The image booted.
    Successful = 0x3,
    /// Recovery failed for a reason the other error states do not name.
    Failed = 0xc,
    /// The image failed authentication.
    AuthenticationError = 0xd,
    /// The device could not enter recovery mode, which an administrator may
    /// have disabled.
    EnterRecoveryError = 0xe,
    /// The Recovery Agent named a component address space the device does not
    /// hold.
    InvalidComponentAddressSpace = 0xf,
}

/// State bits of a [`RecoveryStatus`] that the spec does not define, a value
/// between [`RecoveryState::Successful`] and [`RecoveryState::Failed`].
/// Only [`RecoveryStatus::state`] builds an `UndefinedRecoveryState`, from
/// the status byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndefinedRecoveryState(u8);

impl UndefinedRecoveryState {
    /// The state bits, bits 0 to 3 of the status byte.
    pub const fn get(self) -> u8 {
        self.0
    }
}

/// Which image a [`RecoveryStatus`] refers to, bounded to the upper half of
/// the status byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageIndex(u8);

impl ImageIndex {
    /// Largest index the field holds.
    pub const MAX: u8 = u8::MAX >> RecoveryStatus::INDEX_SHIFT;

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

// `ImageIndex::new` returns `None` for an index above `ImageIndex::MAX` and
// accepts `ImageIndex::MAX`.
const _: () = assert!(ImageIndex::new(ImageIndex::MAX + 1).is_none());
const _: () = assert!(matches!(
    ImageIndex::new(ImageIndex::MAX),
    Some(index) if index.get() == ImageIndex::MAX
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
    vendor_status: u8,
}

/// Field reads that the device and the Recovery Agent both use.
impl RecoveryStatus {
    /// Encoded size in bytes.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// The status byte holds the state in the bits below `INDEX_SHIFT` and
    /// the image index in the bits from `INDEX_SHIFT` up.
    const INDEX_SHIFT: u8 = 4;

    const STATE_MASK: u8 = (1 << Self::INDEX_SHIFT) - 1;

    /// The reported state.
    ///
    /// # Errors
    ///
    /// `state` returns [`UndefinedRecoveryState`] when the state bits hold a
    /// value the spec does not define.
    pub fn state(&self) -> Result<RecoveryState, UndefinedRecoveryState> {
        let bits = self.status & Self::STATE_MASK;
        decode_byte(bits).ok_or(UndefinedRecoveryState(bits))
    }

    /// Which image the reported state refers to.
    pub fn image(&self) -> ImageIndex {
        ImageIndex(self.status >> Self::INDEX_SHIFT)
    }

    /// The vendor status byte. The vendor defines the values.
    pub fn vendor_status(&self) -> u8 {
        self.vendor_status
    }
}

/// Operations only the device performs.
impl RecoveryStatus {
    /// Reports `state` for the image at index `image`.
    ///
    /// [`ImageIndex`] bounds the index to [`ImageIndex::MAX`], so no
    /// index truncates into the state bits and the call cannot fail. The
    /// vendor status byte keeps its value.
    pub fn set(&mut self, state: RecoveryState, image: ImageIndex) {
        self.status = (image.get() << Self::INDEX_SHIFT) | (state as u8);
    }

    /// Reports `vendor_status` in the vendor status byte. The status byte
    /// keeps the state and image index that [`Self::set`] wrote.
    pub fn set_vendor_status(&mut self, vendor_status: u8) {
        self.vendor_status = vendor_status;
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
const _: () = assert!(offset_of!(RecoveryStatus, vendor_status) == 1);

// The spec gives the state the lower half of the status byte and the image
// index the upper half.
const _: () = assert!(RecoveryStatus::INDEX_SHIFT as u32 == u8::BITS / 2);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ResponseError;

    /// Every bit set, so a `set_vendor_status` that also wrote the status byte
    /// would show.
    const VENDOR_STATUS: u8 = u8::MAX;

    #[test]
    fn recovery_status_packs_the_image_index_above_the_state() {
        let mut status = RecoveryStatus::default();
        // `ImageIndex::MAX` sets every index bit, so a state mask that
        // includes an index bit, or an index that loses one of its bits,
        // would show.
        let image = ImageIndex::new(ImageIndex::MAX).unwrap();
        status.set(RecoveryState::AuthenticationError, image);
        assert_eq!(status.state(), Ok(RecoveryState::AuthenticationError));
        assert_eq!(status.image(), image);
        assert_eq!(
            status.as_bytes()[offset_of!(RecoveryStatus, status)],
            (ImageIndex::MAX << RecoveryStatus::INDEX_SHIFT)
                | RecoveryState::AuthenticationError as u8
        );
    }

    #[test]
    fn an_undefined_state_reads_as_err_with_the_state_bits_and_image_returns_the_index() {
        let image = ImageIndex::new(ImageIndex::MAX).unwrap();
        // The spec defines no state between `Successful` and `Failed`.
        for state in (RecoveryState::Successful as u8 + 1)..(RecoveryState::Failed as u8) {
            let status_byte = (image.get() << RecoveryStatus::INDEX_SHIFT) | state;
            let mut bytes = [0; RecoveryStatus::SIZE];
            bytes[offset_of!(RecoveryStatus, status)] = status_byte;
            let status = RecoveryStatus::read_from_bytes(&bytes).unwrap();
            assert_eq!(status.state(), Err(UndefinedRecoveryState(state)));
            assert_eq!(status.image(), image);
        }
    }

    #[test]
    fn set_and_set_vendor_status_each_write_only_their_byte() {
        let status_offset = offset_of!(RecoveryStatus, status);
        let vendor_offset = offset_of!(RecoveryStatus, vendor_status);

        let mut status = RecoveryStatus::default();
        let image = ImageIndex::new(ImageIndex::MAX).unwrap();
        status.set(RecoveryState::Failed, image);
        let status_byte = status.as_bytes()[status_offset];

        status.set_vendor_status(VENDOR_STATUS);
        assert_eq!(status.vendor_status(), VENDOR_STATUS);
        assert_eq!(status.as_bytes()[vendor_offset], VENDOR_STATUS);
        assert_eq!(status.as_bytes()[status_offset], status_byte);

        // A later `set` keeps the vendor status byte.
        status.set(RecoveryState::Successful, image);
        assert_eq!(status.state(), Ok(RecoveryState::Successful));
        assert_eq!(status.vendor_status(), VENDOR_STATUS);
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
                RecoveryStatus::parse(&bytes[..len]).unwrap_err(),
                ResponseError::LengthMismatch {
                    command: RecoveryCommand::RecoveryStatus,
                    got: len,
                }
            );
        }
    }
}
