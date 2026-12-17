// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`DeviceReset`] and the types of its fields.
//!
//! The register on the wire, with the struct field that holds each part.
//! The `offset_of!` asserts below [`DeviceReset`] check the byte numbers.
//!
//! ```text
//! DEVICE_RESET (DeviceReset)
//!          +----------------------+
//! byte 0   | reset_control        |  DeviceResetControl, the device clears
//!          |                      |  the field after the reset
//!          +----------------------+
//! byte 1   | forced_recovery      |  ForcedRecovery
//!          +----------------------+
//! byte 2   | interface_control    |  InterfaceControl
//!          +----------------------+
//! ```

use core::mem::offset_of;

use zerocopy::{Immutable, IntoBytes, KnownLayout, TryFromBytes};

use super::{decode_field, sized_write, struct_matches_command_table};
use crate::command::{Access, RecoveryCommand};
use crate::error::WireError;

// ============================================================================
// Field types of DEVICE_RESET
// ============================================================================

/// The reset the Recovery Agent commands in the `DEVICE_RESET` reset control
/// byte.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(u8)]
pub enum DeviceResetControl {
    /// No reset.
    #[default]
    NoReset = 0x0,
    /// Reset the device, which disrupts the bus.
    ResetDevice = 0x1,
    /// Reset the management subsystem without disrupting the bus.
    ResetManagement = 0x2,
}

/// The mode the Recovery Agent selects in the `DEVICE_RESET` forced recovery
/// byte, which the device enters at the next platform reset.
// The OCP Recovery spec names the value 0x0 "No forced recovery", so the
// variant name contains the enum name.
#[allow(clippy::enum_variant_names)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(u8)]
pub enum ForcedRecovery {
    /// No forced recovery: the device boots normally.
    #[default]
    NoForcedRecovery = 0x0,
    /// Boot with no local image and stream one over the recovery interface.
    EnterFlashlessBootMode = 0xe,
    /// Enter recovery mode.
    EnterRecoveryMode = 0xf,
}

/// The values of the `DEVICE_RESET` interface control byte.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(u8)]
pub enum InterfaceControl {
    /// Interface mastering is off, the state at power-on.
    #[default]
    DisableInterfaceMastering = 0x0,
    /// The Recovery Agent enables interface mastering.
    EnableInterfaceMastering = 0x1,
}

// ============================================================================
// DEVICE_RESET
// ============================================================================

/// `DEVICE_RESET`, the reset and forced-recovery control.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct DeviceReset {
    reset_control: DeviceResetControl,
    forced_recovery: ForcedRecovery,
    interface_control: InterfaceControl,
}

/// Field reads that the device and the Recovery Agent both use.
impl DeviceReset {
    /// Encoded size in bytes.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// The reset the Recovery Agent commanded.
    pub fn reset_control(&self) -> DeviceResetControl {
        self.reset_control
    }

    /// The mode the Recovery Agent selected for the next platform reset.
    pub fn forced_recovery(&self) -> ForcedRecovery {
        self.forced_recovery
    }

    /// Whether the Recovery Agent enabled interface mastering.
    pub fn interface_control(&self) -> InterfaceControl {
        self.interface_control
    }
}

/// Operations only the device performs.
impl DeviceReset {
    /// Returns a write off the wire as the array
    /// [`Self::apply_agent_write`] takes.
    ///
    /// # Errors
    ///
    /// `from_wire` returns [`WireError::LengthMismatch`] for a write of a
    /// length other than [`Self::SIZE`].
    pub fn from_wire(bytes: &[u8]) -> Result<&[u8; Self::SIZE], WireError> {
        sized_write(RecoveryCommand::DeviceReset, bytes)
    }

    /// Stores a write from the Recovery Agent.
    ///
    /// # Errors
    ///
    /// `apply_agent_write` returns [`WireError::UnsupportedParameter`] when a
    /// byte holds a value that the field enum does not define:
    ///
    /// - [`DeviceResetControl`]: the reset control byte.
    /// - [`ForcedRecovery`]: the forced-recovery byte.
    /// - [`InterfaceControl`]: the interface control byte.
    ///
    /// A refused write stores no byte: `apply_agent_write` decodes every byte
    /// before it stores any.
    pub fn apply_agent_write(&mut self, bytes: &[u8; Self::SIZE]) -> Result<(), WireError> {
        let command = RecoveryCommand::DeviceReset;
        *self = Self {
            reset_control: decode_field(command, bytes, offset_of!(Self, reset_control))?,
            forced_recovery: decode_field(command, bytes, offset_of!(Self, forced_recovery))?,
            interface_control: decode_field(command, bytes, offset_of!(Self, interface_control))?,
        };
        Ok(())
    }

    /// Writes [`DeviceResetControl::NoReset`] to the reset control byte after
    /// the device performed the reset the Recovery Agent requested. The
    /// forced-recovery and interface bytes keep their values: the spec has
    /// the device clear only the reset control.
    pub fn clear_reset_control(&mut self) {
        self.reset_control = DeviceResetControl::NoReset;
    }
}

/// Operations only the Recovery Agent performs.
impl DeviceReset {
    /// The bytes a Recovery Agent writes to request a reset, a forced
    /// recovery mode and the interface mastering state.
    pub fn agent_write(
        reset: DeviceResetControl,
        forced: ForcedRecovery,
        interface: InterfaceControl,
    ) -> [u8; Self::SIZE] {
        zerocopy::transmute!(Self {
            reset_control: reset,
            forced_recovery: forced,
            interface_control: interface,
        })
    }
}

