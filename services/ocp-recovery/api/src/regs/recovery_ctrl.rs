// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoveryCtrl`] and the types of its fields.
//!
//! The register on the wire, with the struct field that holds each part.
//! The `offset_of!` asserts below [`RecoveryCtrl`] check the byte numbers.
//!
//! ```text
//! RECOVERY_CTRL (RecoveryCtrl)
//!          +----------------------+
//! byte 0   | cms                  |  ComponentMemorySpace
//!          +----------------------+
//! byte 1   | image_selection      |  ImageSelection
//!          +----------------------+
//! byte 2   | activation           |  RecoveryImageActivation, the device
//!          |                      |  clears the field after activation
//!          +----------------------+
//! ```

use core::mem::offset_of;

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, TryFromBytes};

use super::{decode_field, sized_write, struct_matches_command_table};
use crate::command::{Access, RecoveryCommand};
use crate::error::WireError;

// ============================================================================
// Field types of RECOVERY_CTRL
// ============================================================================

/// The component memory space (CMS) index, which the CMS field of
/// `RECOVERY_CTRL`, `INDIRECT_CTRL` and `INDIRECT_FIFO_CTRL` holds. `Default`
/// gives the default index the spec names for `RECOVERY_CTRL`.
#[repr(transparent)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
pub struct ComponentMemorySpace(u8);

impl ComponentMemorySpace {
    /// Takes any `u8`, because the spec allows every value of the byte.
    pub const fn new(index: u8) -> Self {
        Self(index)
    }

    /// The index as the CMS byte stores it.
    pub const fn get(self) -> u8 {
        self.0
    }
}

/// How the Recovery Agent points the device at an image, in the
/// `RECOVERY_CTRL` image selection byte.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(u8)]
pub enum ImageSelection {
    /// No operation.
    #[default]
    NoOperation = 0x0,
    /// Use the image in the [`ComponentMemorySpace`] the write selects, which
    /// the Recovery Agent filled through the memory window or the FIFO.
    FromCms = 0x1,
    /// Use the image the device holds.
    FromDevice = 0x2,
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
    DoNotActivate = 0x0,
    /// The Recovery Agent requests that the device activate the selected
    /// image.
    Activate = 0xf,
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
    image_selection: ImageSelection,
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
    pub fn image_selection(&self) -> ImageSelection {
        self.image_selection
    }

    /// Returns [`RecoveryImageActivation::Activate`] after the Recovery Agent
    /// requested an activation, until [`Self::clear_activation`] or a later
    /// write replaces the value.
    pub fn activation(&self) -> RecoveryImageActivation {
        self.activation
    }
}

/// Operations only the device performs.
impl RecoveryCtrl {
    /// Returns a write off the wire as the array
    /// [`Self::apply_agent_write`] takes, or [`WireError::LengthMismatch`].
    pub fn from_wire(bytes: &[u8]) -> Result<&[u8; Self::SIZE], WireError> {
        sized_write(RecoveryCommand::RecoveryCtrl, bytes)
    }

    /// Stores a write from the Recovery Agent.
    ///
    /// The activation byte accepts only the [`RecoveryImageActivation`]
    /// values. If the device cleared only the bits the Recovery Agent writes,
    /// a write of 1 bit of [`RecoveryImageActivation::Activate`] would clear
    /// that bit of a stored `Activate` and turn the stored value into a value
    /// the spec does not define, so `apply_agent_write` refuses the write
    /// instead. A refused write stores no byte.
    pub fn apply_agent_write(&mut self, bytes: &[u8; Self::SIZE]) -> Result<(), WireError> {
        let command = RecoveryCommand::RecoveryCtrl;
        *self = Self {
            cms: ComponentMemorySpace::new(bytes[offset_of!(Self, cms)]),
            image_selection: decode_field(command, bytes, offset_of!(Self, image_selection))?,
            activation: decode_field(command, bytes, offset_of!(Self, activation))?,
        };
        Ok(())
    }

    /// Writes [`RecoveryImageActivation::DoNotActivate`] to the activation
    /// byte after the device activated the image, so the Recovery Agent reads
    /// [`RecoveryImageActivation::DoNotActivate`] until it writes
    /// [`RecoveryImageActivation::Activate`] again.
    pub fn clear_activation(&mut self) {
        self.activation = RecoveryImageActivation::DoNotActivate;
    }
}

