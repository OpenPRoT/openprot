// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The staging memory that receives the image the Recovery Agent pushes.

use util_io::{ByteReadError, ByteSource};

/// Why the staging memory refused bytes.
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
    /// `RamStaging` never returns this error, because `begin_image` overwrites
    /// the buffer.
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
/// [`FifoSink::append`] for each data payload. The sink on the eRoT is the
/// staging memory that the verify path reads back. [`RamStaging`] is the
/// RAM-backed `FifoSink`.
pub trait FifoSink {
    /// Starts a fresh image of `size_bytes`, discarding anything staged.
    ///
    /// # Errors
    ///
    /// `begin_image` returns [`StagingError::ImageTooLarge`] for a size that
    /// the memory cannot hold, so the caller refuses the size before the
    /// Recovery Agent pushes a byte, and [`StagingError::CannotRestart`]
    /// when the memory cannot discard the staged image. A refused call keeps
    /// the staged image.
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

/// A RAM-backed staging memory of `N` bytes.
///
/// `RamStaging` implements [`ByteSource`] over the staged bytes, so the code
/// that reads the staged image needs no type from this crate.
pub struct RamStaging<const N: usize> {
    buf: [u8; N],
    len: usize,
    announced: Option<u64>,
}

impl<const N: usize> RamStaging<N> {
    /// An empty memory with no image announced.
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
            announced: None,
        }
    }

    /// How many bytes the Recovery Agent has pushed so far, which equals the
    /// announced size once the image is complete. [`ByteSource::len`] returns
    /// the announced size of the whole image instead.
    pub fn staged_len(&self) -> usize {
        self.len
    }

    /// Whether `RamStaging` holds no byte of the current image: before the
    /// first payload, and after `begin_image` discards a staged image.
    /// [`ByteSource::is_empty`] answers for the announced image instead.
    pub fn staged_is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether the staged bytes amount to the size the Recovery Agent
    /// announced. An announced size of 0 is complete with no byte staged.
    pub fn is_complete(&self) -> bool {
        self.announced
            .is_some_and(|announced| announced == self.len as u64)
    }
}

/// Serves the staged image to a reader. [`ByteSource::len`] returns the size
/// the Recovery Agent announced.
///
/// `read_at` returns [`ByteReadError::OutOfRange`] for a range past the bytes
/// staged so far, so a read beyond the pushed part of an incomplete image
/// returns the error and not zeroes from the buffer. A reader that needs the
/// whole image has to check [`RamStaging::is_complete`] first, because the
/// Recovery Agent can request the activation before the Recovery Agent has
/// pushed the last chunk.
impl<const N: usize> ByteSource for RamStaging<N> {
    fn len(&self) -> u64 {
        self.announced.unwrap_or(0)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ByteReadError> {
        let Ok(offset) = usize::try_from(offset) else {
            return Err(ByteReadError::OutOfRange);
        };
        let end = offset
            .checked_add(buf.len())
            .ok_or(ByteReadError::OutOfRange)?;
        if end > self.len {
            return Err(ByteReadError::OutOfRange);
        }
        let staged = self.buf.get(offset..end).ok_or(ByteReadError::OutOfRange)?;
        buf.copy_from_slice(staged);
        Ok(())
    }
}

impl<const N: usize> Default for RamStaging<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> FifoSink for RamStaging<N> {
    fn begin_image(&mut self, size_bytes: u64) -> Result<(), StagingError> {
        if size_bytes > N as u64 {
            return Err(StagingError::ImageTooLarge);
        }
        self.len = 0;
        self.announced = Some(size_bytes);
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> Result<(), StagingError> {
        let announced = self.announced.ok_or(StagingError::NoImageAnnounced)?;
        let end = self
            .len
            .checked_add(bytes.len())
            .ok_or(StagingError::PastAnnouncedSize)?;
        if end as u64 > announced {
            return Err(StagingError::PastAnnouncedSize);
        }
        // `begin_image` bounds `announced` by `N`, so `end` fits the buffer.
        let dst = self
            .buf
            .get_mut(self.len..end)
            .ok_or(StagingError::PastAnnouncedSize)?;
        dst.copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Capacity of the staging memory in the tests.
    const CAPACITY: usize = 16;

    /// The smallest image size `begin_image` refuses.
    const ABOVE_CAPACITY: u64 = CAPACITY as u64 + 1;

    /// A staging memory after `begin_image` announced `size` bytes and
    /// `append` staged `bytes`.
    fn staging_with(size: u64, bytes: &[u8]) -> RamStaging<CAPACITY> {
        let mut staging = RamStaging::new();
        staging.begin_image(size).unwrap();
        staging.append(bytes).unwrap();
        staging
    }

    #[test]
    fn append_before_begin_image_returns_no_image_announced() {
        let mut staging = RamStaging::<CAPACITY>::new();
        assert_eq!(staging.append(&[1, 2]), Err(StagingError::NoImageAnnounced));
    }

    #[test]
    fn begin_image_returns_image_too_large_above_the_capacity_and_accepts_the_capacity() {
        let mut staging = RamStaging::<CAPACITY>::new();
        assert_eq!(
            staging.begin_image(ABOVE_CAPACITY),
            Err(StagingError::ImageTooLarge)
        );
        assert!(staging.begin_image(CAPACITY as u64).is_ok());
    }

    #[test]
    fn a_refused_image_size_keeps_the_staged_image() {
        let mut staging = staging_with(2, &[1, 2]);
        assert_eq!(
            staging.begin_image(ABOVE_CAPACITY),
            Err(StagingError::ImageTooLarge)
        );
        assert_eq!(staging.staged_len(), 2);
        assert!(staging.is_complete());
    }

    #[test]
    fn append_past_the_announced_size_returns_past_announced_size_and_keeps_the_staged_bytes() {
        let mut staging = staging_with(4, &[1, 2, 3]);
        assert_eq!(
            staging.append(&[4, 5]),
            Err(StagingError::PastAnnouncedSize)
        );
        assert_eq!(staging.staged_len(), 3);
        assert!(!staging.is_complete());
        staging.append(&[4]).unwrap();
        assert!(staging.is_complete());
    }

    #[test]
    fn an_announced_size_of_0_is_accepted_and_complete_with_no_byte_staged() {
        let mut staging = RamStaging::<CAPACITY>::new();
        assert!(!staging.is_complete());
        staging.begin_image(0).unwrap();
        assert!(staging.staged_is_empty());
        assert!(staging.is_complete());
    }

    #[test]
    fn read_at_serves_the_staged_bytes_and_refuses_past_the_end() {
        let staging = staging_with(4, &[1, 2, 3, 4]);

        let mut out = [0u8; 2];
        staging.read_at(1, &mut out).unwrap();
        assert_eq!(out, [2, 3]);
        assert_eq!(staging.read_at(3, &mut out), Err(ByteReadError::OutOfRange));
    }

    #[test]
    fn a_new_image_discards_the_staged_one() {
        let mut staging = staging_with(2, &[1, 2]);
        staging.begin_image(2).unwrap();
        assert!(staging.staged_is_empty());
    }
}
