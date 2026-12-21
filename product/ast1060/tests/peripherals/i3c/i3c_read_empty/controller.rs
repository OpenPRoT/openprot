// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! I3C private read with nothing staged — controller side (device A).
//!
//! Runs on the AST1060 Test Harness with I3C **bus 2** (PAC `I3c2`) wired
//! between device A and device B on the HV pads (`PINCTRL_HVI3C2`). Load the
//! `:target` image on device B.
//!
//! The test observes what a private read does when the target has staged no
//! response. After the target gets a dynamic address, this controller:
//!
//! 1. reads from the target three times while nothing is staged (step 1);
//! 2. asks the target to stage a response with a private write, takes the
//!    IBI the target raises, and reads the response (step 2, the control: the
//!    read path works after the empty reads);
//! 3. reads twice more while nothing is staged again (step 3);
//! 4. tells the target the test is over.
//!
//! Each empty read logs an `OBSERVE` line with the length the driver returned,
//! or the code of the driver error (see `error_code`). The target answers a
//! read with nothing staged with an address NACK, so every empty read must
//! fail with `AddressNack`. The test fails when an empty read ends any other
//! way, when the dynamic address is not assigned, when the control read does
//! not return the staged bytes, or when a step does not finish.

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

/// PID of the peer target (matches the `:target` image).
const KNOWN_PID: u64 = 0x07ec_a003_2000;
/// Dynamic address the controller assigns to the target.
const DYN_ADDR: u8 = 8;

/// Private-write opcode that starts a command to the target.
const CMD_PREFIX: u8 = 0xa5;
/// Command: stage a response and raise the IBI.
const CMD_STAGE: u8 = 0x01;
/// Command: the test is over.
const CMD_DONE: u8 = 0xff;

/// Bytes the target stages for the control read.
const STAGED_LEN: usize = 16;
/// Bytes the controller asks for on every read.
const READ_LEN: usize = 64;

/// Empty reads before and after the control read.
const EMPTY_READS_BEFORE: u32 = 3;
const EMPTY_READS_AFTER: u32 = 2;

/// Idle spins to wait for the target to get a dynamic address (hot-join).
const MAX_WAIT_SPINS: u32 = 0x1000_0000;
/// Idle spins to wait for the IBI the target raises after `CMD_STAGE`.
const MAX_IBI_WAIT_SPINS: u32 = 0x0800_0000;
/// Pause so the target finishes its address setup before the first read.
const SETTLE_SPINS: u32 = 0x0100_0000;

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
/// formatting it. 0xff is any variant not listed here.
///
/// 1 `NoDatPos`, 2 `NoMsgs`, 3 `TooManyMsgs`, 4 `InvalidArgs`, 5 `Timeout`,
/// 6 `NoSuchDev`, 7 `Access`, 8 `IoError`, 9 `Invalid`, 10 `RespError`,
/// 11 `DaaNack`, 12 `AddressNack`, 13 `AddrInUse`, 14 `AddrExhausted`,
/// 15 `NoFreeSlot`, 16 `DevNotFound`, 17 `DevAlreadyAttached`,
/// 18 `InvalidParam`, 19 `CccError`, 20 `Busy`, 21 `Other`.
fn error_code(error: &I3cError) -> u32 {
    match error {
        I3cError::NoDatPos => 1,
        I3cError::NoMsgs => 2,
        I3cError::TooManyMsgs => 3,
        I3cError::InvalidArgs => 4,
        I3cError::Timeout => 5,
        I3cError::NoSuchDev => 6,
        I3cError::Access => 7,
        I3cError::IoError => 8,
        I3cError::Invalid => 9,
        I3cError::RespError => 10,
        I3cError::DaaNack => 11,
        I3cError::AddressNack => 12,
        I3cError::AddrInUse => 13,
        I3cError::AddrExhausted => 14,
        I3cError::NoFreeSlot => 15,
        I3cError::DevNotFound => 16,
        I3cError::DevAlreadyAttached => 17,
        I3cError::InvalidParam => 18,
        I3cError::CccError(_) => 19,
        I3cError::Busy => 20,
        I3cError::Other => 21,
        #[allow(unreachable_patterns)]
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

/// Read-only register snapshot (never pops a queue), logged after an empty
/// read fails so a later reader can see the controller state.
fn dump_i3c2(label: u32) {
    // SAFETY: the pointer is the fixed address of the I3C2 register block, and
    // the reads have no side effects.
    let regs = unsafe { &*ast1060_pac::I3c2::ptr() };
    let status = regs.i3cd03c().read().bits();
    let queue = regs.i3cd04c().read().bits();
    pw_log::info!(
        "[DUMP{}] status={:08x} queue={:08x}",
        label as u32,
        status as u32,
        queue as u32
    );
}

/// One private read with nothing staged. Returns whether the driver reported
/// an address NACK, which is the expected outcome.
#[inline(never)]
fn observe_empty_read(ctrl: &mut I3c2Controller<'_, '_>, step: u32, attempt: u32) -> bool {
    let mut rx = [0u8; READ_LEN];
    match ctrl.priv_read(KNOWN_PID, &mut rx) {
        Ok(len) => {
            let first = rx.first().copied().unwrap_or(0);
            pw_log::info!(
                "OBSERVE step{}.{} read ok len={} first_byte={:02x}",
                step as u32,
                attempt as u32,
                len as u32,
                first as u32
            );
            false
        }
        Err(error) => {
            pw_log::info!(
                "OBSERVE step{}.{} read err code={}",
                step as u32,
                attempt as u32,
                error_code(&error) as u32
            );
            dump_i3c2(step * 10 + attempt);
            matches!(error, I3cError::AddressNack)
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
            spins = spins.wrapping_add(1);
            if spins >= MAX_WAIT_SPINS {
                return Err("timed out waiting for hot-join");
            }
            continue;
        };
        spins = 0;
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::HotJoin => {
                pw_log::info!("[IBI] hotjoin");
                ctrl.handle_hot_join()
                    .map_err(|_| "handle_hot_join failed")?;
                match ctrl.assign_dynamic_address(DYN_ADDR) {
                    Ok(da) => {
                        pw_log::info!("DA assigned: 0x{:02x}", da as u32);
                        return Ok(());
                    }
                    Err(error) => {
                        pw_log::error!(
                            "assign_dynamic_address failed: code={}",
                            error_code(&error) as u32
                        );
                        return Err("assign_dynamic_address failed");
                    }
                }
            }
            IbiWork::Sirq { addr, .. } => {
                pw_log::info!("[IBI] SIRQ from 0x{:02x} before DA", addr as u32);
            }
            IbiWork::TargetDaAssignment => pw_log::info!("[IBI] TargetDaAssignment"),
            IbiWork::TargetMasterWrite { len, .. } => {
                pw_log::info!("[IBI] TargetMasterWrite len {}", len as u32);
            }
        }
    }
}

/// Send a command to the target as a 4-byte private write.
#[inline(never)]
fn send_command(ctrl: &mut I3c2Controller<'_, '_>, command: u8) -> Result<(), &'static str> {
    let mut frame = [CMD_PREFIX, command, 0, 0];
    ctrl.priv_write(KNOWN_PID, &mut frame).map_err(|error| {
        pw_log::error!("command write failed: code={}", error_code(&error) as u32);
        "command write failed"
    })
}

