// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! RAII teardown for in-flight master DMA transactions.
//!
//! A master DMA transfer arms the engine as an AHB bus master pointed at a
//! buffer in shared `.ram_nc`. If the transfer times out, returning an error
//! without stopping the engine leaves it free to keep writing into that buffer
//! (issue #359). The AST1060 has no master-only abort; the only teardown is a
//! controller soft-reset (datasheet §27.6.8).
//!
//! [`ArmedDma`] makes that teardown a property of the type system: constructing
//! it arms the engine, and its [`Drop`] soft-resets the controller
//! unconditionally. [`ArmedDma::commit`] *consumes* the guard (defusing the
//! teardown by forgetting it), so a committed transaction is no longer a
//! droppable `ArmedDma` — "committed" is the absence of the value, not a runtime
//! flag. Every error path that returns before commit therefore drops a live
//! guard and tears the engine down; there is no state in which the teardown can
//! be skipped by mistake. All DMA-lifecycle `unsafe` is confined to this module,
//! holding a pointer to the controller block.

use super::constants;
use ast1060_pac::i2c::RegisterBlock;

/// Guard for one armed master DMA transaction.
///
/// Constructing an `ArmedDma` programs the DMA length + buffer-base registers
/// (the engine is now a potential AHB bus master). [`Drop`] soft-resets the
/// controller and waits for the engine to go idle. The happy path calls
/// [`commit`](ArmedDma::commit), which consumes the guard so its `Drop` never
/// runs — there is no "committed" flag, the committed state is simply the guard
/// no longer existing.
#[must_use = "drop tears down the DMA engine; bind it for the transfer's lifetime"]
pub(crate) struct ArmedDma {
    regs: *const RegisterBlock,
}

impl ArmedDma {
    /// The controller block.
    #[inline]
    fn regs(&self) -> &RegisterBlock {
        // SAFETY: the pointer targets this controller's MMIO block, taken from the `I2c` that
        // owns it. The guard is created under that driver's `&mut` borrow and dropped inside
        // the same operation, so it never outlives the block, and access stays serialized by
        // the driver's single owner.
        // nosemgrep: ast10x0-raw-deref-outside-boundary
        unsafe { &*self.regs }
    }

    /// Arm a TX DMA transaction: program i2cm1c (len-1) + i2cm30 (base addr).
    pub(crate) fn arm_tx(regs: *const RegisterBlock, phy_addr: u32, len: usize) -> Self {
        let this = Self { regs };
        #[allow(clippy::cast_possible_truncation)]
        this.regs().i2cm1c().write(|w| unsafe {
            w.dmatx_buf_len_byte()
                .bits((len - 1) as u16)
                .dmatx_buf_len_wr_enbl_for_cur_write_cmd()
                .set_bit()
        });
        this.regs()
            .i2cm30()
            .write(|w| unsafe { w.sdramdmabuffer_base_addr().bits(phy_addr) });
        this
    }

    /// Arm an RX DMA transaction: program i2cm1c (len-1) + i2cm34 (base addr).
    pub(crate) fn arm_rx(regs: *const RegisterBlock, phy_addr: u32, len: usize) -> Self {
        let this = Self { regs };
        #[allow(clippy::cast_possible_truncation)]
        this.regs().i2cm1c().modify(|_, w| unsafe {
            w.dmarx_buf_len_byte()
                .bits((len - 1) as u16)
                .dmarx_buf_len_wr_enbl_for_cur_write_cmd()
                .set_bit()
        });
        this.regs()
            .i2cm34()
            .modify(|_, w| unsafe { w.sdramdmabuffer_base_addr1().bits(phy_addr) });
        this
    }

    /// Transfer completed cleanly (STOP issued); no teardown needed.
    pub(crate) fn commit(self) {
        core::mem::forget(self);
    }
}

impl Drop for ArmedDma {
    fn drop(&mut self) {
        // Reached only for an *uncommitted* guard: `commit` consumes and forgets
        // the value, so a committed transaction never drops here. Teardown is
        // therefore unconditional.
        //
        // No master-only abort exists; soft-reset the controller (datasheet
        // §27.6.8): clear I2CC00 function-control, then restore it. Timing in
        // I2CC04 survives. Then spin until the engine reports idle, bounded so
        // a wedged controller cannot hang the drop.
        //
        // This disables the slave function for the reset window, which is safe
        // here: the i2c-server-runtime backend is master-only and never arms a
        // concurrent slave on this controller.
        let fun_ctrl = self.regs().i2cc00().read().bits();
        unsafe {
            self.regs().i2cc00().write(|w| w.bits(0));
            self.regs().i2cc00().write(|w| w.bits(fun_ctrl));
        }

        let mut timeout = constants::ABORT_TIMEOUT_US;
        while timeout > 0 && self.regs().i2cc08().read().bus_busy_status().bit() {
            timeout = timeout.saturating_sub(1);
            core::hint::spin_loop();
        }

        // Clear any latched interrupts from the aborted transaction.
        unsafe {
            self.regs().i2cm14().write(|w| w.bits(0xffff_ffff));
        }
    }
}
