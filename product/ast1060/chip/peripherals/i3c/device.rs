// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! I3C Hardware Interface
//!
//! Defines the hardware abstraction traits and IRQ handling infrastructure.
//!
//! # Trait Hierarchy
//!
//! The hardware interface is split into focused sub-traits:
//!
//! ```text
//! HardwareInterface (supertrait)
//! ├── HardwareCore      - Init, IRQ, enable/disable
//! ├── HardwareClock     - Clock configuration
//! ├── HardwareFifo      - FIFO operations
//! ├── HardwareTransfer  - Transfers, CCC, device management
//! ├── HardwareRecovery  - SW mode, bus recovery
//! └── HardwareTarget    - Target mode operations
//! ```
//!
//! # Platform Initialization
//!
//! SCU operations (clock enable, reset control) are **not** part of these traits.
//! They should be performed by the platform/board layer before creating the
//! I3C controller.

use core::cell::UnsafeCell;
use critical_section::Mutex;

use super::ccc::{ccc_events_set, CccPayload};
use super::config::{DaState, I3cConfig, I3C_MIN_CORE_CLK_SDR};
use super::constants::{
    bit, field_get, field_prep, CM_TFR_STS_MASTER_HALT, CM_TFR_STS_TARGET_HALT,
    COMMAND_ATTR_ADDR_ASSGN_CMD, COMMAND_ATTR_SLAVE_DATA_CMD, COMMAND_ATTR_XFER_ARG,
    COMMAND_ATTR_XFER_CMD, COMMAND_PORT_ARG_DATA_LEN, COMMAND_PORT_ARG_DB, COMMAND_PORT_ATTR,
    COMMAND_PORT_CMD, COMMAND_PORT_CP, COMMAND_PORT_DBP, COMMAND_PORT_DEV_COUNT,
    COMMAND_PORT_DEV_INDEX, COMMAND_PORT_READ_TRANSFER, COMMAND_PORT_ROC, COMMAND_PORT_SPEED,
    COMMAND_PORT_TID, COMMAND_PORT_TOC, DEV_ADDR_TABLE_IBI_MDB, DEV_ADDR_TABLE_IBI_PEC,
    DEV_ADDR_TABLE_LEGACY_I2C_DEV, DEV_ADDR_TABLE_MR_REJECT, DEV_ADDR_TABLE_SIR_REJECT,
    DEV_ADDR_TABLE_STATIC_ADDR, I3CG_REG1_SCL_IN_SW_MODE_EN, I3CG_REG1_SCL_IN_SW_MODE_VAL,
    I3CG_REG1_SDA_IN_SW_MODE_EN, I3CG_REG1_SDA_IN_SW_MODE_VAL, I3C_AST10X0_MIPI_MANUF_ID,
    I3C_BCR_IBI_PAYLOAD_HAS_DATA_BYTE, I3C_BUS_FREE_TIMING_RESET, I3C_BUS_I2C_FMP_TF_MAX_NS,
    I3C_BUS_I2C_FMP_THIGH_MIN_NS, I3C_BUS_I2C_FMP_TLOW_MIN_NS, I3C_BUS_I2C_FMP_TR_MAX_NS,
    I3C_BUS_I2C_FM_TF_MAX_NS, I3C_BUS_I2C_FM_THIGH_MIN_NS, I3C_BUS_I2C_FM_TLOW_MIN_NS,
    I3C_BUS_I2C_FM_TR_MAX_NS, I3C_BUS_I2C_STD_TF_MAX_NS, I3C_BUS_I2C_STD_THIGH_MIN_NS,
    I3C_BUS_I2C_STD_TLOW_MIN_NS, I3C_BUS_I2C_STD_TR_MAX_NS, I3C_BUS_THIGH_MAX_NS, I3C_CCC_DEVCTRL,
    I3C_CCC_ENTDAA, I3C_CCC_EVT_INTR, I3C_CCC_GETBCR, I3C_CCC_GETDCR, I3C_CCC_GETMRL,
    I3C_CCC_GETMWL, I3C_CCC_GETMXDS, I3C_CCC_GETPID, I3C_CCC_GETSTATUS, I3C_CCC_SETHID,
    I3C_CCC_SETNEWDA, I3C_CTRL_POLL_DELAY_NS, I3C_DEFAULT_STATIC_ADDR,
    I3C_GLOBAL_RESET_DEASSERT_MASK, I3C_IBI_DATA_THRESHOLD_MAX, I3C_INIT_POLL_DELAY_NS,
    I3C_INTR_STATUS_ALL_BITS, I3C_MSG_READ, I3C_OP_TIMEOUT_US, I3C_POLL_MAX_ITERS,
    IBIQ_STATUS_IBI_DATA_LEN, IBIQ_STATUS_IBI_DATA_LEN_SHIFT, IBIQ_STATUS_IBI_ID,
    IBIQ_STATUS_IBI_ID_SHIFT, INTR_CCC_UPDATED_STAT, INTR_DYN_ADDR_ASSGN_STAT, INTR_IBI_THLD_STAT,
    INTR_RESP_READY_STAT, INTR_TRANSFER_ABORT_STAT, INTR_TRANSFER_ERR_STAT, MAX_CMDS,
    MAX_DEVICES_PER_BUS, MAX_PRIV_XFER_CMDS, MAX_XFER_DATA_LEN, NSEC_PER_SEC, RESET_CTRL_ALL,
    RESET_CTRL_QUEUES, RESET_CTRL_XFER_QUEUES, RESPONSE_ERROR_ADDRESS_NACK,
    RESPONSE_ERROR_IBA_NACK, RESPONSE_PORT_DATA_LEN_MASK, RESPONSE_PORT_DATA_LEN_SHIFT,
    RESPONSE_PORT_ERR_STATUS_MASK, RESPONSE_PORT_ERR_STATUS_SHIFT, RESPONSE_PORT_TID_MASK,
    RESPONSE_PORT_TID_SHIFT, SDA_TX_HOLD_MASK, SDA_TX_HOLD_MAX, SDA_TX_HOLD_MIN, SLV_DCR_MASK,
    SLV_EVENT_CTRL_MRL_UPD, SLV_EVENT_CTRL_MWL_UPD, SLV_EVENT_CTRL_SIR_EN,
};
use super::error::I3cError as I3cDrvError;
use super::error::I3cError;
use super::ibi as ibi_workq;
use super::types::{
    Completion, DevKind, I2cOp, I3cCmd, I3cIbi, I3cMsg, I3cXfer, SpeedI2c, SpeedI3c, Tid,
};

use super::global::I3cGlobal;
use crate::block::Block;
use crate::scu::Scu;
use crate::tokens::{self, Owned};
use ast1060_pac::i3c::RegisterBlock;

/// A controller's register block type.
pub type I3cRegisterBlock = RegisterBlock;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

// =============================================================================
// IRQ Handler Infrastructure
// =============================================================================
//
// The ISR fabricates NO `&mut` over any thread-owned object. It works only
// with:
//   - its own `IsrRegs` handle (all methods take `&self`), stored in the
//     per-bus registry below;
//   - the per-bus `ISR_EVENTS` atomics;
//   - the global IBI work rings (`ibi.rs`).
// Master transfer completion is flag-and-defer (the ISR masks the sources and
// latches the status; the polling thread drains the response queue itself),
// so there is no ISR/thread `&mut` aliasing and no transfer-pointer handoff.

/// Everything the ISR needs for one bus. Built by
/// [`I3c::isr_ctx`] and parked in the per-bus registry at
/// [`I3cController::start`](super::controller::I3cController::start).
pub struct IsrCtx {
    /// ISR-side register handle. A second handle for the same bus as
    /// the driver's own — sound for MMIO (no Rust memory is aliased), and
    /// device-access serialization holds because the single-core ISR runs
    /// atomically with respect to the thread.
    regs: IsrRegs,
    /// Role selected at `start()` (the ISR must not read the thread-owned
    /// config).
    is_secondary: bool,
}

// SAFETY: `IsrCtx` holds raw MMIO pointers (valid from any execution context
// on this single-address-space target) and a bool; parking it in the
// critical-section-guarded registry below is sound.
unsafe impl Send for IsrCtx {}

// INTENTIONAL EXCEPTION to borrow-arbitrated exclusivity: this per-bus
// dispatch table is process-global mutable state, because an ISR cannot
// borrow a stack-owned controller — the global registry is the structural
// price of IRQ dispatch (same rationale as `IBI_RINGS` in `ibi.rs`, ADR-3).
// It is bounded (one slot per bus, claimed once via the single-shot
// `register_i3c_irq_handler`) and serialized by the critical section.
//
// `UnsafeCell` (not `RefCell`): mutual exclusion comes from the critical
// section, and the access helpers below are leaf functions (no caller code
// runs while the reference is live), so the `RefCell` runtime borrow flag
// would only add a reachable panic path that the `no_panics` analysis must
// reject.
static BUS_ISR: [Mutex<UnsafeCell<Option<IsrCtx>>>; 4] = [
    Mutex::new(UnsafeCell::new(None)),
    Mutex::new(UnsafeCell::new(None)),
    Mutex::new(UnsafeCell::new(None)),
    Mutex::new(UnsafeCell::new(None)),
];

/// Per-bus ISR↔thread signal block: plain atomics, written by the ISR and
/// consumed by the polling thread. Part of the same intentional global-state
/// exception as the registry above.
pub(crate) struct IsrEvents {
    /// Latched interrupt-status bits deferred to the thread (master
    /// completion path).
    pending: AtomicU32,
    /// Dynamic address assigned by the bus master; bit 8 = valid.
    dyn_addr: AtomicU32,
    /// Raw `SLV_MAX_LEN` (MRL in bits 31:16, MWL in bits 15:0).
    slv_max_len: AtomicU32,
    slv_max_len_valid: AtomicBool,
    /// A deferred fault: the ISR observed a halted/errored engine and left
    /// recovery (halt/resume sequencing needs the wait policy) to the thread.
    fault: AtomicBool,
    /// Target mode: the SIR (IBI) command completed.
    pub(crate) target_ibi_done: Completion,
    /// Target mode: the pending-read data was fetched by the master.
    pub(crate) target_data_done: Completion,
    /// Target mode: latched when the controller reads a staged response, for a
    /// caller that stages without blocking (see
    /// [`HardwareTarget::target_pending_read_stage`]). The blocking path waits on
    /// `target_data_done` instead and leaves this alone.
    target_read_done: AtomicBool,
}

impl IsrEvents {
    const fn new() -> Self {
        Self {
            pending: AtomicU32::new(0),
            dyn_addr: AtomicU32::new(0),
            slv_max_len: AtomicU32::new(0),
            slv_max_len_valid: AtomicBool::new(false),
            fault: AtomicBool::new(false),
            target_ibi_done: Completion::new(),
            target_data_done: Completion::new(),
            target_read_done: AtomicBool::new(false),
        }
    }

    /// Atomically take (read-and-clear) the latched status bits.
    pub(crate) fn take_pending(&self) -> u32 {
        self.pending.swap(0, Ordering::AcqRel)
    }

    pub(crate) fn clear_pending(&self) {
        self.pending.store(0, Ordering::Release);
    }

    /// Atomically take (read-and-clear) the deferred-fault flag.
    pub(crate) fn take_fault(&self) -> bool {
        self.fault.swap(false, Ordering::AcqRel)
    }

    /// Dynamic address assigned by the master, if any.
    pub(crate) fn dyn_addr(&self) -> Option<u8> {
        let v = self.dyn_addr.load(Ordering::Acquire);
        if v & 0x100 != 0 {
            Some((v & 0x7f) as u8)
        } else {
            None
        }
    }

    pub(crate) fn max_len(&self) -> Option<(u16, u16)> {
        if !self.slv_max_len_valid.load(Ordering::Acquire) {
            return None;
        }
        let value = self.slv_max_len.load(Ordering::Acquire);
        Some(((value >> 16) as u16, (value & 0xffff) as u16))
    }

    /// Clear all ISR-latched state after reinitialization.
    pub(crate) fn reset(&self) {
        self.pending.store(0, Ordering::Release);
        self.dyn_addr.store(0, Ordering::Release);
        self.slv_max_len.store(0, Ordering::Release);
        self.slv_max_len_valid.store(false, Ordering::Release);
        self.fault.store(false, Ordering::Release);
        self.target_ibi_done.reset();
        self.target_data_done.reset();
        self.target_read_done.store(false, Ordering::Release);
    }
}

static ISR_EVENTS: [IsrEvents; 4] = [
    IsrEvents::new(),
    IsrEvents::new(),
    IsrEvents::new(),
    IsrEvents::new(),
];

/// Per-bus ISR event block (clamps an out-of-range bus to 0, which a
/// constructed driver can never pass).
#[inline]
pub(crate) fn isr_events(bus: usize) -> &'static IsrEvents {
    ISR_EVENTS.get(bus).unwrap_or(&ISR_EVENTS[0])
}

/// Take (read and clear) the latch that says the controller has read a response
/// staged with [`HardwareTarget::target_pending_read_stage`] since the last
/// call.
///
/// `isr_events` maps a bus out of range to bus 0, so a caller outside the driver
/// takes the latch through `I3cController::target_take_read_done`, which uses
/// the bus of its own controller.
#[must_use]
pub(crate) fn take_target_read_done(bus: usize) -> bool {
    isr_events(bus)
        .target_read_done
        .swap(false, Ordering::AcqRel)
}

/// Register the ISR context for an I3C bus.
///
/// Single-shot per bus: the first registration claims the slot, mirroring the
/// one-controller-per-physical-bus contract of [`I3c::new`]. Returns
/// `false` (and leaves the existing context in place) if `bus` is out of range
/// or the slot is already claimed.
///
/// Once claimed the slot is normally held for the program's lifetime; the only
/// release is the bring-up failure path via [`unregister_i3c_irq_handler`], so
/// a subsequent registration can succeed after a failed `start()`.
#[must_use]
pub fn register_i3c_irq_handler(bus: usize, ctx: IsrCtx) -> bool {
    let Some(slot) = BUS_ISR.get(bus) else {
        return false;
    };
    critical_section::with(|cs| {
        // SAFETY: the critical section excludes ISR/thread concurrency, and
        // the `&mut` never escapes this leaf function, so this is the only
        // live reference to the slot.
        let parked: &mut Option<IsrCtx> = unsafe { &mut *slot.borrow(cs).get() };
        if parked.is_some() {
            return false;
        }
        *parked = Some(ctx);
        true
    })
}

/// Release a bus's ISR slot.
///
/// Only for the bring-up failure path: `I3cController::start` claims the slot
/// *before* programming the hardware (the claim is the exclusivity gate), so
/// if `init` then fails the claim must be released or every retry would see
/// [`I3cError::Busy`](super::error::I3cError::Busy) forever.
///
/// # Caution
///
/// This clears the slot by bus alone — it does *not* verify which controller
/// owns the parked context. Call it only from the failure path of the same
/// `start()` that claimed the slot; calling it once a controller is live would
/// drop the in-use ISR context. Kept `pub(crate)` for that reason.
pub(crate) fn unregister_i3c_irq_handler(bus: usize) {
    let Some(slot) = BUS_ISR.get(bus) else {
        return;
    };
    critical_section::with(|cs| {
        // SAFETY: same argument as `register_i3c_irq_handler` — the critical
        // section excludes ISR/thread concurrency and the `&mut` never
        // escapes this leaf function.
        let parked: &mut Option<IsrCtx> = unsafe { &mut *slot.borrow(cs).get() };
        *parked = None;
    });
}

// NVIC ownership (Delta D6): the driver does not touch the NVIC and exposes
// no interrupt-line mapping. The kernel/integration layer owns the top-level
// vector *and* the line mask; it selects the bus, so it also knows the line
// (the platform interrupt line) to unmask after `start()` and to mask on
// teardown. This keeps the driver above the register facade entirely free of
// PAC types.

