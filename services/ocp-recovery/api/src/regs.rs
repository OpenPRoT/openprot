// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The register layouts the device serves to the Recovery Agent.
//!
//! Each register struct matches the byte layout of 1 command, so zerocopy
//! converts between the struct and the bytes of the command. A 1-byte field
//! whose values the spec lists holds its enum, so the field holds only the
//! listed values.
//!
//! The spec marks the activation field of `RECOVERY_CTRL`, the reset control
//! field of `DEVICE_RESET` and the reset field of `INDIRECT_FIFO_CTRL`
//! "Write 1, Device Clears". The Recovery Agent writes the command value and
//! the device zeroes the field once it has acted, so each of these registers
//! has an `apply_agent_write` that takes the write and a `clear_*` the device
//! calls afterwards.

mod device_reset;
mod device_status;
mod fifo;
mod hw_status;
mod prot_cap;
mod recovery_ctrl;
mod recovery_register;
mod recovery_status;

pub use device_reset::*;
pub use device_status::*;
pub use fifo::*;
pub use hw_status::*;
pub use prot_cap::*;
pub use recovery_ctrl::*;
pub use recovery_register::*;
pub use recovery_status::*;

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, TryFromBytes};

use crate::command::{Length, RecoveryCommand};
use crate::error::WireError;

// ============================================================================
// Field types that the register files share
// ============================================================================

bitflags::bitflags! {
    /// The bits of the `PROT_CAP` capabilities field.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Capabilities: u16 {
        /// The device serves `DEVICE_ID`.
        const IDENTIFICATION = 1 << 0;
        /// The device enters recovery when the Recovery Agent commands forced
        /// recovery in `DEVICE_RESET`.
        const FORCED_RECOVERY = 1 << 1;
        /// The Recovery Agent may request a management reset in `DEVICE_RESET`.
        const MGMT_RESET = 1 << 2;
        /// The Recovery Agent may request a device reset in `DEVICE_RESET`.
        const DEVICE_RESET = 1 << 3;
        /// The device serves `DEVICE_STATUS`.
        const DEVICE_STATUS = 1 << 4;
        /// The device serves `INDIRECT_CTRL`, `INDIRECT_STATUS` and
        /// `INDIRECT_DATA`.
        const RECOVERY_MEMORY_ACCESS = 1 << 5;
        /// The device can use a recovery image it stores (C-image).
        const LOCAL_C_IMAGE_SUPPORT = 1 << 6;
        /// The Recovery Agent may push a recovery image to the device.
        const PUSH_C_IMAGE_SUPPORT = 1 << 7;
        /// The device disables bus mastering at power-on, so device firmware
        /// cannot block the recovery interface (section 8.3.3).
        const INTERFACE_ISOLATION = 1 << 8;
        /// The device serves `HW_STATUS`.
        const HARDWARE_STATUS = 1 << 9;
        /// The device serves the vendor command.
        const VENDOR_COMMAND = 1 << 10;
        /// The Recovery Agent may select flashless boot mode in `DEVICE_RESET`.
        const FLASHLESS_BOOT = 1 << 11;
        /// The device serves `INDIRECT_FIFO_CTRL`, `INDIRECT_FIFO_STATUS` and
        /// `INDIRECT_FIFO_DATA`.
        const FIFO_CMS_SUPPORT = 1 << 12;
    }
}

/// The protocol error codes of the `DEVICE_STATUS` protocol error field.
///
/// The device latches the code and clears it when the Recovery Agent reads
/// `DEVICE_STATUS`.
// The spec names the values 0x0 "No Protocol Error" and 0xFF
// "General Protocol Error", so the variant names end with the enum name.
#[allow(clippy::enum_variant_names)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(u8)]
pub enum ProtocolError {
    /// No protocol error.
    #[default]
    NoProtocolError = 0x0,
    /// The command is not supported, or the Recovery Agent wrote a read-only
    /// command.
    UnsupportedCommand = 0x1,
    /// A field held a reserved or undefined value.
    UnsupportedParameter = 0x2,
    /// The write carried the wrong number of bytes.
    LengthWriteError = 0x3,
    /// The PEC of the transaction did not match.
    CrcError = 0x4,
    /// Catch-all for errors the other codes do not classify.
    GeneralProtocolError = 0xff,
}

