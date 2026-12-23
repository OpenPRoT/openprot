// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! I3C target spike: the AST10x0 I3C driver run from a userspace process.
//!
//! The existing I3C tests drive the controller from the kernel. This image asks
//! whether a process can own it instead, which an I3C service backend needs. It
//! plays the target side of `tests/peripherals/i3c/i3c_irq` (device B) and uses
//! that test's controller image as its peer: Hot-Join, a dynamic address from
//! the controller, then ten IBIs, each followed by the controller's private
//! write.
//!
//! The driver is not changed. Three things differ from the kernel version:
//!
//! - The process maps the I3C registers and the SCU itself (`system.json5`),
//!   and the driver's `init` does its reset and clock writes through them.
//! - The kernel takes no I3C interrupt. The driver's wait hook and the loops
//!   below call `dispatch_i3c_irq`, which reads the interrupt status and does
//!   what the interrupt handler would, so the waits the handler completes
//!   (`target_get_ibi_payload`) finish.
//! - Retries use the clock and not spin counts, because each spin here runs the
//!   dispatch and is far slower than the kernel version's.
//!
//! Boot order matches the paired runner: this image starts first and keeps
//! raising Hot-Join until the controller image, uploaded after it, answers.

#![no_main]
#![no_std]

use ast1060_peripherals::i3c::{
    dispatch_i3c_irq, i3c_ibi_workq_consumer, I3c, I3cConfig, I3cController, I3cGlobal,
    I3cTargetConfig, IbiConsumer, IbiWork,
};
use ast1060_peripherals::scu::Scu;
use ast1060_peripherals::Peripherals;
use pw_status::Error;
use userspace::entry;
use userspace::syscall;
use userspace::time::{Clock, Duration, Instant, SystemClock};

type I3cHw<'s> = I3c<'s, ast1060_pac::I3c2, fn(u32)>;

/// Bus index under test (PAC `I3c2`, HV pads).
const I3C_BUS: u8 = 2;

/// Number of IBIs the target raises once it has a dynamic address.
const MAX_IBIS: u32 = 10;
const XFER_DATA_LEN: usize = 16;

/// How often Hot-Join is raised again while no dynamic address has arrived.
const HOT_JOIN_RETRY_MS: u64 = 1000;
/// How long to keep raising it. The controller image is uploaded after this
/// one, and a full upload takes about a minute.
const HOT_JOIN_WINDOW_MS: u64 = 150_000;
/// How long to wait for the controller's private write after an IBI.
const MASTER_WRITE_WINDOW_MS: u64 = 10_000;

fn deadline_in(ms: u64) -> Instant {
    SystemClock::now()
        .checked_add_duration(Duration::from_millis(ms))
        .unwrap_or(Instant::MAX)
}

/// The driver's wait hook. There is no kernel interrupt, so each wait step runs
/// the interrupt dispatch itself and then waits about `ns`.
fn pump_delay(ns: u32) {
    dispatch_i3c_irq(I3C_BUS as usize);
    for _ in 0..(ns / 100) {
        core::hint::spin_loop();
    }
}

/// Build the target configuration in its own frame so the builder temporaries
/// are freed on return. Identical to `i3c_irq`'s `slave_target.rs`, so the
/// target presents the same PID the controller image attaches by.
#[inline(never)]
fn build_config() -> Result<I3cConfig, &'static str> {
    let mut config = I3cConfig::new()
        .core_clk_hz(200_000_000)
        .secondary(true)
        .i2c_scl_hz(1_000_000)
        .i3c_scl_hz(12_500_000)
        .i3c_pp_scl_hi_period_ns(36)
        .i3c_pp_scl_lo_period_ns(36)
        .i3c_od_scl_hi_period_ns(0)
        .i3c_od_scl_lo_period_ns(0)
        .sda_tx_hold_ns(0)
        .dcr(0xcc)
        .target_config(I3cTargetConfig::new(0, Some(9), 0xae));
    config.init_runtime_fields();
    config
        .validate_clock()
        .map_err(|_| "invalid clock configuration")?;
    Ok(config)
}

