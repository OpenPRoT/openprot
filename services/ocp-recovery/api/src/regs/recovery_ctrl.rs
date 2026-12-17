// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoveryCtrl`] and the types of its fields.
//!
//! The register on the wire, with the struct field that holds each part.
//! The `offset_of!` asserts below [`RecoveryCtrl`] check the byte numbers.
//!
//! ```text
//! RECOVERY_CTRL (RecoveryCtrl)
//!          +--------------------------+
//! byte 0   | cms                      |  ComponentMemorySpace
//!          +--------------------------+
//! byte 1   | recovery_image_selection |  RecoveryImageSelection
//!          +--------------------------+
//! byte 2   | activation               |  RecoveryImageActivation, the device
//!          |                          |  clears the field after activation
//!          +--------------------------+
//! ```

use core::mem::offset_of;

use zerocopy::{Immutable, IntoBytes, KnownLayout, TryFromBytes};

use super::{
    decode_field, sized_write, struct_matches_command_table, ComponentMemorySpace, FieldAt,
};
use crate::command::{Access, RecoveryCommand};
use crate::error::WireError;

// ============================================================================
// Field types of RECOVERY_CTRL
// ============================================================================

/// How the Recovery Agent points the device at an image, in the
/// `RECOVERY_CTRL` image selection byte.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(u8)]
pub enum RecoveryImageSelection {
    /// No operation.
    #[default]
    NoOperation = 0x0,
    /// Use the image in the [`ComponentMemorySpace`] the write selects, which
    /// the Recovery Agent filled through the memory window or the FIFO.
    UseRecoveryImageFromCms = 0x1,
    /// Use the image the device holds.
    UseRecoveryImageStoredOnDevice = 0x2,
}

/// The values of the `RECOVERY_CTRL` activation byte.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(u8)]
pub enum RecoveryImageActivation {
    /// Do not activate the recovery image. The device writes this value back
    /// after the activation the Recovery Agent requested.
    #[default]
    DoNotActivateRecoveryImage = 0x0,
    /// The Recovery Agent requests that the device activate the selected
    /// image.
    ActivateRecoveryImage = 0xf,
}

// ============================================================================
// RECOVERY_CTRL
// ============================================================================

/// `RECOVERY_CTRL`, in which the Recovery Agent selects an image and requests
/// its activation.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct RecoveryCtrl {
    cms: ComponentMemorySpace,
    recovery_image_selection: RecoveryImageSelection,
    activation: RecoveryImageActivation,
}

/// Field reads that the device and the Recovery Agent both use.
impl RecoveryCtrl {
    /// Encoded size in bytes.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// The component memory space the Recovery Agent selected.
    pub fn cms(&self) -> ComponentMemorySpace {
        self.cms
    }

    /// Where the Recovery Agent pointed the device for the image.
    pub fn recovery_image_selection(&self) -> RecoveryImageSelection {
        self.recovery_image_selection
    }

    /// Returns [`RecoveryImageActivation::ActivateRecoveryImage`] after the
    /// Recovery Agent requested an activation, until [`Self::clear_activation`]
    /// or a later write replaces the value.
    pub fn activation(&self) -> RecoveryImageActivation {
        self.activation
    }
}

/// Operations only the device performs.
impl RecoveryCtrl {
    /// Returns a write off the wire as the array
    /// [`Self::apply_agent_write`] takes.
    ///
    /// # Errors
    ///
    /// `from_wire` returns [`WireError::LengthMismatch`] for a write of a
    /// length other than [`Self::SIZE`].
    pub fn from_wire(bytes: &[u8]) -> Result<&[u8; Self::SIZE], WireError> {
        sized_write(RecoveryCommand::RecoveryCtrl, bytes)
    }

