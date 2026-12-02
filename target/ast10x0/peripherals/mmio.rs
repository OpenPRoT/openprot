// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! A register block reached through a raw pointer, for code that owns its MMIO by a memory-map
//! grant instead of an ownership token.
//!
//! The userspace servers (I2C, flash, SGPIOM) cannot receive a kernel token, so they build the
//! drivers over their own mapped blocks. [`Mmio`] derefs to the block, so it plugs into a driver
//! generic over its block wherever a PAC peripheral would. Kernel code does not use it: it takes
//! its blocks from the tokens in [`Peripherals`](crate::Peripherals).

use core::ops::Deref;

/// A register block of type `T`, reached through a raw pointer.
///
/// `Copy`, like the pointer inside it, so one mapped block can back more than one driver handle.
/// The raw pointer and its one `unsafe` deref are the only MMIO `unsafe` this type has.
pub struct Mmio<T: 'static>(*const T);

impl<T: 'static> Clone for Mmio<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: 'static> Copy for Mmio<T> {}

impl<T: 'static> Mmio<T> {
    /// Wrap a register block pointer.
    ///
    /// # Safety
    /// `ptr` must point to a valid register block that stays mapped for the program, and access
    /// through the returned value must be serialized by the caller.
    #[must_use]
    pub const unsafe fn from_ptr(ptr: *const T) -> Self {
        Self(ptr)
    }
}

impl<T: 'static> Deref for Mmio<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: `from_ptr` guarantees a valid, mapped block for the program's lifetime.
        // nosemgrep: ast10x0-raw-deref-outside-boundary
        unsafe { &*self.0 }
    }
}
