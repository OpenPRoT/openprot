// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Timer probe, kernel side: how many CPU cycles pass between an interrupt
//! event and the kernel handler running.
//!
//! Timer 8 counts down from a reload value and raises its IRQ when it reaches
//! zero. The handler reads the live counter as its first action, so
//! `reload - counter` is the hardware-stamped latency in timer ticks. DWT
//! CYCCNT (privileged only) calibrates ticks to CPU cycles.
//!
//! Experiment only; it uses raw register addresses on purpose.

#![no_std]
#![no_main]

use core::ptr::{addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use arch_arm_cortex_m as _;
use codegen as _;
use console_backend::console_backend_write_all;
use cortex_m::peripheral::NVIC;
use entry as _;
use kernel::Kernel;
use target_common::{declare_target, TargetInterface};

pub struct Target {}

const TIMER_BASE: usize = 0x7e78_2000;
// Timer 8 (IRQ 23): block at +0x80, status = live down counter, then reload.
const T8_COUNT: usize = TIMER_BASE + 0x80;
const T8_RELOAD: usize = TIMER_BASE + 0x84;
const TMC_CTRL: usize = TIMER_BASE + 0x30;
const TMC_INT_STATUS: usize = TIMER_BASE + 0x34;
const TMC_CTRL_CLR: usize = TIMER_BASE + 0x3c;
// Control register: 4 bits per timer, timer 8 in bits 31:28.
const T8_SHIFT: u32 = 28;
const CTRL_ENABLE: u32 = 1 << 0;
const CTRL_IRQ_EN: u32 = 1 << 2;
const T8_STATUS_BIT: u32 = 1 << 7;

const DEMCR: usize = 0xe000_edfc;
const DWT_CTRL: usize = 0xe000_1000;
const DWT_CYCCNT: usize = 0xe000_1004;

const SAMPLES: usize = 512;
const RELOAD: u32 = 20_000;
const CALIBRATION_CYCLES: u32 = 4_000_000;

static LAT: [AtomicU32; SAMPLES] = [const { AtomicU32::new(0) }; SAMPLES];
static COUNT: AtomicU32 = AtomicU32::new(0);
static mut REGFILE: [u32; 64] = [0; 64];
static mut SORTED: [u32; SAMPLES] = [0; SAMPLES];

/// `pw_log` output does not reach the UART on this target, so the probe prints
/// plain text through the console backend.
macro_rules! say {
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let mut line = Line { buf: [0; 192], len: 0 };
        let _ = writeln!(line, $($arg)*);
        let _ = console_backend_write_all(&line.buf[..line.len]);
    }};
}

struct Line {
    buf: [u8; 192],
    len: usize,
}

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let n = bytes.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
        self.len += n;
        Ok(())
    }
}

#[inline(always)]
fn rd(addr: usize) -> u32 {
    // SAFETY: fixed, always-present MMIO or core-peripheral address.
    unsafe { read_volatile(addr as *const u32) }
}

#[inline(always)]
fn wr(addr: usize, value: u32) {
    // SAFETY: as for `rd`.
    unsafe { write_volatile(addr as *mut u32, value) }
}

pub fn timer7_irq<K: Kernel>(_k: K) {
    // First action: stamp the live counter.
    let cnt = rd(T8_COUNT);
    wr(TMC_INT_STATUS, T8_STATUS_BIT);
    let n = COUNT.load(Ordering::Relaxed) as usize;
    if n < SAMPLES {
        LAT[n].store(RELOAD.wrapping_sub(cnt), Ordering::Relaxed);
        COUNT.store(n as u32 + 1, Ordering::Relaxed);
    }
}

fn stop_timer() {
    wr(TMC_CTRL_CLR, 0xf << T8_SHIFT);
}

fn start_timer(reload: u32, irq: bool) {
    stop_timer();
    wr(T8_RELOAD, reload);
    wr(T8_COUNT, reload);
    let bits = CTRL_ENABLE | if irq { CTRL_IRQ_EN } else { 0 };
    wr(TMC_CTRL, rd(TMC_CTRL) | (bits << T8_SHIFT));
}

#[inline(never)]
fn calibrate() {
    start_timer(u32::MAX, false);
    let c0 = rd(DWT_CYCCNT);
    let t0 = rd(T8_COUNT);
    while rd(DWT_CYCCNT).wrapping_sub(c0) < CALIBRATION_CYCLES {}
    let c1 = rd(DWT_CYCCNT);
    let t1 = rd(T8_COUNT);
    let cycles = c1.wrapping_sub(c0);
    let ticks = t0.wrapping_sub(t1);
    say!(
        "CALIBRATION cycles={} ticks={} milli_cycles_per_tick={}",
        cycles as u32,
        ticks as u32,
        (cycles as u64 * 1000 / ticks as u64) as u32
    );
    // Cost of one MMIO read of the timer and of CYCCNT.
    let a = rd(DWT_CYCCNT);
    let _ = rd(T8_COUNT);
    let b = rd(DWT_CYCCNT);
    let _ = rd(T8_COUNT);
    let _ = rd(T8_COUNT);
    let _ = rd(T8_COUNT);
    let _ = rd(T8_COUNT);
    let c = rd(DWT_CYCCNT);
    say!(
        "MMIO_COST one_timer_read_cycles={} four_timer_reads_cycles={}",
        b.wrapping_sub(a) as u32,
        c.wrapping_sub(b) as u32
    );
    stop_timer();
    memory_cost();
}

