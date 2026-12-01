// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! AST10x0 watchdog peripheral driver.
//!
//! The AST10x0 provides four independent watchdog timers clocked at 1 MHz.
//! Build a [`Watchdog`] from an instance's ownership token (`Peripherals::wdt` to
//! `wdt3`), then [`start`](Watchdog::start) the timer and [`feed`](Watchdog::feed) it
//! before the window elapses.
//!
//! ```no_run
//! use ast10x0_peripherals::wdt::{ResetMode, Watchdog, WdtConfig};
//!
//! // `p` is the `Peripherals` taken at boot; this takes WDT0.
//! let mut wdt = Watchdog::new(p.wdt);
//! wdt.start(WdtConfig {
//!     timeout_ms: 1000,
//!     reset_on_timeout: true,
//!     reset_mode: ResetMode::SocSystem,
//! })
//! .unwrap();
//! wdt.feed();
//! ```

mod types;

pub use types::{ResetMode, WdtConfig, WdtError, WDT_CLOCK_HZ};

use crate::tokens::Owned;
use ast1060_pac::wdt::RegisterBlock;
use core::ops::Deref;
use types::RESTART_MAGIC;

/// A watchdog register block: `ast1060_pac::Wdt`..`Wdt3`, or any type that derefs to it.
pub trait WdtBlock: Deref<Target = RegisterBlock> {}
impl<T: Deref<Target = RegisterBlock>> WdtBlock for T {}

/// Blocking AST10x0 watchdog driver bound to one watchdog instance.
///
/// `W` is the instance's register block, for example `ast1060_pac::Wdt` for WDT0. The SoC has
/// four independent watchdogs at a `0x80` stride, each with its own token.
pub struct Watchdog<W> {
    regs: W,
}

impl<W: WdtBlock> Watchdog<W> {
    /// Take ownership of one watchdog, proven by its token (`Peripherals::wdt` for WDT0,
    /// `wdt1`..`wdt3` for the others).
    #[must_use]
    pub fn new<T>(token: T) -> Self
    where
        T: Owned<Pac = W>,
    {
        Self::from_block(token.release())
    }

    /// Build the driver over a register block that is not reached through a token. Kernel code
    /// should use [`new`](Self::new).
    #[must_use]
    pub const fn from_block(regs: W) -> Self {
        Self { regs }
    }

    /// The register block, for register accesses this driver does not wrap.
    #[must_use]
    pub fn regs(&self) -> &RegisterBlock {
        &self.regs
    }

    /// Program the reload window and start counting.
    ///
    /// The counter is loaded from the reload value and the timer is enabled with
    /// the requested reset behavior. Returns [`WdtError::InvalidTimeout`] if the
    /// window does not fit the 32-bit counter.
    pub fn start(&mut self, config: WdtConfig) -> Result<(), WdtError> {
        let ticks = config.reload_ticks()?;
        let regs = &*self.regs;

        // Load the reload value, then trigger a reload so the counter starts from it.
        regs.wdt004().write(|w| unsafe { w.bits(ticks) });
        regs.wdt008().write(|w| unsafe { w.bits(RESTART_MAGIC) });

        regs.wdt00c().write(|w| {
            match config.reset_mode {
                ResetMode::SocSystem => w
                    .rst_sys_mode()
                    .soc_system_ewvergated_by_reset_mask_registers(),
                ResetMode::FullChip => w.rst_sys_mode().full_chip(),
                ResetMode::CpuFmcOnly => w
                    .rst_sys_mode()
                    .cpufmc_only_just_reboot_firmware_no_any_other_ips_will_be_reset(),
            };
            if config.reset_on_timeout {
                w.rst_sys_after_timeout().enable();
            } else {
                w.rst_sys_after_timeout().disable();
            }
            w.wdtenbl_sig().enable()
        });

        Ok(())
    }

    /// Reload the counter, restarting the timeout window.
    pub fn feed(&mut self) {
        self.regs
            .wdt008()
            .write(|w| unsafe { w.bits(RESTART_MAGIC) });
    }

    /// Stop the watchdog by clearing its enable bit.
    pub fn disable(&mut self) {
        self.regs.wdt00c().modify(|_, w| w.wdtenbl_sig().disable());
    }

    /// Report whether the watchdog counter has reached zero at least once.
    #[must_use]
    pub fn is_timeout(&self) -> bool {
        self.regs
            .wdt010()
            .read()
            .indicate_timeout()
            .is_timeout_occur()
    }

    /// Clear the latched timeout / interrupt status.
    pub fn clear_timeout(&mut self) {
        self.regs.wdt014().write(|w| unsafe { w.bits(0x01) });
    }
}