/// Dispatch IRQ for a specific bus.
///
/// Called by the IRQ entry points (defined in the kernel integration layer), in
/// interrupt context. A thread may call it too: the driver's wait hook does in a
/// process that takes the interrupt as an interrupt object, and
/// `target_cancel_pending` does before it resets the queues. The call runs the
/// service routine inside the critical section, so an interrupt cannot run it
/// while a thread is in it, and the section guarantees the registry slot is not
/// concurrently replaced. A process that takes the interrupt as an object calls
/// it from its own thread, so the interrupt never interleaves with that call.
#[inline]
pub fn dispatch_i3c_irq(bus: usize) {
    critical_section::with(|cs| {
        let Some(slot) = BUS_ISR.get(bus) else {
            return;
        };
        // SAFETY: the critical section excludes the writer
        // (`register_i3c_irq_handler`); the shared reference never escapes
        // this leaf closure.
        let parked: &Option<IsrCtx> = unsafe { &*slot.borrow(cs).get() };
        if let Some(ctx) = parked {
            isr_service(ctx);
        }
    });
}

// =============================================================================
// ISR service routines — `&self`/atomics only, no `&mut` anywhere
// =============================================================================

/// Top-level I3C interrupt service. Touches only the ISR-side register
/// handle, the per-bus atomics, and the global IBI rings.
fn isr_service(ctx: &IsrCtx) {
    let regs = &ctx.regs;
    let status = regs.read_intr_status();
    if status == 0 {
        return;
    }
    let bus = regs.bus() as usize;
    let events = isr_events(bus);

    if ctx.is_secondary {
        if status & INTR_DYN_ADDR_ASSGN_STAT != 0 {
            let da = u32::from(regs.dynamic_addr());
            events.dyn_addr.store(0x100 | da, Ordering::Release);
            if !ibi_workq::i3c_ibi_work_enqueue_target_da_assignment(bus) {
                events.fault.store(true, Ordering::Release);
            }
        }

        if (status & INTR_RESP_READY_STAT) != 0 {
            isr_target_responses(regs, events, bus);
        }

        if (status & INTR_CCC_UPDATED_STAT) != 0 {
            // Read-and-clear the event; if the engine halted, defer the
            // resume sequencing (it needs the wait policy) to the thread.
            let event = regs.read_slv_event_ctrl();
            if event & (SLV_EVENT_CTRL_MRL_UPD | SLV_EVENT_CTRL_MWL_UPD) != 0 {
                events
                    .slv_max_len
                    .store(regs.read_slv_max_len(), Ordering::Release);
                events.slv_max_len_valid.store(true, Ordering::Release);
            }
            regs.write_slv_event_ctrl(event);
            if regs.xfer_status() == CM_TFR_STS_TARGET_HALT {
                events.fault.store(true, Ordering::Release);
            }
            // SETNEWDA changes the address in I3CD004 without the DA
            // assignment status, so every CCC update checks it. A new address
            // is latched and reported as an assignment.
            let hw_da = regs.dynamic_addr();
            if regs.dynamic_addr_valid() && events.dyn_addr() != Some(hw_da) {
                events
                    .dyn_addr
                    .store(0x100 | u32::from(hw_da), Ordering::Release);
                if !ibi_workq::i3c_ibi_work_enqueue_target_da_assignment(bus) {
                    events.fault.store(true, Ordering::Release);
                }
            }
        }
    } else {
        if (status & (INTR_RESP_READY_STAT | INTR_TRANSFER_ERR_STAT | INTR_TRANSFER_ABORT_STAT))
            != 0
        {
            // Flag-and-defer (the SMC model): mask the sources so the level
            // status cannot refire, latch the bits; the polling thread drains
            // the response queue itself and re-enables the sources.
            regs.mask_master_xfer_irqs();
            events.pending.fetch_or(
                status & (INTR_RESP_READY_STAT | INTR_TRANSFER_ERR_STAT | INTR_TRANSFER_ABORT_STAT),
                Ordering::AcqRel,
            );
        }

        if (status & INTR_IBI_THLD_STAT) != 0 {
            isr_master_ibis(regs, bus);
        }
    }

    regs.clear_intr_status(status);
}

/// Target mode: service the response queue from the ISR (master writes and
/// SIR/read completions arrive whether or not a thread is waiting, and the
/// hardware queues are shallow — this is the IBI plane that cannot defer).
fn isr_target_responses(regs: &IsrRegs, events: &IsrEvents, bus: usize) {
    let nresp = regs.resp_buf_level();

    for _ in 0..nresp {
        let resp = regs.pop_response();

        let tid = field_get(resp, RESPONSE_PORT_TID_MASK, RESPONSE_PORT_TID_SHIFT) as usize;
        let rx_len = field_get(
            resp,
            RESPONSE_PORT_DATA_LEN_MASK,
            RESPONSE_PORT_DATA_LEN_SHIFT,
        ) as usize;
        let err = field_get(
            resp,
            RESPONSE_PORT_ERR_STATUS_MASK,
            RESPONSE_PORT_ERR_STATUS_SHIFT,
        );

        if err != 0 {
            // Recovery needs halt/resume sequencing (wait policy) — defer.
            // The errored response's data must still be drained here: the
            // deferred recovery may run much later (next SIR attempt), and
            // leftover words would misalign every subsequent RX FIFO read.
            events.fault.store(true, Ordering::Release);
            if rx_len != 0 {
                regs.rx_fifo_drain(rx_len);
            }
            continue;
        }

        if rx_len != 0 {
            // Bounce buffer sized to the work-item payload (NOT 256): this
            // runs on the kernel handler stack, and together with the
            // by-value `IbiWork` copies in the enqueue path a larger buffer
            // HardFaulted the AST1060 ISR stack. Anything beyond the
            // work-item capacity would be truncated at enqueue anyway; the
            // drain below keeps the FIFO aligned for the excess.
            let mut buf = [0u8; ibi_workq::IBI_MWR_DATA_MAX];
            // Bound `rx_len` (a raw hardware field) to the buffer via `get`:
            // an oversized length must not panic in handler mode.
            let n = rx_len.min(buf.len());
            if let Some(dst) = buf.get_mut(..n) {
                regs.rx_fifo_read(dst);
            }
            // An oversized write leaves words beyond the bounce buffer in the
            // RX FIFO; pop them so the next response's data stays aligned
            // (`n` is word-aligned at 256, so the byte count maps 1:1).
            if rx_len > n {
                regs.rx_fifo_drain(rx_len - n);
            }
            if !ibi_workq::i3c_ibi_work_enqueue_target_master_write(
                bus,
                buf.get(..n).unwrap_or(&[]),
            ) {
                events.fault.store(true, Ordering::Release);
            }
        }

        if tid == Tid::TargetIbi as usize {
            events.target_ibi_done.complete();
        }

        if tid == Tid::TargetRdData as usize {
            events.target_data_done.complete();
            events.target_read_done.store(true, Ordering::Release);
        }
    }
}

/// Master mode: drain the IBI status queue into the global work rings.
///
/// Porting delta: the reference validated the SIR address against the
/// attached-device table here; that table is thread-owned, so the check moves
/// to the consumer (`acknowledge_ibi` already validates before acting).
fn isr_master_ibis(regs: &IsrRegs, bus: usize) {
    let nibis = regs.ibi_status_count();
    if nibis == 0 {
        return;
    }
    let events = isr_events(bus);

    for _ in 0..nibis {
        let reg = regs.ibi_fifo_pop();

        let ibi_id = field_get(reg, IBIQ_STATUS_IBI_ID, IBIQ_STATUS_IBI_ID_SHIFT);
        let ibi_data_len = field_get(
            reg,
            IBIQ_STATUS_IBI_DATA_LEN,
            IBIQ_STATUS_IBI_DATA_LEN_SHIFT,
        ) as usize;
        let ibi_addr = (ibi_id >> 1) & 0x7F;
        let rnw = (ibi_id & 1) != 0;

        if ibi_addr != 2 && rnw {
            // Preserve the full supported SIR payload.
            let mut ibi_buf = [0u8; ibi_workq::IBI_DATA_MAX as usize];
            let take = core::cmp::min(ibi_data_len, ibi_buf.len());
            if let Some(dst) = ibi_buf.get_mut(..take) {
                regs.ibi_fifo_read(dst);
            }
            // The read above consumed `take` rounded up to a whole queue word;
            // a payload longer than the bounce buffer leaves further words in
            // the IBI queue, where they would be misparsed as the next entry's
            // status word. Pop the remainder to keep the queue aligned.
            let consumed = take.div_ceil(4) * 4;
            if ibi_data_len > consumed {
                regs.ibi_fifo_drain(ibi_data_len - consumed);
            }
            if !ibi_workq::i3c_ibi_work_enqueue_target_irq(
                bus,
                ibi_addr as u8,
                ibi_buf.get(..take).unwrap_or(&[]),
            ) {
                events.fault.store(true, Ordering::Release);
            }
        } else if ibi_addr == 2 && !rnw {
            // hot-join
            if !ibi_workq::i3c_ibi_work_enqueue_hotjoin(bus) {
                events.fault.store(true, Ordering::Release);
            }
        } else {
            // normal ibi
            regs.ibi_fifo_drain(ibi_data_len);
        }
    }
}

// =============================================================================
// Sub-trait: Core Operations
// =============================================================================

/// Core hardware operations: init, IRQ, enable/disable
pub trait HardwareCore {
    /// Initialize the I3C controller hardware.
    /// `Err(I3cError::Timeout)` if the initial queue-reset poll timed out.
    fn init(&mut self, config: &mut I3cConfig) -> Result<(), I3cError>;

    /// Get the bus number for this instance
    fn bus_num(&self) -> u8;

    /// Enable the I3C controller
    fn i3c_enable(&mut self, config: &I3cConfig);

    /// Disable the I3C controller
    fn i3c_disable(&mut self, is_secondary: bool);

    /// Set the controller role (primary/secondary)
    fn set_role(&mut self, is_secondary: bool);

    /// Build the ISR context to park in the per-bus registry
    /// (see [`register_i3c_irq_handler`]).
    fn isr_ctx(&self, is_secondary: bool) -> IsrCtx;
}

// =============================================================================
// Sub-trait: Clock Configuration
// =============================================================================

/// Clock and timing configuration
pub trait HardwareClock {
    /// Initialize clock timing parameters
    ///
    /// Implementations should use `config.core_clk_hz` if set, falling back
    /// to [`get_clock_rate()`](Self::get_clock_rate) for auto-detection.
    fn init_clock(&mut self, config: &mut I3cConfig);

    /// Calculate I2C clock dividers for given SCL frequency
    fn calc_i2c_clk(&mut self, fscl_hz: u32) -> (u32, u32);

    /// Initialize the PID (Provisional ID) for this controller
    fn init_pid(&mut self, config: &mut I3cConfig);
}

// =============================================================================
// Sub-trait: FIFO Operations
// =============================================================================

/// FIFO read/write operations
pub trait HardwareFifo {
    /// Write to TX FIFO
    fn wr_tx_fifo(&mut self, bytes: &[u8]);

    /// Read `out.len()` bytes from the RX FIFO
    fn rd_rx_fifo(&mut self, out: &mut [u8]);

    /// Read `out.len()` bytes from the IBI FIFO
    fn rd_ibi_fifo(&mut self, out: &mut [u8]);
}

// =============================================================================
// Sub-trait: Transfer Operations
// =============================================================================

/// Transfer, CCC, and device management operations
pub trait HardwareTransfer {
    /// Set the IBI Mandatory Data Byte
    fn set_ibi_mdb(&mut self, mdb: u8);

    /// Exit halt state. `Err(I3cError::Timeout)` if the engine did not leave
    /// the halt state within the poll budget.
    fn exit_halt(&mut self, config: &mut I3cConfig) -> Result<(), I3cError>;

    /// Enter halt state. `Err(I3cError::Timeout)` if the engine did not reach
    /// the halt state within the poll budget.
    fn enter_halt(&mut self, by_sw: bool, config: &mut I3cConfig) -> Result<(), I3cError>;

    /// Reset controller components (FIFOs, queues, etc.).
    /// `Err(I3cError::Timeout)` if the reset bits did not self-clear within
    /// the poll budget.
    fn reset_ctrl(&mut self, reset: u32) -> Result<(), I3cError>;

    /// Enable IBI for a device
    fn ibi_enable(&mut self, config: &mut I3cConfig, addr: u8) -> Result<(), I3cError>;

    /// Disable IBI for a device (DISEC + reject its SIRs at the controller)
    fn ibi_disable(&mut self, config: &mut I3cConfig, addr: u8) -> Result<(), I3cError>;

    /// Start a transfer. Overlap is structurally impossible: the transfer is
    /// thread-owned for its whole life (`&mut` exclusivity), and the ISR only
    /// latches completion flags — there is no in-flight pointer to clobber.
    fn start_xfer(&mut self, config: &mut I3cConfig, xfer: &mut I3cXfer);

    /// Wait (bounded, cooperative-yield) for the transfer the ISR flagged,
    /// then drain the response queue into `xfer` on the thread side.
    /// Returns `false` on timeout (after halt/reset recovery).
    fn wait_xfer_complete(
        &mut self,
        config: &mut I3cConfig,
        xfer: &mut I3cXfer,
        timeout_us: u32,
    ) -> bool;

    /// Detach a device by DAT position
    fn detach_i3c_dev(&mut self, pos: usize);

    /// Attach a device to a DAT position
    fn attach_i3c_dev(&mut self, pos: usize, addr: u8) -> Result<(), I3cError>;

    /// Attach a legacy I2C device to a DAT position (static address,
    /// `LEGACY_I2C_DEV` marked, SIR/MR rejected).
    fn attach_i2c_dev(&mut self, pos: usize, static_addr: u8) -> Result<(), I3cError>;

    /// Execute a legacy-I2C transaction against the device at DAT `pos`.
    ///
    /// Consecutive operations are joined by repeated START; the last ends
    /// with STOP. **Consumes each `Read` buffer** (left empty in the slice,
    /// same contract as [`priv_xfer`](HardwareTransfer::priv_xfer)); the data
    /// lands in the caller-owned memory the reborrow came from.
    fn i2c_priv_xfer<'a>(
        &mut self,
        config: &mut I3cConfig,
        pos: u8,
        ops: &mut [I2cOp<'a>],
    ) -> Result<(), I3cError>;

    /// Execute a CCC
    fn do_ccc(&mut self, config: &mut I3cConfig, ccc: &mut CccPayload) -> Result<(), I3cError>;

    /// Execute ENTDAA (Enter Dynamic Address Assignment)
    fn do_entdaa(&mut self, config: &mut I3cConfig, index: u32) -> Result<(), I3cError>;

    /// Build commands for private transfer.
    ///
    /// **Consumes each message's buffer.** On success every `msgs[i].buf` is
    /// moved into the corresponding command and left `None`; the caller must
    /// re-fill the descriptor (`buf`) before reusing the same `msgs` slice for
    /// another transfer. On error no buffer is taken (all-or-nothing): the
    /// whole `msgs` slice is left untouched. The underlying caller-owned
    /// memory is never modified — only the descriptor's `Option` is cleared.
    fn priv_xfer_build_cmds<'a>(
        &mut self,
        cmds: &mut [I3cCmd<'a>],
        msgs: &mut [I3cMsg<'a>],
        pos: u8,
    ) -> Result<(), I3cError>;

    /// Execute a private transfer.
    ///
    /// **Consumes each message's buffer** (see [`priv_xfer_build_cmds`]): once
    /// the command build succeeds every `msgs[i].buf` is left `None` and stays
    /// `None` for the rest of the call, *including the error paths* below
    /// (timeout / non-zero response status). Only a failure in the build step
    /// itself leaves the slice untouched (the build is all-or-nothing). The
    /// buffers are not restored on a transfer error — the TX side downgrades
    /// the caller's `&mut` to a shared borrow during build and cannot be put
    /// back — so a caller retrying the same descriptors must re-fill `buf`
    /// first regardless of how the previous call returned.
    ///
    /// [`priv_xfer_build_cmds`]: HardwareTransfer::priv_xfer_build_cmds
    fn priv_xfer(
        &mut self,
        config: &mut I3cConfig,
        pid: u64,
        msgs: &mut [I3cMsg],
    ) -> Result<(), I3cError>;

    /// Block transfers until a successful [`HardwareCore::init`].
    fn mark_xfer_faulted(&mut self);
}

// =============================================================================
// Sub-trait: Recovery / Software Mode
// =============================================================================

/// Software mode and bus recovery operations
pub trait HardwareRecovery {
    /// Enter software mode for manual bus control
    fn enter_sw_mode(&mut self);

    /// Exit software mode
    fn exit_sw_mode(&mut self);