// `DeviceReset` has the length the command table gives `DEVICE_RESET`, and
// the command table lets the Recovery Agent write the register.
const _: () = assert!(struct_matches_command_table::<DeviceReset>(
    RecoveryCommand::DeviceReset
));
const _: () = assert!(matches!(
    RecoveryCommand::DeviceReset.access(),
    Access::ReadWrite
));

// The byte numbers of section 9.2 are the truth for the field order.
const _: () = {
    assert!(offset_of!(DeviceReset, forced_recovery) == 1);
    assert!(offset_of!(DeviceReset, interface_control) == 2);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::{assert_from_wire_accepts_only_the_exact_length, assert_write_refused};

    /// The value above [`ForcedRecovery::NoForcedRecovery`], which the spec
    /// marks "Reserved" for the forced recovery byte.
    const RESERVED_FORCED_RECOVERY: u8 = ForcedRecovery::NoForcedRecovery as u8 + 1;

    /// The value above [`InterfaceControl::EnableInterfaceMastering`], which
    /// the spec does not define for the interface control byte.
    const UNDEFINED_INTERFACE_CONTROL: u8 = InterfaceControl::EnableInterfaceMastering as u8 + 1;

    #[test]
    fn from_wire_accepts_only_the_exact_length() {
        assert_from_wire_accepts_only_the_exact_length(
            DeviceReset::from_wire,
            RecoveryCommand::DeviceReset,
        );
    }

    #[test]
    fn agent_write_puts_each_field_in_its_byte() {
        // A management reset with forced recovery mode at the next platform
        // reset.
        assert_eq!(
            DeviceReset::agent_write(
                DeviceResetControl::ResetManagement,
                ForcedRecovery::EnterRecoveryMode,
                InterfaceControl::DisableInterfaceMastering,
            ),
            [
                DeviceResetControl::ResetManagement as u8,
                ForcedRecovery::EnterRecoveryMode as u8,
                InterfaceControl::DisableInterfaceMastering as u8,
            ]
        );
    }

    #[test]
    fn device_reset_clears_only_the_reset_control_byte() {
        let mut reset = DeviceReset::default();
        reset
            .apply_agent_write(&DeviceReset::agent_write(
                DeviceResetControl::ResetManagement,
                ForcedRecovery::EnterRecoveryMode,
                InterfaceControl::EnableInterfaceMastering,
            ))
            .expect("the `DEVICE_RESET` write holds values each field enum defines");
        assert_eq!(reset.reset_control(), DeviceResetControl::ResetManagement);
        assert_eq!(reset.forced_recovery(), ForcedRecovery::EnterRecoveryMode);
        assert_eq!(
            reset.interface_control(),
            InterfaceControl::EnableInterfaceMastering
        );

        reset.clear_reset_control();
        assert_eq!(reset.reset_control(), DeviceResetControl::NoReset);
        assert_eq!(reset.forced_recovery(), ForcedRecovery::EnterRecoveryMode);
        assert_eq!(
            reset.interface_control(),
            InterfaceControl::EnableInterfaceMastering
        );
    }

    #[test]
    fn a_later_write_replaces_a_pending_reset_request() {
        let mut reset = DeviceReset::default();
        reset
            .apply_agent_write(&DeviceReset::agent_write(
                DeviceResetControl::ResetDevice,
                ForcedRecovery::NoForcedRecovery,
                InterfaceControl::DisableInterfaceMastering,
            ))
            .expect("the `DEVICE_RESET` write holds values each field enum defines");

        // The Recovery Agent writes again before the device resets.
        reset
            .apply_agent_write(&DeviceReset::agent_write(
                DeviceResetControl::NoReset,
                ForcedRecovery::EnterRecoveryMode,
                InterfaceControl::DisableInterfaceMastering,
            ))
            .expect("the `DEVICE_RESET` write holds values each field enum defines");
        assert_eq!(reset.reset_control(), DeviceResetControl::NoReset);
        assert_eq!(reset.forced_recovery(), ForcedRecovery::EnterRecoveryMode);
    }

    #[test]
    fn a_reserved_forced_recovery_value_is_refused_and_stores_no_byte() {
        // The reset control and interface control bytes differ from the
        // stored default values, so a partial store would show.
        assert_write_refused(
            &mut DeviceReset::default(),
            DeviceReset::apply_agent_write,
            RecoveryCommand::DeviceReset,
            DeviceReset::agent_write(
                DeviceResetControl::ResetDevice,
                ForcedRecovery::NoForcedRecovery,
                InterfaceControl::EnableInterfaceMastering,
            ),
            offset_of!(DeviceReset, forced_recovery),
            RESERVED_FORCED_RECOVERY,
        );
    }

    #[test]
    fn an_undefined_interface_control_value_is_refused_and_stores_no_byte() {
        // The reset control and forced recovery bytes differ from the stored
        // default values, so a partial store would show.
        assert_write_refused(
            &mut DeviceReset::default(),
            DeviceReset::apply_agent_write,
            RecoveryCommand::DeviceReset,
            DeviceReset::agent_write(
                DeviceResetControl::ResetDevice,
                ForcedRecovery::EnterRecoveryMode,
                InterfaceControl::DisableInterfaceMastering,
            ),
            offset_of!(DeviceReset, interface_control),
            UNDEFINED_INTERFACE_CONTROL,
        );
    }
}
