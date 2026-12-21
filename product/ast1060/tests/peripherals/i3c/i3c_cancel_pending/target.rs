// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! I3C target cancel — controller side (device A).
//!
//! Runs on the AST1060 Test Harness with I3C **bus 2** (PAC `I3c2`) wired
//! between device A and device B on the HV pads (`PINCTRL_HVI3C2`). Load the
//! `:slave_<scenario>` image on device B. The scenario is chosen at build time:
//!
//! - `sir`: this controller rejects the SIRs of the target, so the response the
//!   target stages is never taken. The target cancels it, as a server does when
//!   the response times out. The controller then accepts SIRs again, with
//!   `enable_ibi`, which sends ENEC, and checks that the target can stage and
//!   send a response again.
//! - `drop`: the target stages a response and stops dispatching its interrupt.
//!   This controller writes a frame to the target and reads the staged response.
//!   The target then cancels the response before it dispatches anything, and
//!   checks that the frame and the read are still reported. The target decides
//!   this scenario; this controller only does its transfers.
//!
//! Commands to the target are 4-byte private writes, `[0xa5, command, 0, 0]`.

#![no_std]
#![no_main]

use ast1060_board::{Ast10x0Board, Ast10x0BoardDescriptor};
use ast1060_peripherals::i3c::{
    i3c_ibi_workq_consumer, I3c, I3cConfig, I3cController, I3cError, I3cGlobal, IbiConsumer,
    IbiWork, Ready,
};
use ast1060_peripherals::scu::pinctrl;
use ast1060_peripherals::scu::Scu;
use ast1060_peripherals::Peripherals;
use codegen as _;
use console_backend::console_backend_write_all;
use cortex_m::peripheral::NVIC;
use entry as _;
use kernel::Kernel;
use target_common::{declare_target, TargetInterface};

pub struct Target {}

/// One driver type serves every bus; the instance is selected at runtime.
type I3cHw<'s> = I3c<'s, ast1060_pac::I3c2, fn(u32)>;
type I3c2Controller<'c, 's> = I3cController<'c, I3cHw<'s>, Ready>;

/// PID of the peer target (matches the `:slave_<scenario>` image).
const KNOWN_PID: u64 = 0x07ec_a003_2000;
/// Dynamic address the controller assigns to the target.
const DYN_ADDR: u8 = 8;

/// Private-write opcode that starts a command to the target.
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
/// First bytes of the frame the `drop` scenario writes.
#[cfg(scenario_drop)]
const FRAME: [u8; 8] = [CMD_PREFIX, 0x10, 0xde, 0xad, 0xbe, 0xef, 0x11, 0x22];
/// Command: the test is over.
#[cfg(scenario_sir)]
const CMD_DONE: u8 = 0xff;

/// The mandatory data byte of the target's SIR (`I3cTargetConfig`).
#[cfg(scenario_sir)]
const IBI_MDB: u8 = 0xae;

/// Bytes the target stages for a read.
const STAGED_LEN: usize = 16;
/// Bytes the controller asks for on every read.
const READ_LEN: usize = 64;

/// The SIR reject bit of a device address table entry (`DEV_ADDR_TABLE_SIR_REJECT`).
#[cfg(scenario_sir)]
const DAT_SIR_REJECT: u32 = 1 << 13;

/// Idle spins to wait for the target's Hot-Join.
const MAX_WAIT_SPINS: u32 = 0x1000_0000;
/// Idle spins to wait for the SIR of a staged response.
const MAX_IBI_WAIT_SPINS: u32 = 0x0800_0000;
/// Pause so the target finishes its address setup before the first transfer.
const SETTLE_SPINS: u32 = 0x0100_0000;
/// Idle spins during which the controller rejects the target's SIR.
#[cfg(scenario_sir)]
const SIR_WAIT_SPINS: u32 = 0x0200_0000;
/// Idle spins to let the target finish its cancel.
#[cfg(scenario_sir)]
const CANCEL_WAIT_SPINS: u32 = 0x0100_0000;

