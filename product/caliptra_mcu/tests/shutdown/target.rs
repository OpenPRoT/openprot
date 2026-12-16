// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Kernel target of the images of the stop-path tests. Its `shutdown` is the
//! one of the runtime image, so a process that calls `debug_shutdown` makes
//! the image report a fatal firmware error to the SoC and stop.

#![no_std]
#![no_main]

use arch_riscv::Arch;
use target_common::{declare_target, TargetInterface};
use {console_backend as _, entry as _};

pub struct Target {}

impl TargetInterface for Target {
    const NAME: &'static str = "Caliptra MCU Stop Test";

    fn main() -> ! {
        codegen::start();
        // The bootstrap thread has nothing left to do.
        loop {
            let _ = kernel::sleep_until(Arch, kernel::Instant::MAX);
        }
    }

    fn shutdown(code: u32) -> ! {
        veer_fatal_stop::stop_after_shutdown(code)
    }
}

declare_target!(Target);
