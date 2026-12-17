// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Steps a hardware model until a condition holds. The host tests that boot an
//! image on the model use it to wait for a line of the MCU's log or for a
//! change that the SoC can read.

use std::time::{Duration, Instant};

use caliptra_mcu_hw_model::McuHwModel;

/// How long [`run_until`] lets the model run.
pub const TIMEOUT: Duration = Duration::from_secs(120);

/// Runs `hw` until `done` returns true or [`TIMEOUT`] passes, and returns what
/// the MCU logged. `done` gets the model and the log so far. The log is also
/// printed as it arrives.
pub fn run_until<M: McuHwModel>(hw: &mut M, mut done: impl FnMut(&mut M, &str) -> bool) -> String {
    let start = Instant::now();
    let mut log = String::new();
    hw.step_until(|m| {
        let out = m.output().take(usize::MAX);
        print!("{out}");
        log.push_str(&out);
        done(m, &log) || start.elapsed() > TIMEOUT
    });
    log
}
