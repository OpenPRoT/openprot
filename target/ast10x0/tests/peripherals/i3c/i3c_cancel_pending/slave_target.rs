// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! I3C target cancel — target side (device B).
//!
//! Pairs with the controller image in `target.rs` (device A); the scenario is
//! chosen at build time, as there.
//!
//! - `sir`: the target stages a response when the controller asks. The
//!   controller never answers the SIR, and then asks the target to cancel the
//!   response, as a server does when the response times out. The target cancels
//!   with `target_cancel_response`, and must be able to stage and send a response
//!   again once the controller enables events again.
//! - `drop`: on the controller's command the target stages a response and masks
//!   its interrupt, so nothing is dispatched while the controller writes a frame
//!   and reads the response. The target then cancels the response, as a server
//!   does when the deadline of a response passes before it has serviced an
//!   interrupt that is already pending. The frame and the read must still be
//!   reported afterwards.

#![no_std]
#![no_main]

use ast10x0_board::{Ast10x0Board, Ast10x0BoardDescriptor};
#[cfg(scenario_drop)]
use ast10x0_peripherals::i3c::{dispatch_i3c_irq, take_target_read_done};
use ast10x0_peripherals::i3c::{
    i3c_ibi_workq_consumer, Ast1060I3c, I3cConfig, I3cController, I3cError, I3cTargetConfig,
    IbiConsumer, IbiWork, Ready,
};
use ast10x0_peripherals::scu::pinctrl;
use codegen as _;
use console_backend::console_backend_write_all;
use cortex_m::peripheral::NVIC;
use entry as _;
use kernel::Kernel;
use target_common::{declare_target, TargetInterface};

pub struct Target {}

/// One driver type serves every bus; the instance is selected at runtime.
type I3cHw = Ast1060I3c<fn(u32)>;
type I3c2Target<'c> = I3cController<'c, I3cHw, Ready>;

/// Bus index under test (PAC `I3c2`, HV pads).
const I3C_BUS: u8 = 2;

/// Private-write opcode that starts a command from the controller.
const CMD_PREFIX: u8 = 0xa5;
/// Command: stage a response and raise the SIR.
#[cfg(scenario_sir)]
const CMD_STAGE: u8 = 0x01;
/// Command: cancel the staged response.
#[cfg(scenario_sir)]
const CMD_CANCEL: u8 = 0x02;
/// Command: stage a response, hold the interrupt, then cancel.
#[cfg(scenario_drop)]
const CMD_ARM: u8 = 0x03;
/// The second and third bytes of the frame the controller writes in `drop`.
#[cfg(scenario_drop)]
const FRAME_MARK: [u8; 2] = [0x10, 0xde];
/// Command: the test is over.
#[cfg(scenario_sir)]
const CMD_DONE: u8 = 0xff;

/// Bytes staged for a read.
const STAGED_LEN: usize = 16;

/// Give the controller time to finish init and open the hot-join ACK window.
const HOT_JOIN_STARTUP_DELAY_SPINS: u32 = 0x1000_0000;
/// Re-raise hot-join while waiting, in case the first request hit the NACK
/// window.
const HOT_JOIN_RETRY_SPINS: u32 = 0x0400_0000;
/// Maximum hot-join retry windows.
const HOT_JOIN_MAX_RETRIES: u32 = 64;
/// Idle spins with no event before the test fails.
const IDLE_LIMIT_SPINS: u32 = 0x0c00_0000;
/// Spins the target holds its interrupt while the controller acts.
#[cfg(scenario_drop)]
const HOLD_SPINS: u32 = 0x0200_0000;
/// Spins to let a restored interrupt run.
#[cfg(scenario_drop)]
const SETTLE_SPINS: u32 = 0x0100_0000;

fn spin_wait(mut cycles: u32) {
    while cycles != 0 {
        core::hint::spin_loop();
        cycles = cycles.wrapping_sub(1);
    }
}

/// Busy-wait used as the driver's yield/delay hook.
fn yield_delay(ns: u32) {
    for _ in 0..(ns / 100) {
        core::hint::spin_loop();
    }
}

/// A number for each driver error, so a log line names the error without
/// formatting it: 1 `Access`, 2 `Timeout`, 3 `Busy`, 8 `IoError`, 0xff other.
fn error_code(error: &I3cError) -> u32 {
    match error {
        I3cError::Access => 1,
        I3cError::Timeout => 2,
        I3cError::Busy => 3,
        I3cError::IoError => 8,
        _ => 0xff,
    }
}

/// Build the configuration in its own frame so builder temporaries are freed
/// on return: the kernel bootstrap stack is only 2 KiB.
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

