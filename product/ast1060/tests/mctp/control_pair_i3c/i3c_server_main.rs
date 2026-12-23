// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! I3C server app for device A: bring the AST10x0 I3C controller up as a target,
//! then run the shared `i3c_server_runtime` reactor on it.
//!
//! The process owns the controller block and takes its interrupt as an
//! interrupt object. The driver's wait hook also runs the interrupt dispatch,
//! so the waits the interrupt would complete (a cancelled response, queue
//! resets) finish inside the reactor as well.
//!
//! Before the reactor starts, this app does what a boot ROM does on a target
//! with its address assigned ahead of time: it raises Hot-Join until the bus
//! controller assigns a dynamic address, waits a second for the controller to
//! finish addressing, and permits SIRs. The facade then reports only later
//! changes. Device B, the bus controller, starts first, so the first Hot-Join
//! is normally answered at once.

#![no_main]
#![no_std]

use app_i3c_server::{handle, signals};
use ast1060_peripherals::i3c::{
    dispatch_i3c_irq, i3c_ibi_workq_consumer, I3cConfig, I3cController, I3cGlobal,
    I3cRegisterBlock, I3cTargetConfig, IbiConsumer, IbiWork, Ready,
};
use ast1060_peripherals::scu::Scu;
use ast1060_peripherals::{Block, Peripherals};
use i3c_backend::{AstI3cTarget, I3cHw};
use i3c_server::Server;
use pw_status::Error;
use userspace::entry;
use userspace::syscall;
use userspace::time::{Clock, Duration, Instant, SystemClock};

/// Bus index (PAC `I3c2`, HV pads).
const I3C_BUS: u8 = 2;

/// Static address advertised before a dynamic address is assigned.
const STATIC_ADDRESS: u8 = 9;

/// How often Hot-Join is raised again while no dynamic address has arrived.
const HOT_JOIN_RETRY_MS: u64 = 1000;
/// How long to keep raising it before giving up.
const HOT_JOIN_WINDOW_MS: u64 = 120_000;
/// Time the bus controller gets to finish addressing before the first SIR. The
/// vendor C driver waits the same second.
const SETTLE_MS: u64 = 1000;

fn deadline_in(ms: u64) -> Instant {
    SystemClock::now()
        .checked_add_duration(Duration::from_millis(ms))
        .unwrap_or(Instant::MAX)
}

/// The driver's wait hook: run the interrupt dispatch, then wait about `ns`.
fn pump_delay(ns: u32) {
    dispatch_i3c_irq(I3C_BUS as usize);
    for _ in 0..(ns / 100) {
        core::hint::spin_loop();
    }
}

/// Target configuration, the same as the `i3c_irq` target's, in its own frame so
/// the builder temporaries are freed on return.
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
        .target_config(I3cTargetConfig::new(0, Some(STATIC_ADDRESS), 0xae));
    config.init_runtime_fields();
    config
        .validate_clock()
        .map_err(|_| "invalid clock configuration")?;
    Ok(config)
}

/// Start the controller and get a dynamic address from the bus controller.
fn bring_up<'a, C: Block<I3cRegisterBlock>>(
    config: &'a mut I3cConfig,
    hw: I3cHw<'a, C>,
) -> Result<(I3cController<'a, I3cHw<'a, C>, Ready>, IbiConsumer), &'static str> {
    let mut ctrl = I3cController::new(hw, config)
        .start()
        .map_err(|_| "controller start failed")?;
    let bus = ctrl.bus_num() as usize;
    let mut ibi = i3c_ibi_workq_consumer(bus).ok_or("IBI consumer unavailable")?;
    pw_log::info!("I3C server: controller started on bus {}", bus as u32);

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
                pw_log::info!("I3C server: raising hot-join, attempt {}", attempts as u32);
            }
            let _ = ctrl.target_raise_hot_join();
            next_retry = deadline_in(HOT_JOIN_RETRY_MS);
        }
        match ibi.dequeue() {
            Some(IbiWork::TargetDaAssignment) => break,
            Some(IbiWork::Overflow) => return Err("IBI queue overflow"),
            Some(_) | None => {}
        }
    }
    if let Some(da) = ctrl.target_dynamic_address() {
        pw_log::info!("I3C server: dynamic address 0x{:02x} assigned", da as u32);
    }

    // Let the bus controller finish addressing, then permit SIRs. Writes that
    // arrive meanwhile wait in the driver's work queue for the reactor.
    let settled = deadline_in(SETTLE_MS);
    while SystemClock::now() < settled {
        dispatch_i3c_irq(bus);
    }
    ctrl.target_on_dynamic_address_assigned();
    Ok((ctrl, ibi))
}

fn run() -> Result<(), &'static str> {
    let mut config = build_config()?;
    // This process exclusively owns I3C bus 2 and maps its register blocks as device regions in
    // system.json5, so its `Peripherals` are the only ones that touch them.
    let p = Peripherals::take().ok_or("peripherals already taken")?;
    let scu = Scu::new(p.scu);
    let global = I3cGlobal::new(p.i3cglobal);
    let hw = I3cHw::new(p.i3c2, &scu, &global).with_yield(pump_delay as fn(u32));
    let (ctrl, ibi) = bring_up(&mut config, hw)?;
    let target = AstI3cTarget::new(ctrl, ibi, Some(STATIC_ADDRESS));
    let mut srv = Server::new(handle::CHANNEL, handle::I3C_IRQ, target);
    pw_log::info!("I3C server ready on bus 2");
    i3c_server_runtime::run(handle::WG, signals::I3C, &mut srv)
        .map_err(|_| "i3c server runtime stopped")
}

#[entry]
fn entry() {
    if let Err(error) = run() {
        pw_log::error!("I3C server failed: {}", error as &str);
        let _ = syscall::debug_shutdown(Err(Error::Internal));
    }
    loop {}
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
