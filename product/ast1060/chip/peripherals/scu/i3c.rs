// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SCU reset and clock steps for the I3C controllers.
//!
//! SCU reset and clock registers are write-protected; the lock is lifted only for the duration
//! of each call (see [`Scu::unlock_and_lock_after`]).

use super::device::Scu;

impl Scu {
    /// SCU050: assert I3C bus `bus`'s controller reset (`bus` is 0..=3).
    pub fn i3c_core_reset_assert(&self, bus: u8) {
        self.unlock_and_lock_after(|scu| match bus {
            0 => scu
                .regs()
                .scu050()
                .modify(|_, w| w.rst_i3c0ctrl().set_bit()),
            1 => scu
                .regs()
                .scu050()
                .modify(|_, w| w.rst_i3c1ctrl().set_bit()),
            2 => scu
                .regs()
                .scu050()
                .modify(|_, w| w.rst_i3c2ctrl().set_bit()),
            _ => scu
                .regs()
                .scu050()
                .modify(|_, w| w.rst_i3c3ctrl().set_bit()),
        });
    }

    /// SCU054: deassert I3C bus `bus`'s controller reset (write-1-to-clear).
    pub fn i3c_core_reset_deassert(&self, bus: u8) {
        let mask = 1u32 << (8 + u32::from(bus));
        self.i3c_global_reset_deassert(mask);
    }

    /// SCU050: assert the shared I3C register/DMA reset.
    pub fn i3c_global_reset_assert(&self) {
        self.unlock_and_lock_after(|scu| {
            scu.regs()
                .scu050()
                .modify(|_, w| w.rst_i3cregdmactrl().set_bit());
        });
    }

    /// SCU054: deassert the I3C resets in `mask` (write-1-to-clear).
    pub fn i3c_global_reset_deassert(&self, mask: u32) {
        self.unlock_and_lock_after(|scu| {
            scu.regs()
                .scu054()
                .modify(|_, w| unsafe { w.scu050sys_rst_ctrl_clear_reg2().bits(mask) });
        });
    }

    /// SCU094: ungate I3C bus `bus`'s clock (write-1-to-clear stop bit).
    pub fn i3c_clock_on(&self, bus: u8) {
        let mask = 1u32 << (8 + u32::from(bus));
        self.unlock_and_lock_after(|scu| {
            scu.regs()
                .scu094()
                .modify(|_, w| unsafe { w.scu090clk_stop_ctrl_clear_reg_set2().bits(mask) });
        });
    }
}
