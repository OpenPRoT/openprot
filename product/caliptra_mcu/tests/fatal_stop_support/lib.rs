// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! What the host tests of the stop path have in common: boot an image, run it
//! until it reports a fatal firmware error, and check what the SoC can read in
//! the MCI.

use std::time::{Duration, Instant};

use caliptra_mcu_hw_model::{McuHwModel, McuManager};
use test_boot_files::BootFiles;
use util_error::thread_code;

/// `SHUTDOWN_REQUESTED` in `product/caliptra_mcu/chip/fatal_stop.rs`.
const SHUTDOWN_REQUESTED: u32 = 0xf000_0002;

const TIMEOUT: Duration = Duration::from_secs(120);

/// How long [`assert_stopped`] lets the stopped image run.
const STOPPED_TIME: Duration = Duration::from_secs(2);

/// Boots the image that the test target runs.
pub fn boot() -> impl McuHwModel {
    caliptra_mcu_hw_model::new(BootFiles::from_env().init_params())
        .expect("hardware model failed to boot")
}

/// Runs `hw` until `done` returns true or [`TIMEOUT`] passes, and returns what
/// the MCU logged. `done` gets the model and the log so far.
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

/// Runs `hw` until it reports a fatal firmware error, and returns what the MCU
/// logged.
pub fn run_until_fatal<M: McuHwModel>(hw: &mut M) -> String {
    run_until(hw, |m, _| m.mci_fw_fatal_error().is_some())
}

/// Checks that `hw` stopped after a requested shutdown: the fatal firmware
/// error is `SHUTDOWN_REQUESTED`, the first word of the details is `code`, the
/// second is the `thread_code` of `thread`, which is the name of the thread
/// that asked for the shutdown, the other six are 0, and the watchdog is
/// stopped.
///
/// The image writes the code before it stops the watchdog, so the function
/// lets it run for [`STOPPED_TIME`] before it reads the watchdog. It returns
/// what the MCU logged in that time.
pub fn assert_stopped<M: McuHwModel>(hw: &mut M, code: u32, thread: &str) -> String {
    assert_eq!(
        hw.mci_fw_fatal_error(),
        Some(SHUTDOWN_REQUESTED),
        "the image did not report a shutdown"
    );
    let details: Vec<u32> = hw.mcu_manager().with_mci(|mci| {
        let info = mci.fw_extended_error_info();
        (0..8).map(|word| info.at(word).read()).collect()
    });
    let mut expected = vec![code, thread_code(thread)];
    expected.extend([0; 6]);
    assert_eq!(details, expected, "the image reported other details");

    let start = Instant::now();
    let log = run_until(hw, |_, _| start.elapsed() > STOPPED_TIME);
    let enabled = hw
        .mcu_manager()
        .with_mci(|mci| mci.wdt_timer1_en().read().timer1_en());
    assert!(!enabled, "the image left the watchdog running");
    log
}
