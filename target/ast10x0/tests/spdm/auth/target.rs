// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

#![no_std]
#![no_main]

use arch_arm_cortex_m::Arch;
use ast10x0_board::{Ast10x0Board, Ast10x0BoardDescriptor, I2cBusCfg};
use ast10x0_peripherals::i2c::{ClockConfig, I2cConfig, I2cSpeed, I2cXferMode};
use ast10x0_peripherals::scu::pinctrl;
use ast10x0_peripherals::scu::Scu;
use ast10x0_peripherals::take_i2c_buses;
use ast10x0_peripherals::Peripherals;
use console_backend::console_backend_write_all;
use entry as _;
use target_common::{declare_target, TargetInterface};

const I2C2_CFG: I2cConfig = I2cConfig {
    speed: I2cSpeed::Standard,
    xfer_mode: I2cXferMode::DmaMode,
    multi_master: false,
    smbus_timeout: false,
    smbus_alert: false,
    clock_config: ClockConfig::ast1060_default(),
};

static PINCTRL_GROUPS: [&[ast10x0_peripherals::scu::PinctrlPin]; 1] = [pinctrl::PINCTRL_I2C2];
static I2C_BUSES: [I2cBusCfg; 1] = [I2cBusCfg {
    bus: 2,
    config: I2C2_CFG,
}];

pub struct Target;

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 SPDM Auth Stress Test";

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
        loop {
            let _ = kernel::sleep_until(Arch, kernel::Instant::MAX);
        }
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