/// Raise Hot-Join until the controller assigns the dynamic address.
#[inline(never)]
fn join_bus(
    ctrl: &mut I3c2Target<'_>,
    ibi_cons: &mut IbiConsumer,
    startup_delay: u32,
) -> Result<(), &'static str> {
    spin_wait(startup_delay);
    pw_log::info!("raising hot-join; waiting for dynamic address assignment...");
    if let Err(error) = ctrl.target_raise_hot_join() {
        pw_log::error!(
            "target_raise_hot_join failed: code={}",
            error_code(&error) as u32
        );
    }

    let mut spins = 0u32;
    let mut retries = 0u32;
    loop {
        let Some(work) = ibi_cons.dequeue() else {
            core::hint::spin_loop();
            spins = spins.wrapping_add(1);
            if spins & (HOT_JOIN_RETRY_SPINS - 1) == 0 {
                retries = retries.saturating_add(1);
                if retries > HOT_JOIN_MAX_RETRIES {
                    return Err("hot-join: no dynamic address assigned");
                }
                pw_log::info!("[DBG] retry hot-join, attempt {}", retries as u32);
                if let Err(error) = ctrl.target_raise_hot_join() {
                    pw_log::error!(
                        "target_raise_hot_join failed: code={}",
                        error_code(&error) as u32
                    );
                }
            }
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::TargetDaAssignment => {
                if let Some(da) = ctrl.target_dynamic_address() {
                    pw_log::info!("[IBI] dyn addr 0x{:02x} assigned by master", da as u32);
                }
                ctrl.target_on_dynamic_address_assigned();
                return Ok(());
            }
            IbiWork::HotJoin => pw_log::info!("[IBI] hotjoin"),
            IbiWork::Sirq { addr, len, .. } => {
                pw_log::info!("[IBI] SIRQ from 0x{:02x} len {}", addr as u32, len as u32);
            }
            IbiWork::TargetMasterWrite { len, .. } => {
                pw_log::info!("[IBI] TargetMasterWrite len {} before DA", len as u32);
            }
        }
    }
}

/// Log the slave event control register (`I3CD038`). Its bit 0 enables the SIR.
fn log_event_ctrl(label: u32) {
    // SAFETY: the pointer is the fixed address of the I3C2 register block, and
    // the read has no side effects.
    let regs = unsafe { &*ast1060_pac::I3c2::ptr() };
    pw_log::info!(
        "OBSERVE slv_event_ctrl[{}]={:08x}",
        label as u32,
        regs.i3cd038().read().bits() as u32
    );
}

/// Stage the 16 bytes 0, 1, 2, ... as the response to the next read. This also
/// raises the SIR.
fn stage(ctrl: &mut I3c2Target<'_>) -> Result<(), &'static str> {
    let mut payload = [0u8; STAGED_LEN];
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte = u8::try_from(index).unwrap_or(0);
    }
    log_event_ctrl(1);
    match ctrl.target_stage_response(&payload) {
        Ok(()) => {
            pw_log::info!("[EVT] response staged");
            Ok(())
        }
        Err(error) => {
            pw_log::error!("stage failed: code={}", error_code(&error) as u32);
            log_event_ctrl(9);
            Err("stage failed")
        }
    }
}

/// Log how a cancel ended.
fn log_cancel(result: &Result<(), I3cError>) {
    match result {
        Ok(()) => pw_log::info!("OBSERVE cancel ok"),
        Err(error) => pw_log::info!("OBSERVE cancel err code={}", error_code(error) as u32),
    }
}

/// Cancel the staged response, as a server does when it times out. The
/// unanswered SIR leaves the event enables of the target cleared; only the
/// controller sets them again, with ENEC.
#[cfg(scenario_sir)]
fn cancel(ctrl: &mut I3c2Target<'_>) -> Result<(), &'static str> {
    log_event_ctrl(2);
    let result = ctrl.target_cancel_response();
    log_cancel(&result);
    log_event_ctrl(3);
    result.map_err(|_| "cancel failed")
}

/// Stage a response, hold the interrupt while the controller writes a frame and
/// reads the response, cancel, and check what the target kept.
#[cfg(scenario_drop)]
#[inline(never)]
fn hold_and_cancel(
    ctrl: &mut I3c2Target<'_>,
    ibi_cons: &mut IbiConsumer,
) -> Result<(), &'static str> {
    stage(ctrl)?;
    NVIC::mask(ast1060_pac::Interrupt::i3c2);
    pw_log::info!("[EVT] interrupt held; the controller acts now");
    spin_wait(HOLD_SPINS);

    let result = ctrl.target_cancel_response();
    log_cancel(&result);

    // SAFETY: the handler is registered and the hardware is initialized.
    unsafe { NVIC::unmask(ast1060_pac::Interrupt::i3c2) };
    spin_wait(SETTLE_SPINS);
    // Dispatch once more, whatever the handler already did.
    dispatch_i3c_irq(2);

    let mut frame_kept = false;
    while let Some(work) = ibi_cons.dequeue() {
        if let IbiWork::TargetMasterWrite { len, data, .. } = work {
            let mark = (data.get(1).copied(), data.get(2).copied());
            pw_log::info!(
                "[EVT] TargetMasterWrite len={} after the cancel",
                len as u32
            );
            if mark == (Some(FRAME_MARK[0]), Some(FRAME_MARK[1])) {
                frame_kept = true;
            }
        }
    }
    let read_kept = take_target_read_done(2);
    pw_log::info!(
        "CHECK frame_kept={} read_kept={}",
        frame_kept as u32,
        read_kept as u32
    );
    if !frame_kept {
        return Err("the cancel lost the frame the controller wrote");
    }
    if !read_kept {
        return Err("the cancel lost the read of the staged response");
    }
    result.map_err(|_| "cancel failed")
}

