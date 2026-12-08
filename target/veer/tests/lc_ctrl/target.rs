// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Reads the lifecycle state and the transition count of the emulator or the
//! FPGA with the lifecycle controller driver.
//!
//! The test runner starts the emulator in `Raw` with no transition tried and
//! the FPGA in `TestUnlocked0` with one.

#![no_std]
#![no_main]

use entry::exit;
use kernel_config::LC_BASE;
use target_common::{declare_target, TargetInterface};
use veer_lc_ctrl::{LcCtrl, Reported, State};
use {codegen as _, console_backend as _};

/// The state and the transition count that the test runner sets up.
#[cfg(feature = "fpga")]
const START: (State, u8) = (State::TestUnlocked0, 1);
#[cfg(not(feature = "fpga"))]
const START: (State, u8) = (State::Raw, 0);

fn run(lc: &LcCtrl) -> Result<(), &'static str> {
    let status = lc.status();
    if !status.initialized() || !status.ready() {
        return Err("the controller is not ready");
    }
    if status.errors() != 0 {
        return Err("the controller reports an error");
    }
    if lc.state() != Reported::State(START.0) {
        return Err("the device is not in the state of the test runner");
    }
    if lc.transition_count() != Some(START.1) {
        return Err("the transition count is not the one of the test runner");
    }
    Ok(())
}

pub struct Target {}

impl TargetInterface for Target {
    const NAME: &'static str = "Caliptra-MCU lifecycle controller";

    fn main() -> ! {
        // SAFETY: this code runs in the kernel, which can access the
        // registers of the lifecycle controller.
        let lc = unsafe { LcCtrl::new(LC_BASE) };
        match run(&lc) {
            Ok(()) => {
                pw_log::info!("PASS");
                exit(0);
            }
            Err(reason) => {
                pw_log::info!("FAIL: {}", reason as &str);
                exit(1);
            }
        }
    }
}

declare_target!(Target);