/// Take the IBI the target raises for a staged response, then read it.
#[inline(never)]
fn read_staged_response(
    ctrl: &mut I3c2Controller<'_, '_>,
    ibi_cons: &mut IbiConsumer,
) -> Result<(), &'static str> {
    let mut spins = 0u32;
    loop {
        let Some(work) = ibi_cons.dequeue() else {
            core::hint::spin_loop();
            spins = spins.wrapping_add(1);
            if spins >= MAX_IBI_WAIT_SPINS {
                return Err("timed out waiting for the IBI of the staged response");
            }
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::Sirq { addr, len, .. } => {
                pw_log::info!("[IBI] SIRQ from 0x{:02x} len {}", addr as u32, len as u32);
                ctrl.acknowledge_ibi(addr)
                    .map_err(|_| "acknowledge_ibi failed")?;
                let mut rx = [0u8; READ_LEN];
                let read_len = ctrl.priv_read(KNOWN_PID, &mut rx).map_err(|error| {
                    pw_log::error!("control read failed: code={}", error_code(&error) as u32);
                    "control read failed"
                })?;
                pw_log::info!("OBSERVE step2 control read ok len={}", read_len as u32);
                if read_len as usize != STAGED_LEN {
                    return Err("control read returned the wrong length");
                }
                // The target stages the bytes 0, 1, 2, ...
                for (index, byte) in rx.iter().take(STAGED_LEN).enumerate() {
                    if usize::from(*byte) != index {
                        return Err("control read returned the wrong bytes");
                    }
                }
                return Ok(());
            }
            other => {
                let _ = other;
                pw_log::info!("[IBI] other event while waiting for the staged response");
            }
        }
    }
}

#[inline(never)]
fn run_controller() -> Result<(), &'static str> {
    pw_log::info!("####### I3C empty-read test, controller #######");
    pw_log::info!(
        "error codes: 1 NoDatPos 2 NoMsgs 3 TooManyMsgs 4 InvalidArgs 5 Timeout 6 NoSuchDev 7 Access 8 IoError"
    );
    pw_log::info!(
        "error codes: 9 Invalid 10 RespError 11 DaaNack 12 AddressNack 13 AddrInUse 20 Busy 21 Other 255 unlisted"
    );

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

    pw_log::info!("step 1: reads with nothing staged");
    let mut not_nacked = 0u32;
    for attempt in 0..EMPTY_READS_BEFORE {
        if !observe_empty_read(&mut ctrl, 1, attempt) {
            not_nacked = not_nacked.saturating_add(1);
        }
    }

    pw_log::info!("step 2: stage a response, then read it");
    send_command(&mut ctrl, CMD_STAGE)?;
    read_staged_response(&mut ctrl, &mut ibi_cons)?;

    pw_log::info!("step 3: reads with nothing staged again");
    for attempt in 0..EMPTY_READS_AFTER {
        if !observe_empty_read(&mut ctrl, 3, attempt) {
            not_nacked = not_nacked.saturating_add(1);
        }
    }

    send_command(&mut ctrl, CMD_DONE)?;
    if not_nacked != 0 {
        pw_log::error!(
            "{} empty reads did not end in an address NACK",
            not_nacked as u32
        );
        return Err("an empty read did not end in an address NACK");
    }
    pw_log::info!("I3C empty-read test done");
    Ok(())
}

pub fn i3c2_irq<K: Kernel>(_k: K) {
    ast1060_peripherals::i3c::dispatch_i3c_irq(2);
}

codegen::declare_kernel_interrupt_handlers!();

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 Kernel I3C empty read (controller)";

    fn main() -> ! {
        let sentinel: &[u8] = match run_controller() {
            Ok(()) => b"TEST_RESULT:PASS\n",
            Err(error) => {
                pw_log::error!("I3C empty-read controller test failed: {}", error as &str);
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