    /// Stores a write from the Recovery Agent.
    ///
    /// The activation byte accepts only the [`RecoveryImageActivation`]
    /// values. If the device cleared only the bits the Recovery Agent writes,
    /// a write of 1 bit of [`RecoveryImageActivation::ActivateRecoveryImage`]
    /// would clear that bit of a stored `ActivateRecoveryImage` and turn the
    /// stored value into a value the spec does not define, so
    /// `apply_agent_write` refuses the write instead.
    ///
    /// # Errors
    ///
    /// `apply_agent_write` returns [`WireError::UnsupportedParameter`] when
    /// the image selection byte holds a value that [`RecoveryImageSelection`]
    /// does not define, or when the activation byte holds a value that
    /// [`RecoveryImageActivation`] does not define. A refused write stores no
    /// byte.
    pub fn apply_agent_write(&mut self, bytes: &[u8; Self::SIZE]) -> Result<(), WireError> {
        let command = RecoveryCommand::RecoveryCtrl;
        *self = Self {
            cms: FieldAt::<{ offset_of!(Self, cms) }>::read(bytes),
            recovery_image_selection: decode_field(
                command,
                bytes,
                offset_of!(Self, recovery_image_selection),
            )?,
            activation: decode_field(command, bytes, offset_of!(Self, activation))?,
        };
        Ok(())
    }

    /// Writes [`RecoveryImageActivation::DoNotActivateRecoveryImage`] to the
    /// activation byte after the device activated the image, so the Recovery
    /// Agent reads [`RecoveryImageActivation::DoNotActivateRecoveryImage`]
    /// until it writes [`RecoveryImageActivation::ActivateRecoveryImage`]
    /// again.
    pub fn clear_activation(&mut self) {
        self.activation = RecoveryImageActivation::DoNotActivateRecoveryImage;
    }
}

/// Operations only the Recovery Agent performs.
impl RecoveryCtrl {
    /// The bytes a Recovery Agent writes to select an image and, with
    /// [`RecoveryImageActivation::ActivateRecoveryImage`], to request its
    /// activation.
    pub fn agent_write(
        cms: ComponentMemorySpace,
        selection: RecoveryImageSelection,
        activation: RecoveryImageActivation,
    ) -> [u8; Self::SIZE] {
        zerocopy::transmute!(Self {
            cms,
            recovery_image_selection: selection,
            activation,
        })
    }
}

// `RecoveryCtrl` has the length the command table gives `RECOVERY_CTRL`, and
// the command table lets the Recovery Agent write the register.
const _: () = assert!(struct_matches_command_table::<RecoveryCtrl>(
    RecoveryCommand::RecoveryCtrl
));
const _: () = assert!(matches!(
    RecoveryCommand::RecoveryCtrl.access(),
    Access::ReadWrite
));

