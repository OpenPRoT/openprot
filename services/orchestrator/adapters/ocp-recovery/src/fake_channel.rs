// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! A scripted [`AsyncTransport`] for the host tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use openprot_ocp_recovery_agent_ipc_api::{
    ActivatedImages, AgentStatus, EndState, Op, Request, Response, StatusPayload,
};
use util_error::ErrorCode;
use util_transport::{AsyncTransport, TransportError};

use crate::link::Reported;

/// The `Ended(DeviceHealthy)` status: `DEVICE_STATUS` read `DeviceHealthy`
/// before the downstream device requested an image.
pub(crate) const DEVICE_HEALTHY: AgentStatus = AgentStatus::Ended(EndState::DeviceHealthy);

/// The count of activated images that each response carries, except a
/// [`Step::ReplyPayload`] response.
const NO_ACTIVATION: ActivatedImages = ActivatedImages::new(0);

/// The payload of a [`Step::Reply`] with `status`.
pub(crate) const fn status_payload(status: AgentStatus) -> StatusPayload {
    StatusPayload {
        activated: NO_ACTIVATION,
        status,
    }
}

/// What the link stores for a [`Step::Reply`] with `status`.
pub(crate) const fn reported(status: AgentStatus) -> Reported {
    Reported::Status(status_payload(status))
}

/// What [`FakeChannel`] does at 1 `poll` with a round-trip in flight.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Step {
    /// The response is still outstanding.
    Pending,
    /// An `Applied` response that carries the status and a count of 0
    /// activated images.
    Reply(AgentStatus),
    /// An `Applied` response that carries the status and the count of
    /// activated images that the test picks.
    ReplyPayload(StatusPayload),
    /// A `Refused` response with [`FakeChannel::REFUSAL`], as the Recovery
    /// Agent process sends for a request frame that does not decode.
    Refuse,
    /// A response frame of [`FakeChannel::SHORT_LEN`] bytes.
    Short,
    /// A `poll` that reports [`FakeChannel::LONG_LEN`] bytes, 1 more than
    /// [`Response::WIRE_LEN`].
    Long,
    /// The channel broke: `poll` returns `TransportError::Failed`.
    Break,
    /// A response longer than the buffer that the client passes: `poll`
    /// returns `TransportError::TooLarge`, as `AsyncChannelTransport` does.
    TooLarge,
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
    /// The error code of the response that [`Step::Refuse`] returns.
    pub(crate) const REFUSAL: ErrorCode = util_error::IPC_ERROR_UNKNOWN_OP;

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
        let no_sequence = status_payload(AgentStatus::NoSequence);
        let (response, len): (Response, Option<usize>) = match step {
            Step::Pending => return Ok(None),
            Step::Break => {
                script.in_flight = false;
                return Err(TransportError::Failed);
            }
            Step::TooLarge => {
                script.in_flight = false;
                return Err(TransportError::TooLarge);
            }
            Step::Reply(status) => (Response::Applied(status_payload(status)), None),
            Step::ReplyPayload(payload) => (Response::Applied(payload), None),
            Step::Refuse => (Response::Refused(Self::REFUSAL), None),
            Step::Short => (Response::Applied(no_sequence), Some(Self::SHORT_LEN)),
            Step::Long => (Response::Applied(no_sequence), Some(Self::LONG_LEN)),
        };
        script.in_flight = false;
        let mut frame = [0; Response::WIRE_LEN];
        let encoded_len = response.encode(&mut frame);
        // `Short` and `Long` report a length other than the encoded length.
        let len = len.unwrap_or(encoded_len);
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
