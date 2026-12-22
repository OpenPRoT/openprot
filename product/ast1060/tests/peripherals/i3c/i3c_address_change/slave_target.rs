// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! I3C target address change test, target side (device B).
//!
//! Companion to `target.rs`; runs on I3C **bus 2** (PAC `I3c2`) HV pads. The target
//! raises Hot-Join and gets address 8, then raises IBIs for a few exchanges. The
//! controller moves it to address 9 with SETNEWDA, and the target raises IBIs for
//! the same number of exchanges again.
//!
//! Before it raises each IBI, the target checks the address it reports and the IBI
//! payload it would send. The payload is the mandatory data byte and a PEC that
//! covers the address byte of the IBI, so it has to follow the new address. The
//! expected PEC values are fixed here and do not come from the driver. After the
//! move, the target does not call `target_on_dynamic_address_assigned` again, as a
//! server built on the I3C facade does not, so the address in its configuration
//! stays at 8 and only the address the interrupt service latched is current.
//!
//! Boot order: this image starts first and keeps raising Hot-Join until the
//! controller image, which the runner uploads after it, answers.

#![no_std]
#![no_main]

use ast1060_board::{Ast10x0Board, Ast10x0BoardDescriptor};
use ast1060_peripherals::i3c::{
    i3c_ibi_workq_consumer, Ast1060I3c, I3cConfig, I3cController, I3cError, I3cTargetConfig,
    IbiConsumer, IbiWork, Ready,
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

/// The IBI mandatory data byte of this target's configuration.
const MDB: u8 = 0xae;

/// The addresses the controller gives this target, in order.
const FIRST_DA: u8 = 8;
const NEW_DA: u8 = 9;

/// The PEC of the IBI payload at each address: CRC-8 with polynomial 0x07 over the
/// IBI address byte, `(address << 1) | 1`, then the mandatory data byte.
const PEC_AT_FIRST_DA: u8 = 0x01;
const PEC_AT_NEW_DA: u8 = 0x2b;

/// Exchanges at each address, as many as the controller runs.
const EXCHANGES_BEFORE: u32 = 3;
const EXCHANGES_AFTER: u32 = 3;

const XFER_DATA_LEN: usize = 16;

/// Give the controller time to finish init and open the hot-join ACK window.
const HOT_JOIN_STARTUP_DELAY_SPINS: u32 = 0x1000_0000;
/// Re-raise hot-join while waiting in case the first request hit the NACK window.
const HOT_JOIN_RETRY_SPINS: u32 = 0x0400_0000;
/// Maximum hot-join retry windows.
const HOT_JOIN_MAX_RETRIES: u32 = 64;
/// Idle spins to wait for a controller write or for the address change.
const WAIT_SPINS: u32 = 0x0400_0000;
/// Time the controller gets to finish addressing the target and to enable its IBIs
/// before the first IBI: a target that raises one sooner is refused. The vendor
/// driver waits a second.
const SETTLE_SPINS: u32 = 0x0200_0000;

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

/// Build the target configuration in its own frame so the builder temporaries are
/// freed on return: the kernel bootstrap stack is only 2 KiB.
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
        .target_config(I3cTargetConfig::new(0, Some(9), MDB));
    config.init_runtime_fields();
    config
        .validate_clock()
        .map_err(|_| "invalid clock configuration")?;
    Ok(config)
}

/// Check the address the target reports and the IBI payload it would send.
fn check_payload(ctrl: &I3c2Controller<'_>, da: u8, pec: u8) -> Result<(), &'static str> {
    let reported = ctrl.target_dynamic_address();
    if reported != Some(da) {
        pw_log::error!(
            "target reports address {}, expected {}",
            reported.unwrap_or(0) as u32,
            da as u32
        );
        return Err("the target does not report the expected address");
    }
    let payload = ctrl.target_ibi_payload();
    if payload != Some([MDB, pec]) {
        let got = payload.unwrap_or([0, 0]);
        pw_log::error!(
            "IBI payload {:02x} {:02x} at address {}, expected {:02x} {:02x}",
            got[0] as u32,
            got[1] as u32,
            da as u32,
            MDB as u32,
            pec as u32
        );
        return Err("the IBI payload PEC does not follow the address");
    }
    Ok(())
}

/// Wait for the controller to write after an IBI.
fn wait_for_master_write(ibi: &mut IbiConsumer) -> Result<(), &'static str> {
    let mut spins = 0u32;
    loop {
        let Some(work) = ibi.dequeue() else {
            core::hint::spin_loop();
            spins = spins.wrapping_add(1);
            if spins >= WAIT_SPINS {
                return Err("master write not received");
            }
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::TargetMasterWrite { .. } => return Ok(()),
            _ => {}
        }
    }
}