fn wait_for_master_write(ibi_cons: &mut IbiConsumer, exchange: u32) -> Result<(), &'static str> {
    let deadline = deadline_in(MASTER_WRITE_WINDOW_MS);
    loop {
        dispatch_i3c_irq(I3C_BUS as usize);
        let Some(work) = ibi_cons.dequeue() else {
            if SystemClock::now() >= deadline {
                return Err("master write not received");
            }
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::TargetMasterWrite { len, .. } => {
                pw_log::info!(
                    "exchange {}: master wrote {} bytes",
                    exchange as u32,
                    len as u32
                );
                return Ok(());
            }
            IbiWork::TargetDaAssignment => pw_log::info!("[IBI] TargetDaAssignment"),
            IbiWork::HotJoin => pw_log::info!("[IBI] hotjoin"),
            IbiWork::Sirq { addr, len, .. } => {
                pw_log::info!("[IBI] SIRQ from 0x{:02x} len {}", addr as u32, len as u32);
            }
        }
    }
}

fn run() -> Result<(), &'static str> {
    pw_log::info!("I3C userspace target spike");

    let mut config = build_config()?;
    // This process exclusively owns I3C bus 2 and maps its register blocks as device regions in
    // system.json5, so its `Peripherals` are the only ones that touch them.
    let p = Peripherals::take().ok_or("peripherals already taken")?;
    let scu = Scu::new(p.scu);
    let global = I3cGlobal::new(p.i3cglobal);
    let hw = I3cHw::new(p.i3c2, &scu, &global).with_yield(pump_delay as fn(u32));
    let mut ctrl = I3cController::new(hw, &mut config)
        .start()
        .map_err(|_| "controller start failed")?;
    let bus = ctrl.bus_num() as usize;
    let mut ibi_cons = i3c_ibi_workq_consumer(bus).ok_or("IBI consumer unavailable")?;
    pw_log::info!(
        "controller started; IBI work queue ready on bus {}",
        bus as u32
    );

    // Raise Hot-Join and wait for the controller's dynamic address, raising it
    // again each second in case a request landed while the controller was down.
    let window = deadline_in(HOT_JOIN_WINDOW_MS);
    let mut next_retry = deadline_in(0);
    let mut attempts = 0u32;
    loop {
        dispatch_i3c_irq(bus);
        if SystemClock::now() >= next_retry {
            if SystemClock::now() >= window {
                return Err("hot-join: no dynamic address in time");
            }
            attempts += 1;
            if attempts == 1 || attempts % 20 == 0 {
                pw_log::info!("raising hot-join, attempt {}", attempts as u32);
            }
            let _ = ctrl.target_raise_hot_join();
            next_retry = deadline_in(HOT_JOIN_RETRY_MS);
        }
        let Some(work) = ibi_cons.dequeue() else {
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::TargetDaAssignment => {
                if let Some(da) = ctrl.target_dynamic_address() {
                    pw_log::info!("dynamic address 0x{:02x} assigned", da as u32);
                }
                ctrl.target_on_dynamic_address_assigned();
                break;
            }
            IbiWork::HotJoin => pw_log::info!("[IBI] hotjoin"),
            IbiWork::Sirq { addr, len, .. } => {
                pw_log::info!("[IBI] SIRQ from 0x{:02x} len {}", addr as u32, len as u32);
            }
            IbiWork::TargetMasterWrite { len, .. } => {
                pw_log::info!("early master write of {} bytes", len as u32);
            }
        }
    }

    // Raise IBIs, each presenting a 16-byte incrementing payload for the
    // controller to read.
    let mut ibi_count = 0u32;
    while ibi_count < MAX_IBIS {
        let mut data = [0u8; XFER_DATA_LEN];
        for (i, b) in data.iter_mut().enumerate() {
            *b = u8::try_from(i).unwrap_or(0);
        }
        if ctrl.target_get_ibi_payload(&mut data).is_err() {
            return Err("target_get_ibi_payload failed");
        }
        wait_for_master_write(&mut ibi_cons, ibi_count)?;
        ibi_count += 1;
    }

    pw_log::info!("I3C userspace target spike done");
    Ok(())
}

#[entry]
fn entry() {
    match run() {
        Ok(()) => {
            let _ = syscall::debug_shutdown(Ok(()));
        }
        Err(error) => {
            pw_log::error!("I3C userspace target spike failed: {}", error as &str);
            let _ = syscall::debug_shutdown(Err(Error::Internal));
        }
    }
    loop {}
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
