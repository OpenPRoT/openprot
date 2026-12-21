// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! AST10x0 backend for the I3C target facade.
//!
//! Implements [`I3cTarget`] on the AST10x0 I3C driver so the target-owning
//! `i3c_server_runtime` can serve an MCTP stack from a process, as the VeeR
//! target does with its own driver.
//!
//! # What the process does first
//!
//! The caller starts the controller in secondary mode, gets a dynamic address
//! from the bus controller (Hot-Join, then ENTDAA), and permits SIRs, all before
//! it hands the controller to [`AstI3cTarget::new`]. The facade then reports
//! only what happens later. This matches a target whose address is assigned
//! before the driver runs, which the facade allows for.
//!
//! # Events
//!
//! The driver's interrupt service moves bus events to a work queue and sets a
//! latch when the controller reads a staged response. [`on_interrupt`] runs that
//! service, collects the work, and reports one event per call: a read of the
//! staged response first, then a new dynamic address, then inbound frames.
//! Because the work now sits in this adapter's queue and nothing raises the
//! interrupt again for it, [`has_pending_events`] says when more is waiting, and
//! the runtime asks again before it waits.
//!
//! [`on_interrupt`]: I3cTarget::on_interrupt
//! [`has_pending_events`]: I3cTarget::has_pending_events
//!
//! # Limits
//!
//! The driver delivers at most [`IBI_MWR_DATA_MAX`] bytes of one private write
//! and truncates the rest, so that is `max_recv_len`. `max_send_len` is
//! [`MAX_SEND_LEN`], above the 69 bytes the MCTP binding needs (a 68-byte
//! packet and its PEC). The transmit queue depth behind it has not been
//! measured on the hardware.
//!
//! No event reports a revoked address: the driver does not detect RSTDAA, so
//! `AddressLost` is never reported.

#![no_std]

use ast1060_peripherals::i3c::{
    dispatch_i3c_irq, I3c, I3cController, I3cError, I3cRegisterBlock, IbiConsumer, IbiWork, Ready,
    IBI_MWR_DATA_MAX,
};
use ast1060_peripherals::Block;
use openprot_hal_blocking::i3c_hardware::{DynamicAddress, I3cTarget, TargetEvent};

/// The driver type for the bus whose controller block is `C`, with the wait hook as a plain function so the type can be
/// named. The hook usually runs [`dispatch_i3c_irq`] while it waits.
pub type I3cHw<'s, C> = I3c<'s, C, fn(u32)>;

/// The most bytes this target stages for one private read.
pub const MAX_SEND_LEN: usize = 128;

/// How many inbound frames the adapter holds between one interrupt and the
/// runtime draining them.
const RX_DEPTH: usize = 8;

/// Inbound private writes waiting for the runtime, oldest first.
struct RxQueue {
    data: [[u8; IBI_MWR_DATA_MAX]; RX_DEPTH],
    len: [u8; RX_DEPTH],
    head: usize,
    count: usize,
}

impl RxQueue {
    const fn new() -> Self {
        Self {
            data: [[0; IBI_MWR_DATA_MAX]; RX_DEPTH],
            len: [0; RX_DEPTH],
            head: 0,
            count: 0,
        }
    }

    /// Queue a frame. Returns `false`, dropping it, if the queue is full.
    fn push(&mut self, frame: &[u8]) -> bool {
        if self.count == RX_DEPTH {
            return false;
        }
        let slot = (self.head + self.count) % RX_DEPTH;
        let take = frame.len().min(IBI_MWR_DATA_MAX);
        if let (Some(dst), Some(src)) = (self.data.get_mut(slot), frame.get(..take)) {
            if let Some(dst) = dst.get_mut(..take) {
                dst.copy_from_slice(src);
            }
        }
        if let Some(len) = self.len.get_mut(slot) {
            *len = u8::try_from(take).unwrap_or(u8::MAX);
        }
        self.count += 1;
        true
    }

    /// Copy the oldest frame into `out` and remove it.
    fn pop(&mut self, out: &mut [u8]) -> Option<usize> {
        if self.count == 0 {
            return None;
        }
        let slot = self.head;
        let len = usize::from(self.len.get(slot).copied().unwrap_or(0));
        let n = len.min(out.len());
        if let (Some(dst), Some(src)) = (out.get_mut(..n), self.data.get(slot)) {
            if let Some(src) = src.get(..n) {
                dst.copy_from_slice(src);
            }
        }
        self.head = (self.head + 1) % RX_DEPTH;
        self.count -= 1;
        Some(n)
    }

    const fn is_empty(&self) -> bool {
        self.count == 0
    }
}

/// The AST10x0 I3C controller block as an [`I3cTarget`].
pub struct AstI3cTarget<'c, 's, C: Block<I3cRegisterBlock>> {
    ctrl: I3cController<'c, I3cHw<'s, C>, Ready>,
    work: IbiConsumer,
    bus: usize,
    static_address: Option<DynamicAddress>,
    rx: RxQueue,
    /// A response was staged and the controller has not yet read it.
    tx_outstanding: bool,
    /// The controller read the staged response; not yet reported.
    read_done: bool,
    /// The controller assigned a dynamic address; not yet reported.
    address_assigned: bool,
    /// `disable` took the target off the bus and `enable` has not restored it.
    disabled: bool,
}