/// Wait for the controller to give this target a new address.
fn wait_for_address_change(ibi: &mut IbiConsumer) -> Result<(), &'static str> {
    let mut spins = 0u32;
    loop {
        let Some(work) = ibi.dequeue() else {
            core::hint::spin_loop();
            spins = spins.wrapping_add(1);
            if spins >= WAIT_SPINS {
                // Read-only look at the hardware, for the failure log.
                // SAFETY: this test owns I3C bus 2; the reads pop no queue.
                let regs = unsafe { &*ast1060_pac::I3c2::ptr() };
                pw_log::error!(
                    "dev_addr={:08x} status={:08x}",
                    regs.i3cd004().read().bits() as u32,
                    regs.i3cd03c().read().bits() as u32
                );
                return Err("the address change was not reported");
            }
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::TargetDaAssignment => return Ok(()),
            _ => {}
        }
    }
}

/// Run `count` exchanges at address `da`, checking the IBI payload before each.
#[inline(never)]
fn exchanges(
    ctrl: &mut I3c2Controller<'_>,
    ibi: &mut IbiConsumer,
    da: u8,
    pec: u8,
    count: u32,
) -> Result<(), &'static str> {
    for n in 0..count {
        check_payload(ctrl, da, pec)?;
        let mut data = [0u8; XFER_DATA_LEN];
        for (i, b) in data.iter_mut().enumerate() {
            *b = u8::try_from(i).unwrap_or(0);
        }
        ctrl.target_get_ibi_payload(&mut data).map_err(|e| {
            // 1=Access (no SIR permission yet), 2=Timeout, 0xff=anything else.
            let code: u32 = match e {
                I3cError::Access => 1,
                I3cError::Timeout => 2,
                _ => 0xff,
            };
            pw_log::error!("target_get_ibi_payload failed: code={}", code as u32);
            "target_get_ibi_payload failed"
        })?;
        wait_for_master_write(ibi)?;
        pw_log::info!("exchange {} at address {} done", (n + 1) as u32, da as u32);
    }
    Ok(())
}

fn run_target() -> Result<(), &'static str> {
    pw_log::info!("####### I3C address change test: target #######");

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

    pw_log::info!("raising hot-join; waiting for the first address");
    spin_wait(HOT_JOIN_STARTUP_DELAY_SPINS);
    let _ = ctrl.target_raise_hot_join();

    // Wait for the controller to assign the first address.
    let mut spin_count = 0u32;
    let mut retries = 0u32;
    loop {
        let Some(work) = ibi.dequeue() else {
            core::hint::spin_loop();
            spin_count = spin_count.wrapping_add(1);
            if spin_count & (HOT_JOIN_RETRY_SPINS - 1) == 0 {
                retries += 1;
                if retries > HOT_JOIN_MAX_RETRIES {
                    return Err("hot-join: no dynamic address in time");
                }
                let _ = ctrl.target_raise_hot_join();
            }
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::TargetDaAssignment => {
                spin_wait(SETTLE_SPINS);
                ctrl.target_on_dynamic_address_assigned();
                break;
            }
            _ => {}
        }
    }

    exchanges(
        &mut ctrl,
        &mut ibi,
        FIRST_DA,
        PEC_AT_FIRST_DA,
        EXCHANGES_BEFORE,
    )?;

    wait_for_address_change(&mut ibi)?;
    spin_wait(SETTLE_SPINS);
    pw_log::info!("address changed");
    exchanges(&mut ctrl, &mut ibi, NEW_DA, PEC_AT_NEW_DA, EXCHANGES_AFTER)?;

    pw_log::info!("I3C address change test done (target)");
    Ok(())
}

pub fn i3c2_irq<K: Kernel>(_k: K) {
    ast1060_peripherals::i3c::dispatch_i3c_irq(2);
}

codegen::declare_kernel_interrupt_handlers!();

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 I3C address change (target)";

    fn main() -> ! {
        let sentinel: &[u8] = match run_target() {
            Ok(()) => b"TEST_RESULT:PASS\n",
            Err(error) => {
                pw_log::error!("I3C address change target failed: {}", error as &str);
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
