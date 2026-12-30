// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! I3C register cost probe: CPU cycles (DWT CYCCNT) the kernel spends on the
//! register accesses the AST1060 I3C target needs to answer a read, measured on
//! the real I3C2 block after the driver has brought it up as a target.
//!
//! Experiment only; it uses the PAC directly on purpose.

#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};

use arch_arm_cortex_m as _;
use ast1060_board::{Ast10x0Board, Ast10x0BoardDescriptor};
use ast1060_peripherals::i3c::{
    field_prep, I3c, I3cConfig, I3cController, I3cGlobal, I3cTargetConfig, Tid,
    COMMAND_ATTR_SLAVE_DATA_CMD, COMMAND_PORT_ARG_DATA_LEN, COMMAND_PORT_ATTR, COMMAND_PORT_TID,
};
use ast1060_peripherals::scu::pinctrl;
use ast1060_peripherals::scu::Scu;
use ast1060_peripherals::Peripherals;
use codegen as _;
use console_backend::console_backend_write_all;
use entry as _;
use kernel::Kernel;
use target_common::{declare_target, TargetInterface};

pub struct Target {}

type I3cHw<'s> = I3c<'s, ast1060_pac::I3c2, fn(u32)>;

const DEMCR: usize = 0xe000_edfc;
const DWT_CTRL: usize = 0xe000_1000;
const DWT_CYCCNT: usize = 0xe000_1004;

macro_rules! say {
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let mut line = Line { buf: [0; 192], len: 0 };
        let _ = writeln!(line, $($arg)*);
        let _ = console_backend_write_all(line.buf.get(..line.len).unwrap_or(&[]));
    }};
}

struct Line {
    buf: [u8; 192],
    len: usize,
}

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let n = bytes.len().min(self.buf.len().saturating_sub(self.len));
        if let (Some(dst), Some(src)) = (self.buf.get_mut(self.len..self.len + n), bytes.get(..n)) {
            dst.copy_from_slice(src);
            self.len += n;
        }
        Ok(())
    }
}

#[inline(always)]
fn rd(addr: usize) -> u32 {
    // SAFETY: fixed core-peripheral address.
    unsafe { read_volatile(addr as *const u32) }
}

fn yield_delay(ns: u32) {
    for _ in 0..(ns / 100) {
        core::hint::spin_loop();
    }
}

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

fn regs() -> &'static ast1060_pac::i3c::RegisterBlock {
    // SAFETY: the probe owns I3C bus 2 for the whole run.
    unsafe { &*ast1060_pac::I3c2::ptr() }
}

/// Drop everything staged so each timed batch starts from empty queues.
fn clear_tx_queues() {
    regs()
        .i3cd034()
        .write(|w| w.tx_buffer_sw_rst().set_bit().cmd_queue_sw_rst().set_bit());
    while regs().i3cd034().read().bits() != 0 {}
}

fn stage_command(len: u32) {
    let cmd = field_prep(COMMAND_PORT_ATTR, COMMAND_ATTR_SLAVE_DATA_CMD)
        | field_prep(COMMAND_PORT_ARG_DATA_LEN, len)
        | field_prep(COMMAND_PORT_TID, Tid::TargetRdData as u32);
    regs().i3cd00c().write(|w| unsafe { w.bits(cmd) });
}

/// Time `body` over `iters` runs, each from freshly cleared queues, and print
/// min / mean / max cycles for one run.
#[inline(never)]
fn time_batch(name: &str, iters: u32, mut body: impl FnMut()) {
    let (mut min, mut max, mut sum) = (u32::MAX, 0u32, 0u64);
    for _ in 0..iters {
        clear_tx_queues();
        let c0 = rd(DWT_CYCCNT);
        body();
        let c = rd(DWT_CYCCNT).wrapping_sub(c0);
        min = min.min(c);
        max = max.max(c);
        sum += c as u64;
    }
    say!(
        "I3C_COST {} min={} mean_x10={} max={}",
        name,
        min,
        (sum * 10).checked_div(iters as u64).unwrap_or(0),
        max
    );
}

fn run() -> Result<(), &'static str> {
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
    let _ctrl = I3cController::new(hw, &mut config)
        .start()
        .map_err(|_| "controller start failed")?;

    // SAFETY: core debug registers.
    unsafe {
        write_volatile(DEMCR as *mut u32, rd(DEMCR) | (1 << 24));
        write_volatile(DWT_CTRL as *mut u32, rd(DWT_CTRL) | 1);
    }
    if rd(DWT_CTRL) & 1 == 0 {
        return Err("DWT CYCCNT unavailable");
    }
    let tx = |i: u32| {
        regs()
            .i3cd014()
            .write(|w| unsafe { w.tx_data_port().bits(i) });
    };

    time_batch("empty_batch", 64, || {});
    time_batch("status_read_x1", 64, || {
        let _ = regs().i3cd03c().read().bits();
    });
    time_batch("status_read_x8", 64, || {
        for _ in 0..8 {
            let _ = regs().i3cd03c().read().bits();
        }
    });
    time_batch("rx_fifo_read_x4", 64, || {
        for _ in 0..4 {
            let _ = regs().i3cd014().read().bits();
        }
    });
    time_batch("tx_write_x1", 64, || {
        tx(0x1234_5678);
    });
    time_batch("tx_write_x4", 64, || {
        for i in 0..4 {
            tx(i);
        }
    });
    time_batch("tx_write_x8", 64, || {
        for i in 0..8 {
            tx(i);
        }
    });
    time_batch("cmd_push_x1", 64, || stage_command(4));
    time_batch("stage_4B_(1w+cmd)", 64, || {
        tx(0xdead_beef);
        stage_command(4);
    });
    time_batch("stage_16B_(4w+cmd)", 64, || {
        for i in 0..4 {
            tx(i);
        }
        stage_command(16);
    });
    time_batch("stage_32B_(8w+cmd)", 64, || {
        for i in 0..8 {
            tx(i);
        }
        stage_command(32);
    });
    clear_tx_queues();
    Ok(())
}

pub fn i3c2_irq<K: Kernel>(_k: K) {}

codegen::declare_kernel_interrupt_handlers!();

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 I3C Register Cost Probe";

    fn main() -> ! {
        let sentinel: &[u8] = match run() {
            Ok(()) => b"TEST_RESULT:PASS\n",
            Err(error) => {
                say!("i3c reg cost probe failed: {}", error);
                b"TEST_RESULT:FAIL\n"
            }
        };
        let _ = console_backend_write_all(sentinel);
        #[expect(clippy::empty_loop)]
        loop {}
    }
}

declare_target!(Target);
