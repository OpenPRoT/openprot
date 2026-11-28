// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The AST1060 I2C buses, owned, for selecting a bus by number at runtime.
//!
//! Each bus is a controller block plus a buffer block, and every one of the 14 has its own
//! token types, so code that gets a bus number at runtime (the board descriptor) cannot name
//! them. [`I2cBuses`] holds all of them and brings one up by number. Code that knows its bus
//! at compile time builds an [`I2c`](super::device::I2c) straight from the tokens instead.

use super::device::I2c;
use super::error::I2cError;
use super::types::I2cConfig;
use crate::tokens::{self, Owned};
use ast1060_pac::{i2c::RegisterBlock, i2cbuff::RegisterBlock as BuffRegisterBlock};
use core::ops::Deref;

/// Number of AST1060 I2C controllers.
pub const I2C_BUS_COUNT: usize = 14;

/// Cooperative yield used while a bus is brought up: spin.
fn spin(_ns: u32) {
    core::hint::spin_loop();
}

/// Bring up one bus from its tokens, then release it. Only the hardware registers persist.
fn take_and_init<TC, TB>(pair: Option<(TC, TB)>, config: &I2cConfig) -> Result<(), I2cError>
where
    TC: Owned,
    TC::Pac: Deref<Target = RegisterBlock>,
    TB: Owned,
    TB::Pac: Deref<Target = BuffRegisterBlock>,
{
    let (ctrl, buff) = pair.ok_or(I2cError::Invalid)?;
    I2c::new(ctrl, buff, config, spin as fn(u32)).map(drop)
}

/// Every I2C bus's tokens, each handed out once.
///
/// Build it with [`take_i2c_buses!`](crate::take_i2c_buses), which moves the controller and
/// buffer tokens of all 14 buses out of a [`Peripherals`](crate::Peripherals).
pub struct I2cBuses {
    #[doc(hidden)]
    pub b0: Option<(tokens::I2c, tokens::I2cbuff)>,
    #[doc(hidden)]
    pub b1: Option<(tokens::I2c1, tokens::I2cbuff1)>,
    #[doc(hidden)]
    pub b2: Option<(tokens::I2c2, tokens::I2cbuff2)>,
    #[doc(hidden)]
    pub b3: Option<(tokens::I2c3, tokens::I2cbuff3)>,
    #[doc(hidden)]
    pub b4: Option<(tokens::I2c4, tokens::I2cbuff4)>,
    #[doc(hidden)]
    pub b5: Option<(tokens::I2c5, tokens::I2cbuff5)>,
    #[doc(hidden)]
    pub b6: Option<(tokens::I2c6, tokens::I2cbuff6)>,
    #[doc(hidden)]
    pub b7: Option<(tokens::I2c7, tokens::I2cbuff7)>,
    #[doc(hidden)]
    pub b8: Option<(tokens::I2c8, tokens::I2cbuff8)>,
    #[doc(hidden)]
    pub b9: Option<(tokens::I2c9, tokens::I2cbuff9)>,
    #[doc(hidden)]
    pub b10: Option<(tokens::I2c10, tokens::I2cbuff10)>,
    #[doc(hidden)]
    pub b11: Option<(tokens::I2c11, tokens::I2cbuff11)>,
    #[doc(hidden)]
    pub b12: Option<(tokens::I2c12, tokens::I2cbuff12)>,
    #[doc(hidden)]
    pub b13: Option<(tokens::I2c13, tokens::I2cbuff13)>,
}

impl I2cBuses {
    /// Bring up bus `bus` (0..=13) with `config`, once.
    ///
    /// The driver built for the bring-up is dropped; only the hardware registers persist. The
    /// bus is then used by whoever builds a driver over it later, such as the userspace I2C
    /// server.
    ///
    /// # Errors
    /// `Invalid` if `bus` is out of range or was already brought up, otherwise the hardware
    /// init failure.
    pub fn init_bus(&mut self, bus: u8, config: &I2cConfig) -> Result<(), I2cError> {
        match bus {
            0 => take_and_init(self.b0.take(), config),
            1 => take_and_init(self.b1.take(), config),
            2 => take_and_init(self.b2.take(), config),
            3 => take_and_init(self.b3.take(), config),
            4 => take_and_init(self.b4.take(), config),
            5 => take_and_init(self.b5.take(), config),
            6 => take_and_init(self.b6.take(), config),
            7 => take_and_init(self.b7.take(), config),
            8 => take_and_init(self.b8.take(), config),
            9 => take_and_init(self.b9.take(), config),
            10 => take_and_init(self.b10.take(), config),
            11 => take_and_init(self.b11.take(), config),
            12 => take_and_init(self.b12.take(), config),
            13 => take_and_init(self.b13.take(), config),
            _ => Err(I2cError::Invalid),
        }
    }
}

/// Build the [`I2cBuses`] from a [`Peripherals`](crate::Peripherals) bound to a local variable,
/// moving the I2C controller and buffer tokens out of it.
///
/// ```ignore
/// let p = Peripherals::take().ok_or(..)?;
/// let scu = Scu::new(p.scu);
/// let mut buses = take_i2c_buses!(p);
/// board.init_i2c(p.i2cglobal, &mut buses)?;
/// ```
#[macro_export]
macro_rules! take_i2c_buses {
    ($p:ident) => {
        $crate::i2c::I2cBuses {
            b0: Some(($p.i2c, $p.i2cbuff)),
            b1: Some(($p.i2c1, $p.i2cbuff1)),
            b2: Some(($p.i2c2, $p.i2cbuff2)),
            b3: Some(($p.i2c3, $p.i2cbuff3)),
            b4: Some(($p.i2c4, $p.i2cbuff4)),
            b5: Some(($p.i2c5, $p.i2cbuff5)),
            b6: Some(($p.i2c6, $p.i2cbuff6)),
            b7: Some(($p.i2c7, $p.i2cbuff7)),
            b8: Some(($p.i2c8, $p.i2cbuff8)),
            b9: Some(($p.i2c9, $p.i2cbuff9)),
            b10: Some(($p.i2c10, $p.i2cbuff10)),
            b11: Some(($p.i2c11, $p.i2cbuff11)),
            b12: Some(($p.i2c12, $p.i2cbuff12)),
            b13: Some(($p.i2c13, $p.i2cbuff13)),
        }
    };
}
