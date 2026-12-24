// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RamStaging`] and [`SliceStaging`], staging memories in RAM that receive
//! the image the Recovery Agent pushes.

use util_io::{ByteReadError, ByteSource};

use crate::staging::{FifoSink, StagingError};

/// A RAM-backed staging memory of `N` bytes.
///
/// `RamStaging` implements [`ByteSource`] over the staged bytes, so a reader
/// of the staged image needs only the `ByteSource` trait.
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

    /// How many bytes the Recovery Agent has pushed since `begin_image`, which
    /// equals the announced size once the image is complete.
    /// [`ByteSource::len`] returns the same count as a `u64`.
    pub fn staged_len(&self) -> usize {
        self.len
    }

    /// Whether `RamStaging` holds no byte of the current image: before the
    /// first payload, and after `begin_image` discards a staged image.
    pub fn staged_is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether the staged bytes amount to the size the Recovery Agent
    /// announced. Returns `false` before `begin_image`. An announced size of 0
    /// is complete with no byte staged.
    pub fn is_complete(&self) -> bool {
        self.announced
            .is_some_and(|announced| announced == self.len as u64)
    }
}

/// Serves the staged bytes to a reader. [`ByteSource::len`] returns the
/// count of staged bytes, so `read_at` serves every range inside `len` and
/// returns [`ByteReadError::OutOfRange`] for a range that ends past the
/// staged bytes. A caller that needs the whole image checks
/// [`RamStaging::is_complete`] before the caller hands `&RamStaging` to a
/// reader, because `len` returns the staged count, which stays below the
/// announced size until the last payload arrives.
///
/// `ByteSource` requires that the length "stays the same for the lifetime of
/// the source". `begin_image` and `append` change the staged byte count and
/// take `&mut self`, so the compiler rejects both calls while a reader holds
/// the staging memory through `&RamStaging`, and the count stays the same for
/// the lifetime of that borrow.
impl<const N: usize> ByteSource for RamStaging<N> {
    fn len(&self) -> u64 {
        self.len as u64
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

/// A staging memory over a region the board hands over.
///
/// The same behavior as [`RamStaging`], for a board that places the staging
/// region itself (a `static`, a linker section) and for a firmware whose stack
/// cannot hold the `[u8; N]` that `RamStaging` keeps by value.
pub struct SliceStaging<'a> {
    region: &'a mut [u8],
    len: usize,
    announced: Option<u64>,
}

impl<'a> SliceStaging<'a> {
    /// A memory over `region`, with no image announced. The region size is the
    /// capacity.
    pub fn new(region: &'a mut [u8]) -> Self {
        Self {
            region,
            len: 0,
            announced: None,
        }
    }

    /// The bytes staged since the last `begin_image`.
    pub fn staged(&self) -> &[u8] {
        self.region.get(..self.len).unwrap_or(&[])
    }

    /// Whether the staged bytes amount to the size the Recovery Agent
    /// announced. Returns `false` before `begin_image`. An announced size of 0
    /// is complete with no byte staged.
    pub fn is_complete(&self) -> bool {
        self.announced
            .is_some_and(|announced| announced == self.len as u64)
    }
}

impl ByteSource for SliceStaging<'_> {
    fn len(&self) -> u64 {
        self.len as u64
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
        let staged = self
            .region
            .get(offset..end)
            .ok_or(ByteReadError::OutOfRange)?;
        buf.copy_from_slice(staged);
        Ok(())
    }
}