impl<'c, 's, C: Block<I3cRegisterBlock>> AstI3cTarget<'c, 's, C> {
    /// Wrap a started controller that already holds a dynamic address and may
    /// raise SIRs.
    ///
    /// `work` is the controller's IBI work queue consumer; the adapter takes it
    /// over, so the caller must have finished with the queue.
    #[must_use]
    pub fn new(
        ctrl: I3cController<'c, I3cHw<'s, C>, Ready>,
        work: IbiConsumer,
        static_address: Option<u8>,
    ) -> Self {
        let bus = usize::from(ctrl.bus_num());
        Self {
            ctrl,
            work,
            bus,
            static_address: static_address.and_then(|a| DynamicAddress::try_from(a).ok()),
            rx: RxQueue::new(),
            tx_outstanding: false,
            read_done: false,
            address_assigned: false,
            disabled: false,
        }
    }

    /// Move what the interrupt service queued into the adapter's own state.
    fn collect(&mut self) {
        while let Some(work) = self.work.dequeue() {
            match work {
                IbiWork::TargetMasterWrite { len, data } => {
                    let n = usize::from(len).min(data.len());
                    if let Some(frame) = data.get(..n) {
                        // A full queue drops the frame, as a full work queue does.
                        let _ = self.rx.push(frame);
                    }
                }
                IbiWork::TargetDaAssignment => self.address_assigned = true,
                // Nothing here acts on these: a target has no use for another
                // device's Hot-Join or SIR, and an overflow only means older
                // work was lost, which the runtime cannot recover.
                IbiWork::Overflow | IbiWork::HotJoin | IbiWork::Sirq { .. } => {}
            }
        }
        if self.ctrl.target_take_read_done() && self.tx_outstanding {
            self.read_done = true;
        }
    }
}

impl<C: Block<I3cRegisterBlock>> I3cTarget for AstI3cTarget<'_, '_, C> {
    type Error = I3cError;

    /// The caller started the controller, so this only gathers what arrived
    /// before the server loop began. The loop reports it, since no interrupt is
    /// left to announce it. After a `disable` it also puts the target back on
    /// the bus.
    fn enable(&mut self) -> Result<(), I3cError> {
        if self.disabled {
            self.ctrl.target_enable();
            self.disabled = false;
        }
        self.collect();
        Ok(())
    }

    /// Nothing to do: the read of a staged response is always latched.
    fn enable_response_read_events(&mut self) -> Result<(), I3cError> {
        Ok(())
    }

    fn disable(&mut self) -> Result<(), I3cError> {
        self.ctrl.target_disable();
        self.disabled = true;
        Ok(())
    }

    fn request_hot_join(&mut self) -> Result<bool, I3cError> {
        match self.ctrl.target_raise_hot_join() {
            Ok(()) => Ok(true),
            // A dynamic address is already assigned.
            Err(I3cError::Access) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn on_interrupt(&mut self) -> Result<TargetEvent, I3cError> {
        dispatch_i3c_irq(self.bus);
        self.collect();

        // Events that cannot be reported again later come first.
        if self.read_done {
            self.read_done = false;
            self.tx_outstanding = false;
            return Ok(TargetEvent::ResponseRead);
        }
        if self.address_assigned {
            self.address_assigned = false;
            if let Some(da) = self.dynamic_address() {
                return Ok(TargetEvent::AddressAssigned(da));
            }
        }
        if !self.rx.is_empty() {
            return Ok(TargetEvent::InboundReady);
        }
        Ok(TargetEvent::None)
    }

    // The adapter holds events in its own queue, and nothing raises the
    // interrupt again for them, so it reports whether any is waiting.
    fn has_pending_events(&self) -> bool {
        self.read_done || self.address_assigned || !self.rx.is_empty()
    }

    fn read_frame(&mut self, buf: &mut [u8]) -> Result<Option<usize>, I3cError> {
        Ok(self.rx.pop(buf))
    }

    fn send(&mut self, data: &[u8]) -> Result<(), I3cError> {
        if data.len() > MAX_SEND_LEN {
            return Err(I3cError::InvalidArgs);
        }
        self.ctrl.target_stage_response(data)?;
        self.tx_outstanding = true;
        Ok(())
    }

    fn cancel_response(&mut self) -> Result<(), I3cError> {
        // Collect queues a write that arrived before the reset. The driver
        // also keeps a read that completed before the reset, but the runtime
        // has already counted the response as discarded, so the adapter must
        // not report it.
        let result = self.ctrl.target_cancel_response();
        self.collect();
        self.read_done = false;
        self.tx_outstanding = false;
        result
    }

    fn dynamic_address(&self) -> Option<DynamicAddress> {
        self.ctrl
            .target_dynamic_address()
            .and_then(|a| DynamicAddress::try_from(a).ok())
    }

    fn static_address(&self) -> Option<DynamicAddress> {
        self.static_address
    }

    fn max_send_len(&self) -> usize {
        MAX_SEND_LEN
    }

    fn max_recv_len(&self) -> usize {
        IBI_MWR_DATA_MAX
    }
}
