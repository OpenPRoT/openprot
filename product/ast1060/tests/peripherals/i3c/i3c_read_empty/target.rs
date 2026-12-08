// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! I3C private read with nothing staged — target side (device B).
//!
//! Pairs with the controller image in `controller.rs` (device A). This target joins
//! the bus, takes the dynamic address the controller assigns, and then stages
//! nothing. Every event it sees is logged, so the log shows whether a private
//! read with an empty transmit queue reaches the target at all.
//!
//! The target stages a 16-byte response only when the controller asks with the
//! command write `[0xa5, 0x01, 0, 0]`. It ends the test on `[0xa5, 0xff, 0, 0]`.
//! If no event arrives for a long time, the test fails.

#![no_std]
#![no_main]

use ast1060_board::{Ast10x0Board, Ast10x0BoardDescriptor};
use ast1060_peripherals::i3c::{
    i3c_ibi_workq_consumer, Ast1060I3c, I3cConfig, I3cController, I3cTargetConfig, IbiConsumer,
    IbiWork,
};
use ast1060_peripherals::scu::pinctrl;
use codegen as _;
use console_backend::console_backend_write_all;
use cortex_m::peripheral::NVIC;
use entry as _;
use kernel::Kernel;
use target_common::{declare_target, TargetInterface};

pub struct Target {}

/// One driver type serves every bus; the instance is selected at runtime.
type I3cHw = Ast1060I3c<fn(u32)>;

/// Bus index under test (PAC `I3c2`, HV pads).
const I3C_BUS: u8 = 2;

/// Private-write opcode that starts a command from the controller.
const CMD_PREFIX: u8 = 0xa5;
/// Command: stage a response and raise the IBI.
const CMD_STAGE: u8 = 0x01;
/// Command: the test is over.
const CMD_DONE: u8 = 0xff;

/// Bytes staged for the control read.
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

fn log_hot_join_err(error: ast1060_peripherals::i3c::I3cError) {
    use ast1060_peripherals::i3c::I3cError;
    let code: u32 = match error {
        I3cError::Access => 1,
        I3cError::Timeout => 2,
        I3cError::Busy => 3,
        _ => 0xff,
    };
    pw_log::error!("target_raise_hot_join failed: code={}", code as u32);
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

/// What a command write asks for.
enum Command {
    Stage,
    Done,
    Unknown,
}

fn parse_command(data: &[u8]) -> Command {
    match (data.first().copied(), data.get(1).copied()) {
        (Some(CMD_PREFIX), Some(CMD_STAGE)) => Command::Stage,
        (Some(CMD_PREFIX), Some(CMD_DONE)) => Command::Done,
        _ => Command::Unknown,
    }
}

/// Wait for the controller to assign the dynamic address, raising Hot-Join
/// until it does.
#[inline(never)]
fn join_bus(
    ctrl: &mut I3cController<'_, I3cHw, ast1060_peripherals::i3c::Ready>,
    ibi_cons: &mut IbiConsumer,
) -> Result<(), &'static str> {
    pw_log::info!("waiting before hot-join...");
    spin_wait(HOT_JOIN_STARTUP_DELAY_SPINS);
    pw_log::info!("raising hot-join; waiting for dynamic address assignment...");
    if let Err(error) = ctrl.target_raise_hot_join() {
        log_hot_join_err(error);
    }

    let mut spins = 0u32;
    let mut retries = 0u32;
    loop {
        let Some(work) = ibi_cons.dequeue() else {
            core::hint::spin_loop();
            spins = spins.wrapping_add(1);
            if spins & (HOT_JOIN_RETRY_SPINS - 1) == 0 {
                retries += 1;
                if retries > HOT_JOIN_MAX_RETRIES {
                    return Err("hot-join: no dynamic address assigned");
                }
                pw_log::info!("[DBG] retry hot-join, attempt {}", retries as u32);
                if let Err(error) = ctrl.target_raise_hot_join() {
                    log_hot_join_err(error);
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

#[inline(never)]
fn run_target() -> Result<(), &'static str> {
    pw_log::info!("####### I3C empty-read test, target #######");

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

    join_bus(&mut ctrl, &mut ibi_cons)?;

    // From here the target stages nothing until the controller asks.
    let mut spins = 0u32;
    loop {
        let Some(work) = ibi_cons.dequeue() else {
            core::hint::spin_loop();
            spins = spins.wrapping_add(1);
            if spins >= IDLE_LIMIT_SPINS {
                return Err("no event from the controller");
            }
            continue;
        };
        spins = 0;
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::TargetMasterWrite { len, data, .. } => {
                let first = data.first().copied().unwrap_or(0);
                pw_log::info!(
                    "[EVT] TargetMasterWrite len={} first_byte={:02x}",
                    len as u32,
                    first as u32
                );
                match parse_command(&data) {
                    Command::Stage => {
                        let mut payload = [0u8; STAGED_LEN];
                        for (index, byte) in payload.iter_mut().enumerate() {
                            *byte = u8::try_from(index).unwrap_or(0);
                        }
                        // Stages the bytes and raises the IBI, then waits until
                        // the controller has read them.
                        ctrl.target_get_ibi_payload(&mut payload)
                            .map_err(|_| "target_get_ibi_payload failed")?;
                        pw_log::info!("[EVT] staged response was read by the controller");
                    }
                    Command::Done => {
                        pw_log::info!("I3C empty-read target done");
                        return Ok(());
                    }
                    Command::Unknown => pw_log::info!("[EVT] unknown command write"),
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
    ast1060_peripherals::i3c::dispatch_i3c_irq(2);
}

codegen::declare_kernel_interrupt_handlers!();

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 Kernel I3C empty read (target)";

    fn main() -> ! {
        let sentinel: &[u8] = match run_target() {
            Ok(()) => b"TEST_RESULT:PASS\n",
            Err(error) => {
                pw_log::error!("I3C empty-read target test failed: {}", error as &str);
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