/// Busy-wait used as the driver's yield/delay hook.
fn yield_delay(ns: u32) {
    for _ in 0..(ns / 100) {
        core::hint::spin_loop();
    }
}

fn spin_wait(mut cycles: u32) {
    while cycles != 0 {
        core::hint::spin_loop();
        cycles = cycles.wrapping_sub(1);
    }
}

/// A number for each driver error, so a log line names the error without
/// formatting it: 5 `Timeout`, 10 `RespError`, 12 `AddressNack`, 13
/// `AddrInUse`, 0xff any other.
fn error_code(error: &I3cError) -> u32 {
    match error {
        I3cError::Timeout => 5,
        I3cError::RespError => 10,
        I3cError::AddressNack => 12,
        I3cError::AddrInUse => 13,
        _ => 0xff,
    }
}

/// Build the configuration in its own frame so builder temporaries are freed
/// on return: the kernel bootstrap stack is only 2 KiB.
#[inline(never)]
fn build_config() -> Result<I3cConfig, &'static str> {
    let mut config = I3cConfig::new()
        .core_clk_hz(200_000_000)
        .secondary(false)
        .i2c_scl_hz(1_000_000)
        .i3c_scl_hz(12_500_000)
        .i3c_pp_scl_hi_period_ns(250)
        .i3c_pp_scl_lo_period_ns(250)
        .i3c_od_scl_hi_period_ns(0)
        .i3c_od_scl_lo_period_ns(0)
        .sda_tx_hold_ns(20);
    config.init_runtime_fields();
    config
        .validate_clock()
        .map_err(|_| "invalid clock configuration")?;
    Ok(config)
}

/// Reject, or accept again, the SIRs of the device in slot 0 of the device
/// address table, which is the target this test attached. Unlike `disable_ibi`,
/// this does not send DISEC, so the target still tries to raise its SIR.
#[cfg(scenario_sir)]
fn set_sir_reject(reject: bool) {
    // SAFETY: the pointer is the fixed address of the I3C2 register block, and
    // the test owns the bus. Entry 0 holds the target attached below.
    let regs = unsafe { &*ast1060_pac::I3c2::ptr() };
    let mut entry = regs.i3cd280().read().bits();
    if reject {
        entry |= DAT_SIR_REJECT;
    } else {
        entry &= !DAT_SIR_REJECT;
    }
    // SAFETY: a plain write of the device address table entry read above.
    regs.i3cd280().write(|w| unsafe { w.bits(entry) });
}

/// Handle a Hot-Join: assign the target its dynamic address.
fn join_target(ctrl: &mut I3c2Controller<'_, '_>) -> Result<(), &'static str> {
    pw_log::info!("[IBI] hotjoin");
    ctrl.handle_hot_join()
        .map_err(|_| "handle_hot_join failed")?;
    match ctrl.assign_dynamic_address(DYN_ADDR) {
        Ok(da) => {
            pw_log::info!("DA assigned: 0x{:02x}", da as u32);
            Ok(())
        }
        Err(error) => {
            pw_log::error!(
                "assign_dynamic_address failed: code={}",
                error_code(&error) as u32
            );
            Err("assign_dynamic_address failed")
        }
    }
}

/// Wait for the target's Hot-Join and assign its dynamic address.
#[inline(never)]
fn wait_for_dynamic_address(
    ctrl: &mut I3c2Controller<'_, '_>,
    ibi_cons: &mut IbiConsumer,
) -> Result<(), &'static str> {
    let mut spins = 0u32;
    loop {
        let Some(work) = ibi_cons.dequeue() else {
            core::hint::spin_loop();
            spins = spins.saturating_add(1);
            if spins >= MAX_WAIT_SPINS {
                return Err("timed out waiting for hot-join");
            }
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::HotJoin => return join_target(ctrl),
            _ => pw_log::info!("[IBI] other event before DA"),
        }
    }
}

