// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Makes a lifecycle transition on the emulator or the FPGA with the
//! lifecycle controller driver.
//!
//! The test runner starts the emulator in `Raw` and the FPGA in
//! `TestUnlocked0`, so the test goes to `TestUnlocked0` on the emulator and
//! to `Dev` on the FPGA. Both transitions need a token. The test runner sets
//! up the OTP memory before each run, so the transition does not last.

#![no_std]
#![no_main]

use entry::exit;
use kernel_config::LC_BASE;
use target_common::{declare_target, TargetInterface};
use veer_lc_ctrl::{Error, LcCtrl, Reported, State, Token};
use {codegen as _, console_backend as _};

/// The state and the transition count that the test runner sets up.
#[cfg(feature = "fpga")]
const START: (State, u8) = (State::TestUnlocked0, 1);
#[cfg(not(feature = "fpga"))]
const START: (State, u8) = (State::Raw, 0);

/// The state that the test goes to.
#[cfg(feature = "fpga")]
const TARGET: State = State::Dev;
#[cfg(not(feature = "fpga"))]
const TARGET: State = State::TestUnlocked0;

/// The token for the transition. On the FPGA it is the token whose hash the
/// test runner writes to the OTP memory (`DEFAULT_LIFECYCLE_RAW_TOKEN` in the
/// caliptra-sw hardware model). On the emulator it is the token for a
/// transition out of `Raw`, as the lifecycle test firmware of
/// caliptra-mcu-sw has it (`hw/model/test-fw/lc-ctrl`).
#[cfg(feature = "fpga")]
const TOKEN: [u32; 4] = [0xcfd6_5e57, 0xde18_1732, 0x08fc_c830, 0x05ed_b8c6];
#[cfg(not(feature = "fpga"))]
const TOKEN: [u32; 4] = [0xb532_a0ca, 0x74ce_9687, 0xa2ec_ef9a, 0x6141_be65];

fn run(lc: &mut LcCtrl) -> Result<(), &'static str> {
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

    lc.transition(TARGET, &Token::new(TOKEN))
        .map_err(|error| match error {
            Error::NotReady(_) => "the transition did not start",
            Error::Claim => "the driver could not claim the transition interface",
            Error::Timeout => "the transition did not end",
            Error::Failed(status) if status.token_error() => "the controller rejected the token",
            Error::Failed(status) if status.transition_error() => {
                "the controller rejected the target state"
            }
            Error::Failed(_) => "the transition failed",
        })?;

    let status = lc.status();
    if !status.transition_successful() || status.errors() != 0 {
        return Err("the status does not show a successful transition");
    }
    if lc.state() != Reported::PostTransition {
        return Err("the state after the transition is not PostTransition");
    }
    // The emulator keeps the controller ready and reports the new count.
    #[cfg(feature = "fpga")]
    if status.ready() || lc.transition_count().is_some() {
        return Err("the controller is ready or reports a count after the transition");
    }
    #[cfg(not(feature = "fpga"))]
    if lc.transition_count() != Some(START.1 + 1) {
        return Err("the transition count after the transition is not one more");
    }
    // The controller takes one transition between resets.
    match lc.transition(State::Scrap, &Token::ZERO) {
        Err(Error::NotReady(status)) if status.transition_successful() => {}
        Err(Error::NotReady(_)) => {
            return Err("the status in NotReady does not show the transition");
        }
        _ => return Err("the controller took a second transition"),
    }
    Ok(())
}

pub struct Target {}

impl TargetInterface for Target {
    const NAME: &'static str = "Caliptra-MCU lifecycle controller";

    fn main() -> ! {
        // SAFETY: this code runs in the kernel, which can access the
        // registers of the lifecycle controller, and this image has no other
        // user of the transition interface.
        let mut lc = unsafe { LcCtrl::new(LC_BASE) };
        match run(&mut lc) {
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
