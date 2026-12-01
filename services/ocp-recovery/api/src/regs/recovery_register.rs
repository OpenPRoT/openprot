// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The trait [`RecoveryRegister`] that ties a register layout to its
//! command.

use zerocopy::{ConvertError, TryFromBytes, TryReadError};

use super::struct_matches_command_table;
use crate::command::{Length, RecoveryCommand};
use crate::error::ResponseError;

/// A register layout that the Recovery Agent reads, tied to the command that
/// carries the layout.
///
/// A reader generic over `RecoveryRegister` takes the command from
/// [`COMMAND`](Self::COMMAND) and decodes the response with
/// [`parse`](Self::parse), so a caller cannot pair 1 command with the layout
/// of another.
pub trait RecoveryRegister: TryFromBytes + Sized {
    /// The command whose response the layout decodes.
    const COMMAND: RecoveryCommand;

    /// Decodes a response as the Recovery Agent receives it, or returns the
    /// reason the Recovery Agent refuses the response.
    ///
    /// The default `parse` takes the rule from the length that the command
    /// table gives [`COMMAND`](Self::COMMAND). A [`Length::Fixed`] response
    /// holds the layout alone, and a [`Length::Range`] response holds the
    /// layout followed by vendor data, which the default `parse` skips. The
    /// default `parse` returns [`ResponseError::LengthMismatch`] for a length
    /// that the command table refuses, and [`ResponseError::UndefinedValue`]
    /// for a byte that holds a value the field enum does not define. A layout
    /// overrides `parse` where the spec fixes a field value, as the spec fixes
    /// the magic string of `PROT_CAP`.
    fn parse(bytes: &[u8]) -> Result<Self, ResponseError> {
        parse_by_command_length(bytes)
    }
}

/// Decodes a response by the length that the command table gives
/// `T::COMMAND`. The doc of [`RecoveryRegister::parse`] gives the rules of the
/// default `parse`. An override calls `parse_by_command_length` first and then
/// checks the fields the spec fixes.
pub(super) fn parse_by_command_length<T: RecoveryRegister>(
    bytes: &[u8],
) -> Result<T, ResponseError> {
    const { assert!(struct_matches_command_table::<T>(T::COMMAND)) };
    let length_mismatch = ResponseError::LengthMismatch {
        command: T::COMMAND,
        got: bytes.len(),
    };
    match T::COMMAND.length() {
        Length::Fixed(_) => {
            T::try_read_from_bytes(bytes).map_err(|error| refused(length_mismatch, error))
        }
        Length::Range { max, .. } if bytes.len() <= max => T::try_read_from_prefix(bytes)
            .map(|(register, _vendor_data)| register)
            .map_err(|error| refused(length_mismatch, error)),
        // Section 9.2 caps the length of a `Range` command, so the default
        // `parse` refuses a longer response.
        Length::Range { .. } => Err(length_mismatch),
        // The const assert above fails the build of a layout for a `Payload`
        // command, so no `RecoveryRegister` type runs this arm.
        Length::Payload { .. } => Err(length_mismatch),
    }
}

/// The [`ResponseError`] for a response that zerocopy refuses to read as
/// `T`. The size of `T` equals the fixed length or the minimum length that
/// the command table gives `T::COMMAND`, so a size error from zerocopy is
/// `length_mismatch`.
fn refused<T: RecoveryRegister>(
    length_mismatch: ResponseError,
    error: TryReadError<&[u8], T>,
) -> ResponseError {
    match error {
        ConvertError::Alignment(infallible) => match infallible {},
        ConvertError::Size(_) => length_mismatch,
        ConvertError::Validity(_) => ResponseError::UndefinedValue(T::COMMAND),
    }
}