/// Send a command to the target as a 4-byte private write.
#[cfg(scenario_sir)]
#[inline(never)]
fn send_command(ctrl: &mut I3c2Controller<'_, '_>, command: u8) -> Result<(), &'static str> {
    let mut frame = [CMD_PREFIX, command, 0, 0];
    ctrl.priv_write(KNOWN_PID, &mut frame).map_err(|error| {
        pw_log::error!("command write failed: code={}", error_code(&error) as u32);
        "command write failed"
    })
}

/// Serve the bus for `spins` idle spins, logging what the target raises.
#[cfg(scenario_sir)]
#[inline(never)]
fn service_bus(
    ctrl: &mut I3c2Controller<'_, '_>,
    ibi_cons: &mut IbiConsumer,
    spins: u32,
) -> Result<(), &'static str> {
    let mut idle = 0u32;
    while idle < spins {
        let Some(work) = ibi_cons.dequeue() else {
            core::hint::spin_loop();
            idle = idle.saturating_add(1);
            continue;
        };
        idle = 0;
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::HotJoin => join_target(ctrl)?,
            IbiWork::Sirq { addr, .. } => {
                pw_log::info!(
                    "[IBI] SIRQ from 0x{:02x} while serving the bus",
                    addr as u32
                );
            }
            _ => pw_log::info!("[IBI] other event while serving the bus"),
        }
    }
    Ok(())
}

/// Wait for the SIR of a staged response and acknowledge it.
#[inline(never)]
fn wait_for_sirq(
    ctrl: &mut I3c2Controller<'_, '_>,
    ibi_cons: &mut IbiConsumer,
) -> Result<(), &'static str> {
    let mut spins = 0u32;
    loop {
        let Some(work) = ibi_cons.dequeue() else {
            core::hint::spin_loop();
            spins = spins.saturating_add(1);
            if spins >= MAX_IBI_WAIT_SPINS {
                return Err("timed out waiting for the SIR of the staged response");
            }
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::Sirq { addr, len, .. } => {
                pw_log::info!("[IBI] SIRQ from 0x{:02x} len {}", addr as u32, len as u32);
                return ctrl
                    .acknowledge_ibi(addr)
                    .map_err(|_| "acknowledge_ibi failed");
            }
            IbiWork::HotJoin => join_target(ctrl)?,
            _ => pw_log::info!("[IBI] other event while waiting for the SIR"),
        }
    }
}

/// Read the staged response and check its bytes.
#[inline(never)]
fn read_response(ctrl: &mut I3c2Controller<'_, '_>) -> Result<(), &'static str> {
    let mut rx = [0u8; READ_LEN];
    let len = ctrl.priv_read(KNOWN_PID, &mut rx).map_err(|error| {
        pw_log::error!("read failed: code={}", error_code(&error) as u32);
        "read failed"
    })?;
    pw_log::info!("OBSERVE read ok len={}", len as u32);
    if len as usize != STAGED_LEN {
        return Err("the read returned the wrong length");
    }
    // The target stages the bytes 0, 1, 2, ...
    for (index, byte) in rx.iter().take(STAGED_LEN).enumerate() {
        if usize::from(*byte) != index {
            return Err("the read returned the wrong bytes");
        }
    }
    Ok(())
}

/// The controller rejects the SIR of the target: the target cancels the
/// staged response, and must be able to send again afterwards.
#[cfg(scenario_sir)]
#[inline(never)]
fn run_scenario(
    ctrl: &mut I3c2Controller<'_, '_>,
    ibi_cons: &mut IbiConsumer,
) -> Result<(), &'static str> {
    pw_log::info!("step 1: reject the SIRs of the target, then have it stage a response");
    set_sir_reject(true);
    send_command(ctrl, CMD_STAGE)?;
    service_bus(ctrl, ibi_cons, SIR_WAIT_SPINS)?;

    pw_log::info!("step 2: have the target cancel the staged response");
    send_command(ctrl, CMD_CANCEL)?;
    service_bus(ctrl, ibi_cons, CANCEL_WAIT_SPINS)?;

    pw_log::info!("step 3: accept SIRs again and have the target stage a response again");
    set_sir_reject(false);
    // The target keeps its SIR enable only while the controller has events
    // enabled, so a controller that takes SIRs again enables them again.
    ctrl.enable_ibi(DYN_ADDR, IBI_MDB).map_err(|error| {
        pw_log::error!("enable_ibi failed: code={}", error_code(&error) as u32);
        "enable_ibi failed"
    })?;
    send_command(ctrl, CMD_STAGE)?;
    wait_for_sirq(ctrl, ibi_cons)?;
    read_response(ctrl)?;

    send_command(ctrl, CMD_DONE)
}

