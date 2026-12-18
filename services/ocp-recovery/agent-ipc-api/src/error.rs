// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

/// Why a decode refuses the bytes of a frame.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MalformedFrame {
    /// The frame has this many bytes, and the frame type has another fixed
    /// length.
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
