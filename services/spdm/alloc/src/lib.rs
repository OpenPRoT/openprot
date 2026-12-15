// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Fixed-size buffers for the allocator of an SPDM platform (`SpdmPalAlloc`).
//!
//! The SPDM stack takes its buffers from the platform. These types give a
//! platform those buffers without a heap:
//!
//! - [`Pool`]: `SLOTS` scratch buffers of `SIZE` bytes each, for
//!   `ApiAlloc::alloc` and `SpdmPalAlloc::alloc_bytes`. A [`SlotBuf`] borrows
//!   one slot and returns it to the pool when dropped.
//! - [`LargeBuf`]: a response buffer that holds its `SIZE` bytes inline, for
//!   `SpdmPalAlloc::alloc_large_buf`.
//! - [`Inline`]: a value held inline, for `SpdmPalAlloc::alloc_persistent`.
//! - [`Never`]: an allocation that cannot be made, for an entry point that
//!   the platform does not support.
//!
//! A pool is not `Sync`: one thread uses it, as the SPDM stack does.

#![no_std]
#![warn(missing_docs)]

use core::cell::{RefCell, RefMut};
use core::convert::Infallible;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};

use spdm_errors::codes::{INVARIANT, OUT_OF_MEMORY};
use spdm_errors::PalResult;

/// `SLOTS` scratch buffers of `SIZE` bytes each.
pub struct Pool<const SLOTS: usize, const SIZE: usize> {
    slots: [RefCell<[u8; SIZE]>; SLOTS],
}

impl<const SLOTS: usize, const SIZE: usize> Pool<SLOTS, SIZE> {
    /// Returns a pool whose slots are all free.
    pub const fn new() -> Self {
        Self {
            slots: [const { RefCell::new([0u8; SIZE]) }; SLOTS],
        }
    }

    /// Borrows a free slot and returns its first `len` bytes, set to zero.
    ///
    /// Returns `OUT_OF_MEMORY` when `len` is larger than `SIZE` or no slot
    /// is free. The slot is free again when the returned buffer is dropped.
    pub fn take(&self, len: usize) -> PalResult<SlotBuf<'_, SIZE>> {
        if len > SIZE {
            return Err(OUT_OF_MEMORY);
        }
        for slot in &self.slots {
            if let Ok(mut slot) = slot.try_borrow_mut() {
                if let Some(bytes) = slot.get_mut(..len) {
                    bytes.fill(0);
                }
                return Ok(SlotBuf { slot, len });
            }
        }
        Err(OUT_OF_MEMORY)
    }

    /// Copies the first `len` bytes of `buf` into a free slot, for
    /// `SpdmPalAlloc::large_buf_into_bytes`.
    ///
    /// Returns `INVARIANT` when `len` is larger than `buf`, and the errors of
    /// [`Pool::take`].
    pub fn take_from<const N: usize>(
        &self,
        buf: &LargeBuf<N>,
        len: usize,
    ) -> PalResult<SlotBuf<'_, SIZE>> {
        let src = buf.get(..len).ok_or(INVARIANT)?;
        let mut bytes = self.take(len)?;
        bytes.copy_from_slice(src);
        Ok(bytes)
    }
}

impl<const SLOTS: usize, const SIZE: usize> Default for Pool<SLOTS, SIZE> {
    fn default() -> Self {
        Self::new()
    }
}

/// The first bytes of one slot of a [`Pool`]. Dropping it frees the slot.
pub struct SlotBuf<'a, const SIZE: usize> {
    slot: RefMut<'a, [u8; SIZE]>,
    /// At most `SIZE`.
    len: usize,
}

impl<const SIZE: usize> Deref for SlotBuf<'_, SIZE> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.slot.get(..self.len).unwrap_or_default()
    }
}

impl<const SIZE: usize> DerefMut for SlotBuf<'_, SIZE> {
    fn deref_mut(&mut self) -> &mut [u8] {
        self.slot.get_mut(..self.len).unwrap_or_default()
    }
}

/// A buffer that holds `SIZE` bytes inline and shows the first `len`.
///
/// `SpdmPalAlloc::LargeBuf` does not borrow the platform, so the bytes are in
/// the value.
pub struct LargeBuf<const SIZE: usize> {
    data: [u8; SIZE],
    /// At most `SIZE`.
    len: usize,
}

impl<const SIZE: usize> LargeBuf<SIZE> {
    /// Returns a buffer of `len` bytes set to zero.
    ///
    /// Returns `OUT_OF_MEMORY` when `len` is larger than `SIZE`.
    pub fn new(len: usize) -> PalResult<Self> {
        if len > SIZE {
            return Err(OUT_OF_MEMORY);
        }
        Ok(Self {
            data: [0u8; SIZE],
            len,
        })
    }
}

impl<const SIZE: usize> Deref for LargeBuf<SIZE> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.data.get(..self.len).unwrap_or_default()
    }
}

impl<const SIZE: usize> DerefMut for LargeBuf<SIZE> {
    fn deref_mut(&mut self) -> &mut [u8] {
        self.data.get_mut(..self.len).unwrap_or_default()
    }
}

/// A value held inline.
pub struct Inline<T>(T);

impl<T> Inline<T> {
    /// Holds `value`.
    pub const fn new(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for Inline<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Inline<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

/// An allocation that cannot exist. No value of this type can be made.
pub struct Never<'a, T: ?Sized>(Infallible, PhantomData<&'a T>);

impl<T: ?Sized> Deref for Never<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        match self.0 {}
    }
}

impl<T: ?Sized> DerefMut for Never<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        match self.0 {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_returns_zeroed_bytes_of_the_requested_length() {
        let pool = Pool::<1, 8>::new();
        {
            let mut buf = pool.take(8).unwrap();
            buf.fill(0xaa);
        }
        let buf = pool.take(5).unwrap();
        assert_eq!(&*buf, &[0u8; 5]);
    }

    #[test]
    fn take_fails_when_too_large_or_exhausted() {
        let pool = Pool::<2, 8>::new();
        assert_eq!(pool.take(9).err(), Some(OUT_OF_MEMORY));
        let a = pool.take(1).unwrap();
        let _b = pool.take(1).unwrap();
        assert_eq!(pool.take(1).err(), Some(OUT_OF_MEMORY));
        drop(a);
        assert!(pool.take(8).is_ok());
    }

    #[test]
    fn take_from_copies_a_large_buffer() {
        let pool = Pool::<1, 4>::new();
        let mut large = LargeBuf::<16>::new(6).unwrap();
        large.copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(&*pool.take_from(&large, 3).unwrap(), &[1, 2, 3]);
        assert_eq!(pool.take_from(&large, 7).err(), Some(INVARIANT));
        assert_eq!(pool.take_from(&large, 5).err(), Some(OUT_OF_MEMORY));
    }

    #[test]
    fn large_buf_has_the_requested_length() {
        assert_eq!(LargeBuf::<4>::new(3).unwrap().len(), 3);
        assert_eq!(LargeBuf::<4>::new(5).err(), Some(OUT_OF_MEMORY));
    }
}
