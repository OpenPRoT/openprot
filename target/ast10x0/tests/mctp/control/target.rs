// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Kernel target for the MCTP control responder hardware image.
//!
//! Applies the bus 0 pinmux and initializes the bus, then starts the three
//! processes. The MCTP server takes requests on bus 0 as a slave and writes
//! replies as a master.

#![no_std]
#![no_main]

use ast10x0_board::{Ast10x0Board, Ast10x0BoardDescriptor, I2cBusCfg};
use ast10x0_peripherals::i2c::{ClockConfig, I2cConfig, I2cSpeed, I2cXferMode};
use ast10x0_peripherals::scu::pinctrl;
use ast10x0_peripherals::scu::Scu;
use ast10x0_peripherals::take_i2c_buses;
use ast10x0_peripherals::Peripherals;
use console_backend::console_backend_write_all;
use entry as _;
use target_common::{declare_target, TargetInterface};

pub struct Target;

const I2C0_CFG: I2cConfig = I2cConfig {
    speed: I2cSpeed::Standard,
    xfer_mode: I2cXferMode::DmaMode,
    multi_master: false,
    smbus_timeout: true,
    smbus_alert: false,
    clock_config: ClockConfig::ast1060_default(),
};

// Bus 0's SCL1/SDA1 need an SCU mux select (SCU414[28:29] -> balls R15/P12).
// Without it the AST1060 never drives the pads and a bus owner cannot see the
// slave address.
static PINCTRL_GROUPS: [&[ast10x0_peripherals::scu::PinctrlPin]; 1] = [pinctrl::PINCTRL_I2C0];
static I2C_BUSES: [I2cBusCfg; 1] = [I2cBusCfg {
    bus: 0,
    config: I2C0_CFG,
}];

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 MCTP Control";

    fn main() -> ! {
        let p = Peripherals::take().unwrap_or_else(|| Self::shutdown(1));
        let scu = Scu::new(p.scu);
        let mut i2c = take_i2c_buses!(p);
        let board = Ast10x0Board::new(Ast10x0BoardDescriptor {
            pinctrl_groups: &PINCTRL_GROUPS,
            i2c_buses: &I2C_BUSES,
        });
        board.init(&scu);
        if board.init_i2c(p.i2cglobal, &mut i2c).is_err() {
            loop {}
        }

        codegen::start();
        loop {}
    }

    fn shutdown(code: u32) -> ! {
        let sentinel: &[u8] = if code == 0 {
            b"TEST_RESULT:PASS\n"
        } else {
            b"TEST_RESULT:FAIL\n"
        };
        let _ = console_backend_write_all(sentinel);
        #[expect(clippy::empty_loop)]
        loop {}
    }
}

declare_target!(Target);
