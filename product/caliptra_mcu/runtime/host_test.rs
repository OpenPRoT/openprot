// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Boots the runtime image and checks that it has read the handoff table of
//! the MCU ROM, read the reset reason, recorded its milestone in the MCI and
//! left the watchdog that the ROM starts running.
//!
//! The test then makes Caliptra's request for an MCU reset pending through
//! the MCI's trigger register and checks that the image resets the MCU: the
//! ROM runs again.
//!
//! A second test makes an error event of the MCI pending in the same way and
//! checks that the image reports a fatal firmware error, stops the watchdog
//! and stops.
//!
//! The ROM's timer 1 period is 800 million clock cycles. The watchdog tests
//! write a shorter period to the MCI, which the hardware model can do
//! because it has the AXI user of the MCU. With a period of two restart
//! intervals the watchdog does not time out. With a period shorter than the
//! interval it raises the NMI, and on the VCK190 the test checks that the
//! image does not run again. The emulator does not take the NMI vector from
//! the MCI, so the NMI does not reach the ROM there.

use std::time::{Duration, Instant};

use caliptra_mcu_hw_model::{McuHwModel, McuManager};
use test_boot_files::BootFiles;

/// Logged by `target.rs` when the kernel has started and the image has set up
/// the hardware.
const KERNEL_STARTED: &str = "kernel started";

/// Start of the line that `target.rs` logs when it has read a valid handoff
/// table.
const HANDOFF_READ: &str = "ROM handoff table 1.";

/// The line that `target.rs` logs for the reset reason. The ROM starts the
/// first image after a power-on with this reason.
const RESET_REASON: &str = "MCU reset reason: firmware boot";

/// `FIRMWARE_OS_INITIALIZED` in the milestone half of the MCI's firmware flow
/// status.
const OS_INITIALIZED: u32 = 1 << 24;

/// Start of every line that the ROM logs.
const ROM_LOG: &str = "[mcu-rom]";

/// `FATAL_HARDWARE_ERROR` in `target.rs`.
const FATAL_HARDWARE_ERROR: u32 = 0xf000_0001;

/// The internal error event of the MCI in `error0_internal_intr_r`.
const INTERNAL_ERROR: u32 = 1 << 1;

const TIMEOUT: Duration = Duration::from_secs(120);

/// How long a test lets a stopped image run.
const STOPPED_TIME: Duration = Duration::from_secs(2);

/// Start of a line that the kernel logs when it starts.
const KERNEL_WELCOME: &str = "Welcome to";

/// Whether the test runs on the VCK190.
fn on_fpga() -> bool {
    std::env::var("CALIPTRA_INTERFACE").as_deref() == Ok("fpga")
}

/// Clock cycles in a second of the image's time: `SYSTEM_CLOCK_HZ` in
/// `product/caliptra_mcu/config.rs`. The watchdog and `mtime` count these cycles.
fn clock_hz() -> u64 {
    if on_fpga() {
        20_000_000
    } else {
        1_000_000
    }
}

/// The MCI's `mtime` counter.
fn mtime<M: McuHwModel>(hw: &mut M) -> u64 {
    hw.mcu_manager().with_mci(|mci| {
        let high = mci.mcu_rv_mtime_h().read();
        let low = mci.mcu_rv_mtime_l().read();
        (u64::from(high) << 32) | u64::from(low)
    })
}

/// Sets the period of watchdog timer 1 in clock cycles.
fn set_timer1_period<M: McuHwModel>(hw: &mut M, period: u64) {
    hw.mcu_manager().with_mci(|mci| {
        let reg = mci.wdt_timer1_timeout_period();
        reg.at(0).write(|_| period as u32);
        reg.at(1).write(|_| (period >> 32) as u32);
    });
}

/// The state of the watchdog and what the MCI recorded about it.
struct Watchdog {
    enabled: bool,
    timer1_period: u64,
    timer1_expired: bool,
    timer2_expired: bool,
    nmi: bool,
}

fn watchdog<M: McuHwModel>(hw: &mut M) -> Watchdog {
    hw.mcu_manager().with_mci(|mci| {
        let period = mci.wdt_timer1_timeout_period();
        let status = mci.wdt_status().read();
        Watchdog {
            enabled: mci.wdt_timer1_en().read().timer1_en(),
            timer1_period: (u64::from(period.at(1).read()) << 32) | u64::from(period.at(0).read()),
            timer1_expired: status.t1_timeout(),
            timer2_expired: status.t2_timeout(),
            nmi: mci.hw_error_fatal().read().nmi_pin(),
        }
    })
}

