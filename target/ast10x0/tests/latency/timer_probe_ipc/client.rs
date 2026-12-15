// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! IPC probe, client side: time one register write sent to the server process
//! and acknowledged, in timer ticks (4 CPU cycles each; see the kernel probe).

#![no_main]
#![no_std]

use core::ptr::{addr_of_mut, read_volatile, write_volatile};

use app_ipc_client::handle;
use pw_status::{Error, Result};
use userspace::time::Instant;
use userspace::{entry, syscall};

const TIMER_BASE: usize = 0x7e78_2000;
const T8_COUNT: usize = TIMER_BASE + 0x80;
const T8_RELOAD: usize = TIMER_BASE + 0x84;
const TMC_CTRL: usize = TIMER_BASE + 0x30;
const TMC_CTRL_CLR: usize = TIMER_BASE + 0x3c;
const T8_SHIFT: u32 = 28;

const SAMPLES: usize = 512;

static mut ROUND_TRIP: [u32; SAMPLES] = [0; SAMPLES];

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

fn run() -> Result<()> {
    // Free-running down counter, no interrupt.
    wr(TMC_CTRL_CLR, 0xf << T8_SHIFT);
    wr(T8_RELOAD, u32::MAX);
    wr(T8_COUNT, u32::MAX);
    wr(TMC_CTRL, rd(TMC_CTRL) | (1 << T8_SHIFT));

    // SAFETY: only this thread touches the array.
    let samples =
        unsafe { core::slice::from_raw_parts_mut(addr_of_mut!(ROUND_TRIP) as *mut u32, SAMPLES) };
    for (i, slot) in samples.iter_mut().enumerate() {
        let mut req = [0u8; 8];
        req[..4].copy_from_slice(&(i as u32).to_ne_bytes());
        req[4..].copy_from_slice(&(i as u32 ^ 0x5a5a).to_ne_bytes());
        let mut resp = [0u8; 4];
        let t0 = rd(T8_COUNT);
        let len = syscall::channel_transact(handle::IPC, &req, &mut resp, Instant::MAX)?;
        let t1 = rd(T8_COUNT);
        if len != resp.len() || u32::from_ne_bytes(resp) != (i as u32 ^ 0x5a5a) {
            return Err(Error::DataLoss);
        }
        *slot = t0.wrapping_sub(t1);
    }
    wr(TMC_CTRL_CLR, 0xf << T8_SHIFT);

    let mut sum: u64 = 0;
    for s in samples.iter() {
        sum += *s as u64;
    }
    let first = samples[0];
    samples.sort_unstable();
    let n = SAMPLES;
    pw_log::info!(
        "LATENCY_TICKS ipc_round_trip n={} first={} min={} mean_x100={} p5={} p25={} p50={} p95={} p99={} max={}",
        n as u32,
        first as u32,
        samples[0] as u32,
        (sum * 100 / n as u64) as u32,
        samples[n * 5 / 100] as u32,
        samples[n / 4] as u32,
        samples[n / 2] as u32,
        samples[n * 95 / 100] as u32,
        samples[n * 99 / 100] as u32,
        samples[n - 1] as u32
    );
    Ok(())
}

#[entry]
fn entry() {
    match run() {
        Ok(()) => {
            let _ = syscall::debug_shutdown(Ok(()));
        }
        Err(e) => {
            pw_log::error!("ipc probe failed: {}", e as u32);
            let _ = syscall::debug_shutdown(Err(e));
        }
    }
    loop {}
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}