#[inline(never)]
fn run_target() -> Result<(), &'static str> {
    pw_log::info!("####### I3C cancel test, target #######");

    let board = Ast10x0Board::new(Ast10x0BoardDescriptor {
        pinctrl_groups: &[pinctrl::PINCTRL_HVI3C2],
        i2c_buses: &[],
    });
    // SAFETY: single call at boot with exclusive access to the board.
    unsafe { board.init() }.map_err(|_| "board init failed")?;

    let mut config = build_config()?;
    // SAFETY: the test owns I3C bus 2 and uses the matching PAC blocks.
    let hw = unsafe { I3cHw::new(I3C_BUS, yield_delay) }.ok_or("invalid I3C bus index")?;
    let mut ctrl = I3cController::new(hw, &mut config)
        .start()
        .map_err(|_| "controller start failed")?;
    let bus = ctrl.bus_num() as usize;
    let mut ibi_cons = i3c_ibi_workq_consumer(bus).ok_or("IBI consumer unavailable")?;

    // SAFETY: the handler is registered and the hardware is initialized.
    unsafe { NVIC::unmask(ast1060_pac::Interrupt::i3c2) };

    join_bus(&mut ctrl, &mut ibi_cons, HOT_JOIN_STARTUP_DELAY_SPINS)?;

    let mut spins = 0u32;
    loop {
        let Some(work) = ibi_cons.dequeue() else {
            core::hint::spin_loop();
            spins = spins.saturating_add(1);
            if spins >= IDLE_LIMIT_SPINS {
                return Err("no event from the controller");
            }
            continue;
        };
        spins = 0;
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::TargetMasterWrite { len, data, .. } => {
                let command = match (data.first().copied(), data.get(1).copied()) {
                    (Some(CMD_PREFIX), Some(command)) => command,
                    _ => {
                        pw_log::info!("[EVT] write of {} bytes, not a command", len as u32);
                        continue;
                    }
                };
                pw_log::info!("[EVT] command {:02x}", command as u32);
                #[cfg(scenario_sir)]
                match command {
                    CMD_STAGE => stage(&mut ctrl)?,
                    CMD_CANCEL => cancel(&mut ctrl)?,
                    CMD_DONE => {
                        pw_log::info!("I3C cancel target done");
                        return Ok(());
                    }
                    _ => pw_log::info!("[EVT] unknown command"),
                }
                #[cfg(scenario_drop)]
                match command {
                    CMD_ARM => {
                        hold_and_cancel(&mut ctrl, &mut ibi_cons)?;
                        pw_log::info!("I3C cancel target done");
                        return Ok(());
                    }
                    _ => pw_log::info!("[EVT] unknown command"),
                }
            }
            IbiWork::TargetDaAssignment => pw_log::info!("[EVT] TargetDaAssignment"),
            IbiWork::HotJoin => pw_log::info!("[EVT] hotjoin"),
            IbiWork::Sirq { addr, len, .. } => {
                pw_log::info!("[EVT] SIRQ from 0x{:02x} len {}", addr as u32, len as u32);
            }
        }
    }
}

pub fn i3c2_irq<K: Kernel>(_k: K) {
    ast10x0_peripherals::i3c::dispatch_i3c_irq(2);
}

codegen::declare_kernel_interrupt_handlers!();

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 Kernel I3C cancel (target)";

    fn main() -> ! {
        let sentinel: &[u8] = match run_target() {
            Ok(()) => b"TEST_RESULT:PASS\n",
            Err(error) => {
                pw_log::error!("I3C cancel target test failed: {}", error as &str);
                b"TEST_RESULT:FAIL\n"
            }
        };
        if console_backend_write_all(sentinel).is_err() {
            pw_log::error!("failed to write target test result sentinel");
        }
        #[expect(clippy::empty_loop)]
        loop {}
    }
}

declare_target!(Target);
