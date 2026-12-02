// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SCU clock and reset steps that bring the HACE engine up.

use super::device::Scu;
use super::types::{ClockRegisterHalf, ScuRegisterHalf};

impl Scu {
    /// Ungate the HACE clock and take the engine out of reset, so its registers can be read.
    ///
    /// SCU080 bit 13 is StopYCLKForHACE: writing bit 13 to SCU084 clears the clock-stop bit and
    /// enables the HACE YCLK. SCU040 bit 4 is the HACE reset: writing bit 4 to SCU044 deasserts
    /// it. Without this, the AHB bus hangs on the first HACE register read when the ROM
    /// bootloader (UART/fwspick mode) leaves HACE in reset.
    pub fn enable_hace(&self) {
        self.unlock_and_lock_after(|scu| {
            scu.ungate_clock_mask(ClockRegisterHalf::Lower, 1 << 13);
            scu.deassert_reset_mask(ScuRegisterHalf::Lower, 1 << 4);
        });
    }
}
