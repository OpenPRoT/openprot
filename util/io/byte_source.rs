// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Reads at any offset from a byte range of fixed length.

/// A byte range of fixed length that a reader reads at any offset.
///
/// `read_at` takes `&self`, so several readers can hold the same source
/// through shared references. The error type is the fixed
/// [`ByteReadError`], so a caller can hold sources of different types
/// as `&dyn ByteSource` without naming an error type.
/// [`RandomRead`](crate::RandomRead) reads through `&mut self` and
/// lets each implementation choose its error type.
///
/// The implementation decides where the bytes live: flash, a blob in
/// memory, or a slice in a test.
pub trait ByteSource {
    /// Total length in bytes. The length stays the same for the
    /// lifetime of the source, so readers size their buffers from it
    /// and stop reading once they have read `len` bytes.
    fn len(&self) -> u64;

    // Clippy `len_without_is_empty` requires `is_empty` next to a
    // public `len`.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fills `buf` completely from `offset` on, or returns an error:
    /// [`ByteReadError::OutOfRange`] for a range that ends past
    /// [`len`](Self::len), [`ByteReadError::Storage`] for a fault in
    /// the storage behind the source. A reader that gets `Ok` holds
    /// every requested byte, so 1 call per range is enough.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ByteReadError>;
}

/// Why a read failed. The variant tells the reader whether a second
/// read can succeed.
///
/// The error carries no further detail, so an implementation that needs
/// the concrete cause logs it before `read_at` returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteReadError {
    /// The requested range ends past [`ByteSource::len`]. The caller
    /// passed a wrong offset or length, so a second read fails the same
    /// way.
    OutOfRange,
    /// The storage behind the source failed the read. The fault can be
    /// transient, so a second read can succeed.
    Storage,
}

impl core::fmt::Display for ByteReadError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            ByteReadError::OutOfRange => "read out of range",
            ByteReadError::Storage => "storage fault",
        })
    }
}

impl core::error::Error for ByteReadError {}
