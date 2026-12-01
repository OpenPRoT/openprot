// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! AST10x0 Serial GPIO Matrix (SGPIOM) peripheral driver.

mod controller;
mod device;
mod hal_impl;
mod types;

pub use controller::SgpiomController;
pub use device::{Sgpiom, SgpiomBankState, SgpiomBlock};
pub use hal_impl::{SgpiomBankPort, SgpiomMask};
/// The SGPIOM register block type, for code that names it, such as a userspace server that
/// wraps the block it was granted in an [`Mmio`](crate::mmio::Mmio).
pub type SgpiomRegisterBlock = ast1060_pac::sgpiom::RegisterBlock;

/// The SGPIOM register block's base address.
pub const SGPIOM_BASE: usize = <ast1060_pac::Sgpiom as crate::scu::pins::PeriphAddr>::ADDR;

pub use types::{
    Bank, BankDevice, Direction, Error, InitialLevel, InterruptMode, InterruptTrigger,
    SgpiomPinConfig,
};

impl core::fmt::Display for SgpiomBankState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "bank={} cfg(554)=0x{:08x} data(500)=0x{:08x} latch=0x{:08x} int_en=0x{:08x} int_sts=0x{:08x}",
            self.bank as u32,
            self.config,
            self.data,
            self.latch,
            self.int_en,
            self.int_status
        )
    }
}