    /// Toggle SCL line in software mode
    fn i3c_toggle_scl_in(&mut self, count: u32);

    /// Generate an internal STOP condition
    fn gen_internal_stop(&mut self);

    /// Calculate even parity for a byte
    fn even_parity(byte: u8) -> bool;
}

// =============================================================================
// Sub-trait: Target Mode Operations
// =============================================================================

/// Target (secondary) mode operations
pub trait HardwareTarget {
    /// Write data to target TX buffer
    fn target_tx_write(&mut self, config: &I3cConfig, buf: &[u8]) -> Result<(), I3cError>;

    /// Raise a Hot-Join IBI (target mode)
    fn target_ibi_raise_hj(&self, config: &mut I3cConfig) -> Result<(), I3cError>;

    /// Notify pending read in target mode
    fn target_pending_read_notify(
        &mut self,
        config: &mut I3cConfig,
        buf: &[u8],
        notifier: &mut I3cIbi,
    ) -> Result<(), I3cError>;

    /// Stage a response and raise the IBI for it, without waiting.
    ///
    /// Does what [`target_pending_read_notify`](Self::target_pending_read_notify)
    /// does up to and including the SIR, and returns. Nothing waits for the
    /// controller to take the IBI or read the data; the read is reported later
    /// by `I3cController::target_take_read_done`. For a caller whose own loop services the
    /// interrupt and cannot sit in a wait the interrupt would have to end.
    fn target_pending_read_stage(
        &mut self,
        config: &mut I3cConfig,
        buf: &[u8],
        notifier: &mut I3cIbi,
    ) -> Result<(), I3cError>;

    /// Discard a staged response and any IBI still being raised for it.
    ///
    /// Resets the transmit and response queues, which is the recovery the
    /// blocking path runs when the controller never reads. It does not
    /// re-initialize the engine, which the blocking path does when a SIR is never
    /// answered. Frames the interrupt service already moved to the work queue are
    /// kept; only the hardware's queues are reset.
    fn target_cancel_pending(&mut self, config: &mut I3cConfig) -> Result<(), I3cError>;
}

// =============================================================================
// Supertrait: Full Hardware Interface
// =============================================================================

/// Complete hardware abstraction for I3C controllers
///
/// This is a supertrait combining all sub-traits. Implementors must provide
/// all operations.
///
/// # Sub-traits
///
/// - [`HardwareCore`] - Init, IRQ, enable/disable
/// - [`HardwareClock`] - Clock configuration
/// - [`HardwareFifo`] - FIFO operations
/// - [`HardwareTransfer`] - Transfers, CCC, device management
/// - [`HardwareRecovery`] - SW mode, bus recovery
/// - [`HardwareTarget`] - Target mode operations
pub trait HardwareInterface:
    HardwareCore + HardwareClock + HardwareFifo + HardwareTransfer + HardwareRecovery + HardwareTarget
{
}

// Blanket implementation: any type implementing all sub-traits implements HardwareInterface
impl<T> HardwareInterface for T where
    T: HardwareCore
        + HardwareClock
        + HardwareFifo
        + HardwareTransfer
        + HardwareRecovery
        + HardwareTarget
{
}
/// I3C bus 0 interrupt handler - call this from your ISR
#[inline]
pub fn i3c_irq_handler() {
    dispatch_i3c_irq(0);
}

/// I3C bus 1 interrupt handler - call this from your ISR
#[inline]
pub fn i3c1_irq_handler() {
    dispatch_i3c_irq(1);
}

/// I3C bus 2 interrupt handler - call this from your ISR
#[inline]
pub fn i3c2_irq_handler() {
    dispatch_i3c_irq(2);
}

/// I3C bus 3 interrupt handler - call this from your ISR
#[inline]
pub fn i3c3_irq_handler() {
    dispatch_i3c_irq(3);
}

// Delta D6: the reference's `#[cfg(feature = "isr-handlers")] #[no_mangle]
// extern "C" fn i3c{,1,2,3}()` symbol exports are dropped here. openprot is the
// kernel-integration target: the kernel owns the interrupt vector and calls
// `dispatch_i3c_irq(bus)` (via the `i3c*_irq_handler` helpers above), which is
// exactly the case the reference gated those exports OFF for. Carrying a
// never-enabled `isr-handlers` feature would only risk a symbol clash with the
// kernel ISR and an `unexpected_cfgs` lint, with no observable difference in
// the deployed (feature-off) build.

/// A bus's controller token. It knows which of the four buses it is.
pub trait BusToken: Owned {
    /// Bus index (0..=3).
    const BUS: u8;
}

impl BusToken for tokens::I3cToken {
    const BUS: u8 = 0;
}
impl BusToken for tokens::I3c1Token {
    const BUS: u8 = 1;
}
impl BusToken for tokens::I3c2Token {
    const BUS: u8 = 2;
}
impl BusToken for tokens::I3c3Token {
    const BUS: u8 = 3;
}

/// Cooperative yield used until [`I3c::with_yield`] replaces it: spin.
fn spin_yield(_ns: u32) {
    core::hint::spin_loop();
}

/// Concrete AST1060 I3C hardware implementation: one bus's controller block, owned through
/// its token (Delta D3 — the register methods live on this type), plus a Cooperative-Yield
/// wait policy (Delta D2).
///
/// `C` is the bus's controller block, for example `ast1060_pac::I3c2`. Build it from the
/// matching token, lending the SCU and the I3C global block that all buses share:
/// `I3c::new(p.i3c2, &scu, &global)`. The yield hook starts as a spin; set another with
/// [`with_yield`](Self::with_yield). `Y` is that hook, invoked between completion polls (see
/// [`super::types::Completion::wait_for_us`]) with a suggested wait window in nanoseconds.
///
/// Not `Copy`/`Clone`: this value owns the bus's controller block, so bus exclusivity follows
/// from ownership.
pub struct I3c<'s, C, Y: FnMut(u32) = fn(u32)> {
    /// This bus's controller register block.
    ctrl: C,
    /// Bus index (0..=3), from the controller token.
    bus: u8,
    /// The SCU, lent by the caller, for this bus's reset and clock bring-up.
    scu: &'s Scu,
    /// The I3C global block, lent by the caller; holds this bus's reg0/reg1 pair.
    global: &'s I3cGlobal,
    /// Cooperative yield hook invoked between status polls. Argument is the
    /// suggested wait window in nanoseconds (advisory). Private so external
    /// code cannot swap the wait policy out from under an active driver.
    yield_fn: Y,
    /// Sticky fault cleared by successful initialization.
    xfer_faulted: AtomicBool,
}

impl<'s, C: Block<I3cRegisterBlock>> I3c<'s, C> {
    /// Take ownership of one bus, proven by its controller token.
    ///
    /// The SCU and the I3C global block are lent for the driver's lifetime. The bus number
    /// comes from the token, so there is no invalid bus. The yield hook starts as a spin;
    /// replace it with [`with_yield`](Self::with_yield).
    pub fn new<T>(ctrl: T, scu: &'s Scu, global: &'s I3cGlobal) -> Self
    where
        T: BusToken + Owned<Pac = C>,
    {
        Self {
            ctrl: ctrl.release(),
            bus: T::BUS,
            scu,
            global,
            yield_fn: spin_yield as fn(u32),
            xfer_faulted: AtomicBool::new(false),
        }
    }
}

impl<'s, C: Block<I3cRegisterBlock>, Y: FnMut(u32)> I3c<'s, C, Y> {
    /// Replace the cooperative yield hook, called between completion polls with a suggested
    /// wait window in nanoseconds. It may capture state.
    #[must_use]
    pub fn with_yield<F: FnMut(u32)>(self, yield_fn: F) -> I3c<'s, C, F> {
        I3c {
            ctrl: self.ctrl,
            bus: self.bus,
            scu: self.scu,
            global: self.global,
            yield_fn,
            xfer_faulted: self.xfer_faulted,
        }
    }

    /// Bus index this driver was constructed for.
    #[inline]
    fn bus(&self) -> u8 {
        self.bus
    }
}

