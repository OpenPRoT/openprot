// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

#![no_std]
#![no_main]

#[path = "test_common.rs"]
mod test_common;

use ast10x0_peripherals::scu::SpiMonitorInstance;
use ast10x0_peripherals::spimonitor::SpiMonitorController;
use ast10x0_peripherals::{tokens, Peripherals};
use console_backend::console_backend_write_all;
use target_common::{declare_target, TargetInterface};
use {console_backend as _, entry as _};

struct Spim4Config;

impl test_common::TestConfig for Spim4Config {
    const INSTANCE: SpiMonitorInstance = SpiMonitorInstance::Spim3;
    const CONTROLLER: SpiMonitorController = SpiMonitorController::Spim3;
    type Token = tokens::Spipf3Token;
}

struct Target;

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 External SPIM4 Configuration Test";

    fn main() -> ! {
        let sentinel = if Peripherals::take()
            .is_some_and(|p| test_common::run::<Spim4Config>(p.scu, p.spipf3).is_ok())
        {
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
