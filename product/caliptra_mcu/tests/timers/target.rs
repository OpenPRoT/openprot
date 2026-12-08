// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Reads the cycle counter and runs the internal timers of the VeeR core of
//! the emulator or the FPGA with the timers driver.
//!
//! On the emulator the test only checks that timer 0 counts clock cycles.
//! The emulator (`sw-emulator/lib/cpu` in caliptra-sw) differs from the core
//! in ways that rule out the other checks:
//!
//! - A stopped timer goes on counting.
//! - When timer 0 reaches its bound the emulator raises the timer's
//!   interrupt, although the interrupt is disabled in `mie`.
//! - `mitctl1` is at the address of `mitcnt1`, so timer 1 has no count and a
//!   write to the address that `mitctl1` has on the core does nothing.

#![no_std]
#![no_main]

use entry::exit;
use target_common::{declare_target, TargetInterface};
use veer_timers::{CycleCounter, InternalTimer, MachineCsrs, TimerId};
use {codegen as _, console_backend as _};

/// Whether the platform has the internal timers of the core. The emulator
/// models part of timer 0.
const HAS_TIMERS: bool = cfg!(feature = "fpga");

/// How long the test lets a timer count or stay stopped, in clock cycles.
const INTERVAL: u64 = 100_000;

/// The bound of a timer that the test lets reach its bound.
const BOUND: u32 = 99_999;

/// How many times the test lets that timer reach its bound.
const PERIODS: u64 = 10;

fn wait(cycles: &CycleCounter<MachineCsrs>, interval: u64) {
    let start = cycles.now();
    while cycles.now().wrapping_sub(start) < interval {
        core::hint::spin_loop();
    }
}

fn cycle_counter(cycles: &CycleCounter<MachineCsrs>) -> Result<(), &'static str> {
    let mut last = cycles.now();
    for _ in 0..1000 {
        let now = cycles.now();
        if now <= last {
            return Err("the cycle counter did not go up");
        }
        last = now;
    }
    Ok(())
}

/// Checks that the timer counts one per clock cycle.
fn counts_cycles(
    cycles: &CycleCounter<MachineCsrs>,
    timer: &mut InternalTimer<MachineCsrs>,
) -> Result<(), &'static str> {
    timer.start(u32::MAX);
    if !timer.is_running() {
        return Err("start did not enable the timer");
    }
    if timer.bound() != u32::MAX {
        return Err("start did not set the bound");
    }

    // The two reads of the count are between the outer reads of the cycle
    // counter and around the inner ones, so the count goes up by a number
    // between the two differences.
    let outer_start = cycles.now();
    let count_start = timer.count();
    let inner_start = cycles.now();
    wait(cycles, INTERVAL);
    let inner_end = cycles.now();
    let count_end = timer.count();
    let outer_end = cycles.now();

    let counted = u64::from(count_end.wrapping_sub(count_start));
    if counted < inner_end.wrapping_sub(inner_start) {
        return Err("the timer counted fewer cycles than the cycle counter");
    }
    if counted > outer_end.wrapping_sub(outer_start) {
        return Err("the timer counted more cycles than the cycle counter");
    }
    Ok(())
}

fn stop_holds_the_count(
    cycles: &CycleCounter<MachineCsrs>,
    timer: &mut InternalTimer<MachineCsrs>,
) -> Result<(), &'static str> {
    timer.stop();
    if timer.is_running() {
        return Err("stop left the timer enabled");
    }
    let count = timer.count();
    if count == 0 {
        return Err("stop did not keep the count");
    }
    wait(cycles, INTERVAL);
    if timer.count() != count {
        return Err("the timer counted while stopped");
    }
    Ok(())
}

/// Checks that the count stays in `0..=BOUND` and starts again from 0 every
/// `BOUND + 1` cycles.
fn starts_again_at_the_bound(
    cycles: &CycleCounter<MachineCsrs>,
    timer: &mut InternalTimer<MachineCsrs>,
) -> Result<(), &'static str> {
    timer.start(BOUND);
    let start = cycles.now();
    let mut last = timer.count();
    let mut periods = 0u64;
    while cycles.now().wrapping_sub(start) < PERIODS * (u64::from(BOUND) + 1) {
        let count = timer.count();
        if count > BOUND {
            return Err("the count went above the bound");
        }
        if count < last {
            periods += 1;
        }
        last = count;
    }
    timer.stop();
    // The loop can end just before or just after the count starts again.
    if !(PERIODS - 1..=PERIODS + 1).contains(&periods) {
        return Err("the count did not start again once per period");
    }
    Ok(())
}

fn run() -> Result<(), &'static str> {
    // SAFETY: this code runs in the kernel, which runs in machine mode.
    let cycles = unsafe { CycleCounter::new() };
    cycle_counter(&cycles)?;

    // SAFETY: this code runs in the kernel, which runs in machine mode, and
    // this image has no other user of the internal timers.
    let mut timer0 = unsafe { InternalTimer::new(TimerId::Timer0) };
    // SAFETY: as for timer 0.
    let mut timer1 = unsafe { InternalTimer::new(TimerId::Timer1) };

    counts_cycles(&cycles, &mut timer0)?;
    if !HAS_TIMERS {
        timer0.stop();
        return Ok(());
    }
    stop_holds_the_count(&cycles, &mut timer0)?;
    starts_again_at_the_bound(&cycles, &mut timer0)?;

    counts_cycles(&cycles, &mut timer1)?;
    stop_holds_the_count(&cycles, &mut timer1)?;
    starts_again_at_the_bound(&cycles, &mut timer1)?;

    // Both timers at once, with different bounds.
    timer0.start(u32::MAX);
    starts_again_at_the_bound(&cycles, &mut timer1)?;
    stop_holds_the_count(&cycles, &mut timer0)?;
    Ok(())
}

pub struct Target {}

impl TargetInterface for Target {
    const NAME: &'static str = "Caliptra-MCU Timers";

    fn main() -> ! {
        match run() {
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