/// Debug logging is dropped in the openprot port (Delta D4): the reference's
/// `Logger`/`heapless::String` path is removed. This no-op still evaluates the
/// format arguments (via `format_args!`) so the surrounding `let reg = …`
/// bindings stay "used", but performs no formatting or I/O. The leading
/// `$logger` fragment is captured and ignored (never expanded), so the absent
/// `logger` field is never referenced.
#[inline]
fn consume_debug_args(_args: core::fmt::Arguments<'_>) {}

macro_rules! i3c_debug {
    ($logger:expr, $($arg:tt)*) => {{
        consume_debug_args(format_args!($($arg)*));
    }};
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollError {
    Timeout,
}

/// The error for a private transfer whose response status is `ret`.
///
/// A target that does not take the address phase, such as one asked to send
/// with nothing staged, answers with an address NACK. Any other failed response
/// stays `RespError`.
fn priv_xfer_error(ret: i32) -> I3cDrvError {
    if ret == i32::try_from(RESPONSE_ERROR_ADDRESS_NACK).unwrap_or(-1) {
        I3cDrvError::AddressNack
    } else {
        I3cDrvError::RespError
    }
}

/// Bounded poll loop (Cooperative-Yield Bounded-Poll Device, Delta D2).
///
/// The reference took a `&mut D: DelayNs`; here the wait policy is the
/// caller-injected, type-erased `yield_fn`, invoked once per non-completing
/// poll with an advisory wait window (`delay_ns`). Exhausting `max_iters`
/// returns a typed [`PollError::Timeout`] — never an unbounded spin.
pub fn poll_with_timeout<F, C>(
    mut read_reg: F,
    mut condition: C,
    yield_fn: &mut dyn FnMut(u32),
    delay_ns: u32,
    max_iters: u32,
) -> Result<u32, PollError>
where
    F: FnMut() -> u32,
    C: FnMut(u32) -> bool,
{
    for _ in 0..max_iters {
        let val = read_reg();
        if condition(val) {
            return Ok(val);
        }
        yield_fn(delay_ns);
    }
    Err(PollError::Timeout)
}

impl<'s, C: Block<I3cRegisterBlock>, Y: FnMut(u32)> I3c<'s, C, Y> {
    #[inline]
    fn ensure_xfer_ready(&self) -> Result<(), I3cDrvError> {
        if self.xfer_faulted.load(Ordering::Acquire) {
            return Err(I3cDrvError::IoError);
        }
        Ok(())
    }

    /// Recover a timed-out transfer and re-arm its IRQs.
    fn recover_timeout_xfer(&mut self, config: &mut I3cConfig) {
        i3c_debug!(self.logger, "wait_xfer_complete: timeout");
        // enter_halt isn't expected to fail; reset_ctrl still runs
        // unconditionally, and a halt failure is caught below via halt_ok.
        let halt_ok = self.enter_halt(true, config).is_ok();
        let reset_ok = self.reset_ctrl(RESET_CTRL_XFER_QUEUES).is_ok();
        let exit_ok = self.exit_halt(config).is_ok();
        if !(halt_ok && reset_ok && exit_ok) {
            // Recovery failure is sticky until init.
            self.xfer_faulted.store(true, Ordering::Release);
        }
        self.isr().clear_intr_status(
            INTR_RESP_READY_STAT | INTR_TRANSFER_ERR_STAT | INTR_TRANSFER_ABORT_STAT,
        );
        isr_events(self.bus() as usize).clear_pending();
        self.unmask_master_xfer_irqs();
    }

    fn toggle_scl_in(&mut self, count: u32) {
        for _ in 0..count {
            self.i3cg_reg1_clear_bits(I3CG_REG1_SCL_IN_SW_MODE_VAL);
            self.i3cg_reg1_set_bits(I3CG_REG1_SCL_IN_SW_MODE_VAL);
        }
    }

    fn gen_internal_stop(&mut self) {
        self.i3cg_reg1_clear_bits(I3CG_REG1_SCL_IN_SW_MODE_VAL);
        self.i3cg_reg1_clear_bits(I3CG_REG1_SDA_IN_SW_MODE_VAL);
        self.i3cg_reg1_set_bits(I3CG_REG1_SCL_IN_SW_MODE_VAL);
        self.i3cg_reg1_set_bits(I3CG_REG1_SDA_IN_SW_MODE_VAL);
    }

    fn enter_sw_mode(&mut self) {
        i3c_debug!(self.logger, "enter sw mode");
        let mut reg = self.i3cg_read_reg1();
        reg |= I3CG_REG1_SCL_IN_SW_MODE_VAL | I3CG_REG1_SDA_IN_SW_MODE_VAL;
        self.i3cg_reg1_overwrite(reg);
        reg |= I3CG_REG1_SCL_IN_SW_MODE_EN | I3CG_REG1_SDA_IN_SW_MODE_EN;
        self.i3cg_reg1_overwrite(reg);
    }

    fn exit_sw_mode(&mut self) {
        let mut reg = self.i3cg_read_reg1();
        reg &= !(I3CG_REG1_SCL_IN_SW_MODE_EN | I3CG_REG1_SDA_IN_SW_MODE_EN);
        self.i3cg_reg1_overwrite(reg);
    }

    /// Thread-side response drain — the old ISR `end_xfer`, minus the
    /// transfer-pointer handoff: the ISR only latched completion (see
    /// [`isr_service`]), so this runs with the thread's own `&mut xfer` and
    /// no `unsafe`.
    fn process_responses(&mut self, config: &mut I3cConfig, xfer: &mut I3cXfer) {
        let nresp = self.isr().resp_buf_level();
        let mut ret = 0;

        for _ in 0..nresp {
            let resp = self.isr().pop_response();

            let tid = field_get(resp, RESPONSE_PORT_TID_MASK, RESPONSE_PORT_TID_SHIFT) as usize;
            let rx_len = field_get(
                resp,
                RESPONSE_PORT_DATA_LEN_MASK,
                RESPONSE_PORT_DATA_LEN_SHIFT,
            ) as usize;
            let err = field_get(
                resp,
                RESPONSE_PORT_ERR_STATUS_MASK,
                RESPONSE_PORT_ERR_STATUS_SHIFT,
            );

            i3c_debug!(
                self.logger,
                "process_responses: tid={}, rx_len={}, err={}",
                tid,
                rx_len,
                err
            );
            if tid >= xfer.cmds.len() {
                if rx_len > 0 {
                    self.isr().rx_fifo_drain(rx_len);
                }
                // Reject an out-of-sync response TID.
                ret = -1;
                continue;
            }

            // `get_mut` (not `[tid]`) keeps the scatter path panic-free for the
            // `no_panics` analysis; `tid < len` is already guaranteed above.
            let Some(cmd) = xfer.cmds.get_mut(tid) else {
                continue;
            };
            cmd.rx_len = u32::try_from(rx_len).unwrap_or(0);
            cmd.ret = i32::try_from(err).unwrap_or(-1);
            // Accumulate errors by response TID.
            if cmd.ret != 0 {
                ret = cmd.ret;
            }

            if rx_len == 0 {
                continue;
            }

            if err == 0 {
                // `get_mut(..rx_len)` guards a malformed hardware length that
                // would otherwise panic on `rx_buf[..rx_len]`; on mismatch the
                // bytes are drained instead.
                if let Some(dst) = cmd.rx.as_deref_mut().and_then(|b| b.get_mut(..rx_len)) {
                    self.isr().rx_fifo_read(dst);
                } else {
                    self.isr().rx_fifo_drain(rx_len);
                    // Reject responses larger than the caller's buffer.
                    cmd.ret = -1;
                    cmd.rx_len = 0;
                    ret = -1;
                }
            } else if rx_len > 0 {
                self.isr().rx_fifo_drain(rx_len);
            }
        }

        if ret != 0 {
            // Keep the IBI queue while recovering transfer queues.
            // enter_halt isn't expected to fail; reset_ctrl still runs
            // unconditionally, and a halt failure is caught below via halt_ok.
            let halt_ok = self.enter_halt(false, config).is_ok();
            let reset_ok = self.reset_ctrl(RESET_CTRL_XFER_QUEUES).is_ok();
            let exit_ok = self.exit_halt(config).is_ok();
            if !(halt_ok && reset_ok && exit_ok) {
                self.xfer_faulted.store(true, Ordering::Release);
            }
        }

        xfer.ret = ret;
    }
}

impl<'s, C: Block<I3cRegisterBlock>, Y: FnMut(u32)> HardwareCore for I3c<'s, C, Y> {
    fn init(&mut self, config: &mut I3cConfig) -> Result<(), I3cError> {
        i3c_debug!(self.logger, "i3c init");

        // Block transfers while hardware is partially initialized.
        self.xfer_faulted.store(true, Ordering::Release);

        self.global_reset_deassert(I3C_GLOBAL_RESET_DEASSERT_MASK);

        self.i3cg_program_reg1(I3C_DEFAULT_STATIC_ADDR);
        let reg = self.i3cg_read_reg1();
        i3c_debug!(self.logger, "i3cg_reg1: {:#x}", reg);

        self.i3cg_write_reg0(0x0);
        let reg = self.i3cg_read_reg0();
        i3c_debug!(self.logger, "i3cg_reg0: {:#x}", reg);

        self.core_reset_assert();
        self.clock_on();
        self.core_reset_deassert();
        self.i3c_disable(config.is_secondary);

        // Drop pre-reset ISR and work-queue state while IRQs are disabled.
        isr_events(self.bus() as usize).reset();
        ibi_workq::i3c_ibi_workq_clear(self.bus() as usize);

        // Invalidate the software target-address cache too.
        if let Some(tc) = config.target_config.as_mut() {
            tc.addr = None;
        }

        i3c_debug!(
            self.logger,
            "bus num: {}, is_secondary: {}",
            self.bus(),
            config.is_secondary
        );

        self.assert_all_queue_resets();

        self.poll(
            |hw| hw.read_reset_ctrl(),
            |val| val == 0,
            I3C_INIT_POLL_DELAY_NS,
            I3C_POLL_MAX_ITERS,
        )
        .map_err(|_| I3cError::Timeout)?;

        self.set_role(config.is_secondary);
        self.init_clock(config);

        self.isr().clear_intr_status(I3C_INTR_STATUS_ALL_BITS);
        if config.is_secondary {
            self.enable_target_irqs();
        } else {
            self.enable_master_irqs();
        }

        config.sir_allowed_by_sw = false;

        self.set_ibi_data_threshold(I3C_IBI_DATA_THRESHOLD_MAX);
        self.set_rx_buf_threshold(0);

        self.init_pid(config);

        // Clamp hardware depth to the software DAT capacity.
        config.maxdevs = self.dat_depth().min(MAX_DEVICES_PER_BUS as u16);
        config.free_pos = if config.maxdevs == 32 {
            u32::MAX
        } else {
            (1u32 << config.maxdevs) - 1
        };
        config.need_da = 0;

        for i in 0..(config.maxdevs) {
            self.dat_set_reject(i.into());
        }

        self.write_mr_reject(I3C_INTR_STATUS_ALL_BITS);
        self.write_sir_reject(I3C_INTR_STATUS_ALL_BITS);
        self.set_hot_join_nack(true);

        if config.is_secondary {
            // Apply the configured target static address.
            let static_addr = config
                .target_config
                .as_ref()
                .and_then(|t| t.static_addr)
                .unwrap_or(9);
            self.program_secondary_static_addr(static_addr);
        } else {
            self.program_primary_dynamic_addr(8);
        }

        self.i3c_enable(config);

        i3c_debug!(self.logger, "i3c enabled");
        if !config.is_secondary {
            self.enable_ibi_thld_irq();
        }
        self.set_hot_join_nack(false);
        i3c_debug!(self.logger, "i3c init done");

        // Initialization completed; transfers are safe again.
        self.xfer_faulted.store(false, Ordering::Release);

        // Safety: Ensure memory barrier and init completion before interrupts are enabled by the caller
        core::sync::atomic::compiler_fence(Ordering::SeqCst);
        Ok(())
    }

    fn bus_num(&self) -> u8 {
        self.bus()
    }

    fn i3c_disable(&mut self, is_secondary: bool) {
        i3c_debug!(self.logger, "i3c disable");
        if !self.controller_enabled() {
            return;
        }

        if is_secondary {
            self.enter_sw_mode();
        }
        self.disable_controller();

        if is_secondary {
            self.toggle_scl_in(8);
            self.gen_internal_stop();
            self.exit_sw_mode();
        }
    }

    fn i3c_enable(&mut self, config: &I3cConfig) {
        i3c_debug!(self.logger, "i3c enable");
        if config.is_secondary {
            i3c_debug!(self.logger, "i3c enable as secondary");
            self.isr().write_slv_event_ctrl(0);
            self.enter_sw_mode();
            self.enable_controller_secondary();
            let wait_cnt = self.ibi_free_cycles();
            let wait_ns = wait_cnt * config.core_period;
            (self.yield_fn)(wait_ns * 100_u32);
            self.toggle_scl_in(8);
            if self.controller_enabled() {
                self.gen_internal_stop();
            }
            self.exit_sw_mode();
        } else {
            self.enable_controller_primary();
        }
    }

    fn set_role(&mut self, is_secondary: bool) {
        self.set_dev_op_mode(u8::from(is_secondary));
    }

    fn isr_ctx(&self, is_secondary: bool) -> IsrCtx {
        // The ISR runs atomically with respect to the thread on this single-core
        // target, so device access through the `IsrRegs` handle stays serialized
        // (see `IsrRegs`).
        IsrCtx {
            regs: self.isr(),
            is_secondary,
        }
    }
}

impl<'s, C: Block<I3cRegisterBlock>, Y: FnMut(u32)> HardwareClock for I3c<'s, C, Y> {
    fn init_clock(&mut self, config: &mut I3cConfig) {
        // `unwrap_or` + `.max(1)` (not `.expect()` / raw divides) keep this
        // panic-free for the `no_panics` analysis: a missing/zero core clock
        // cannot trigger an `expect` panic or a divide-by-zero. For a valid
        // config the values are unchanged. `period` is a local clamped `>= 1`
        // so the compiler proves every `div_ceil(period)` divisor non-zero.
        let clk_rate = config.core_clk_hz.unwrap_or(I3C_MIN_CORE_CLK_SDR).max(1);
        i3c_debug!(self.logger, "i3c clock rate: {} Hz", clk_rate);
        config.core_period = (NSEC_PER_SEC).div_ceil(clk_rate);
        let period = config.core_period.max(1);

        let ns_to_cnt_u8 = |ns: u32| -> u8 { u8::try_from(ns.div_ceil(period)).unwrap_or(u8::MAX) };
        let ns_to_cnt_u16 =
            |ns: u32| -> u16 { u16::try_from(ns.div_ceil(period)).unwrap_or(u16::MAX) };

        // I2C FM
        let (fm_hi_ns, fm_lo_ns) = self.calc_i2c_clk(config.i2c_scl_hz);
        self.set_i2c_fm_timing(ns_to_cnt_u16(fm_hi_ns), ns_to_cnt_u16(fm_lo_ns));

        // Program FMP at the requested rate above 400 kHz.
        let fmp_target_hz = if config.i2c_scl_hz > 400_000 {
            config.i2c_scl_hz
        } else {
            1_000_000
        };
        let (i2c_fmp_hi_ns, i2c_fmp_lo_ns) = self.calc_i2c_clk(fmp_target_hz);
        self.set_i2c_fmp_timing(ns_to_cnt_u8(i2c_fmp_hi_ns), ns_to_cnt_u16(i2c_fmp_lo_ns));

        // I3C OD
        let (od_hi_ns, od_lo_ns) =
            if config.i3c_od_scl_hi_period_ns != 0 && config.i3c_od_scl_lo_period_ns != 0 {
                (
                    config.i3c_od_scl_hi_period_ns,
                    config.i3c_od_scl_lo_period_ns,
                )
            } else {
                (i2c_fmp_hi_ns, i2c_fmp_lo_ns)
            };
        self.set_od_timing(ns_to_cnt_u8(od_hi_ns), ns_to_cnt_u8(od_lo_ns));

        // I3C PP
        let (i3c_pp_hi_ns, i3c_pp_lo_ns) =
            if config.i3c_pp_scl_hi_period_ns != 0 && config.i3c_pp_scl_lo_period_ns != 0 {
                (
                    config.i3c_pp_scl_hi_period_ns,
                    config.i3c_pp_scl_lo_period_ns,
                )
            } else {
                let total_ns = NSEC_PER_SEC.div_ceil(config.i3c_scl_hz.max(1));
                let hi_ns = core::cmp::min(I3C_BUS_THIGH_MAX_NS, total_ns.saturating_sub(1));
                let lo_ns = total_ns.saturating_sub(hi_ns).max(1);
                (hi_ns, lo_ns)
            };
        self.set_pp_timing(ns_to_cnt_u8(i3c_pp_hi_ns), ns_to_cnt_u8(i3c_pp_lo_ns));

        // SDA TX hold time (`period` is the clamped, provably-non-zero divisor)
        let hold_steps = (config.sda_tx_hold_ns)
            .div_ceil(period)
            .clamp(SDA_TX_HOLD_MIN, SDA_TX_HOLD_MAX);
        let mut reg = self.read_sda_hold();
        reg = (reg & !SDA_TX_HOLD_MASK) | ((hold_steps & 0x7) << 16);
        self.write_sda_hold(reg);

        // BUS_FREE_TIMING
        self.write_bus_free_timing(I3C_BUS_FREE_TIMING_RESET);
    }

    fn calc_i2c_clk(&mut self, fscl_hz: u32) -> (u32, u32) {
        // `.max(1)` on both the SCL frequency and the resulting period keeps the
        // downstream `div_ceil(period_ns)` divisors provably non-zero (panic-free
        // for the `no_panics` analysis); a valid `fscl_hz` is unaffected.
        let period_ns: u32 = (1_000_000_000u32).div_ceil(fscl_hz.max(1)).max(1);

        let (lo_min, hi_min): (u32, u32) = if fscl_hz <= 100_000 {
            (
                I3C_BUS_I2C_STD_TLOW_MIN_NS + I3C_BUS_I2C_STD_TF_MAX_NS,
                I3C_BUS_I2C_STD_THIGH_MIN_NS + I3C_BUS_I2C_STD_TR_MAX_NS,
            )
        } else if fscl_hz <= 400_000 {
            (
                I3C_BUS_I2C_FM_TLOW_MIN_NS + I3C_BUS_I2C_FM_TF_MAX_NS,
                I3C_BUS_I2C_FM_THIGH_MIN_NS + I3C_BUS_I2C_FM_TR_MAX_NS,
            )
        } else {
            (
                I3C_BUS_I2C_FMP_TLOW_MIN_NS + I3C_BUS_I2C_FMP_TF_MAX_NS,
                I3C_BUS_I2C_FMP_THIGH_MIN_NS + I3C_BUS_I2C_FMP_TR_MAX_NS,
            )
        };

        // Split the period remaining after timing minima.
        let leftover = period_ns.saturating_sub(lo_min.saturating_add(hi_min));
        let lo = lo_min + leftover / 2;
        let hi = hi_min + leftover.saturating_sub(leftover / 2);

        (hi, lo)
    }

    fn init_pid(&mut self, config: &mut I3cConfig) {
        let bus = self.bus();
        self.set_pid_mfg_id(I3C_AST10X0_MIPI_MANUF_ID);

        let rev_id: u32 = self.hw_rev_id();
        let mut reg: u32 = rev_id << 16 | u32::from(bus) << 12;
        reg |= 0xa000_0000;
        self.write_slv_pid_value(reg);
        let mut reg: u32 = self.read_slv_char_ctrl();
        reg &= !SLV_DCR_MASK;
        reg |= (config.dcr << 8) | 0x66;
        self.write_slv_char_ctrl(reg);
    }
}

impl<'s, C: Block<I3cRegisterBlock>, Y: FnMut(u32)> HardwareFifo for I3c<'s, C, Y> {
    fn wr_tx_fifo(&mut self, bytes: &[u8]) {
        self.tx_fifo_write(bytes);
    }

    fn rd_rx_fifo(&mut self, out: &mut [u8]) {
        self.isr().rx_fifo_read(out);
    }

    fn rd_ibi_fifo(&mut self, out: &mut [u8]) {
        self.isr().ibi_fifo_read(out);
    }
}

impl<'s, C: Block<I3cRegisterBlock>, Y: FnMut(u32)> HardwareRecovery for I3c<'s, C, Y> {
    fn enter_sw_mode(&mut self) {
        self.enter_sw_mode();
    }

    fn exit_sw_mode(&mut self) {
        self.exit_sw_mode();
    }

    fn i3c_toggle_scl_in(&mut self, count: u32) {
        self.toggle_scl_in(count);
    }

    fn gen_internal_stop(&mut self) {
        self.gen_internal_stop();
    }

    fn even_parity(byte: u8) -> bool {
        let mut parity = false;
        let mut b = byte;

        while b != 0 {
            parity = !parity;
            b &= b - 1;
        }

        !parity
    }
}

impl<'s, C: Block<I3cRegisterBlock>, Y: FnMut(u32)> HardwareTransfer for I3c<'s, C, Y> {
    fn set_ibi_mdb(&mut self, mdb: u8) {
        self.write_ibi_mdb(mdb);
    }

    fn exit_halt(&mut self, config: &mut I3cConfig) -> Result<(), I3cError> {
        let state = self.isr().xfer_status();
        let expected = if config.is_secondary {
            CM_TFR_STS_TARGET_HALT
        } else {
            CM_TFR_STS_MASTER_HALT
        };

        if state != expected {
            return Ok(());
        }

        self.resume();

        let rc = self.poll(
            |hw| u32::from(hw.isr().xfer_status()),
            |val| val != u32::from(expected),
            I3C_CTRL_POLL_DELAY_NS,
            I3C_POLL_MAX_ITERS,
        );

        if rc.is_err() {
            i3c_debug!(self.logger, "exit_halt: timeout");
            return Err(I3cError::Timeout);
        }
        Ok(())
    }

    fn enter_halt(&mut self, by_sw: bool, config: &mut I3cConfig) -> Result<(), I3cError> {
        let expected = if config.is_secondary {
            CM_TFR_STS_TARGET_HALT
        } else {
            CM_TFR_STS_MASTER_HALT
        };

        if by_sw {
            self.abort();
        }

        let rc = self.poll(
            |hw| u32::from(hw.isr().xfer_status()),
            |val| val == u32::from(expected),
            I3C_CTRL_POLL_DELAY_NS,
            I3C_POLL_MAX_ITERS,
        );

        if rc.is_err() {
            i3c_debug!(self.logger, "enter_halt: timeout");
            return Err(I3cError::Timeout);
        }
        Ok(())
    }

    fn reset_ctrl(&mut self, reset: u32) -> Result<(), I3cError> {
        let reg = reset & RESET_CTRL_ALL;

        if reg == 0 {
            return Ok(());
        }

        self.write_reset_ctrl(reg);
        let rc = self.poll(
            |hw| hw.read_reset_ctrl(),
            |val| val == 0,
            I3C_CTRL_POLL_DELAY_NS,
            I3C_POLL_MAX_ITERS,
        );

        if rc.is_err() {
            i3c_debug!(self.logger, "reset_ctrl: timeout");
            return Err(I3cError::Timeout);
        }
        Ok(())
    }

    fn ibi_enable(&mut self, config: &mut I3cConfig, addr: u8) -> Result<(), I3cDrvError> {
        self.ensure_xfer_ready()?;
        // Enforce the role at the hardware boundary.
        if config.is_secondary {
            return Err(I3cDrvError::Access);
        }
        let dev_idx = config
            .attached
            .find_dev_idx_by_addr(addr)
            .ok_or(I3cDrvError::NoSuchDev)?;
        i3c_debug!(self.logger, "ibi_enable: dev_idx={}", dev_idx);
        // `get(dev_idx)` (not `[dev_idx]`) keeps this path panic-free for the
        // `no_panics` analysis; `find_dev_idx_by_addr` already returns a valid
        // index.
        let pos_opt = config
            .attached
            .pos_of(dev_idx)
            .or_else(|| config.attached.devices.get(dev_idx).and_then(|d| d.pos));

        let pos: u8 = pos_opt.ok_or(I3cDrvError::NoDatPos)?;
        i3c_debug!(self.logger, "ibi_enable: pos={}", pos);
        let dev = config
            .attached
            .devices
            .get(dev_idx)
            .ok_or(I3cDrvError::NoSuchDev)?;
        if dev.kind != DevKind::I3c || dev.da_state != DaState::Verified {
            return Err(I3cDrvError::Access);
        }
        let tgt_bcr: u32 = u32::from(dev.bcr);
        let dyn_addr = dev.dyn_addr;

        // Accept locally before sending ENEC.
        let orig_reg = self.dat_read(pos.into());
        let mut reg = orig_reg;
        reg &= !DEV_ADDR_TABLE_SIR_REJECT;
        if tgt_bcr & I3C_BCR_IBI_PAYLOAD_HAS_DATA_BYTE != 0 {
            reg |= DEV_ADDR_TABLE_IBI_MDB | DEV_ADDR_TABLE_IBI_PEC;
        }

        self.dat_write_raw(pos.into(), reg);

        let orig_sir_reject = self.read_sir_reject();
        let mut sir_reject = orig_sir_reject;
        sir_reject &= !bit(pos.into());
        self.write_sir_reject(sir_reject);

        self.enable_ibi_thld_irq();

        let events = I3C_CCC_EVT_INTR;
        if let Err(e) = ccc_events_set(self, config, dyn_addr, true, events) {
            // Preserve local acceptance after an ambiguous ENEC result.
            if !matches!(e, I3cDrvError::Timeout | I3cDrvError::RespError) {
                self.dat_write_raw(pos.into(), orig_reg);
                self.write_sir_reject(orig_sir_reject);
            }
            return Err(e);
        }

        i3c_debug!(self.logger, "i3cd030 (SIR reject) = {:#x}", sir_reject);
        i3c_debug!(
            self.logger,
            "i3cd040 (IBI thld) = {:#x}",
            self.read_intr_status_en()
        );
        i3c_debug!(
            self.logger,
            "i3cd044 (IBI thld sig) = {:#x}",
            self.read_intr_signal_en()
        );
        i3c_debug!(
            self.logger,
            "i3cd280 dat_addr[{}] = {:#x}",
            pos,
            self.dat_read(pos.into())
        );
        i3c_debug!(self.logger, "ibi_enable done");
        Ok(())
    }

    fn ibi_disable(&mut self, config: &mut I3cConfig, addr: u8) -> Result<(), I3cDrvError> {
        self.ensure_xfer_ready()?;
        if config.is_secondary {
            return Err(I3cDrvError::Access);
        }
        let dev_idx = config
            .attached
            .find_dev_idx_by_addr(addr)
            .ok_or(I3cDrvError::NoSuchDev)?;
        let pos_opt = config
            .attached
            .pos_of(dev_idx)
            .or_else(|| config.attached.devices.get(dev_idx).and_then(|d| d.pos));
        let pos: u8 = pos_opt.ok_or(I3cDrvError::NoDatPos)?;
        let dyn_addr = config
            .attached
            .devices
            .get(dev_idx)
            .ok_or(I3cDrvError::NoSuchDev)
            .and_then(|dev| {
                if dev.kind == DevKind::I3c && dev.da_state == DaState::Verified {
                    Ok(dev.dyn_addr)
                } else {
                    Err(I3cDrvError::Access)
                }
            })?;

        // Send DISEC before rejecting locally.
        let disec_result = ccc_events_set(self, config, dyn_addr, false, I3C_CCC_EVT_INTR);

        // Reject locally even if DISEC fails.
        let mut reg = self.dat_read(pos.into());
        reg |= DEV_ADDR_TABLE_SIR_REJECT;
        reg &= !(DEV_ADDR_TABLE_IBI_MDB | DEV_ADDR_TABLE_IBI_PEC);
        self.dat_write_raw(pos.into(), reg);

        let mut sir_reject = self.read_sir_reject();
        sir_reject |= bit(pos.into());
        self.write_sir_reject(sir_reject);

        disec_result
    }

    fn start_xfer(&mut self, _config: &mut I3cConfig, xfer: &mut I3cXfer) {
        xfer.ret = -1;

        // Clear stale completion and response state.
        if isr_events(self.bus() as usize).take_pending() != 0 {
            i3c_debug!(self.logger, "cleared stale transfer completion");
        }
        let nresp = self.isr().resp_buf_level();
        for _ in 0..nresp {
            let resp = self.isr().pop_response();
            // Drain stale response data with its descriptor.
            let rx_len = field_get(
                resp,
                RESPONSE_PORT_DATA_LEN_MASK,
                RESPONSE_PORT_DATA_LEN_SHIFT,
            ) as usize;
            if rx_len > 0 {
                self.isr().rx_fifo_drain(rx_len);
            }
        }
        // Re-arm IRQs masked by a late response.
        self.unmask_master_xfer_irqs();

        for cmd in xfer.cmds.iter() {
            if let Some(tx) = cmd.tx {
                let take = tx.len().min(cmd.tx_len as usize);
                if take > 0 {
                    i3c_debug!(self.logger, "start_xfer: write {} bytes", take);
                    self.wr_tx_fifo(&tx[..take]);
                }
            }
        }
        self.set_resp_buf_threshold(u8::try_from(xfer.cmds.len().saturating_sub(1)).unwrap_or(0));

        for cmd in xfer.cmds.iter() {
            i3c_debug!(
                self.logger,
                "start_xfer: cmd: cmd_hi={:#x}, cmd_lo={:#x}",
                cmd.cmd_hi,
                cmd.cmd_lo
            );
            self.push_cmd(cmd.cmd_hi);
            self.push_cmd(cmd.cmd_lo);
        }
    }

    fn wait_xfer_complete(
        &mut self,
        config: &mut I3cConfig,
        xfer: &mut I3cXfer,
        timeout_us: u32,
    ) -> bool {
        let events = isr_events(self.bus() as usize);

        // Cooperative-yield bounded poll (Delta D2) on the ISR's latched
        // status; the ISR masked the sources, so on a hit this thread owns
        // the response queue and drains it into its own `xfer` — no `&mut`
        // ever crosses the ISR boundary.
        let mut left = timeout_us;
        loop {
            let pending = events.take_pending();
            if pending & (INTR_RESP_READY_STAT | INTR_TRANSFER_ERR_STAT | INTR_TRANSFER_ABORT_STAT)
                != 0
            {
                self.process_responses(config, xfer);
                if xfer.ret == 0
                    && pending & (INTR_TRANSFER_ERR_STAT | INTR_TRANSFER_ABORT_STAT) != 0
                {
                    // Recover transfer-level errors lacking a response.
                    xfer.ret = -1;
                    // enter_halt isn't expected to fail; reset_ctrl still runs
                    // unconditionally, and a halt failure is caught below via
                    // halt_ok.
                    let halt_ok = self.enter_halt(false, config).is_ok();
                    let reset_ok = self.reset_ctrl(RESET_CTRL_XFER_QUEUES).is_ok();
                    let exit_ok = self.exit_halt(config).is_ok();
                    if !(halt_ok && reset_ok && exit_ok) {
                        self.xfer_faulted.store(true, Ordering::Release);
                    }
                }
                self.unmask_master_xfer_irqs();
                return true;
            }
            if left == 0 {
                break;
            }
            (self.yield_fn)(1_000);
            left -= 1;
        }

        // Recover and re-arm after timeout.
        self.recover_timeout_xfer(config);
        false
    }

    fn detach_i3c_dev(&mut self, pos: usize) {
        self.dat_set_reject(pos);
    }

    fn attach_i3c_dev(&mut self, pos: usize, addr: u8) -> Result<(), I3cDrvError> {
        let mut da_with_parity = addr;
        if Self::even_parity(addr) {
            da_with_parity |= 1 << 7;
        }

        self.dat_program_addr(pos, da_with_parity);

        Ok(())
    }

    fn attach_i2c_dev(&mut self, pos: usize, static_addr: u8) -> Result<(), I3cDrvError> {
        // Legacy I2C entry: static address in the low field, the LEGACY bit
        // routes transfers through the controller's I2C engine; SIR/MR stay
        // rejected (an I2C device cannot raise them).
        let raw = DEV_ADDR_TABLE_LEGACY_I2C_DEV
            | DEV_ADDR_TABLE_SIR_REJECT
            | DEV_ADDR_TABLE_MR_REJECT
            | field_prep(DEV_ADDR_TABLE_STATIC_ADDR, u32::from(static_addr));
        self.dat_write_raw(pos, raw);
        Ok(())
    }

    fn i2c_priv_xfer<'a>(
        &mut self,
        config: &mut I3cConfig,
        pos: u8,
        ops: &mut [I2cOp<'a>],
    ) -> Result<(), I3cDrvError> {
        self.ensure_xfer_ready()?;
        // Enforce the role at the hardware boundary.
        if config.is_secondary {
            return Err(I3cDrvError::Access);
        }
        if ops.is_empty() {
            return Ok(());
        }
        // Same TID-width bound as private I3C transfers.
        if ops.len() > MAX_PRIV_XFER_CMDS {
            return Err(I3cDrvError::TooManyMsgs);
        }
        // Pre-validate every length before consuming any buffer
        // (all-or-nothing, mirroring priv_xfer_build_cmds).
        for op in ops.iter() {
            let len = match op {
                I2cOp::Write(b) => b.len(),
                I2cOp::Read(b) => b.len(),
            };
            if len == 0 || len > MAX_XFER_DATA_LEN {
                return Err(I3cDrvError::Invalid);
            }
        }

        // The DAT entry marks the device as legacy I2C, so the SPEED field
        // selects between the I2C timing sets programmed by init_clock.
        let speed = if config.i2c_scl_hz > 400_000 {
            SpeedI2c::Fmp
        } else {
            SpeedI2c::Fm
        } as u32;

        let mut cmds: heapless::Vec<I3cCmd<'a>, MAX_CMDS> = heapless::Vec::new();
        // Save requested lengths before responses overwrite `rx_len`.
        let mut requested_rx_len: [usize; MAX_PRIV_XFER_CMDS] = [0; MAX_PRIV_XFER_CMDS];
        let nops = ops.len();
        for (i, op) in ops.iter_mut().enumerate() {
            let mut cmd = I3cCmd::new();
            let len = match op {
                I2cOp::Write(b) => b.len(),
                I2cOp::Read(b) => {
                    if let Some(slot) = requested_rx_len.get_mut(i) {
                        *slot = b.len();
                    }
                    b.len()
                }
            };
            cmd.cmd_hi = field_prep(COMMAND_PORT_ATTR, COMMAND_ATTR_XFER_ARG)
                | field_prep(
                    COMMAND_PORT_ARG_DATA_LEN,
                    u32::try_from(len).map_err(|_| I3cDrvError::Invalid)?,
                );
            cmd.cmd_lo = field_prep(
                COMMAND_PORT_TID,
                u32::try_from(i).map_err(|_| I3cDrvError::Invalid)?,
            ) | field_prep(COMMAND_PORT_DEV_INDEX, u32::from(pos))
                | field_prep(COMMAND_PORT_SPEED, speed)
                | COMMAND_PORT_ROC;

            match op {
                I2cOp::Write(b) => {
                    cmd.tx = Some(*b);
                    cmd.tx_len = u32::try_from(len).map_err(|_| I3cDrvError::Invalid)?;
                }
                I2cOp::Read(b) => {
                    // Move the caller's reborrow into the command (same
                    // consume contract as priv_xfer); `take` leaves an empty
                    // slice behind.
                    let buf: &'a mut [u8] = core::mem::take(b);
                    cmd.rx = Some(buf);
                    cmd.rx_len = u32::try_from(len).map_err(|_| I3cDrvError::Invalid)?;
                    cmd.cmd_lo |= COMMAND_PORT_READ_TRANSFER;
                }
            }

            if i + 1 == nops {
                cmd.cmd_lo |= COMMAND_PORT_TOC;
            }
            cmds.push(cmd).map_err(|_| I3cDrvError::TooManyMsgs)?;
        }

        let mut xfer = I3cXfer::new(cmds.as_mut_slice());
        self.start_xfer(config, &mut xfer);

        if !self.wait_xfer_complete(config, &mut xfer, I3C_OP_TIMEOUT_US) {
            return Err(I3cDrvError::Timeout);
        }

        match xfer.ret {
            0 => {
                // Detect per-command short reads.
                for (i, requested) in requested_rx_len.iter().enumerate().take(nops) {
                    if *requested == 0 {
                        continue;
                    }
                    let Some(cmd) = cmds.get(i) else { continue };
                    if cmd.ret == 0 && (cmd.rx_len as usize) < *requested {
                        return Err(I3cDrvError::RespError);
                    }
                }
                Ok(())
            }
            // Completion with a failed response.
            _ => Err(I3cDrvError::RespError),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn do_ccc(
        &mut self,
        config: &mut I3cConfig,
        payload: &mut CccPayload<'_, '_>,
    ) -> Result<(), I3cDrvError> {
        self.ensure_xfer_ready()?;
        // Enforce the role at the hardware boundary.
        if config.is_secondary {
            return Err(I3cDrvError::Access);
        }
        let mut cmds = [I3cCmd {
            cmd_lo: 0,
            cmd_hi: 0,
            tx: None,
            rx: None,
            tx_len: 0,
            rx_len: 0,
            ret: 0,
        }];

        let mut pos = 0;
        let mut rnw: bool = false;
        let mut is_broadcast = false;
        let mut requested_rx_len: usize = 0;

        let (id, data_len) = {
            let Some(ccc) = payload.ccc.as_ref() else {
                return Err(I3cDrvError::Invalid);
            };
            (ccc.id, ccc.data.as_deref().map_or(0, <[u8]>::len))
        };
        // Reject lengths that exceed the command field.
        if data_len > MAX_XFER_DATA_LEN {
            return Err(I3cDrvError::Invalid);
        }

        let dbp_is_direct = id > 0x7F;
        let db: u8 = if dbp_is_direct && data_len > 0 {
            // Avoid indexing caller data.
            payload
                .ccc
                .as_ref()
                .and_then(|c| c.data.as_deref())
                .and_then(|d| d.first())
                .copied()
                .unwrap_or(0)
        } else {
            0
        };

        {
            let cmd = &mut cmds[0];

            if id <= 0x7F {
                is_broadcast = true;

                if data_len > 0
                    && let Some(d) = payload.ccc.as_ref().and_then(|c| c.data.as_deref())
                {
                    cmd.tx = Some(d);
                    cmd.tx_len = u32::try_from(data_len).map_err(|_| I3cDrvError::Invalid)?;
                }
            } else {
                let Some(tgt_addr) = payload
                    .targets
                    .as_ref()
                    .and_then(|ts| ts.first())
                    .map(|t| t.addr)
                else {
                    return Err(I3cDrvError::Invalid);
                };
                let target_state = config
                    .attached
                    .devices
                    .iter()
                    .find(|dev| dev.kind == DevKind::I3c && dev.dyn_addr == tgt_addr)
                    .map(|dev| dev.da_state);
                // Unknown targets allow only discovery and DAA operations.
                let allowed_for_unknown = matches!(
                    id,
                    I3C_CCC_GETPID
                        | I3C_CCC_GETBCR
                        | I3C_CCC_GETDCR
                        | I3C_CCC_GETMWL
                        | I3C_CCC_GETMRL
                        | I3C_CCC_GETSTATUS
                        | I3C_CCC_GETMXDS
                        | I3C_CCC_SETNEWDA
                );
                if !matches!(target_state, Some(DaState::Verified))
                    && !(matches!(target_state, Some(DaState::Unknown)) && allowed_for_unknown)
                {
                    return Err(I3cDrvError::Access);
                }
                let pos_ops = config.attached.pos_of_addr(tgt_addr);
                i3c_debug!(
                    self.logger,
                    "do_ccc: tgt_addr=0x{:02x}, pos_ops={:?}",
                    tgt_addr,
                    pos_ops
                );
                pos = match pos_ops {
                    Some(p) => p,
                    None => return Err(I3cDrvError::Invalid),
                };
                i3c_debug!(
                    self.logger,
                    "do_ccc: tgt_addr=0x{:02x}, pos={}",
                    tgt_addr,
                    pos
                );

                let Some(tp) = payload.targets.as_deref_mut().and_then(|ts| ts.first_mut()) else {
                    return Err(I3cDrvError::Invalid);
                };

                rnw = tp.rnw;

                if rnw {
                    let len = tp.data.as_deref().map_or(0, <[u8]>::len);
                    if len == 0 || len > MAX_XFER_DATA_LEN {
                        return Err(I3cDrvError::Invalid);
                    }
                    requested_rx_len = len;
                    cmd.rx_len = u32::try_from(len).map_err(|_| I3cDrvError::Invalid)?;
                    cmd.rx = tp.data.as_deref_mut();
                } else {
                    let (d_opt, len) = match tp.data.as_deref() {
                        Some(d) => (Some(d), d.len()),
                        None => (None, 0),
                    };
                    if len > MAX_XFER_DATA_LEN {
                        return Err(I3cDrvError::Invalid);
                    }
                    cmd.tx = d_opt;
                    cmd.tx_len = u32::try_from(len).map_err(|_| I3cDrvError::Invalid)?;
                    tp.num_xfer = len;
                }
            }
        }

        let cmd = &mut cmds[0];
        cmd.cmd_hi = field_prep(COMMAND_PORT_ATTR, COMMAND_ATTR_XFER_ARG);

        if dbp_is_direct && data_len > 0 {
            cmd.cmd_lo |= COMMAND_PORT_DBP;
            cmd.cmd_hi |= field_prep(COMMAND_PORT_ARG_DB, db.into());
        }

        if rnw {
            cmd.cmd_hi |= field_prep(COMMAND_PORT_ARG_DATA_LEN, cmd.rx_len);
        } else {
            cmd.cmd_hi |= field_prep(COMMAND_PORT_ARG_DATA_LEN, cmd.tx_len);
        }

        cmd.cmd_lo |= field_prep(COMMAND_PORT_ATTR, COMMAND_ATTR_XFER_CMD)
            | field_prep(COMMAND_PORT_CMD, id.into())
            | field_prep(COMMAND_PORT_READ_TRANSFER, u32::from(rnw))
            | COMMAND_PORT_CP
            | COMMAND_PORT_ROC
            | COMMAND_PORT_TOC;

        if !is_broadcast {
            cmd.cmd_lo |= field_prep(COMMAND_PORT_DEV_INDEX, u32::from(pos));
        }

        if id == I3C_CCC_SETHID || id == I3C_CCC_DEVCTRL {
            cmd.cmd_lo |= field_prep(COMMAND_PORT_SPEED, SpeedI3c::I2cFmAsI3c as u32);
        }

        let mut xfer = I3cXfer::new(&mut cmds[..]);
        self.start_xfer(config, &mut xfer);

        if !self.wait_xfer_complete(config, &mut xfer, I3C_OP_TIMEOUT_US) {
            return Err(I3cDrvError::Timeout);
        }

        let ret = xfer.ret;
        // Copy before mutably borrowing the payload below.
        let actual_rx_len = cmds[0].rx_len as usize;
        // IBA_NACK is benign only for broadcast CCCs.
        if is_broadcast
            && ret == i32::try_from(RESPONSE_ERROR_IBA_NACK).map_err(|_| I3cDrvError::Invalid)?
        {
            return Ok(());
        }

        if is_broadcast && let Some(ccc_rw) = payload.ccc.as_mut() {
            let num_xfer = ccc_rw.data.as_deref().map(<[u8]>::len);
            if let Some(n) = num_xfer {
                ccc_rw.num_xfer = n;
            }
        }

        if !is_broadcast && rnw {
            let actual = actual_rx_len;
            if let Some(tp) = payload.targets.as_deref_mut().and_then(|ts| ts.first_mut()) {
                // Report the actual response length.
                tp.num_xfer = actual;
            }
            if ret == 0 && actual < requested_rx_len {
                // Reject short direct-read responses.
                return Err(I3cDrvError::RespError);
            }
        }

        match ret {
            0 => Ok(()),
            r if r == i32::try_from(RESPONSE_ERROR_ADDRESS_NACK).unwrap_or(-1) => {
                Err(I3cDrvError::AddressNack)
            }
            // The CCC completed with a response error.
            _ => Err(I3cDrvError::RespError),
        }
    }

    fn do_entdaa(&mut self, config: &mut I3cConfig, pos: u32) -> Result<(), I3cDrvError> {
        self.ensure_xfer_ready()?;
        // Enforce the role at the hardware boundary.
        if config.is_secondary {
            return Err(I3cDrvError::Access);
        }
        i3c_debug!(self.logger, "do_entdaa: pos={}", pos);
        let cmd = I3cCmd {
            cmd_lo: field_prep(COMMAND_PORT_ATTR, COMMAND_ATTR_ADDR_ASSGN_CMD)
                | field_prep(COMMAND_PORT_CMD, u32::from(I3C_CCC_ENTDAA))
                | field_prep(COMMAND_PORT_DEV_COUNT, 1)
                | field_prep(COMMAND_PORT_DEV_INDEX, pos)
                | COMMAND_PORT_ROC
                | COMMAND_PORT_TOC,
            cmd_hi: field_prep(COMMAND_PORT_ATTR, COMMAND_ATTR_XFER_ARG),
            tx: None,
            rx: None,
            tx_len: 0,
            rx_len: 0,
            ret: 0,
        };

        i3c_debug!(
            self.logger,
            "do_entdaa: cmd_lo=0x{:08x}, cmd_hi=0x{:08x}",
            cmd.cmd_lo,
            cmd.cmd_hi
        );
        let mut cmds = [cmd];
        let mut xfer = I3cXfer::new(&mut cmds[..]);
        xfer.ret = -1;

        self.start_xfer(config, &mut xfer);

        // Full operation budget — NOT the C driver's 10 ms. The C timeout is
        // wall-clock (`k_sem_take(K_MSEC(10))`); this driver's timeout unit is
        // cooperative-yield ticks, and a fast `yield_fn` makes the nominal
        // value run far shorter in real time. A short budget here aborts a
        // live ENTDAA mid-flight (halt + queue reset), wedging the DAA
        // handshake. An ENTDAA nobody answers still exits early via NACK.
        if !self.wait_xfer_complete(config, &mut xfer, I3C_OP_TIMEOUT_US) {
            return Err(I3cDrvError::Timeout);
        }

        i3c_debug!(self.logger, "do_entdaa: xfer done");
        match xfer.ret {
            0 => Ok(()),
            // Address NACK normally ends DAA.
            r if r == i32::try_from(RESPONSE_ERROR_ADDRESS_NACK).unwrap_or(-1) => {
                Err(I3cDrvError::DaaNack)
            }
            _ => Err(I3cDrvError::RespError),
        }
    }

    fn priv_xfer_build_cmds<'a>(
        &mut self,
        cmds: &mut [I3cCmd<'a>],
        msgs: &mut [I3cMsg<'a>],
        pos: u8,
    ) -> Result<(), I3cDrvError> {
        let cmds_len = cmds.len();
        if cmds_len != msgs.len() {
            return Err(I3cDrvError::Invalid);
        }

        // The transfer-ID field is 4 bits, so the message index used as the TID
        // must stay below `MAX_PRIV_XFER_CMDS`. A larger batch would see indices
        // >= 16 alias earlier commands once `field_prep` masks the TID, routing
        // their responses onto the wrong message. Reject before consuming any
        // buffer so the build stays all-or-nothing.
        if cmds_len > MAX_PRIV_XFER_CMDS {
            return Err(I3cDrvError::TooManyMsgs);
        }

        // Pre-validate every message before taking any buffer, so the build is
        // all-or-nothing: a bad message late in the batch must not leave the
        // earlier messages' `buf` already moved out to `None`. Non-consuming
        // (`as_deref`) — purely a length/presence check. The upper bound is the
        // 16-bit `COMMAND_PORT_ARG_DATA_LEN` field width; a longer buffer would
        // truncate silently in `field_prep` (the per-command `u32::try_from`
        // below only catches lengths above `u32::MAX`).
        for m in msgs.iter() {
            match m.buf.as_deref() {
                Some(b) if !b.is_empty() && b.len() <= MAX_XFER_DATA_LEN => {}
                _ => return Err(I3cDrvError::Invalid),
            }
        }

        // Zip (not parallel `cmds[i]`/`msgs[i]` indexing) so the build loop is
        // panic-free for the `no_panics` analysis; lengths are equal (checked).
        for (i, (cmd, m)) in cmds.iter_mut().zip(msgs.iter_mut()).enumerate() {
            let is_read = (m.flags & I3C_MSG_READ) != 0;

            // Move (`Option::take`) — never alias — the caller's buffer out of
            // the message and into the command: the one `&'a mut` reborrow is
            // transferred, so the FIFO scatter path in `process_responses`
            // holds the only live reference. No `unsafe`, no second `&mut` to
            // the same memory. The message keeps only the transfer lengths
            // (`num_xfer`/`actual_len`); `m.buf` is `None` after this call and
            // no caller reads it post-transfer (the caller still owns the real
            // buffer the reborrow came from). Pre-validation above guarantees
            // the `Some(non-empty)` arm here, so no message is ever left with a
            // half-built (taken) buffer on the error path.
            let buf = match m.buf.take() {
                Some(b) if !b.is_empty() => b,
                other => {
                    m.buf = other;
                    return Err(I3cDrvError::Invalid);
                }
            };
            let len = buf.len();

            *cmd = I3cCmd {
                cmd_hi: field_prep(COMMAND_PORT_ATTR, COMMAND_ATTR_XFER_ARG)
                    | field_prep(
                        COMMAND_PORT_ARG_DATA_LEN,
                        u32::try_from(len).map_err(|_| I3cDrvError::Invalid)?,
                    ),
                cmd_lo: field_prep(
                    COMMAND_PORT_TID,
                    u32::try_from(i).map_err(|_| I3cDrvError::Invalid)?,
                ) | field_prep(COMMAND_PORT_DEV_INDEX, u32::from(pos))
                    | COMMAND_PORT_ROC,
                tx: None,
                rx: None,
                tx_len: 0,
                rx_len: 0,
                ret: 0,
            };

            if is_read {
                cmd.rx = Some(buf);
                cmd.rx_len = u32::try_from(len).map_err(|_| I3cDrvError::Invalid)?;
                cmd.cmd_lo |= COMMAND_PORT_READ_TRANSFER;
            } else {
                m.num_xfer = u32::try_from(len).map_err(|_| I3cDrvError::Invalid)?;
                // Downgrade the moved `&'a mut [u8]` to `&'a [u8]` for the TX
                // side (a move-coercion, not a reborrow — keeps lifetime `'a`).
                let tx_slice: &'a [u8] = buf;
                cmd.tx = Some(tx_slice);
                cmd.tx_len = u32::try_from(len).map_err(|_| I3cDrvError::Invalid)?;
            }

            let is_last = i + 1 == cmds_len;
            if is_last {
                cmd.cmd_lo |= COMMAND_PORT_TOC;
            }
        }

        Ok(())
    }

    fn priv_xfer(
        &mut self,
        config: &mut I3cConfig,
        pid: u64,
        msgs: &mut [I3cMsg],
    ) -> Result<(), I3cDrvError> {
        self.ensure_xfer_ready()?;
        // Enforce the role at the hardware boundary.
        if config.is_secondary {
            return Err(I3cDrvError::Access);
        }
        let pos_opt = config
            .attached
            .devices
            .iter()
            .position(|dev| {
                dev.kind == DevKind::I3c
                    && dev.pid == Some(pid)
                    && dev.da_state == DaState::Verified
            })
            .and_then(|idx| config.attached.pos_of(idx));
        let pos: u8 = pos_opt.ok_or(I3cDrvError::NoDatPos)?;

        if msgs.len() == 1 {
            let mut cmd = I3cCmd::new();
            let cmds = core::slice::from_mut(&mut cmd);

            self.priv_xfer_build_cmds(cmds, msgs, pos)?;

            let mut xfer = I3cXfer::new(cmds);
            self.start_xfer(config, &mut xfer);

            if !self.wait_xfer_complete(config, &mut xfer, I3C_OP_TIMEOUT_US) {
                return Err(I3cDrvError::Timeout);
            }

            if let Some(m) = msgs.first_mut()
                && (m.flags & I3C_MSG_READ) != 0
            {
                m.actual_len = xfer.cmds.first().map_or(0, |c| c.rx_len);
            }

            return match xfer.ret {
                0 => Ok(()),
                // Completion with a failed response.
                ret => Err(priv_xfer_error(ret)),
            };
        }

        let mut cmds: heapless::Vec<I3cCmd, MAX_CMDS> = heapless::Vec::new();
        for _ in 0..msgs.len() {
            // `?` (not `.unwrap()`) keeps this panic-free; > MAX_CMDS msgs is a
            // typed error, not a panic.
            cmds.push(I3cCmd {
                cmd_lo: 0,
                cmd_hi: 0,
                tx: None,
                rx: None,
                tx_len: 0,
                rx_len: 0,
                ret: 0,
            })
            .map_err(|_| I3cDrvError::TooManyMsgs)?;
        }

        self.priv_xfer_build_cmds(cmds.as_mut_slice(), msgs, pos)?;

        let mut xfer = I3cXfer::new(cmds.as_mut_slice());
        self.start_xfer(config, &mut xfer);

        if !self.wait_xfer_complete(config, &mut xfer, I3C_OP_TIMEOUT_US) {
            return Err(I3cDrvError::Timeout);
        }

        for (i, m) in msgs.iter_mut().enumerate() {
            if (m.flags & I3C_MSG_READ) != 0
                && let Some(c) = xfer.cmds.get(i)
            {
                m.actual_len = c.rx_len;
            }
        }

        match xfer.ret {
            0 => Ok(()),
            // Completion with a failed response.
            ret => Err(priv_xfer_error(ret)),
        }
    }

    fn mark_xfer_faulted(&mut self) {
        self.xfer_faulted.store(true, Ordering::Release);
    }
}

impl<'s, C: Block<I3cRegisterBlock>, Y: FnMut(u32)> HardwareTarget for I3c<'s, C, Y> {
    fn target_tx_write(&mut self, config: &I3cConfig, buf: &[u8]) -> Result<(), I3cDrvError> {
        self.ensure_xfer_ready()?;
        if !config.is_secondary {
            return Err(I3cDrvError::Access);
        }
        if buf.len() > MAX_XFER_DATA_LEN {
            return Err(I3cDrvError::Invalid);
        }
        let len = buf.len();
        self.wr_tx_fifo(buf);
        let cmd = field_prep(COMMAND_PORT_ATTR, COMMAND_ATTR_SLAVE_DATA_CMD)
            | field_prep(
                COMMAND_PORT_ARG_DATA_LEN,
                u32::try_from(len).map_err(|_| I3cDrvError::Invalid)?,
            )
            | field_prep(COMMAND_PORT_TID, Tid::TargetRdData as u32);

        self.push_cmd(cmd);
        Ok(())
    }

    fn target_ibi_raise_hj(&self, config: &mut I3cConfig) -> Result<(), I3cDrvError> {
        self.ensure_xfer_ready()?;
        if !config.is_secondary {
            return Err(I3cDrvError::Invalid);
        }
        if !self.hj_capable() {
            return Err(I3cDrvError::Invalid);
        }

        if self.dynamic_addr_valid() {
            return Err(I3cDrvError::Access);
        }

        self.raise_hot_join_request();

        Ok(())
    }

    fn target_pending_read_stage(
        &mut self,
        config: &mut I3cConfig,
        buf: &[u8],
        notifier: &mut I3cIbi,
    ) -> Result<(), I3cDrvError> {
        self.ensure_xfer_ready()?;
        if !config.is_secondary {
            return Err(I3cDrvError::Access);
        }
        let events = isr_events(self.bus() as usize);

        // A fault the ISR deferred (errored response / halted engine after a
        // CCC): recover here on the thread, where the wait policy lives.
        if events.take_fault() {
            i3c_debug!(self.logger, "recovering deferred target fault");
            // enter_halt isn't expected to fail; reset_ctrl still runs
            // unconditionally, and a halt failure is caught below via halt_ok.
            let halt_ok = self.enter_halt(false, config).is_ok();
            let reset_ok = self.reset_ctrl(RESET_CTRL_QUEUES).is_ok();
            let exit_ok = self.exit_halt(config).is_ok();
            if !(halt_ok && reset_ok && exit_ok) {
                // Block I/O after failed recovery.
                self.xfer_faulted.store(true, Ordering::Release);
                return Err(I3cDrvError::IoError);
            }
        }

        let reg = self.isr().read_slv_event_ctrl();
        if !(config.sir_allowed_by_sw && (reg & SLV_EVENT_CTRL_SIR_EN != 0)) {
            return Err(I3cDrvError::Access);
        }

        let Some(mdb) = notifier.first_byte() else {
            return Err(I3cDrvError::Invalid);
        };

        // Validate command lengths before writing the FIFO.
        if buf.len() > MAX_XFER_DATA_LEN
            || notifier
                .payload
                .is_some_and(|p| p.len() > MAX_XFER_DATA_LEN)
        {
            return Err(I3cDrvError::Invalid);
        }

        self.set_ibi_mdb(mdb);
        if let Some(p) = notifier.payload
            && !p.is_empty()
        {
            self.wr_tx_fifo(p);
        }

        let payload_len = u32::try_from(notifier.payload.map_or(0, <[u8]>::len))
            .map_err(|_| I3cDrvError::Invalid)?;
        let cmd: u32 = field_prep(COMMAND_PORT_ATTR, COMMAND_ATTR_SLAVE_DATA_CMD)
            | field_prep(COMMAND_PORT_ARG_DATA_LEN, payload_len)
            | field_prep(COMMAND_PORT_TID, Tid::TargetIbi as u32);
        events.target_ibi_done.reset();
        self.push_cmd(cmd);

        self.set_resp_buf_threshold(0);

        events.target_data_done.reset();
        events.target_read_done.store(false, Ordering::Release);
        self.target_tx_write(config, buf)?;

        self.raise_sir();

        Ok(())
    }

    fn target_pending_read_notify(
        &mut self,
        config: &mut I3cConfig,
        buf: &[u8],
        notifier: &mut I3cIbi,
    ) -> Result<(), I3cDrvError> {
        self.target_pending_read_stage(config, buf, notifier)?;
        let events = isr_events(self.bus() as usize);

        if !events
            .target_ibi_done
            .wait_for_us(I3C_OP_TIMEOUT_US, &mut self.yield_fn)
        {
            // Vendor C driver parity (`target_rst_worker`): an unanswered SIR
            // means the engine may be wedged beyond a queue reset — re-run the
            // full controller init. Side effects match the C driver: the
            // dynamic address is dropped (the bus master must re-run DAA) and
            // `sir_allowed_by_sw` is cleared until the next DA assignment.
            i3c_debug!(self.logger, "SIR timeout! Reset I3C controller");
            if let Err(e) = self.init(config) {
                // Keep the controller faulted after failed recovery.
                i3c_debug!(self.logger, "SIR timeout recovery init failed: {:?}", e);
                self.xfer_faulted.store(true, Ordering::Release);
            }
            return Err(I3cDrvError::IoError);
        }

        if !events
            .target_data_done
            .wait_for_us(I3C_OP_TIMEOUT_US, &mut self.yield_fn)
        {
            i3c_debug!(self.logger, "wait master read timeout! Reset queues");
            self.i3c_disable(config.is_secondary);
            if self.reset_ctrl(RESET_CTRL_QUEUES).is_err() {
                // Leave the engine disabled and faulted.
                i3c_debug!(self.logger, "target-data timeout: queue reset failed");
                self.xfer_faulted.store(true, Ordering::Release);
            } else {
                self.i3c_enable(config);
            }
            return Err(I3cDrvError::Timeout);
        }

        Ok(())
    }

    fn target_cancel_pending(&mut self, config: &mut I3cConfig) -> Result<(), I3cDrvError> {
        self.ensure_xfer_ready()?;
        if !config.is_secondary {
            return Err(I3cDrvError::Access);
        }
        // The recovery the blocking path runs when the controller never reads:
        // take the engine off the bus, reset the queues, bring it back.
        //
        // The interrupt service is what moves a received write and the response
        // of a read out of the hardware queues, and a caller that runs it from
        // its own loop has not yet run it for what arrived since the last
        // interrupt. Run it before the reset drops them: once before the engine
        // leaves the bus, and once for what arrived until then.
        let bus = self.bus() as usize;
        dispatch_i3c_irq(bus);
        self.i3c_disable(config.is_secondary);
        dispatch_i3c_irq(bus);
        if self.reset_ctrl(RESET_CTRL_QUEUES).is_err() {
            // Leave the engine disabled and faulted.
            self.xfer_faulted.store(true, Ordering::Release);
            return Err(I3cDrvError::IoError);
        }
        self.i3c_enable(config);
        let events = isr_events(bus);
        events.target_ibi_done.reset();
        events.target_data_done.reset();
        // `target_read_done` is left as it is: a read that completed before the
        // reset happened, and the caller takes it with `target_take_read_done`.
        Ok(())
    }
}

// =============================================================================
// Register access
// =============================================================================
//
// The I3C-global block packs one reg0/reg1 pair per bus, and the DAT is eight
// identically-shaped registers; the PAC gives each its own accessor, so these
// macros do the bus/position match once, here. The `_` arms are unreachable:
// `bus` comes from the controller token, and DAT positions are bounded by
// `dat_depth()` — kept panic-free regardless.

macro_rules! i3cg_reg0 {
    ($self:expr, $($ops:tt)*) => {{
        match $self.bus {
            0 => $self.i3cg().i3c010().$($ops)*,
            1 => $self.i3cg().i3c020().$($ops)*,
            2 => $self.i3cg().i3c030().$($ops)*,
            _ => $self.i3cg().i3c040().$($ops)*,
        }
    }};
}

macro_rules! i3cg_reg1 {
    ($self:expr, $($ops:tt)*) => {{
        match $self.bus {
            0 => $self.i3cg().i3c014().$($ops)*,
            1 => $self.i3cg().i3c024().$($ops)*,
            2 => $self.i3cg().i3c034().$($ops)*,
            _ => $self.i3cg().i3c044().$($ops)*,
        }
    }};
}

macro_rules! dat_reg {
    ($self:expr, $pos:expr, $($ops:tt)*) => {{
        match $pos {
            0 => $self.i3c().i3cd280().$($ops)*,
            1 => $self.i3c().i3cd284().$($ops)*,
            2 => $self.i3c().i3cd288().$($ops)*,
            3 => $self.i3c().i3cd28c().$($ops)*,
            4 => $self.i3c().i3cd290().$($ops)*,
            5 => $self.i3c().i3cd294().$($ops)*,
            6 => $self.i3c().i3cd298().$($ops)*,
            _ => $self.i3c().i3cd29c().$($ops)*,
        }
    }};
}

/// The register methods the interrupt handler also needs, on a handle it can keep.
///
/// The handler runs from a `static` registry, so it cannot borrow the thread-owned [`I3c`]
/// and cannot hold a second owned block. This handle points at the same bus's controller
/// block instead. It is taken from the owned block by [`I3c::isr`], so it exists only for a
/// bus whose token was consumed. The pointer targets MMIO, not a Rust object, so no Rust
/// memory is aliased, and access stays serialized because the single-core handler runs
/// atomically with respect to the thread.
#[derive(Clone, Copy)]
pub struct IsrRegs {
    ctrl: *const RegisterBlock,
    bus: u8,
}

impl IsrRegs {
    /// Bus index (0..=3).
    #[inline]
    #[must_use]
    pub fn bus(&self) -> u8 {
        self.bus
    }

    /// The controller block.
    #[inline]
    fn i3c(&self) -> &'static RegisterBlock {
        // SAFETY: `I3c::isr` took the pointer from the owned controller block, which is valid
        // MMIO for the program's lifetime; access is serialized as described on the type.
        // nosemgrep: ast1060-raw-deref-outside-boundary
        unsafe { &*self.ctrl }
    }

    /// I3CD004: currently assigned dynamic address.
    pub(crate) fn dynamic_addr(&self) -> u8 {
        self.i3c().i3cd004().read().dev_dynamic_addr().bits()
    }

    /// I3CD010: pop one word from the response queue.
    pub(crate) fn pop_response(&self) -> u32 {
        self.i3c().i3cd010().read().bits()
    }

    /// I3CD014: read `out.len()` bytes from the RX FIFO (LE words).
    pub(crate) fn rx_fifo_read(&self, out: &mut [u8]) {
        Self::fifo_read(|| self.i3c().i3cd014().read().rx_data_port().bits(), out);
    }

    /// I3CD014: discard `len` bytes from the RX FIFO.
    pub(crate) fn rx_fifo_drain(&self, len: usize) {
        Self::fifo_drain(|| self.i3c().i3cd014().read().rx_data_port().bits(), len);
    }

    /// I3CD018: pop one word from the IBI queue.
    pub(crate) fn ibi_fifo_pop(&self) -> u32 {
        self.i3c().i3cd018().read().bits()
    }

    /// I3CD018: read `out.len()` bytes from the IBI queue (LE words).
    pub(crate) fn ibi_fifo_read(&self, out: &mut [u8]) {
        Self::fifo_read(|| self.i3c().i3cd018().read().bits(), out);
    }

    /// I3CD018: discard `len` bytes from the IBI queue.
    pub(crate) fn ibi_fifo_drain(&self, len: usize) {
        Self::fifo_drain(|| self.i3c().i3cd018().read().bits(), len);
    }

    /// Word-at-a-time FIFO scatter helper (shared by RX/IBI reads).
    fn fifo_read<F: FnMut() -> u32>(mut read_word: F, out: &mut [u8]) {
        let mut chunks = out.chunks_exact_mut(4);
        for chunk in &mut chunks {
            let val = read_word();
            chunk.copy_from_slice(&val.to_le_bytes());
        }

        let rem = chunks.into_remainder();
        if !rem.is_empty() {
            let val = read_word();
            let bytes = val.to_le_bytes();
            rem.copy_from_slice(&bytes[..rem.len()]);
        }
    }

    /// Word-at-a-time FIFO discard helper (shared by RX/IBI drains).
    fn fifo_drain<F: FnMut() -> u32>(mut read_word: F, len: usize) {
        let nwords = (len + 3) >> 2;
        for _ in 0..nwords {
            read_word();
        }
    }

    /// I3CD038: raw read.
    pub(crate) fn read_slv_event_ctrl(&self) -> u32 {
        self.i3c().i3cd038().read().bits()
    }

    /// I3CD038: raw write.
    pub(crate) fn write_slv_event_ctrl(&self, val: u32) {
        self.i3c().i3cd038().write(|w| unsafe { w.bits(val) });
    }

    /// I3CD03C: read the interrupt status.
    pub(crate) fn read_intr_status(&self) -> u32 {
        self.i3c().i3cd03c().read().bits()
    }

    /// I3CD03C: clear the given interrupt-status bits (write-1-to-clear).
    pub(crate) fn clear_intr_status(&self, mask: u32) {
        self.i3c().i3cd03c().write(|w| unsafe { w.bits(mask) });
    }

    /// I3CD040/I3CD044: mask the master transfer-completion interrupt sources
    /// (response ready + transfer error), status and signal.
    ///
    /// Called by the ISR (flag-and-defer): the response queue stays non-empty
    /// until the polling thread drains it, so the level-style status would
    /// refire the line forever if left enabled. The thread re-enables via
    /// [`unmask_master_xfer_irqs`](Self::unmask_master_xfer_irqs) after
    /// draining. `modify` (not `write`) so the IBI-threshold enables are
    /// untouched.
    pub(crate) fn mask_master_xfer_irqs(&self) {
        self.i3c().i3cd040().modify(|_, w| {
            w.transfererrstaten()
                .clear_bit()
                .respreadystatintren()
                .clear_bit()
        });
        self.i3c().i3cd044().modify(|_, w| {
            w.transfererrsignalen()
                .clear_bit()
                .respreadysignalintren()
                .clear_bit()
        });
    }

    /// I3CD04C: number of entries in the response buffer.
    pub(crate) fn resp_buf_level(&self) -> usize {
        self.i3c().i3cd04c().read().respbufblr().bits() as usize
    }

    /// I3CD04C: number of pending IBI status entries.
    pub(crate) fn ibi_status_count(&self) -> u8 {
        self.i3c().i3cd04c().read().ibistatuscnt().bits()
    }

    /// I3CD054: current transfer state machine status.
    pub(crate) fn xfer_status(&self) -> u8 {
        self.i3c().i3cd054().read().cmtfrstatus().bits()
    }

    /// I3CD07C: read the max write/read length register (MRL in bits 31:16,
    /// MWL in bits 15:0; updated by the bus master via SETMRL/SETMWL).
    pub(crate) fn read_slv_max_len(&self) -> u32 {
        self.i3c().i3cd07c().read().bits()
    }
}

impl<C: Block<I3cRegisterBlock>, Y: FnMut(u32)> I3c<'_, C, Y> {
    /// The handle the interrupt handler keeps for this bus.
    #[inline]
    pub(crate) fn isr(&self) -> IsrRegs {
        IsrRegs {
            ctrl: core::ptr::from_ref::<RegisterBlock>(&self.ctrl),
            bus: self.bus,
        }
    }

    /// The controller block.
    #[inline]
    fn i3c(&self) -> &RegisterBlock {
        &self.ctrl
    }

    /// The I3C global block.
    #[inline]
    fn i3cg(&self) -> &ast1060_pac::i3cglobal::RegisterBlock {
        self.global.regs()
    }

    /// Bounded poll loop over one of this bus's registers, yielding between polls.
    ///
    /// Like [`poll_with_timeout`], but it reads through `self` instead of a borrowed closure,
    /// so the yield hook and the register access do not need separate borrows.
    fn poll(
        &mut self,
        read: impl Fn(&Self) -> u32,
        condition: impl Fn(u32) -> bool,
        delay_ns: u32,
        max_iters: u32,
    ) -> Result<u32, PollError> {
        for _ in 0..max_iters {
            let val = read(self);
            if condition(val) {
                return Ok(val);
            }
            (self.yield_fn)(delay_ns);
        }
        Err(PollError::Timeout)
    }

    /// SCU050: assert this bus's controller reset.
    ///
    /// SCU reset and clock registers are write-protected; the lock is lifted only for the
    /// duration of each call (see [`Scu::unlock_and_lock_after`]).
    pub(crate) fn core_reset_assert(&self) {
        self.scu.unlock_and_lock_after(|scu| match self.bus {
            0 => scu
                .regs()
                .scu050()
                .modify(|_, w| w.rst_i3c0ctrl().set_bit()),
            1 => scu
                .regs()
                .scu050()
                .modify(|_, w| w.rst_i3c1ctrl().set_bit()),
            2 => scu
                .regs()
                .scu050()
                .modify(|_, w| w.rst_i3c2ctrl().set_bit()),
            _ => scu
                .regs()
                .scu050()
                .modify(|_, w| w.rst_i3c3ctrl().set_bit()),
        });
    }

    /// SCU054: deassert this bus's controller reset (write-1-to-clear).
    pub(crate) fn core_reset_deassert(&self) {
        let mask = 1u32 << (8 + u32::from(self.bus));
        self.scu.unlock_and_lock_after(|scu| {
            scu.regs()
                .scu054()
                .modify(|_, w| unsafe { w.scu050sys_rst_ctrl_clear_reg2().bits(mask) });
        });
    }

    /// SCU050: assert the shared I3C register/DMA reset.
    #[allow(dead_code)]
    pub(crate) fn global_reset_assert(&self) {
        self.scu.unlock_and_lock_after(|scu| {
            scu.regs()
                .scu050()
                .modify(|_, w| w.rst_i3cregdmactrl().set_bit());
        });
    }

    /// SCU054: deassert the shared I3C register/DMA reset (write-1-to-clear).
    pub(crate) fn global_reset_deassert(&self, mask: u32) {
        self.scu.unlock_and_lock_after(|scu| {
            scu.regs()
                .scu054()
                .modify(|_, w| unsafe { w.scu050sys_rst_ctrl_clear_reg2().bits(mask) });
        });
    }

    /// SCU094: ungate this bus's clock (write-1-to-clear stop bit).
    pub(crate) fn clock_on(&self) {
        let mask = 1u32 << (8 + u32::from(self.bus));
        self.scu.unlock_and_lock_after(|scu| {
            scu.regs()
                .scu094()
                .modify(|_, w| unsafe { w.scu090clk_stop_ctrl_clear_reg_set2().bits(mask) });
        });
    }

    /// SCU004: hardware revision ID.
    pub(crate) fn hw_rev_id(&self) -> u32 {
        self.scu.regs().scu004().read().hw_rev_id().bits().into()
    }

    /// I3CG reg0: raw read.
    pub(crate) fn i3cg_read_reg0(&self) -> u32 {
        i3cg_reg0!(self, read().bits())
    }

    /// I3CG reg0: raw write.
    pub(crate) fn i3cg_write_reg0(&self, val: u32) {
        i3cg_reg0!(self, write(|w| unsafe { w.bits(val) }));
    }

    /// I3CG reg1: raw read.
    pub(crate) fn i3cg_read_reg1(&self) -> u32 {
        i3cg_reg1!(self, read().bits())
    }

    /// I3CG reg1: program act-mode 1, instance id = bus, and the bring-up
    /// static address.
    pub(crate) fn i3cg_program_reg1(&self, static_addr: u8) {
        let bus = self.bus;
        i3cg_reg1!(
            self,
            write(|w| unsafe {
                w.actmode()
                    .bits(1)
                    .instid()
                    .bits(bus)
                    .staticaddr()
                    .bits(static_addr)
            })
        );
    }

    /// I3CG reg1: read-modify-write setting `mask` bits.
    pub(crate) fn i3cg_reg1_set_bits(&self, mask: u32) {
        i3cg_reg1!(self, modify(|r, w| unsafe { w.bits(r.bits() | mask) }));
    }

    /// I3CG reg1: read-modify-write clearing `mask` bits.
    pub(crate) fn i3cg_reg1_clear_bits(&self, mask: u32) {
        i3cg_reg1!(self, modify(|r, w| unsafe { w.bits(r.bits() & !mask) }));
    }

    /// I3CG reg1: absolute write via read-modify-write (preserves the
    /// reference's RMW bus access pattern).
    pub(crate) fn i3cg_reg1_overwrite(&self, val: u32) {
        i3cg_reg1!(self, modify(|_r, w| unsafe { w.bits(val) }));
    }

    /// I3CD000: set/clear automatic hot-join NACK.
    pub(crate) fn set_hot_join_nack(&self, on: bool) {
        self.i3c().i3cd000().modify(|_, w| {
            if on {
                w.hot_join_ack_nack_ctrl().set_bit()
            } else {
                w.hot_join_ack_nack_ctrl().clear_bit()
            }
        });
    }

    /// I3CD000: is the controller enable bit set?
    pub(crate) fn controller_enabled(&self) -> bool {
        self.i3c().i3cd000().read().enbl_i3cctrl().bit_is_set()
    }

    /// I3CD000: clear the controller enable bit.
    pub(crate) fn disable_controller(&self) {
        self.i3c()
            .i3cd000()
            .modify(|_, w| w.enbl_i3cctrl().clear_bit());
    }

    /// I3CD000: enable in primary (master) role — include broadcast address.
    pub(crate) fn enable_controller_primary(&self) {
        self.i3c().i3cd000().modify(|_, w| {
            w.i3cbroadcast_addr_include()
                .set_bit()
                .enbl_i3cctrl()
                .set_bit()
        });
    }

    /// I3CD000: enable in secondary (target) role — IBI payload on, I2C/I3C
    /// mode adaption off.
    pub(crate) fn enable_controller_secondary(&self) {
        self.i3c().i3cd000().modify(|_, w| {
            w.enbl_adaption_of_i2ci3cmode()
                .clear_bit()
                .ibipayloaden()
                .set_bit()
                .enbl_i3cctrl()
                .set_bit()
        });
    }

    /// I3CD000: resume from a halted transfer state.
    pub(crate) fn resume(&self) {
        self.i3c().i3cd000().modify(|_, w| w.i3cresume().set_bit());
    }

    /// I3CD000: abort the current transfer (software halt request).
    pub(crate) fn abort(&self) {
        self.i3c().i3cd000().modify(|_, w| w.i3cabort().set_bit());
    }

    /// I3CD000: program the IBI mandatory data byte.
    pub(crate) fn write_ibi_mdb(&self, mdb: u8) {
        self.i3c()
            .i3cd000()
            .modify(|_, w| unsafe { w.mdb().bits(mdb) });
    }

    /// I3CD004: program the secondary-role static address (and mark valid).
    pub(crate) fn program_secondary_static_addr(&self, addr: u8) {
        self.i3c()
            .i3cd004()
            .write(|w| unsafe { w.dev_static_addr().bits(addr).static_addr_valid().set_bit() });
    }

    /// I3CD004: program the primary-role dynamic address (and mark valid).
    pub(crate) fn program_primary_dynamic_addr(&self, addr: u8) {
        self.i3c().i3cd004().write(|w| unsafe {
            w.dev_dynamic_addr()
                .bits(addr)
                .dynamic_addr_valid()
                .set_bit()
        });
    }

    /// I3CD004: is the dynamic address valid?
    pub(crate) fn dynamic_addr_valid(&self) -> bool {
        self.i3c().i3cd004().read().dynamic_addr_valid().bit()
    }

    /// I3CD008: does the device advertise hot-join capability?
    pub(crate) fn hj_capable(&self) -> bool {
        self.i3c().i3cd008().read().slvhjcap().bit()
    }

    /// I3CD00C: push one word into the command queue.
    pub(crate) fn push_cmd(&self, val: u32) {
        self.i3c().i3cd00c().write(|w| unsafe { w.bits(val) });
    }

    /// I3CD014: write `bytes` into the TX FIFO (LE words; tail zero-padded).
    pub(crate) fn tx_fifo_write(&self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(4);
        for chunk in &mut chunks {
            let word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            self.i3c()
                .i3cd014()
                .write(|w| unsafe { w.tx_data_port().bits(word) });
        }

        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut tmp = [0u8; 4];
            tmp[..rem.len()].copy_from_slice(rem);
            let word = u32::from_le_bytes(tmp);
            self.i3c()
                .i3cd014()
                .write(|w| unsafe { w.tx_data_port().bits(word) });
        }
    }

    /// I3CD01C: program the IBI data threshold.
    pub(crate) fn set_ibi_data_threshold(&self, val: u8) {
        self.i3c()
            .i3cd01c()
            .write(|w| unsafe { w.ibidata_threshold_value().bits(val) });
    }

    /// I3CD01C: program the response-buffer threshold.
    pub(crate) fn set_resp_buf_threshold(&self, val: u8) {
        self.i3c()
            .i3cd01c()
            .modify(|_, w| unsafe { w.response_buffer_threshold_value().bits(val) });
    }

    /// I3CD020: program the RX-buffer threshold.
    pub(crate) fn set_rx_buf_threshold(&self, val: u8) {
        self.i3c()
            .i3cd020()
            .modify(|_, w| unsafe { w.rx_buffer_threshold_value().bits(val) });
    }

    /// I3CD02C: write the master-request reject mask.
    pub(crate) fn write_mr_reject(&self, val: u32) {
        self.i3c().i3cd02c().write(|w| unsafe { w.bits(val) });
    }

    /// I3CD030: read the SIR reject mask.
    pub(crate) fn read_sir_reject(&self) -> u32 {
        self.i3c().i3cd030().read().bits()
    }

    /// I3CD030: write the SIR reject mask.
    pub(crate) fn write_sir_reject(&self, val: u32) {
        self.i3c().i3cd030().write(|w| unsafe { w.bits(val) });
    }

    /// I3CD034: assert every queue/buffer/core software reset at once.
    pub(crate) fn assert_all_queue_resets(&self) {
        self.i3c().i3cd034().write(|w| {
            w.ibiqueue_sw_rst()
                .set_bit()
                .rx_buffer_sw_rst()
                .set_bit()
                .tx_buffer_sw_rst()
                .set_bit()
                .response_queue_sw_rst()
                .set_bit()
                .cmd_queue_sw_rst()
                .set_bit()
                .core_sw_rst()
                .set_bit()
        });
    }

    /// I3CD034: raw write (selected reset bits).
    pub(crate) fn write_reset_ctrl(&self, val: u32) {
        self.i3c().i3cd034().write(|w| unsafe { w.bits(val) });
    }

    /// I3CD034: raw read (0 once all resets have self-cleared).
    pub(crate) fn read_reset_ctrl(&self) -> u32 {
        self.i3c().i3cd034().read().bits()
    }

    /// I3CD038: request a hot-join (secondary role, no dynamic address yet).
    pub(crate) fn raise_hot_join_request(&self) {
        self.isr()
            .write_slv_event_ctrl(super::constants::SLV_EVENT_CTRL_HJ_REQ);
    }

    /// I3CD040/I3CD044: enable the primary-role interrupt set
    /// (transfer error + response ready), status and signal.
    pub(crate) fn enable_master_irqs(&self) {
        self.i3c().i3cd040().write(|w| {
            w.transfererrstaten()
                .set_bit()
                .respreadystatintren()
                .set_bit()
        });

        self.i3c().i3cd044().write(|w| {
            w.transfererrsignalen()
                .set_bit()
                .respreadysignalintren()
                .set_bit()
        });
    }

    /// I3CD040/I3CD044: enable the secondary-role interrupt set
    /// (transfer error, response ready, CCC update, DA assignment, IBI
    /// update, read request), status and signal.
    pub(crate) fn enable_target_irqs(&self) {
        self.i3c().i3cd040().write(|w| {
            w.transfererrstaten()
                .set_bit()
                .respreadystatintren()
                .set_bit()
                .cccupdatedstaten()
                .set_bit()
                .dynaddrassgnstaten()
                .set_bit()
                .ibiupdatedstaten()
                .set_bit()
                .readreqrecvstaten()
                .set_bit()
        });

        self.i3c().i3cd044().write(|w| {
            w.transfererrsignalen()
                .set_bit()
                .respreadysignalintren()
                .set_bit()
                .cccupdatedsignalen()
                .set_bit()
                .dynaddrassgnsignalen()
                .set_bit()
                .ibiupdatedsignalen()
                .set_bit()
                .readreqrecvsignalen()
                .set_bit()
        });
    }

    /// I3CD040/I3CD044: additionally enable the IBI threshold interrupt,
    /// status and signal.
    pub(crate) fn enable_ibi_thld_irq(&self) {
        self.i3c()
            .i3cd040()
            .modify(|_, w| w.ibithldstaten().set_bit());
        self.i3c()
            .i3cd044()
            .modify(|_, w| w.ibithldsignalen().set_bit());
    }

    /// I3CD040/I3CD044: re-enable the master transfer-completion interrupt
    /// sources after the thread has drained the response queue. Counterpart
    /// of [`mask_master_xfer_irqs`](Self::mask_master_xfer_irqs).
    pub(crate) fn unmask_master_xfer_irqs(&self) {
        self.i3c().i3cd040().modify(|_, w| {
            w.transfererrstaten()
                .set_bit()
                .respreadystatintren()
                .set_bit()
        });
        self.i3c().i3cd044().modify(|_, w| {
            w.transfererrsignalen()
                .set_bit()
                .respreadysignalintren()
                .set_bit()
        });
    }

    /// I3CD040: read the interrupt status-enable mask (debug).
    #[allow(dead_code)]
    pub(crate) fn read_intr_status_en(&self) -> u32 {
        self.i3c().i3cd040().read().bits()
    }

    /// I3CD044: read the interrupt signal-enable mask (debug).
    #[allow(dead_code)]
    pub(crate) fn read_intr_signal_en(&self) -> u32 {
        self.i3c().i3cd044().read().bits()
    }

    /// I3CD05C: device address table depth.
    pub(crate) fn dat_depth(&self) -> u16 {
        self.i3c().i3cd05c().read().devaddrtabledepth().bits()
    }

    /// I3CD070: program the MIPI manufacturer ID (and select PID[31:0] as
    /// the instance value, not DCR).
    pub(crate) fn set_pid_mfg_id(&self, id: u16) {
        self.i3c()
            .i3cd070()
            .write(|w| unsafe { w.slvmipimfgid().bits(id).slvpiddcr().clear_bit() });
    }

    /// I3CD074: program the PID instance value word.
    pub(crate) fn write_slv_pid_value(&self, val: u32) {
        self.i3c().i3cd074().write(|w| unsafe { w.bits(val) });
    }

    /// I3CD078: read the slave characteristics register.
    pub(crate) fn read_slv_char_ctrl(&self) -> u32 {
        self.i3c().i3cd078().read().bits()
    }

    /// I3CD078: write the slave characteristics register.
    pub(crate) fn write_slv_char_ctrl(&self, val: u32) {
        self.i3c().i3cd078().write(|w| unsafe { w.bits(val) });
    }

    /// I3CD08C: raise a slave interrupt request (SIR).
    pub(crate) fn raise_sir(&self) {
        self.i3c().i3cd08c().write(|w| w.sir().set_bit());
    }

    /// I3CD0B0: program the device operation mode (0 = master, 1 = slave).
    pub(crate) fn set_dev_op_mode(&self, mode: u8) {
        self.i3c()
            .i3cd0b0()
            .modify(|_, w| unsafe { w.dev_op_mode().bits(mode) });
    }

    /// I3CD0BC: program the I2C Fast-mode SCL high/low counts.
    pub(crate) fn set_i2c_fm_timing(&self, hi: u16, lo: u16) {
        self.i3c()
            .i3cd0bc()
            .write(|w| unsafe { w.i2cfmhcnt().bits(hi).i2cfmlcnt().bits(lo) });
    }

    /// I3CD0C0: program the I2C Fast-mode-Plus SCL high/low counts.
    pub(crate) fn set_i2c_fmp_timing(&self, hi: u8, lo: u16) {
        self.i3c()
            .i3cd0c0()
            .write(|w| unsafe { w.i2cfmphcnt().bits(hi).i2cfmplcnt().bits(lo) });
    }

    /// I3CD0B4: program the I3C open-drain SCL high/low counts.
    pub(crate) fn set_od_timing(&self, hi: u8, lo: u8) {
        self.i3c()
            .i3cd0b4()
            .write(|w| unsafe { w.i3codhcnt().bits(hi).i3codlcnt().bits(lo) });
    }

    /// I3CD0B8: program the I3C push-pull SCL high/low counts.
    pub(crate) fn set_pp_timing(&self, hi: u8, lo: u8) {
        self.i3c()
            .i3cd0b8()
            .write(|w| unsafe { w.i3cpphcnt().bits(hi).i3cpplcnt().bits(lo) });
    }

    /// I3CD0D0: read the SDA hold/debounce register.
    pub(crate) fn read_sda_hold(&self) -> u32 {
        self.i3c().i3cd0d0().read().bits()
    }

    /// I3CD0D0: write the SDA hold/debounce register.
    pub(crate) fn write_sda_hold(&self, val: u32) {
        self.i3c().i3cd0d0().write(|w| unsafe { w.bits(val) });
    }

    /// I3CD0D4: program the bus-free timing register.
    pub(crate) fn write_bus_free_timing(&self, val: u32) {
        self.i3c().i3cd0d4().write(|w| unsafe { w.bits(val) });
    }

    /// I3CD0D4: IBI-free wait window in core-clock cycles.
    pub(crate) fn ibi_free_cycles(&self) -> u32 {
        self.i3c().i3cd0d4().read().i3cibifree().bits().into()
    }

    /// DAT[pos]: raw read.
    pub(crate) fn dat_read(&self, pos: usize) -> u32 {
        dat_reg!(self, pos, read().bits())
    }

    /// DAT[pos]: raw write.
    pub(crate) fn dat_write_raw(&self, pos: usize, val: u32) {
        dat_reg!(self, pos, write(|w| unsafe { w.bits(val) }));
    }

    /// DAT[pos]: reject SIR and master requests (detached/idle slot).
    pub(crate) fn dat_set_reject(&self, pos: usize) {
        dat_reg!(
            self,
            pos,
            write(|w| w.sirreject().set_bit().mrreject().set_bit())
        );
    }

    /// DAT[pos]: program a device's dynamic address (with parity bit) while
    /// keeping SIR/MR rejected until IBIs are explicitly enabled.
    pub(crate) fn dat_program_addr(&self, pos: usize, addr_with_parity: u8) {
        dat_reg!(
            self,
            pos,
            write(|w| unsafe {
                w.sirreject()
                    .set_bit()
                    .mrreject()
                    .set_bit()
                    .devdynamicaddr()
                    .bits(addr_with_parity)
            })
        );
    }
}