/// The target holds its interrupt while this controller writes a frame and
/// reads the staged response. The target judges the result.
#[cfg(scenario_drop)]
#[inline(never)]
fn run_scenario(
    ctrl: &mut I3c2Controller<'_, '_>,
    ibi_cons: &mut IbiConsumer,
) -> Result<(), &'static str> {
    pw_log::info!("step 1: have the target stage a response and hold its interrupt");
    let mut command = [CMD_PREFIX, CMD_ARM, 0, 0];
    ctrl.priv_write(KNOWN_PID, &mut command).map_err(|error| {
        pw_log::error!("command write failed: code={}", error_code(&error) as u32);
        "command write failed"
    })?;
    // The SIR of the staged response shows that the target is holding.
    wait_for_sirq(ctrl, ibi_cons)?;

    pw_log::info!("step 2: write a frame, then read the staged response");
    let mut frame = FRAME;
    ctrl.priv_write(KNOWN_PID, &mut frame).map_err(|error| {
        pw_log::error!("frame write failed: code={}", error_code(&error) as u32);
        "frame write failed"
    })?;
    read_response(ctrl)
}

#[inline(never)]
fn run_controller() -> Result<(), &'static str> {
    pw_log::info!("####### I3C cancel test, controller #######");

    let p = Peripherals::take().ok_or("peripherals already taken")?;

    let scu = Scu::new(p.scu);

    let global = I3cGlobal::new(p.i3cglobal);

    let board = Ast10x0Board::new(Ast10x0BoardDescriptor {
        pinctrl_groups: &[pinctrl::PINCTRL_HVI3C2],
        i2c_buses: &[],
    });
    board.init(&scu);

    let mut config = build_config()?;
    let hw = I3cHw::new(p.i3c2, &scu, &global).with_yield(yield_delay as fn(u32));
    let mut ctrl = I3cController::new(hw, &mut config)
        .start()
        .map_err(|_| "controller start failed")?;
    let bus = ctrl.bus_num() as usize;
    let mut ibi_cons = i3c_ibi_workq_consumer(bus).ok_or("IBI consumer unavailable")?;

    // SAFETY: the handler is registered and the hardware is initialized.
    unsafe { NVIC::unmask(ast1060_pac::Interrupt::i3c2) };

    ctrl.attach_i3c_dev(KNOWN_PID, DYN_ADDR, 0)
        .map_err(|_| "attach_i3c_dev failed")?;

    wait_for_dynamic_address(&mut ctrl, &mut ibi_cons)?;
    spin_wait(SETTLE_SPINS);

    run_scenario(&mut ctrl, &mut ibi_cons)?;
    pw_log::info!("I3C cancel test, controller done");
    Ok(())
}

pub fn i3c2_irq<K: Kernel>(_k: K) {
    ast1060_peripherals::i3c::dispatch_i3c_irq(2);
}

codegen::declare_kernel_interrupt_handlers!();

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 Kernel I3C cancel (controller)";

    fn main() -> ! {
        let sentinel: &[u8] = match run_controller() {
            Ok(()) => b"TEST_RESULT:PASS\n",
            Err(error) => {
                pw_log::error!("I3C cancel controller test failed: {}", error as &str);
                b"TEST_RESULT:FAIL\n"
            }
        };
        if console_backend_write_all(sentinel).is_err() {
            pw_log::error!("failed to write controller test result sentinel");
        }
        #[expect(clippy::empty_loop)]
        loop {}
    }
}

declare_target!(Target);