/// Runs the model until `done` returns true or [`TIMEOUT`] passes, and
/// returns what the MCU logged.
fn run_until<M: McuHwModel>(hw: &mut M, mut done: impl FnMut(&mut M, &str) -> bool) -> String {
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

#[test]
fn sets_up_the_hardware_and_answers_a_reset_request() {
    let files = BootFiles::from_env();
    let mut hw =
        caliptra_mcu_hw_model::new(files.init_params()).expect("hardware model failed to boot");

    let log = run_until(&mut hw, |_, log| log.contains(KERNEL_STARTED));
    assert!(log.contains(KERNEL_STARTED), "the kernel did not start");
    assert!(
        log.contains(HANDOFF_READ),
        "the image did not read the ROM's handoff table"
    );
    assert!(
        log.contains(RESET_REASON),
        "the image did not log a firmware boot as the reset reason"
    );
    assert_ne!(
        hw.mci_flow_status() & OS_INITIALIZED,
        0,
        "the image did not record that the kernel started"
    );

    let wdt = watchdog(&mut hw);
    // The period is all ones after a reset, and the image does not change it.
    // Any other value is the period that the ROM set when it started the
    // watchdog.
    assert_ne!(
        wdt.timer1_period,
        u64::MAX,
        "the ROM did not start the watchdog"
    );
    assert!(wdt.enabled, "the image stopped the watchdog");
    assert!(!wdt.timer1_expired, "watchdog timer 1 timed out");
    assert!(!wdt.timer2_expired, "watchdog timer 2 timed out");
    assert!(!wdt.nmi, "the watchdog raised an NMI");
    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");

    hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .notif0_intr_trig_r()
            .write(|w| w.notif_cptra_mcu_reset_req_trig(true));
    });
    let log = run_until(&mut hw, |_, log| log.contains(ROM_LOG));
    assert!(
        log.contains(ROM_LOG),
        "the image did not reset the MCU at Caliptra's request"
    );
    let pending = hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .notif0_internal_intr_r()
            .read()
            .notif_cptra_mcu_reset_req_sts()
    });
    assert!(!pending, "the image did not acknowledge Caliptra's request");
}

#[test]
fn reports_a_fatal_hardware_error_and_stops() {
    let files = BootFiles::from_env();
    let mut hw =
        caliptra_mcu_hw_model::new(files.init_params()).expect("hardware model failed to boot");

    let log = run_until(&mut hw, |_, log| log.contains(KERNEL_STARTED));
    assert!(log.contains(KERNEL_STARTED), "the kernel did not start");
    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");

    hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .error0_intr_trig_r()
            .write(|w| w.error_internal_trig(true));
    });
    run_until(&mut hw, |m, _| m.mci_fw_fatal_error().is_some());
    assert_eq!(
        hw.mci_fw_fatal_error(),
        Some(FATAL_HARDWARE_ERROR),
        "the image did not report the fatal hardware error"
    );
    let (errors, aggregated) = hw.mcu_manager().with_mci(|mci| {
        let info = mci.fw_extended_error_info();
        (info.at(0).read(), info.at(1).read())
    });
    assert_eq!(errors, INTERNAL_ERROR, "the image reported other errors");
    assert_eq!(aggregated, 0, "the image reported aggregated errors");

    // A stopped image does not answer Caliptra's request for an MCU reset.
    hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .notif0_intr_trig_r()
            .write(|w| w.notif_cptra_mcu_reset_req_trig(true));
    });
    let start = Instant::now();
    let log = run_until(&mut hw, |_, _| start.elapsed() > STOPPED_TIME);
    assert!(!log.contains(ROM_LOG), "the image reset the MCU");
    let pending = hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .notif0_internal_intr_r()
            .read()
            .notif_cptra_mcu_reset_req_sts()
    });
    assert!(pending, "the image handled an event after it stopped");
    assert!(
        !watchdog(&mut hw).enabled,
        "the image left the watchdog running when it stopped"
    );
}

#[test]
fn restarts_the_watchdog() {
    let files = BootFiles::from_env();
    let mut hw =
        caliptra_mcu_hw_model::new(files.init_params()).expect("hardware model failed to boot");

    let log = run_until(&mut hw, |_, log| log.contains(KERNEL_STARTED));
    assert!(log.contains(KERNEL_STARTED), "the kernel did not start");

    // Two restart intervals of the image.
    let period = 2 * clock_hz();
    set_timer1_period(&mut hw, period);
    let start = mtime(&mut hw);
    let mut steps = 0u32;
    let log = run_until(&mut hw, |m, _| {
        steps = steps.wrapping_add(1);
        steps.is_multiple_of(1000) && mtime(m).wrapping_sub(start) > 2 * period
    });
    assert!(
        mtime(&mut hw).wrapping_sub(start) > 2 * period,
        "two periods of the watchdog did not pass"
    );

    let wdt = watchdog(&mut hw);
    assert!(wdt.enabled, "the image stopped the watchdog");
    assert!(!wdt.timer1_expired, "watchdog timer 1 timed out");
    assert!(!wdt.timer2_expired, "watchdog timer 2 timed out");
    assert!(!wdt.nmi, "the watchdog raised an NMI");
    assert!(!log.contains(ROM_LOG), "the ROM ran again");
    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");
}

#[test]
fn stops_after_the_watchdog_nmi() {
    if !on_fpga() {
        return;
    }
    let files = BootFiles::from_env();
    let mut hw =
        caliptra_mcu_hw_model::new(files.init_params()).expect("hardware model failed to boot");

    let log = run_until(&mut hw, |_, log| log.contains(KERNEL_STARTED));
    assert!(log.contains(KERNEL_STARTED), "the kernel did not start");

    // A hundredth of the image's restart interval. Timer 1 reaches it after
    // the image next restarts the watchdog.
    set_timer1_period(&mut hw, clock_hz() / 100);
    let log = run_until(&mut hw, |_, log| log.contains(ROM_LOG));
    assert!(
        log.contains(ROM_LOG),
        "the NMI did not start the ROM: {log}"
    );
    let wdt = watchdog(&mut hw);
    assert!(wdt.timer2_expired, "watchdog timer 2 did not time out");
    assert!(wdt.nmi, "the MCI did not record the NMI");

    let start = Instant::now();
    let log = run_until(&mut hw, |_, _| start.elapsed() > STOPPED_TIME);
    assert!(
        !log.contains(KERNEL_WELCOME),
        "the kernel started again after the NMI"
    );
}