/// The component memory space (CMS) index, which the CMS field of
/// `RECOVERY_CTRL`, `INDIRECT_CTRL` and `INDIRECT_FIFO_CTRL` holds. The spec
/// gives the CMS field the range 0 to 255, so every byte value is an index.
/// `Default` gives the default index the spec names for `RECOVERY_CTRL`.
#[repr(transparent)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
pub struct ComponentMemorySpace(u8);

impl ComponentMemorySpace {
    /// The index that the CMS byte `byte` holds.
    pub const fn new(byte: u8) -> Self {
        Self(byte)
    }

    /// The CMS byte that holds the index.
    pub const fn get(self) -> u8 {
        self.0
    }
}

// ============================================================================
// Helpers for the register files
// ============================================================================

/// Whether the size of `T` equals the length the command table gives
/// `command`: the whole length of a fixed command, or the minimum length of
/// a [`Length::Range`] command, the fixed bytes before the vendor data. A
/// [`Length::Payload`] command has no fixed part, so no struct matches. The
/// command table is the truth, and a const assert in each register file
/// checks the struct against the table with `struct_matches_command_table`.
const fn struct_matches_command_table<T>(command: RecoveryCommand) -> bool {
    match command.length() {
        Length::Fixed(len) | Length::Range { min: len, .. } => len == core::mem::size_of::<T>(),
        Length::Payload { .. } => false,
    }
}

// The asserts pin both answers of `struct_matches_command_table`. The
// asserts that expect `true` state the spec lengths of `PROT_CAP` and of the
// fixed fields of `DEVICE_STATUS` again, so a wrong command table fails the
// build. The asserts that expect `false` use a length 1 byte off.
const _: () = {
    use RecoveryCommand::{DeviceStatus, ProtCap, Vendor};
    assert!(struct_matches_command_table::<[u8; 15]>(ProtCap));
    assert!(!struct_matches_command_table::<[u8; 14]>(ProtCap));
    assert!(struct_matches_command_table::<[u8; 7]>(DeviceStatus));
    assert!(!struct_matches_command_table::<[u8; 8]>(DeviceStatus));
    // A `Length::Payload` command matches no struct, not even 1 byte.
    assert!(!struct_matches_command_table::<[u8; 1]>(Vendor));
};

/// Decodes a byte into a field enum, or `None` if the spec does not define
/// the value.
fn decode_byte<T: TryFromBytes + KnownLayout + Immutable>(value: u8) -> Option<T> {
    const { assert!(core::mem::size_of::<T>() == core::mem::size_of::<u8>()) };
    T::try_read_from_bytes(&[value]).ok()
}

/// Decodes byte `offset` of a write from the Recovery Agent into the field
/// enum at that offset, or reports the offset and the value the spec does
/// not define for the field.
///
/// Every caller passes `offset_of!` of a field of the struct whose bytes
/// `write` holds, so the index stays inside `write`.
fn decode_field<T: TryFromBytes + KnownLayout + Immutable>(
    command: RecoveryCommand,
    write: &[u8],
    offset: usize,
) -> Result<T, WireError> {
    let value = write[offset];
    decode_byte(value).ok_or(WireError::UnsupportedParameter {
        command,
        offset,
        value,
    })
}

/// The field at byte `OFFSET` of a write from the Recovery Agent, for a
/// field type that takes every byte value. `OFFSET` is a parameter of the
/// type and not of [`FieldAt::read`], so a caller names only the offset and
/// the compiler infers the field type and the length of the write.
struct FieldAt<const OFFSET: usize>;

impl<const OFFSET: usize> FieldAt<OFFSET> {
    /// Reads the field from `write`. The build fails if the field ends after
    /// the last byte of `write`, so `read` returns the field without a
    /// `Result`.
    fn read<T: FromBytes + IntoBytes, const N: usize>(write: &[u8; N]) -> T {
        const { assert!(OFFSET + size_of::<T>() <= N) };
        // The zerocopy reads return a `Result` and the crate denies
        // `unwrap`, so `read` copies the bytes into a zeroed field.
        let mut field = T::new_zeroed();
        field
            .as_mut_bytes()
            .copy_from_slice(&write[OFFSET..OFFSET + size_of::<T>()]);
        field
    }
}

