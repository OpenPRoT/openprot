// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Timer probe, userspace side: how many timer ticks pass between an
//! interrupt event and a userspace thread that was blocked on the interrupt
//! object running again.
//!
//! Same method as the kernel probe: timer 8 counts down from `RELOAD` and
//! raises IRQ 23 at zero, and the thread reads the live counter as soon as
//! `object_wait` returns, so `RELOAD - counter` is the hardware-stamped
//! latency. One tick is 4 CPU cycles (calibrated against DWT in the kernel
//! probe). The timer block is mapped into this process at its physical
//! address.
//!
//! Experiment only; it uses raw register addresses on purpose.

#![no_main]
#![no_std]

use core::ptr::{addr_of_mut, read_volatile, write_volatile};

use app_timer_probe_user::{handle, signals};
use pw_status::Result;
use userspace::time::Instant;
use userspace::{entry, syscall};

const TIMER_BASE: usize = 0x7e78_2000;
const T8_COUNT: usize = TIMER_BASE + 0x80;
const T8_RELOAD: usize = TIMER_BASE + 0x84;
const TMC_CTRL: usize = TIMER_BASE + 0x30;
const TMC_INT_STATUS: usize = TIMER_BASE + 0x34;
const TMC_CTRL_CLR: usize = TIMER_BASE + 0x3c;
const T8_SHIFT: u32 = 28;
const CTRL_ENABLE: u32 = 1 << 0;
const CTRL_IRQ_EN: u32 = 1 << 2;
const T8_STATUS_BIT: u32 = 1 << 7;

const SAMPLES: usize = 512;
const RELOAD: u32 = 20_000;
const CYCLES_PER_TICK: u32 = 4;

static mut REGFILE: [u32; 64] = [0; 64];
static mut WAKE: [u32; SAMPLES] = [0; SAMPLES];
static mut DONE: [u32; SAMPLES] = [0; SAMPLES];

#[inline(always)]
fn rd(addr: usize) -> u32 {
    // SAFETY: the timer block is mapped into this process (system.json5).
    unsafe { read_volatile(addr as *const u32) }
}

#[inline(always)]
fn wr(addr: usize, value: u32) {
    // SAFETY: as for `rd`.
    unsafe { write_volatile(addr as *mut u32, value) }
}

fn start_timer(reload: u32, irq: bool) {
    wr(TMC_CTRL_CLR, 0xf << T8_SHIFT);
    wr(T8_RELOAD, reload);
    wr(T8_COUNT, reload);
    let bits = CTRL_ENABLE | if irq { CTRL_IRQ_EN } else { 0 };
    wr(TMC_CTRL, rd(TMC_CTRL) | (bits << T8_SHIFT));
}

fn stop_timer() {
    wr(TMC_CTRL_CLR, 0xf << T8_SHIFT);
}

fn report(name: &str, samples: &mut [u32]) {
    let mut sum: u64 = 0;
    for s in samples.iter() {
        sum += *s as u64;
    }
    pw_log::info!(
        "RAW {} first8={} {} {} {} {} {} {} {}",
        name as &str,
        samples[0] as u32,
        samples[1] as u32,
        samples[2] as u32,
        samples[3] as u32,
        samples[4] as u32,
        samples[5] as u32,
        samples[6] as u32,
        samples[7] as u32
    );
    samples.sort_unstable();
    let n = samples.len();
    pw_log::info!(
        "LATENCY_TICKS {} n={} min={} mean_x100={} p5={} p25={} p50={} p95={} p99={} max={}",
        name as &str,
        n as u32,
        samples[0] as u32,
        (sum * 100 / n as u64) as u32,
        samples[n * 5 / 100] as u32,
        samples[n / 4] as u32,
        samples[n / 2] as u32,
        samples[n * 95 / 100] as u32,
        samples[n * 99 / 100] as u32,
        samples[n - 1] as u32
    );
}

/// Cost per access of a RAM register file and of an APB register write, in
/// ticks over 1000 accesses (loop overhead included).
fn memory_cost() {
    const N: u32 = 1000;
    let base = addr_of_mut!(REGFILE) as *mut u32;
    start_timer(u32::MAX, false);
    let t0 = rd(T8_COUNT);
    for i in 0..N {
        // SAFETY: index is masked into the 64-word array.
        unsafe { write_volatile(base.add((i & 63) as usize), i) };
    }
    let t1 = rd(T8_COUNT);
    let mut acc = 0u32;
    for i in 0..N {
        // SAFETY: as above.
        acc = acc.wrapping_add(unsafe { read_volatile(base.add((i & 63) as usize)) });
    }
    let t2 = rd(T8_COUNT);
    for i in 0..N {
        wr(T8_RELOAD, i);
    }
    let t3 = rd(T8_COUNT);
    stop_timer();
    pw_log::info!(
        "MEMORY_COST ram_write_x1000_ticks={} ram_read_x1000_ticks={} apb_write_x1000_ticks={} acc={}",
        t0.wrapping_sub(t1) as u32,
        t1.wrapping_sub(t2) as u32,
        t2.wrapping_sub(t3) as u32,
        acc as u32
    );
}

fn run() -> Result<()> {
    // Cost of one timer read from userspace, averaged over 1000 back-to-back
    // reads (timer resolution is 4 cycles).
    start_timer(u32::MAX, false);
    let t0 = rd(T8_COUNT);
    for _ in 0..1000 {
        let _ = rd(T8_COUNT);
    }
    let t1 = rd(T8_COUNT);
    stop_timer();
    pw_log::info!(
        "MMIO_COST user_1000_reads_ticks={} cycles_per_tick={}",
        t0.wrapping_sub(t1) as u32,
        CYCLES_PER_TICK as u32
    );

    memory_cost();

    start_timer(RELOAD, true);
    // SAFETY: only this thread touches the arrays.
    let (wake, done) = unsafe {
        (
            core::slice::from_raw_parts_mut(addr_of_mut!(WAKE) as *mut u32, SAMPLES),
            core::slice::from_raw_parts_mut(addr_of_mut!(DONE) as *mut u32, SAMPLES),
        )
    };
    for i in 0..SAMPLES {
        syscall::object_wait(handle::TIMER_IRQ, signals::TIMER8, Instant::MAX)?;
        let cnt = rd(T8_COUNT);
        wr(TMC_INT_STATUS, T8_STATUS_BIT);
        syscall::interrupt_ack(handle::TIMER_IRQ, signals::TIMER8)?;
        let after = rd(T8_COUNT);
        wake[i] = RELOAD.wrapping_sub(cnt);
        done[i] = cnt.wrapping_sub(after);
    }
    stop_timer();
    report("user_wake", wake);
    report("user_ack_cost", done);
    Ok(())
}

#[entry]
fn entry() {
    match run() {
        Ok(()) => {
            let _ = syscall::debug_shutdown(Ok(()));
        }
        Err(e) => {
            pw_log::error!("timer probe failed: {}", e as u32);
            let _ = syscall::debug_shutdown(Err(e));
        }
    }
    loop {}
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}
