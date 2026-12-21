// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Kernel target for the I3C userspace target spike (device B).
//!
//! Applies the I3C bus 2 HV pinmux and starts the one userspace process, which
//! owns the I3C controller block itself. The kernel takes no I3C interrupt.

#![no_std]
#![no_main]

use arch_arm_cortex_m::Arch;
use ast1060_board::{Ast10x0Board, Ast10x0BoardDescriptor};
use ast1060_peripherals::scu::pinctrl;
use ast1060_peripherals::scu::Scu;
use ast1060_peripherals::Peripherals;
use console_backend::console_backend_write_all;
use entry as _;
use target_common::{declare_target, TargetInterface};

pub struct Target;

static PINCTRL_GROUPS: [&[ast1060_peripherals::scu::PinctrlPin]; 1] = [pinctrl::PINCTRL_HVI3C2];

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 I3C userspace target";

    fn main() -> ! {
        let p = Peripherals::take().unwrap_or_else(|| Self::shutdown(1));
        let scu = Scu::new(p.scu);
        Ast10x0Board::new(Ast10x0BoardDescriptor {
            pinctrl_groups: &PINCTRL_GROUPS,
            i2c_buses: &[],
        })
        .init(&scu);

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