impl FifoSink for SliceStaging<'_> {
    fn begin_image(&mut self, size_bytes: u64) -> Result<(), StagingError> {
        if size_bytes > self.region.len() as u64 {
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
        // `begin_image` bounds `announced` by the region length, so `end` fits
        // the region.
        let dst = self
            .region
            .get_mut(self.len..end)
            .ok_or(StagingError::PastAnnouncedSize)?;
        dst.copy_from_slice(bytes);
        self.len = end;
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
        staging
            .begin_image(size)
            .expect("`size` lies within `CAPACITY`");
        staging
            .append(bytes)
            .expect("`bytes` fit the announced `size`");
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
        assert_eq!(staging.begin_image(CAPACITY as u64), Ok(()));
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
        assert_eq!(staging.append(&[4]), Ok(()));
        assert!(staging.is_complete());
    }

    #[test]
    fn an_announced_size_of_0_is_accepted_and_complete_with_no_byte_staged() {
        let mut staging = RamStaging::<CAPACITY>::new();
        assert!(!staging.is_complete());
        assert_eq!(staging.begin_image(0), Ok(()));
        assert!(staging.staged_is_empty());
        assert!(staging.is_complete());
    }

    #[test]
    fn is_complete_returns_false_before_begin_image() {
        let staging = RamStaging::<CAPACITY>::new();
        assert!(!staging.is_complete());
    }

    #[test]
    fn len_returns_0_before_begin_image() {
        let staging = RamStaging::<CAPACITY>::new();
        assert_eq!(ByteSource::len(&staging), 0);
    }

    #[test]
    fn len_of_a_partly_staged_image_returns_the_staged_len_and_read_at_serves_the_whole_len() {
        let staging = staging_with(4, &[1, 2]);
        assert_eq!(ByteSource::len(&staging), 2);

        let mut out = [0u8; 2];
        assert_eq!(staging.read_at(0, &mut out), Ok(()));
        assert_eq!(out, [1, 2]);
    }

    #[test]
    fn read_at_serves_the_staged_bytes_and_returns_out_of_range_past_the_staged_bytes() {
        let staging = staging_with(4, &[1, 2, 3]);

        let mut out = [0u8; 2];
        assert_eq!(staging.read_at(1, &mut out), Ok(()));
        assert_eq!(out, [2, 3]);
        assert_eq!(staging.read_at(2, &mut out), Err(ByteReadError::OutOfRange));
    }

    #[test]
    fn begin_image_discards_the_staged_image_so_len_returns_0_and_read_at_returns_out_of_range() {
        let mut staging = staging_with(2, &[1, 2]);
        assert_eq!(staging.begin_image(2), Ok(()));
        assert!(staging.staged_is_empty());
        assert_eq!(ByteSource::len(&staging), 0);

        let mut out = [0u8; 1];
        assert_eq!(staging.read_at(0, &mut out), Err(ByteReadError::OutOfRange));
    }

    // `SliceStaging` has the behavior of `RamStaging`; these cover the
    // differences in how the memory is held and the checks that matter.

    #[test]
    fn slice_staging_stages_an_image_in_the_region() {
        let mut region = [0u8; CAPACITY];
        let mut staging = SliceStaging::new(&mut region);
        assert!(!staging.is_complete(), "no image announced");

        staging.begin_image(4).expect("within the region");
        staging.append(&[1, 2]).expect("fits");
        assert!(!staging.is_complete());
        staging.append(&[3, 4]).expect("fits");
        assert!(staging.is_complete());
        assert_eq!(staging.staged(), [1, 2, 3, 4]);

        let mut back = [0u8; 4];
        staging.read_at(0, &mut back).expect("inside the image");
        assert_eq!(back, [1, 2, 3, 4]);
        assert_eq!(
            staging.read_at(2, &mut [0u8; 4]),
            Err(ByteReadError::OutOfRange)
        );
    }

    #[test]
    fn slice_staging_refuses_what_the_region_cannot_hold() {
        let mut region = [0u8; CAPACITY];
        let mut staging = SliceStaging::new(&mut region);
        assert_eq!(
            staging.begin_image(ABOVE_CAPACITY),
            Err(StagingError::ImageTooLarge)
        );
        assert_eq!(staging.append(&[1]), Err(StagingError::NoImageAnnounced));

        staging.begin_image(2).expect("within the region");
        assert_eq!(
            staging.append(&[1, 2, 3]),
            Err(StagingError::PastAnnouncedSize)
        );
        assert!(
            staging.staged().is_empty(),
            "a refused payload stages nothing"
        );
    }

    #[test]
    fn slice_staging_begin_image_discards_the_staged_image() {
        let mut region = [0u8; CAPACITY];
        let mut staging = SliceStaging::new(&mut region);
        staging.begin_image(2).expect("within the region");
        staging.append(&[1, 2]).expect("fits");

        staging.begin_image(3).expect("within the region");
        assert!(staging.staged().is_empty());
        assert!(!staging.is_complete());
    }
}