/// Cost per access of a RAM register file and of an APB register write, with
/// the loop overhead included.
#[inline(never)]
fn memory_cost() {
    const N: u32 = 1000;
    let base = addr_of_mut!(REGFILE) as *mut u32;
    let c0 = rd(DWT_CYCCNT);
    for i in 0..N {
        // SAFETY: index is masked into the 64-word array.
        unsafe { write_volatile(base.add((i & 63) as usize), i) };
    }
    let c1 = rd(DWT_CYCCNT);
    let mut acc = 0u32;
    for i in 0..N {
        // SAFETY: as above.
        acc = acc.wrapping_add(unsafe { read_volatile(base.add((i & 63) as usize)) });
    }
    let c2 = rd(DWT_CYCCNT);
    for i in 0..N {
        wr(T8_RELOAD, i);
    }
    let c3 = rd(DWT_CYCCNT);
    // Reads from different SRAM regions (kernel image, kernel RAM, upper SRAM,
    // non-cached RAM), 1000 word reads each, loop overhead included.
    let b0 = rd(DWT_CYCCNT);
    let mut sink = 0u32;
    for i in 0..N as usize {
        sink = sink.wrapping_add(core::hint::black_box(0x1_0000 + (i & 63) * 4) as u32);
    }
    let b1 = rd(DWT_CYCCNT);
    say!(
        "REGION_READ baseline_no_load x1000_cycles={} sink={}",
        b1.wrapping_sub(b0),
        sink
    );
    for base in [
        0x0001_0000usize,
        0x0004_8000,
        0x0009_0000,
        0x000a_0000,
        0x000b_0000,
    ] {
        let r0 = rd(DWT_CYCCNT);
        let mut sink = 0u32;
        for i in 0..N as usize {
            sink = sink.wrapping_add(rd(base + (i & 63) * 4));
        }
        let r1 = rd(DWT_CYCCNT);
        say!(
            "REGION_READ addr={:#x} x1000_cycles={} sink={}",
            base,
            r1.wrapping_sub(r0),
            sink
        );
    }
    say!(
        "MEMORY_COST ram_write_x1000_cycles={} ram_read_x1000_cycles={} apb_write_x1000_cycles={} acc={}",
        c1.wrapping_sub(c0),
        c2.wrapping_sub(c1),
        c3.wrapping_sub(c2),
        acc
    );
}

#[inline(never)]
fn collect(use_wfi: bool) {
    COUNT.store(0, Ordering::Relaxed);
    start_timer(RELOAD, true);
    while (COUNT.load(Ordering::Relaxed) as usize) < SAMPLES {
        if use_wfi {
            cortex_m::asm::wfi();
        }
    }
    stop_timer();
}

#[inline(never)]
fn report(name: &str) {
    // SAFETY: only the main thread touches SORTED, after the IRQ is stopped.
    let sorted =
        unsafe { core::slice::from_raw_parts_mut(addr_of_mut!(SORTED) as *mut u32, SAMPLES) };
    let mut sum: u64 = 0;
    for (dst, src) in sorted.iter_mut().zip(LAT.iter()) {
        *dst = src.load(Ordering::Relaxed);
        sum += *dst as u64;
    }
    sorted.sort_unstable();
    say!(
        "LATENCY_TICKS {} n={} min={} mean_x100={} p50={} p95={} p99={} max={}",
        name,
        SAMPLES as u32,
        sorted[0] as u32,
        (sum * 100 / SAMPLES as u64) as u32,
        sorted[SAMPLES / 2] as u32,
        sorted[SAMPLES * 95 / 100] as u32,
        sorted[SAMPLES * 99 / 100] as u32,
        sorted[SAMPLES - 1] as u32
    );
}

fn run() -> Result<(), &'static str> {
    wr(DEMCR, rd(DEMCR) | (1 << 24));
    wr(DWT_CTRL, rd(DWT_CTRL) | 1);
    if rd(DWT_CTRL) & 1 == 0 {
        return Err("DWT CYCCNT unavailable");
    }
    calibrate();
    // SAFETY: handler registered through system.json5 (IRQ 23 -> timer7_irq).
    unsafe { NVIC::unmask(ast1060_pac::Interrupt::timer7) };
    collect(false);
    report("kernel_spin");
    collect(true);
    report("kernel_wfi");
    Ok(())
}

codegen::declare_kernel_interrupt_handlers!();

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 Timer Probe (kernel)";

    fn main() -> ! {
        let sentinel: &[u8] = match run() {
            Ok(()) => b"TEST_RESULT:PASS\n",
            Err(error) => {
                say!("timer probe failed: {}", error);
                b"TEST_RESULT:FAIL\n"
            }
        };
        let _ = console_backend_write_all(sentinel);
        #[expect(clippy::empty_loop)]
        loop {}
    }
}

declare_target!(Target);
