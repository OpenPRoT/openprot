// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! An in-memory [`Flash`] for the tests of this crate.

use core::num::NonZero;

use hal_flash::{Flash, FlashAddress};
use util_types::PowerOf2Usize;

pub(crate) const DEVICE_SIZE: usize = 4 * 1024 * 1024;
pub(crate) const ERASE_SIZE: usize = 4096;

/// A flash that keeps its contents in memory and counts accesses.
///
/// Erasing sets bytes to 0xFF. Programming ANDs the new bytes into the stored
/// ones, as NOR flash does, so a program without an erase first leaves the
/// wrong data.
pub(crate) struct FakeFlash {
    pub(crate) data: Vec<u8>,
    pub(crate) accesses: usize,
    pub(crate) fail: bool,
    /// Makes `erase` and `program` fail, and leaves `read` working.
    pub(crate) fail_writes: bool,
    /// Makes `program` fail after `erase` succeeded.
    pub(crate) fail_program: bool,
}

impl FakeFlash {
    pub(crate) fn new() -> Self {
        Self {
            data: vec![0xff; DEVICE_SIZE],
            accesses: 0,
            fail: false,
            fail_writes: false,
            fail_program: false,
        }
    }

    fn access(&mut self, addr: FlashAddress, len: usize) -> Result<usize, ()> {
        self.accesses += 1;
        let start = addr.offset() as usize;
        if self.fail || start + len > self.data.len() {
            return Err(());
        }
        Ok(start)
    }
}

impl Flash for FakeFlash {
    type Error = ();

    fn geometry(&mut self) -> Result<(NonZero<usize>, PowerOf2Usize, u32), ()> {
        Ok((
            NonZero::new(DEVICE_SIZE).unwrap(),
            PowerOf2Usize::new(ERASE_SIZE).unwrap(),
            ERASE_SIZE as u32,
        ))
    }

    fn read(&mut self, addr: FlashAddress, buf: &mut [u8]) -> Result<(), ()> {
        let start = self.access(addr, buf.len())?;
        buf.copy_from_slice(&self.data[start..start + buf.len()]);
        Ok(())
    }

    fn erase(&mut self, addr: FlashAddress, size: PowerOf2Usize) -> Result<(), ()> {
        if self.fail_writes {
            self.accesses += 1;
            return Err(());
        }
        let start = self.access(addr, size.get())?;
        self.data[start..start + size.get()].fill(0xff);
        Ok(())
    }

    fn program(&mut self, addr: FlashAddress, data: &[u8]) -> Result<(), ()> {
        if self.fail_writes || self.fail_program {
            self.accesses += 1;
            return Err(());
        }
        let start = self.access(addr, data.len())?;
        for (stored, new) in self.data[start..start + data.len()].iter_mut().zip(data) {
            *stored &= new;
        }
        Ok(())
    }
}