/// Operations only the Recovery Agent performs.
impl RecoveryCtrl {
    /// The bytes a Recovery Agent writes to select an image and, with
    /// [`RecoveryImageActivation::Activate`], to request its activation.
    pub fn agent_write(
        cms: ComponentMemorySpace,
        selection: ImageSelection,
        activation: RecoveryImageActivation,
    ) -> [u8; Self::SIZE] {
        zerocopy::transmute!(Self {
            cms,
            image_selection: selection,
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
    assert!(offset_of!(RecoveryCtrl, image_selection) == 1);
    assert!(offset_of!(RecoveryCtrl, activation) == 2);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::{assert_write_refused, ProtocolError};

    /// The lowest bit of [`RecoveryImageActivation::Activate`], which the
    /// spec does not define for the activation byte. See
    /// [`RecoveryCtrl::apply_agent_write`] for why the device refuses the
    /// write.
    const UNDEFINED_ACTIVATION: u8 = RecoveryImageActivation::Activate as u8 & 1;

    /// The value above [`ImageSelection::FromDevice`], which the spec marks
    /// "reserved" for the image selection byte.
    const RESERVED_IMAGE_SELECTION: u8 = ImageSelection::FromDevice as u8 + 1;

    /// An index other than the default, so a test can tell a stored CMS byte
    /// from the default.
    const IMAGE_CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

    /// A second index, different from both the default and [`IMAGE_CMS`].
    const OTHER_CMS: ComponentMemorySpace = ComponentMemorySpace::new(3);

    #[test]
    fn agent_write_puts_each_field_in_its_byte() {
        assert_eq!(
            RecoveryCtrl::agent_write(
                IMAGE_CMS,
                ImageSelection::FromCms,
                RecoveryImageActivation::Activate,
            ),
            [
                IMAGE_CMS.get(),
                ImageSelection::FromCms as u8,
                RecoveryImageActivation::Activate as u8,
            ]
        );
    }

    #[test]
    fn from_wire_accepts_a_full_write_and_refuses_a_short_one() {
        let wire = RecoveryCtrl::agent_write(
            ComponentMemorySpace::default(),
            ImageSelection::FromCms,
            RecoveryImageActivation::DoNotActivate,
        );
        let sized = RecoveryCtrl::from_wire(&wire).unwrap();
        assert_eq!(sized, &wire);

        let short = &wire[..RecoveryCtrl::SIZE - 1];
        let err = RecoveryCtrl::from_wire(short).unwrap_err();
        assert_eq!(ProtocolError::from(err), ProtocolError::LengthWriteError);
    }

    #[test]
    fn an_undefined_activation_value_is_refused_and_stores_no_byte() {
        let mut ctrl = RecoveryCtrl::default();
        ctrl.apply_agent_write(&RecoveryCtrl::agent_write(
            ComponentMemorySpace::default(),
            ImageSelection::FromCms,
            RecoveryImageActivation::DoNotActivate,
        ))
        .unwrap();

        // `IMAGE_CMS` and FromDevice differ from the stored default CMS and
        // FromCms, so a partial store would show.
        let err = assert_write_refused(
            &mut ctrl,
            RecoveryCtrl::apply_agent_write,
            RecoveryCommand::RecoveryCtrl,
            RecoveryCtrl::agent_write(
                IMAGE_CMS,
                ImageSelection::FromDevice,
                RecoveryImageActivation::DoNotActivate,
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
            ImageSelection::FromCms,
            RecoveryImageActivation::Activate,
        ))
        .unwrap();
        assert_eq!(ctrl.activation(), RecoveryImageActivation::Activate);
        assert_eq!(ctrl.cms(), IMAGE_CMS);
        assert_eq!(ctrl.image_selection(), ImageSelection::FromCms);

        ctrl.clear_activation();
        assert_eq!(ctrl.activation(), RecoveryImageActivation::DoNotActivate);
        assert_eq!(
            ctrl.as_bytes()[offset_of!(RecoveryCtrl, activation)],
            RecoveryImageActivation::DoNotActivate as u8
        );
    }

    #[test]
    fn a_later_write_replaces_a_pending_activation_request() {
        let mut ctrl = RecoveryCtrl::default();
        ctrl.apply_agent_write(&RecoveryCtrl::agent_write(
            IMAGE_CMS,
            ImageSelection::FromCms,
            RecoveryImageActivation::Activate,
        ))
        .unwrap();

        // The Recovery Agent writes again before the device activates.
        ctrl.apply_agent_write(&RecoveryCtrl::agent_write(
            OTHER_CMS,
            ImageSelection::FromCms,
            RecoveryImageActivation::DoNotActivate,
        ))
        .unwrap();
        assert_eq!(ctrl.cms(), OTHER_CMS);
        assert_eq!(ctrl.activation(), RecoveryImageActivation::DoNotActivate);
    }

    #[test]
    fn a_reserved_image_selection_is_refused_and_stores_no_byte() {
        let mut ctrl = RecoveryCtrl::default();
        ctrl.apply_agent_write(&RecoveryCtrl::agent_write(
            IMAGE_CMS,
            ImageSelection::FromDevice,
            RecoveryImageActivation::DoNotActivate,
        ))
        .unwrap();

        // `OTHER_CMS` and Activate differ from the stored `IMAGE_CMS` and
        // DoNotActivate, so a partial store would show.
        assert_write_refused(
            &mut ctrl,
            RecoveryCtrl::apply_agent_write,
            RecoveryCommand::RecoveryCtrl,
            RecoveryCtrl::agent_write(
                OTHER_CMS,
                ImageSelection::NoOperation,
                RecoveryImageActivation::Activate,
            ),
            offset_of!(RecoveryCtrl, image_selection),
            RESERVED_IMAGE_SELECTION,
        );
    }
}