// The byte numbers of section 9.2 are the truth for the field order.
const _: () = {
    assert!(offset_of!(RecoveryCtrl, recovery_image_selection) == 1);
    assert!(offset_of!(RecoveryCtrl, activation) == 2);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::{
        assert_from_wire_accepts_only_the_exact_length, assert_write_refused, ProtocolError,
        IMAGE_CMS, OTHER_CMS,
    };

    /// The lowest bit of [`RecoveryImageActivation::ActivateRecoveryImage`],
    /// which the spec does not define for the activation byte. See
    /// [`RecoveryCtrl::apply_agent_write`] for why the device refuses the
    /// write.
    const UNDEFINED_ACTIVATION: u8 = RecoveryImageActivation::ActivateRecoveryImage as u8 & 1;

    /// The value above
    /// [`RecoveryImageSelection::UseRecoveryImageStoredOnDevice`], which the
    /// spec marks "reserved" for the image selection byte.
    const RESERVED_RECOVERY_IMAGE_SELECTION: u8 =
        RecoveryImageSelection::UseRecoveryImageStoredOnDevice as u8 + 1;

    #[test]
    fn agent_write_puts_each_field_in_its_byte() {
        assert_eq!(
            RecoveryCtrl::agent_write(
                IMAGE_CMS,
                RecoveryImageSelection::UseRecoveryImageFromCms,
                RecoveryImageActivation::ActivateRecoveryImage,
            ),
            [
                IMAGE_CMS.get(),
                RecoveryImageSelection::UseRecoveryImageFromCms as u8,
                RecoveryImageActivation::ActivateRecoveryImage as u8,
            ]
        );
    }

    #[test]
    fn from_wire_accepts_only_the_exact_length() {
        assert_from_wire_accepts_only_the_exact_length(
            RecoveryCtrl::from_wire,
            RecoveryCommand::RecoveryCtrl,
        );
    }

    #[test]
    fn an_undefined_activation_value_is_refused_and_stores_no_byte() {
        let mut ctrl = RecoveryCtrl::default();
        ctrl.apply_agent_write(&RecoveryCtrl::agent_write(
            ComponentMemorySpace::default(),
            RecoveryImageSelection::UseRecoveryImageFromCms,
            RecoveryImageActivation::DoNotActivateRecoveryImage,
        ))
        .expect("the `RECOVERY_CTRL` write holds values each field enum defines");

        // `IMAGE_CMS` and UseRecoveryImageStoredOnDevice differ from the stored
        // default CMS and UseRecoveryImageFromCms, so a partial store would
        // show.
        let err = assert_write_refused(
            &mut ctrl,
            RecoveryCtrl::apply_agent_write,
            RecoveryCommand::RecoveryCtrl,
            RecoveryCtrl::agent_write(
                IMAGE_CMS,
                RecoveryImageSelection::UseRecoveryImageStoredOnDevice,
                RecoveryImageActivation::DoNotActivateRecoveryImage,
            ),
            offset_of!(RecoveryCtrl, activation),
            UNDEFINED_ACTIVATION,
        );
        assert_eq!(
            ProtocolError::from(err),
            ProtocolError::UnsupportedParameter
        );
    }

    #[test]
    fn the_recovery_agent_requests_an_activation_and_the_device_clears_it() {
        let mut ctrl = RecoveryCtrl::default();
        ctrl.apply_agent_write(&RecoveryCtrl::agent_write(
            IMAGE_CMS,
            RecoveryImageSelection::UseRecoveryImageFromCms,
            RecoveryImageActivation::ActivateRecoveryImage,
        ))
        .expect("the `RECOVERY_CTRL` write holds values each field enum defines");
        assert_eq!(
            ctrl.activation(),
            RecoveryImageActivation::ActivateRecoveryImage
        );
        assert_eq!(ctrl.cms(), IMAGE_CMS);
        assert_eq!(
            ctrl.recovery_image_selection(),
            RecoveryImageSelection::UseRecoveryImageFromCms
        );

        ctrl.clear_activation();
        assert_eq!(
            ctrl.activation(),
            RecoveryImageActivation::DoNotActivateRecoveryImage
        );
        assert_eq!(
            ctrl.as_bytes()[offset_of!(RecoveryCtrl, activation)],
            RecoveryImageActivation::DoNotActivateRecoveryImage as u8
        );
    }

    #[test]
    fn a_later_write_replaces_a_pending_activation_request() {
        let mut ctrl = RecoveryCtrl::default();
        ctrl.apply_agent_write(&RecoveryCtrl::agent_write(
            IMAGE_CMS,
            RecoveryImageSelection::UseRecoveryImageFromCms,
            RecoveryImageActivation::ActivateRecoveryImage,
        ))
        .expect("the `RECOVERY_CTRL` write holds values each field enum defines");

        // The Recovery Agent writes again before the device activates.
        ctrl.apply_agent_write(&RecoveryCtrl::agent_write(
            OTHER_CMS,
            RecoveryImageSelection::UseRecoveryImageFromCms,
            RecoveryImageActivation::DoNotActivateRecoveryImage,
        ))
        .expect("the `RECOVERY_CTRL` write holds values each field enum defines");
        assert_eq!(ctrl.cms(), OTHER_CMS);
        assert_eq!(
            ctrl.activation(),
            RecoveryImageActivation::DoNotActivateRecoveryImage
        );
    }

    #[test]
    fn a_reserved_image_selection_is_refused_and_stores_no_byte() {
        let mut ctrl = RecoveryCtrl::default();
        ctrl.apply_agent_write(&RecoveryCtrl::agent_write(
            IMAGE_CMS,
            RecoveryImageSelection::UseRecoveryImageStoredOnDevice,
            RecoveryImageActivation::DoNotActivateRecoveryImage,
        ))
        .expect("the `RECOVERY_CTRL` write holds values each field enum defines");

        // `OTHER_CMS` and ActivateRecoveryImage differ from the stored
        // `IMAGE_CMS` and DoNotActivateRecoveryImage, so a partial store would
        // show.
        assert_write_refused(
            &mut ctrl,
            RecoveryCtrl::apply_agent_write,
            RecoveryCommand::RecoveryCtrl,
            RecoveryCtrl::agent_write(
                OTHER_CMS,
                RecoveryImageSelection::NoOperation,
                RecoveryImageActivation::ActivateRecoveryImage,
            ),
            offset_of!(RecoveryCtrl, recovery_image_selection),
            RESERVED_RECOVERY_IMAGE_SELECTION,
        );
    }
}
