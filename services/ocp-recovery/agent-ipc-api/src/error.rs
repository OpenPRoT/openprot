// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use zerocopy::{ConvertError, TryFromBytes, TryReadError};

/// Why a decode refuses the bytes of a frame.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MalformedFrame {
    /// The frame has this many bytes, and the frame type defines no layout of
    /// that length.
    Length(usize),
    /// A field carries a value that the frame type does not define.
    UndefinedValue,
}

impl core::fmt::Display for MalformedFrame {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Length(received) => write!(f, "frame of {received} bytes has the wrong length"),
            Self::UndefinedValue => f.write_str("frame field carries an undefined value"),
        }
    }
}

impl core::error::Error for MalformedFrame {}

/// A size error reports the length of the bytes that zerocopy refused to read
/// as `T`, so a decode that reads the whole frame as `T` reports the length of
/// the frame.
impl<T: TryFromBytes> From<TryReadError<&[u8], T>> for MalformedFrame {
    fn from(error: TryReadError<&[u8], T>) -> Self {
        match error {
            ConvertError::Alignment(infallible) => match infallible {},
            ConvertError::Size(size) => Self::Length(size.into_src().len()),
            ConvertError::Validity(_) => Self::UndefinedValue,
        }
    }
}
