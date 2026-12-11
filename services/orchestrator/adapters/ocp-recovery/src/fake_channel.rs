// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! A scripted [`AsyncTransport`] for the host tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use openprot_ocp_recovery_agent_ipc_api::{
    ActivatedImages, AgentStatus, EndState, Op, Request, Response, ResponseCode, StatusPayload,
};
use util_transport::{AsyncTransport, TransportError};

/// The `Ended(DeviceHealthy)` status: `DEVICE_STATUS` read `DeviceHealthy`
/// after an activation, or before the downstream Device requested an image.
pub(crate) const DEVICE_HEALTHY: AgentStatus = AgentStatus::Ended(EndState::DeviceHealthy);

/// What [`FakeChannel`] does at 1 `poll` with a round-trip in flight.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Step {
    /// The response is still outstanding.
    Pending,
    /// An `Ok` response that carries the status.
    Reply(AgentStatus),
    /// A `Malformed` response, as the Recovery Agent process sends for a
    /// request frame that does not decode.
    Refuse,
    /// A response frame of [`FakeChannel::SHORT_LEN`] bytes.
    Short,
    /// A `poll` that reports [`FakeChannel::LONG_LEN`] bytes, 1 more than
    /// [`Response::WIRE_LEN`].
    Long,
    /// The channel broke: `poll` returns `TransportError::Failed`.
    Break,
}

#[derive(Debug, Default)]
struct Script {
    steps: VecDeque<Step>,
    sent: Vec<Op>,
    in_flight: bool,
    break_next_start: bool,
}

/// A handle to 1 scripted channel. The test keeps a clone, so the test can
/// script steps and read the sent requests while the client owns the channel.
#[derive(Debug, Default, Clone)]
pub(crate) struct FakeChannel(Rc<RefCell<Script>>);

impl FakeChannel {
    /// The length of the frame that [`Step::Short`] returns.
    pub(crate) const SHORT_LEN: usize = Response::WIRE_LEN - 1;

    /// The length that `poll` reports for [`Step::Long`].
    pub(crate) const LONG_LEN: usize = Response::WIRE_LEN + 1;

    /// Appends `steps` to the script. An empty script answers `Pending`.
    pub(crate) fn script(&self, steps: impl IntoIterator<Item = Step>) {
        self.0.borrow_mut().steps.extend(steps);
    }

    /// The next `start` returns `TransportError::Failed` and records no
    /// request.
    pub(crate) fn break_next_start(&self) {
        self.0.borrow_mut().break_next_start = true;
    }

    /// The operation of each request that `start` took, oldest first.
    pub(crate) fn sent(&self) -> Vec<Op> {
        self.0.borrow().sent.clone()
    }
}

impl AsyncTransport for FakeChannel {
    fn start(&mut self, req: &[u8]) -> Result<(), TransportError> {
        let mut script = self.0.borrow_mut();
        if script.in_flight {
            return Err(TransportError::WrongState);
        }
        if core::mem::take(&mut script.break_next_start) {
            return Err(TransportError::Failed);
        }
        let Ok(request) = Request::decode(req) else {
            return Err(TransportError::Failed);
        };
        script.sent.push(request.op);
        script.in_flight = true;
        Ok(())
    }

    fn poll(&mut self, resp: &mut [u8]) -> Result<Option<usize>, TransportError> {
        let mut script = self.0.borrow_mut();
        if !script.in_flight {
            return Err(TransportError::WrongState);
        }
        let step = script.steps.pop_front().unwrap_or(Step::Pending);
        let (code, status, len) = match step {
            Step::Pending => return Ok(None),
            Step::Break => {
                script.in_flight = false;
                return Err(TransportError::Failed);
            }
            Step::Reply(status) => (ResponseCode::Ok, status, Response::WIRE_LEN),
            Step::Refuse => (
                ResponseCode::Malformed,
                AgentStatus::NoSequence,
                Response::WIRE_LEN,
            ),
            Step::Short => (ResponseCode::Ok, AgentStatus::NoSequence, Self::SHORT_LEN),
            Step::Long => (ResponseCode::Ok, AgentStatus::NoSequence, Self::LONG_LEN),
        };
        script.in_flight = false;
        let payload = StatusPayload {
            activated: ActivatedImages::new(0),
            status,
        };
        let frame = Response { code, payload }.encode();
        // `Step::Long` reports more bytes than the frame has, so the copy
        // stops at the end of the frame.
        let copied = len.min(frame.len());
        resp[..copied].copy_from_slice(&frame[..copied]);
        Ok(Some(len))
    }

    fn cancel(&mut self) -> Result<(), TransportError> {
        let mut script = self.0.borrow_mut();
        if !script.in_flight {
            return Err(TransportError::WrongState);
        }
        script.in_flight = false;
        Ok(())
    }
}
