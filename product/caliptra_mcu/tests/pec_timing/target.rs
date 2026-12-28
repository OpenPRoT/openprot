// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks [`ZbcPec`] against [`SoftwarePec`] on the emulator or the FPGA, and
//! prints what each costs in CPU cycles.
//!
//! The host tests of `util/pec_zbc` run its arithmetic with software multiplies.
//! This runs the instructions. The emulator counts one cycle per instruction,
//! so its numbers are instruction counts.
//!
//! The image has no apps: this runs in the kernel, in M-mode, where `mcycle` is
//! readable. It fails on a wrong CRC and asserts nothing about the cycles.

#![no_std]
#![no_main]

use core::hint::black_box;

use entry::exit;
use target_common::{declare_target, TargetInterface};
use util_pec::{transfer_pec, Pec, SoftwarePec};
use util_pec_zbc::ZbcPec;
use veer_timers::{CycleCounter, MachineCsrs};
use {codegen as _, console_backend as _};

/// The address byte of the timed transfers.
const ADDRESS_BYTE: u8 = 0x10;

/// Data lengths to time. 68 bytes is the baseline MCTP packet and 254 bytes the
/// largest that the I3C transport sends.
const LENGTHS: [usize; 6] = [1, 4, 16, 68, 128, 254];

/// Runs per measurement. The fastest one has no timer interrupt in it.
const RUNS: u32 = 5;

/// Aligned, so an offset into it is the alignment of the data.
#[repr(align(4))]
struct Buffer([u8; 260]);

fn check(data: &[u8]) -> Result<(), &'static str> {
    for crc in [0x00, 0x5a, 0xff] {
        if ZbcPec.update(crc, data) != SoftwarePec.update(crc, data) {
            return Err("ZbcPec and SoftwarePec differ");
        }
    }
    Ok(())
}

/// The cycles of one [`transfer_pec`] over `data`.
fn time(cycles: &CycleCounter<MachineCsrs>, pec: &impl Pec, data: &[u8]) -> u64 {
    (0..RUNS).fold(u64::MAX, |fastest, _| {
        let start = cycles.now();
        black_box(transfer_pec(pec, ADDRESS_BYTE, black_box(data)));
        fastest.min(cycles.now().wrapping_sub(start))
    })
}

fn run() -> Result<(), &'static str> {
    // SAFETY: this code runs in the kernel, which runs in machine mode.
    let cycles = unsafe { CycleCounter::new() };
    let mut buffer = Buffer([0; 260]);
    for (i, byte) in buffer.0.iter_mut().enumerate() {
        *byte = (i as u8).wrapping_mul(0x9d) ^ 0x5a;
    }

    for offset in 0..4 {
        let data = buffer.0.get(offset..).ok_or("offset out of range")?;
        for length in 0..=data.len() {
            check(data.get(..length).ok_or("length out of range")?)?;
        }
        for length in LENGTHS {
            let data = data.get(..length).ok_or("length out of range")?;
            pw_log::info!(
                "offset {} length {}: table {} zbc {} cycles",
                offset as u32,
                length as u32,
                time(&cycles, &SoftwarePec, data) as u64,
                time(&cycles, &ZbcPec, data) as u64
            );
        }
    }
    Ok(())
}

pub struct Target {}

impl TargetInterface for Target {
    const NAME: &'static str = "Caliptra-MCU PEC timing";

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
