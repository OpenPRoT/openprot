// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! AST10x0 SCU owner: register access and the write-protection lock.
//!
//! [`Scu`] holds the PAC peripheral it got from its ownership token and reaches the register
//! block through the PAC's safe `Deref`. No raw pointer to the register block is created here.

use super::pins::ScuMmio;
use crate::hal::field_mux::RegisterAccess;
use crate::tokens::ScuToken;
use ast1060_pac as device;
use core::sync::atomic::{AtomicU32, Ordering};

const SCU_UNLOCK_KEY: u32 = 0x1688_A8A8;

/// Write-enable the SCU's protected registers, through the confined `ScuMmio` accessor. The key
/// stays private here; the pin-mux route path calls this before applying a pin's coalesced mux writes.
pub(crate) fn unlock_scu_writes(mmio: &ScuMmio) {
    mmio.write_at::<0x000>(SCU_UNLOCK_KEY);
}

/// Write-protect the SCU's protected registers again: any value other than [`SCU_UNLOCK_KEY`]
/// re-asserts protection, per the standard Aspeed SCU protection-key convention (same key across
/// their SCU family). The pin-mux route path calls this once it's done applying a boot-time mux —
/// nothing after boot has a legitimate reason to need the SCU open for writes.
pub(crate) fn lock_scu_writes(mmio: &ScuMmio) {
    mmio.write_at::<0x000>(0);
}

/// Nesting depth of [`Scu::unlock_and_lock_after`]; the SCU is
/// unlocked while this is non-zero.
static UNLOCK_DEPTH: AtomicU32 = AtomicU32::new(0);

/// The AST10x0 SCU, owned.
///
/// Build it with [`Scu::new`], which consumes the SCU token from
/// [`Peripherals`](crate::Peripherals). The SCU (pinmux, clocks, resets, write-protect unlock)
/// is shared by many drivers, so lend it as `&Scu` rather than building more than one (#757).
pub struct Scu {
    /// The SCU register block, through the PAC peripheral the token owned.
    regs: device::Scu,
}

impl Scu {
    /// Take ownership of the SCU, proven by the `scu` token.
    #[must_use]
    pub fn new(scu: ScuToken) -> Self {
        Self {
            regs: scu.into_pac(),
        }
    }

    /// SCU004 and SCU014: the chip revision, decoded.
    #[must_use]
    pub fn chip_version(&self) -> crate::otp::common::AspeedChipVersion {
        crate::otp::decode_chip_version(
            self.regs.scu004().read().bits(),
            self.regs.scu014().read().bits(),
        )
    }

    /// SCU004: the hardware revision ID field.
    #[must_use]
    pub fn hw_rev_id(&self) -> u32 {
        self.regs.scu004().read().hw_rev_id().bits().into()
    }

    #[inline]
    pub fn regs(&self) -> &device::scu::RegisterBlock {
        &self.regs
    }

    /// Unlock SCU write-protected registers for subsequent write operations.
    #[inline]
    fn unlock_write_protection(&self) {
        self.regs()
            .scu000()
            .write(|w| unsafe { w.bits(SCU_UNLOCK_KEY) });
    }

    /// Lock SCU write-protected registers.
    #[inline]
    fn lock_write_protection(&self) {
        self.regs().scu000().write(|w| unsafe { w.bits(0) });
    }

    /// Run `f` with the SCU write-protected registers unlocked, then re-lock.
    ///
    /// Calls may be nested: only the outermost call unlocks and only the
    /// outermost call re-locks, so a setter that takes the lock itself can be
    /// invoked from inside another `unlock_and_lock_after` closure without
    /// re-locking the SCU under the caller.
    ///
    /// The SCU is not re-locked if `f` panics.
    ///
    /// # Example
    /// ```rust,no_run
    /// # use ast10x0_peripherals::scu::Scu;
    /// # fn example(scu: Scu) {
    /// scu.unlock_and_lock_after(|scu| {
    ///     let mut bits = scu.regs().scu0f0().read().bits();
    ///     bits &= !0xF;
    ///     scu.regs().scu0f0().write(|w| unsafe { w.bits(bits) });
    /// });
    /// # }
    /// ```
    #[inline]
    pub fn unlock_and_lock_after<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&Scu) -> R,
    {
        if UNLOCK_DEPTH.fetch_add(1, Ordering::AcqRel) == 0 {
            self.unlock_write_protection();
        }
        let result = f(self);
        if UNLOCK_DEPTH.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.lock_write_protection();
        }
        result
    }
}
