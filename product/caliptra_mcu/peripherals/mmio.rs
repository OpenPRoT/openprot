// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Access to the memory-mapped registers of the VeeR peripherals.
//!
//! A driver lists the registers it uses in a type that implements
//! [`Register`], usually an enum named `Reg`, and accesses them through
//! [`Mmio`]. On the hardware the driver runs over an [`MmioBlock`]. A host
//! test runs it over a model of the peripheral that implements [`Mmio`].
//!
//! [`MmioBlock`] holds the volatile register accesses of the VeeR drivers.
//! `product/caliptra_mcu/MMIO.md` has the rules for register access on this target.

#![cfg_attr(not(test), no_std)]

use core::marker::PhantomData;
use core::ptr::{with_exposed_provenance, with_exposed_provenance_mut};

/// A 32-bit register of a block of registers.
pub trait Register: Copy {
    /// Byte offset of the register from the base of the block.
    fn offset(self) -> usize;
}

/// Access to the registers `R`. A driver is generic over this trait so that
/// host tests can use a model in place of the hardware.
pub trait Mmio<R> {
    /// Reads `reg`.
    fn read(&self, reg: R) -> u32;
    /// Writes `value` to `reg`.
    fn write(&mut self, reg: R, value: u32);
}

/// The memory-mapped registers `R` of the block at a base address.
///
/// Each access is one volatile 32-bit read or write of the register.
pub struct MmioBlock<R> {
    base: usize,
    _registers: PhantomData<fn(R)>,
}

impl<R: Register> MmioBlock<R> {
    /// # Safety
    ///
    /// For every offset that [`Register::offset`] can return for a value of
    /// `R`, `base` plus the offset must be the address of a 32-bit register
    /// and a multiple of 4. The registers must stay mapped for the caller
    /// while the returned value is in use.
    ///
    /// No other code may access the registers while the returned value is in
    /// use, unless its accesses and the accesses made through the returned
    /// value cannot affect each other. Two readers of registers whose reads
    /// have no side effect are an example.
    pub const unsafe fn new(base: usize) -> Self {
        Self {
            base,
            _registers: PhantomData,
        }
    }
}

impl<R: Register> Mmio<R> for MmioBlock<R> {
    fn read(&self, reg: R) -> u32 {
        let addr = self.base.wrapping_add(reg.offset());
        // SAFETY: the caller of `new` guaranteed that every offset of an `R`
        // is that of a mapped register at a multiple of 4, which this value
        // may access.
        unsafe { with_exposed_provenance::<u32>(addr).read_volatile() }
    }

    fn write(&mut self, reg: R, value: u32) {
        let addr = self.base.wrapping_add(reg.offset());
        // SAFETY: as for `read`.
        unsafe { with_exposed_provenance_mut::<u32>(addr).write_volatile(value) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    enum Reg {
        First,
        Third,
    }

    impl Register for Reg {
        fn offset(self) -> usize {
            match self {
                Reg::First => 0,
                Reg::Third => 8,
            }
        }
    }

    #[test]
    fn a_block_accesses_each_register_at_its_offset() {
        let mut words = [0u32; 3];
        let base = (&raw mut words).expose_provenance();
        // SAFETY: `words` is 12 bytes at a multiple of 4, and only `block`
        // accesses them until its last use.
        let mut block = unsafe { MmioBlock::<Reg>::new(base) };
        block.write(Reg::First, 0x1111_1111);
        block.write(Reg::Third, 0x3333_3333);
        assert_eq!(block.read(Reg::First), 0x1111_1111);
        assert_eq!(block.read(Reg::Third), 0x3333_3333);
        assert_eq!(words, [0x1111_1111, 0, 0x3333_3333]);
    }
}
