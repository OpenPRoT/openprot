// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

#![no_std]
#![feature(associated_type_defaults)]
#![feature(adt_const_params)]

pub mod block;
pub mod gpio;
pub mod hace;
pub mod hal;
pub mod i2c;
pub mod i3c;
pub mod mmio;
pub mod otp;
pub mod scu;
pub mod sgpiom;
pub mod smc;
pub mod spimonitor;
pub mod tokens;
pub mod uart;
pub mod wdt;

pub use block::Block;
pub use tokens::Peripherals;
