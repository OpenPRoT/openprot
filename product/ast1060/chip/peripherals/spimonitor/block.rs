// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! AST10x0 SPI monitor (SPIPF) register access.
//!
//! All four monitors share one PAC block type, `spipf::RegisterBlock`, so [`SpiMonitorRegs`] is
//! implemented once for it. A [`SpiMonitor`](super::controller::SpiMonitor) owns its block
//! through the PAC peripheral its token handed over, and [`SpiMonitor::regs`] lends it, so
//! these methods work on a monitor in any state.

use ast1060_pac::spipf::RegisterBlock;

const LOG_DMA_ENABLE: u32 = 1 << 31;

/// Register access for one SPI monitor (SPIPF) block.
pub trait SpiMonitorRegs {
    /// SPIPF000: Common control register.
    fn read_ctrl(&self) -> u32;

    fn write_ctrl(&self, value: u32);

    fn modify_ctrl<F>(&self, f: F)
    where
        F: FnOnce(&mut u32);

    /// SPIPF004: Secondary control/config register.
    fn read_ctrl2(&self) -> u32;

    fn write_ctrl2(&self, value: u32);

    fn modify_ctrl2<F>(&self, f: F)
    where
        F: FnOnce(&mut u32);

    /// SPIPF07C: Lock/status register.
    fn read_lock_status(&self) -> u32;

    fn write_lock_status(&self, value: u32);

    fn modify_lock_status<F>(&self, f: F)
    where
        F: FnOnce(&mut u32);

    /// SPIPFWT[n]: Allow-command table entry.
    fn read_allow_cmd_slot(&self, index: usize) -> u32;

    fn write_allow_cmd_slot(&self, index: usize, value: u32);

    /// Read an allow-command slot without panicking for an invalid index.
    fn read_allow_cmd_slot_checked(&self, index: usize) -> Option<u32>;

    /// SPIPFWA[n]: Address filter table entry.
    fn read_addr_filter_slot(&self, index: usize) -> u32;

    fn write_addr_filter_slot(&self, index: usize, value: u32);

    /// Read an address-filter slot without panicking for an invalid index.
    fn read_addr_filter_slot_checked(&self, index: usize) -> Option<u32>;

    /// Write an address-filter slot, returning false for an invalid index.
    #[must_use]
    fn write_addr_filter_slot_checked(&self, index: usize, value: u32) -> bool;

    /// Current violation log write index (number of 32-bit entries written).
    fn read_log_idx_reg(&self) -> u32;

    /// Maximum violation log capacity in 32-bit entries.
    fn read_log_capacity_entries(&self) -> u32;

    /// Base address of the violation log RAM region.
    fn log_ram_base_addr(&self) -> usize;

    /// Configure the violation-log DMA buffer.
    fn write_log_config(&self, base_addr: u32, entries: u32);
}

impl SpiMonitorRegs for RegisterBlock {
    fn read_ctrl(&self) -> u32 {
        self.spipf000().read().bits()
    }

    fn write_ctrl(&self, value: u32) {
        self.spipf000().write(|w| unsafe { w.bits(value) });
    }

    fn modify_ctrl<F>(&self, f: F)
    where
        F: FnOnce(&mut u32),
    {
        self.spipf000().modify(|r, w| {
            let mut bits = r.bits();
            f(&mut bits);
            // SAFETY: Callback is responsible for valid register image.
            unsafe { w.bits(bits) }
        });
    }

    fn read_ctrl2(&self) -> u32 {
        self.spipf004().read().bits()
    }

    fn write_ctrl2(&self, value: u32) {
        self.spipf004().write(|w| unsafe { w.bits(value) });
    }

    fn modify_ctrl2<F>(&self, f: F)
    where
        F: FnOnce(&mut u32),
    {
        self.spipf004().modify(|r, w| {
            let mut bits = r.bits();
            f(&mut bits);
            unsafe { w.bits(bits) }
        });
    }

    fn read_lock_status(&self) -> u32 {
        self.spipf07c().read().bits()
    }

    fn write_lock_status(&self, value: u32) {
        self.spipf07c().write(|w| unsafe { w.bits(value) });
    }

    fn modify_lock_status<F>(&self, f: F)
    where
        F: FnOnce(&mut u32),
    {
        self.spipf07c().modify(|r, w| {
            let mut bits = r.bits();
            f(&mut bits);
            unsafe { w.bits(bits) }
        });
    }

    fn read_allow_cmd_slot(&self, index: usize) -> u32 {
        self.spipfwt(index).read().bits()
    }

    fn write_allow_cmd_slot(&self, index: usize, value: u32) {
        self.spipfwt(index).write(|w| unsafe { w.bits(value) });
    }

    fn read_allow_cmd_slot_checked(&self, index: usize) -> Option<u32> {
        self.spipfwt_iter()
            .nth(index)
            .map(|register| register.read().bits())
    }

    fn read_addr_filter_slot(&self, index: usize) -> u32 {
        self.spipfwa(index).read().bits()
    }

    fn write_addr_filter_slot(&self, index: usize, value: u32) {
        self.spipfwa(index).write(|w| unsafe { w.bits(value) });
    }

    fn read_addr_filter_slot_checked(&self, index: usize) -> Option<u32> {
        self.spipfwa_iter()
            .nth(index)
            .map(|register| register.read().bits())
    }

    fn write_addr_filter_slot_checked(&self, index: usize, value: u32) -> bool {
        let Some(register) = self.spipfwa_iter().nth(index) else {
            return false;
        };
        register.write(|w| unsafe { w.bits(value) });
        true
    }

    fn read_log_idx_reg(&self) -> u32 {
        self.spipf018().read().block_log_dmawr_pointer().bits()
    }

    fn read_log_capacity_entries(&self) -> u32 {
        self.spipf014().read().size_of_block_log_dmabuffer().bits()
    }

    fn log_ram_base_addr(&self) -> usize {
        (self.spipf010().read().bits() & !0x3) as usize
    }

    fn write_log_config(&self, base_addr: u32, entries: u32) {
        self.spipf010()
            .write(|w| unsafe { w.bits(base_addr & !0x3) });
        self.spipf014()
            .write(|w| unsafe { w.bits(LOG_DMA_ENABLE | entries) });
    }
}
