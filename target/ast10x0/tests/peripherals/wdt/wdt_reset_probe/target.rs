// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Experiment: what the AST1060 does after a watchdog reset on the Test Harness.
//!
//! The Test Harness runner loads this image into RAM over the UART bootloader
//! with FWSPICK driven high. The probe prints the hardware strap and
//! reset-event registers, arms watchdog 0 to reset after 500 ms in the mode
//! chosen at build time, and waits. The log after the reset shows what the
//! board does next: bootloader `U` bytes, silence, or the image running again.

#![no_std]
#![no_main]

use ast10x0_peripherals::wdt::{ResetMode, Watchdog, WdtConfig, WdtRegisters};
use codegen as _;
use console_backend::console_backend_write_all;
use entry as _;
use target_common::{declare_target, TargetInterface};

pub struct Target {}

#[cfg(reset_soc)]
const MODE: ResetMode = ResetMode::SocSystem;
#[cfg(reset_soc)]
const MODE_ID: u32 = 1;
#[cfg(reset_full)]
const MODE: ResetMode = ResetMode::FullChip;
#[cfg(reset_full)]
const MODE_ID: u32 = 2;
#[cfg(reset_cpu)]
const MODE: ResetMode = ResetMode::CpuFmcOnly;
#[cfg(reset_cpu)]
const MODE_ID: u32 = 3;

/// Spins to wait for the reset; at about 1.3 million spins a second this is
/// several seconds, far longer than the 500 ms watchdog window.
const WAIT_SPINS: u32 = 0x0200_0000;
/// Spins to let the UART drain before the watchdog is armed.
const DRAIN_SPINS: u32 = 0x0040_0000;

fn spin(mut cycles: u32) {
    while cycles != 0 {
        core::hint::spin_loop();
        cycles = cycles.wrapping_sub(1);
    }
}

fn run_probe() -> bool {
    pw_log::info!(
        "=== wdt reset probe, mode id {} (1 soc, 2 full, 3 cpu) ===",
        MODE_ID as u32
    );

    // SAFETY: fixed address of the SCU register block; the reads have no side effects.
    let scu = unsafe { &*ast1060_pac::Scu::ptr() };
    pw_log::info!(
        "SCU500 hw strap1   = {:08x}",
        scu.scu500().read().bits() as u32
    );
    pw_log::info!(
        "SCU510 hw strap2   = {:08x}",
        scu.scu510().read().bits() as u32
    );
    pw_log::info!(
        "SCU51C pin strap   = {:08x}",
        scu.scu51c().read().bits() as u32
    );
    pw_log::info!(
        "SCU074 reset log 1 = {:08x}",
        scu.scu074().read().bits() as u32
    );
    pw_log::info!(
        "SCU078 reset log 2 = {:08x}",
        scu.scu078().read().bits() as u32
    );

    spin(DRAIN_SPINS);

    // SAFETY: the probe owns watchdog 0 for its runtime.
    let mut wdt = Watchdog::new(unsafe { WdtRegisters::new_wdt0() });
    let config = WdtConfig {
        timeout_ms: 500,
        reset_on_timeout: true,
        reset_mode: MODE,
    };
    if wdt.start(config).is_err() {
        pw_log::error!("watchdog start failed");
        return false;
    }
    pw_log::info!("PROBE_ARMED: the watchdog resets in 500 ms; nothing is fed");

    spin(WAIT_SPINS);
    pw_log::error!("NO_RESET: still running after the watchdog window");
    false
}

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 watchdog reset probe";

    fn main() -> ! {
        let sentinel: &[u8] = if run_probe() {
            b"TEST_RESULT:PASS\n"
        } else {
            b"TEST_RESULT:FAIL\n"
        };
        let _ = console_backend_write_all(sentinel);

        #[expect(clippy::empty_loop)]
        loop {}
    }
}

declare_target!(Target);