/// Returns a write off the wire as the array a fixed-length register takes,
/// or [`WireError::LengthMismatch`] for another length.
fn sized_write<const N: usize>(
    command: RecoveryCommand,
    bytes: &[u8],
) -> Result<&[u8; N], WireError> {
    bytes.try_into().map_err(|_| WireError::LengthMismatch {
        command,
        got: bytes.len(),
    })
}

// ============================================================================
// Test helpers for the register files
// ============================================================================

/// A CMS index other than the default, so a test can tell a stored CMS byte
/// from the default. The value is no valid image selection, activation or
/// FIFO reset byte, so a CMS byte written at the offset of one of those
/// fields makes `decode_field` refuse the write.
#[cfg(test)]
const IMAGE_CMS: ComponentMemorySpace = ComponentMemorySpace::new(0x5a);

/// A second CMS index, different from both the default and [`IMAGE_CMS`].
#[cfg(test)]
const OTHER_CMS: ComponentMemorySpace = ComponentMemorySpace::new(0x11);

/// Checks that `from_wire` returns `Ok` with the same `N` bytes for a write
/// of exactly `N` bytes, and refuses a write 1 byte short and 1 byte long with
/// [`WireError::LengthMismatch`] for `command`.
#[cfg(test)]
#[track_caller]
fn assert_from_wire_accepts_only_the_exact_length<const N: usize>(
    from_wire: fn(&[u8]) -> Result<&[u8; N], WireError>,
    command: RecoveryCommand,
) {
    // Each byte holds its offset, so the `Ok` check fails when `from_wire`
    // returns `N` bytes that start at another offset.
    let write: [u8; N] = core::array::from_fn(|offset| offset as u8);
    let twice = [write; 2];
    let wire = twice.as_flattened();
    assert_eq!(from_wire(&wire[..N]), Ok(&write));
    for len in [N - 1, N + 1] {
        assert_eq!(
            from_wire(&wire[..len]),
            Err(WireError::LengthMismatch { command, got: len })
        );
    }
}

/// Replaces byte `offset` of the valid `write` with `value` and applies the
/// result to `register` with `apply`. Checks that `apply` returns
/// [`WireError::UnsupportedParameter`] for `command`, `offset` and `value`,
/// and that `register` holds the same bytes afterwards. Returns the error for
/// further checks.
#[cfg(test)]
#[track_caller]
fn assert_write_refused<R: IntoBytes + Immutable + Copy, const N: usize>(
    register: &mut R,
    apply: fn(&mut R, &[u8; N]) -> Result<(), WireError>,
    command: RecoveryCommand,
    mut write: [u8; N],
    offset: usize,
    value: u8,
) -> WireError {
    write[offset] = value;
    let before = *register;
    let err = apply(register, &write).expect_err("`apply` refuses `value` at `offset`");
    assert_eq!(
        err,
        WireError::UnsupportedParameter {
            command,
            offset,
            value,
        }
    );
    assert_eq!(register.as_bytes(), before.as_bytes());
    err
}

#[cfg(test)]
mod tests {
    use zerocopy::little_endian::U32;

    use super::*;

    #[test]
    fn field_at_reads_the_field_at_the_offset() {
        // A `U32` that starts after the first byte and ends before the last.
        const OFFSET: usize = 1;
        // Each byte holds its offset, so a read from another offset or in
        // another byte order returns another value.
        let write: [u8; OFFSET + size_of::<U32>() + 1] =
            core::array::from_fn(|offset| offset as u8);
        let field: U32 = FieldAt::<OFFSET>::read(&write);
        assert_eq!(field, U32::from_bytes([1, 2, 3, 4]));
    }

    #[test]
    fn image_cms_is_no_valid_byte_of_the_enum_fields() {
        assert!(decode_byte::<RecoveryImageSelection>(IMAGE_CMS.get()).is_none());
        assert!(decode_byte::<RecoveryImageActivation>(IMAGE_CMS.get()).is_none());
        assert!(decode_byte::<FifoReset>(IMAGE_CMS.get()).is_none());
    }
}
