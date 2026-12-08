// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The interface of the staging memory that receives the image the Recovery
//! Agent pushes. A board implements [`FifoSink`] over the memory the board
//! picks.

/// Why the staging memory refused a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StagingError {
    /// `begin_image` refused an image size above the capacity of the memory.
    ImageTooLarge,
    /// `append` refused a payload that would run past the image size the
    /// Recovery Agent announced in `INDIRECT_FIFO_CTRL`.
    PastAnnouncedSize,
    /// `append` refused bytes that arrived before the Recovery Agent
    /// announced an image size.
    NoImageAnnounced,
    /// `begin_image` could not discard the staged image to start a new image.
    /// `RamStaging::begin_image` sets the staged length to 0 and returns `Ok`
    /// for every size up to `N`, so `RamStaging` never returns this error.
    CannotRestart,
}

impl core::fmt::Display for StagingError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::ImageTooLarge => write!(f, "announced image size above the capacity"),
            Self::PastAnnouncedSize => write!(f, "write past the announced image size"),
            Self::NoImageAnnounced => write!(f, "bytes before an image size was announced"),
            Self::CannotRestart => write!(f, "staged image cannot be discarded"),
        }
    }
}

impl core::error::Error for StagingError {}

/// The sink the payloads of `INDIRECT_FIFO_DATA` drain into.
///
/// The caller starts an image with [`FifoSink::begin_image`] when the
/// Recovery Agent programs `INDIRECT_FIFO_CTRL` with a reset, and calls
/// [`FifoSink::append`] for each data payload.
/// [`RamStaging`](crate::RamStaging) is the RAM-backed `FifoSink`.
pub trait FifoSink {
    /// Starts a fresh image of `size_bytes`, discarding the staged image.
    ///
    /// # Errors
    ///
    /// `begin_image` returns [`StagingError::ImageTooLarge`] for a size that
    /// the memory cannot hold, so the caller refuses the size before the
    /// Recovery Agent pushes a byte. `begin_image` returns
    /// [`StagingError::CannotRestart`] when the memory cannot discard the
    /// staged image. A refused call keeps the staged image.
    fn begin_image(&mut self, size_bytes: u64) -> Result<(), StagingError>;

    /// Stores `bytes` after the bytes already staged, so the staged image
    /// grows in the order of the payloads.
    ///
    /// # Errors
    ///
    /// `append` returns [`StagingError::NoImageAnnounced`] before
    /// `begin_image` announced a size, and [`StagingError::PastAnnouncedSize`]
    /// for a payload that runs past the announced size. A refused payload
    /// stages no byte.
    fn append(&mut self, bytes: &[u8]) -> Result<(), StagingError>;
}
