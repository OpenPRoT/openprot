// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! I3C target address change test, controller side (device A).
//!
//! Runs on the AST1060 Test Harness with I3C **bus 2** (PAC `I3c2`) wired between
//! device A and device B on the **HV** pads (`PINCTRL_HVI3C2`). Load the `:slave`
//! image on device B.
//!
//! The controller answers the target's Hot-Join with dynamic address 8 and runs
//! some IBI exchanges at that address: the target raises an IBI, and the controller
//! reads the target's data and writes its own. It then moves the target to address 9
//! with SETNEWDA and runs the same exchanges again, expecting the IBIs from address 9.

#![no_std]
#![no_main]

use ast1060_board::{Ast10x0Board, Ast10x0BoardDescriptor};
use ast1060_peripherals::i3c::{
    i3c_ibi_workq_consumer, Ast1060I3c, I3cConfig, I3cController, IbiWork, Ready,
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
type I3c2Controller<'c> = I3cController<'c, I3cHw, Ready>;

/// Bus index under test (PAC `I3c2`, HV pads).
const I3C_BUS: u8 = 2;

/// PID of the target, which the `:slave` image presents.
const KNOWN_PID: u64 = 0x07ec_a003_2000;

/// The dynamic address the target gets first, and the one SETNEWDA moves it to.
const FIRST_DA: u8 = 8;
const NEW_DA: u8 = 9;

/// Exchanges at each address.
const EXCHANGES_BEFORE: u32 = 3;
const EXCHANGES_AFTER: u32 = 3;

/// Maximum consecutive idle spins while waiting for IBI work.
const MAX_WAIT_SPINS: u32 = 0x2000_0000;

/// Busy-wait used as the driver's yield/delay hook.
fn yield_delay(ns: u32) {
    for _ in 0..(ns / 100) {
        core::hint::spin_loop();
    }
}

/// Build the configuration in its own frame so the builder temporaries are freed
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

/// One exchange: take the IBI, read what the target staged, and write a frame back.
#[inline(never)]
fn exchange(ctrl: &mut I3c2Controller<'_>, addr: u8) -> Result<(), &'static str> {
    ctrl.acknowledge_ibi(addr)
        .map_err(|_| "acknowledge_ibi failed")?;
    let mut rx = [0u8; 128];
    ctrl.priv_read(KNOWN_PID, &mut rx)
        .map_err(|_| "private read failed")?;
    let mut tx: [u8; 16] = [
        0xde, 0xad, 0xbe, 0xef, 0xca, 0xfe, 0xba, 0xbe, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
        0x88,
    ];
    ctrl.priv_write(KNOWN_PID, &mut tx)
        .map_err(|_| "private write failed")?;
    Ok(())
}

fn run_controller() -> Result<(), &'static str> {
    pw_log::info!("####### I3C address change test: controller #######");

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
    let mut ibi = i3c_ibi_workq_consumer(bus).ok_or("IBI consumer unavailable")?;

    // The kernel vector (system.json5 IRQ 104 -> `i3c2_irq`) is in place and the
    // handler is registered; unmask the line the bus uses.
    // SAFETY: handler registered and hardware initialized (Ready state).
    unsafe { NVIC::unmask(ast1060_pac::Interrupt::i3c2) };

    ctrl.attach_i3c_dev(KNOWN_PID, FIRST_DA, 0)
        .map_err(|_| "attach_i3c_dev failed")?;
    pw_log::info!("controller ready; waiting for the target's Hot-Join");

    let mut done = 0u32;
    let mut spins = 0u32;
    loop {
        let Some(work) = ibi.dequeue() else {
            core::hint::spin_loop();
            spins = spins.wrapping_add(1);
            if spins >= MAX_WAIT_SPINS {
                return Err("timed out waiting for IBI work");
            }
            continue;
        };
        // Measure consecutive idle time only.
        spins = 0;
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::HotJoin => {
                ctrl.handle_hot_join()
                    .map_err(|_| "handle_hot_join failed")?;
                ctrl.assign_dynamic_address(FIRST_DA)
                    .map_err(|_| "assign_dynamic_address failed")?;
                pw_log::info!("target joined; address {} assigned", FIRST_DA as u32);
            }
            IbiWork::Sirq { addr, .. } => {
                let expected = if done < EXCHANGES_BEFORE {
                    FIRST_DA
                } else {
                    NEW_DA
                };
                if addr != expected {
                    pw_log::error!(
                        "IBI from address {}, expected {}",
                        addr as u32,
                        expected as u32
                    );
                    return Err("IBI from an unexpected address");
                }
                exchange(&mut ctrl, addr)?;
                done += 1;
                pw_log::info!("exchange {} at address {} done", done as u32, addr as u32);

                if done == EXCHANGES_BEFORE {
                    ctrl.set_new_dynamic_address(FIRST_DA, NEW_DA)
                        .map_err(|_| "SETNEWDA failed")?;
                    pw_log::info!("target moved to address {}", NEW_DA as u32);
                }
                if done == EXCHANGES_BEFORE + EXCHANGES_AFTER {
                    pw_log::info!("I3C address change test done (controller)");
                    return Ok(());
                }
            }
            IbiWork::TargetDaAssignment | IbiWork::TargetMasterWrite { .. } => {}
        }
    }
}

pub fn i3c2_irq<K: Kernel>(_k: K) {
    ast1060_peripherals::i3c::dispatch_i3c_irq(2);
}

codegen::declare_kernel_interrupt_handlers!();

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 I3C address change (controller)";

    fn main() -> ! {
        let sentinel: &[u8] = match run_controller() {
            Ok(()) => b"TEST_RESULT:PASS\n",
            Err(error) => {
                pw_log::error!("I3C address change controller failed: {}", error as &str);
                b"TEST_RESULT:FAIL\n"
            }
        };
        if console_backend_write_all(sentinel).is_err() {
            pw_log::error!("failed to write the result sentinel");
        }
        #[expect(clippy::empty_loop)]
        loop {}
    }
}

declare_target!(Target);
