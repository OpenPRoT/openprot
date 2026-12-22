// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoveryFlow`], [`FlowLoopback`] and the flow requests that
//! [`RecoveryDeviceServer::serve_flow`] serves.
//!
//! A flow request holds a [`FlowOp`] byte and the body of the op. A flow
//! response holds a [`FlowStatus`] byte and the body of the reply.

use core::cell::RefCell;

use openprot_ocp_recovery_api::regs::{
    DeviceRecoveryStatus, DeviceStatus, RecoveryImageIndex, RecoveryStatus, ReportedState,
    UndefinedDeviceRecoveryStatus,
};
use util_transport::{Transport, TransportError};
use zerocopy::{ConvertError, Immutable, IntoBytes, KnownLayout, TryFromBytes};

use crate::recovery_device_server::RecoveryDeviceServer;
use crate::registers::{ActivationRequest, RecoveryInterface, ResetRequest};
use crate::staging::FifoSink;

/// The operation of a flow request, in the first byte.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
enum FlowOp {
    /// [`RecoveryInterface::pending_activation`]. The request has no body.
    TakeActivation = 0x01,
    /// [`RecoveryInterface::pending_reset_request`]. The request has no body.
    TakeResetRequest = 0x02,
    /// [`RecoveryInterface::set_device_state`], with a
    /// [`SetDeviceStateRequest`].
    SetDeviceState = 0x03,
    /// [`RecoveryInterface::set_recovery_status`], with a
    /// [`SetRecoveryStatusRequest`].
    SetRecoveryStatus = 0x04,
    /// [`RecoveryInterface::acknowledge_activation`], with an
    /// [`AcknowledgeActivationRequest`].
    AcknowledgeActivation = 0x05,
    /// [`RecoveryInterface::acknowledge_reset_request`], with an
    /// [`AcknowledgeResetRequest`].
    AcknowledgeReset = 0x06,
}

/// The result of a flow request, in the first byte of the response.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
enum FlowStatus {
    /// `serve_flow` applied the request. The body holds the
    /// [`ActivationRequest`] or the [`ResetRequest`] that a take op returned,
    /// and is empty for a take op that found no request, for an acknowledge op
    /// and for a set op.
    Done = 0x00,
    /// `serve_flow` refused the request and changed no register, because
    /// the op byte, the length or a field of the body is undefined.
    MalformedRequest = 0x01,
}

/// The `SetDeviceState` request. The body is a whole `DEVICE_STATUS`, and
/// `serve_flow` takes only the state and the reason code from the body.
#[repr(C)]
#[derive(TryFromBytes, IntoBytes, Immutable, KnownLayout)]
struct SetDeviceStateRequest {
    op: FlowOp,
    device_status: DeviceStatus,
}

/// The `SetRecoveryStatus` request. The body is a whole `RECOVERY_STATUS`,
/// and `serve_flow` takes only the status and the image index from the body.
#[repr(C)]
#[derive(TryFromBytes, IntoBytes, Immutable, KnownLayout)]
struct SetRecoveryStatusRequest {
    op: FlowOp,
    recovery_status: RecoveryStatus,
}

/// The `AcknowledgeActivation` request. The body is the activation that the
/// take returned.
#[repr(C)]
#[derive(TryFromBytes, IntoBytes, Immutable, KnownLayout)]
struct AcknowledgeActivationRequest {
    op: FlowOp,
    activation: ActivationRequest,
}

/// The `AcknowledgeReset` request. The body is the reset that the take
/// returned.
#[repr(C)]
#[derive(TryFromBytes, IntoBytes, Immutable, KnownLayout)]
struct AcknowledgeResetRequest {
    op: FlowOp,
    reset: ResetRequest,
}

const fn max(a: usize, b: usize) -> usize {
    if a > b {
        a
    } else {
        b
    }
}

/// The length of the longest flow response: the status byte and the larger
/// of the 2 take results.
pub const MAX_FLOW_RESPONSE_LEN: usize =
    size_of::<FlowStatus>() + max(size_of::<ActivationRequest>(), size_of::<ResetRequest>());

/// Why a [`RecoveryFlow`] call failed.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowError {
    /// The transport did not complete the round trip. Each `RecoveryFlow`
    /// call can return the error. A take keeps the request in the register
    /// until the acknowledge, so the next take call returns the request that
    /// the lost response carried.
    Transport(TransportError),
    /// The serving loop refused the request and changed no register, because
    /// the op byte, the length or a field of the body is undefined. Each
    /// `RecoveryFlow` call can return the error.
    MalformedRequest,
    /// The response has an undefined status byte, or a body of the wrong
    /// length or with an undefined field.
    MalformedResponse,
}

impl From<TransportError> for FlowError {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

/// The reply that [`apply`] built for a request it applied.
enum FlowReply {
    /// A set op, an acknowledge op, or a take op that found no request.
    Empty,
    Activation(ActivationRequest),
    Reset(ResetRequest),
}

/// [`apply`] found an undefined op byte, length or field in the request.
struct MalformedRequest;

impl From<UndefinedDeviceRecoveryStatus> for MalformedRequest {
    fn from(_: UndefinedDeviceRecoveryStatus) -> Self {
        Self
    }
}

impl<A, S, V> From<ConvertError<A, S, V>> for MalformedRequest {
    fn from(_: ConvertError<A, S, V>) -> Self {
        Self
    }
}

/// Serves 1 flow request on `iface` and writes the response into `response`.
/// Returns the length of the response. [`RecoveryDeviceServer::serve_flow`]
/// describes the call.
pub(crate) fn serve_flow(
    iface: &mut RecoveryInterface,
    request: &[u8],
    response: &mut [u8; MAX_FLOW_RESPONSE_LEN],
) -> usize {
    match apply(iface, request) {
        Ok(FlowReply::Empty) => write_response(response, FlowStatus::Done, &[]),
        Ok(FlowReply::Activation(activation)) => {
            write_response(response, FlowStatus::Done, activation.as_bytes())
        }
        Ok(FlowReply::Reset(reset)) => write_response(response, FlowStatus::Done, reset.as_bytes()),
        Err(MalformedRequest) => write_response(response, FlowStatus::MalformedRequest, &[]),
    }
}

/// Decodes `request` and applies the op on `iface`. Decodes every field
/// before the op changes a register, so a refused request changes none.
fn apply(iface: &mut RecoveryInterface, request: &[u8]) -> Result<FlowReply, MalformedRequest> {
    let (op, body) = FlowOp::try_read_from_prefix(request)?;
    match op {
        FlowOp::TakeActivation if body.is_empty() => Ok(iface
            .pending_activation()
            .map_or(FlowReply::Empty, FlowReply::Activation)),
        FlowOp::TakeResetRequest if body.is_empty() => Ok(iface
            .pending_reset_request()
            .map_or(FlowReply::Empty, FlowReply::Reset)),
        FlowOp::TakeActivation | FlowOp::TakeResetRequest => Err(MalformedRequest),
        FlowOp::AcknowledgeActivation => {
            let acknowledge = AcknowledgeActivationRequest::try_read_from_bytes(request)?;
            iface.acknowledge_activation(acknowledge.activation);
            Ok(FlowReply::Empty)
        }
        FlowOp::AcknowledgeReset => {
            let acknowledge = AcknowledgeResetRequest::try_read_from_bytes(request)?;
            iface.acknowledge_reset_request(acknowledge.reset);
            Ok(FlowReply::Empty)
        }
        FlowOp::SetDeviceState => {
            let set = SetDeviceStateRequest::try_read_from_bytes(request)?;
            iface.set_device_state(set.device_status.reported());
            Ok(FlowReply::Empty)
        }
        FlowOp::SetRecoveryStatus => {
            let set = SetRecoveryStatusRequest::try_read_from_bytes(request)?;
            let device_recovery_status = set.recovery_status.device_recovery_status()?;
            iface.set_recovery_status(
                device_recovery_status,
                set.recovery_status.recovery_image_index(),
            );
            Ok(FlowReply::Empty)
        }
    }
}

/// Writes `status` and `body` into `response` and returns the length.
/// `MAX_FLOW_RESPONSE_LEN` holds the longest body, so the copy takes every
/// byte of `body`.
fn write_response(
    response: &mut [u8; MAX_FLOW_RESPONSE_LEN],
    status: FlowStatus,
    body: &[u8],
) -> usize {
    let [status_byte, rest @ ..] = response;
    *status_byte = status as u8;
    let mut len = size_of::<FlowStatus>();
    for (dst, src) in rest.iter_mut().zip(body) {
        *dst = *src;
        len += 1;
    }
    len
}

/// The handle of the recovery flow: reads the commands of the Recovery Agent
/// and writes the state and the status that the Recovery Agent reads, through
/// flow requests on `T`.
///
/// The serving loop owns the [`RecoveryDeviceServer`] and serves the register
/// accesses of the Recovery Agent. The recovery flow runs in a second context
/// and holds the `RecoveryFlow`. The serving loop passes each flow request to
/// [`RecoveryDeviceServer::serve_flow`] between 2 register accesses, so the
/// serving loop applies the writes of the recovery flow and of the Recovery
/// Agent one after the other. On the target, `T` is IPC between the 2
/// processes. [`FlowLoopback`] calls `serve_flow` in the same thread, so host
/// tests run both contexts without IPC.
///
/// Each call returns at once. The recovery flow polls
/// [`RecoveryFlow::take_activation`] and [`RecoveryFlow::take_reset_request`]
/// until a take returns a request. The example of [`RecoveryDeviceServer`]
/// drives the serving loop and the recovery flow in 1 thread.
pub struct RecoveryFlow<T: Transport> {
    transport: T,
    /// The activation that a take returned and that no acknowledge has
    /// cleared yet.
    unacknowledged_activation: Option<ActivationRequest>,
    /// The reset that a take returned and that no acknowledge has cleared yet.
    unacknowledged_reset: Option<ResetRequest>,
}

impl<T: Transport> RecoveryFlow<T> {
    /// Sends each flow request through `transport`.
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            unacknowledged_activation: None,
            unacknowledged_reset: None,
        }
    }

    /// Returns the activation that the Recovery Agent wrote to
    /// `RECOVERY_CTRL`, and clears the activation field with an acknowledge
    /// before `take_activation` returns. Returns `None` while no activation is
    /// pending.
    ///
    /// `take_activation` sends a take, which returns the activation and keeps
    /// the field set, and then an acknowledge, which clears the field as
    /// [`RecoveryInterface::acknowledge_activation`] describes. The handle
    /// keeps the activation until the acknowledge succeeds. After an error on
    /// the acknowledge, the next call sends only the acknowledge and returns
    /// the same activation, so the recovery flow gets each activation once.
    /// After an error on the take, the next call sends the take again.
    ///
    /// # Errors
    ///
    /// `take_activation` returns [`FlowError::MalformedResponse`] for:
    ///
    /// - The status byte: a value that `FlowStatus` does not define.
    /// - [`ActivationRequest`]: a take response with a body that is no
    ///   `ActivationRequest`.
    /// - The acknowledge response: a response with a body.
    ///
    /// `take_activation` returns [`FlowError::Transport`] or
    /// [`FlowError::MalformedRequest`] as the variants describe.
    pub fn take_activation(&mut self) -> Result<Option<ActivationRequest>, FlowError> {
        self.take_and_acknowledge(
            FlowOp::TakeActivation,
            |flow| &mut flow.unacknowledged_activation,
            |activation| AcknowledgeActivationRequest {
                op: FlowOp::AcknowledgeActivation,
                activation,
            },
        )
    }

    /// Returns the reset that the Recovery Agent wrote to `DEVICE_RESET`, and
    /// clears the reset control field with an acknowledge before
    /// `take_reset_request` returns. Returns `None` while no reset is pending.
    ///
    /// `take_reset_request` sends a take and then an acknowledge, as
    /// [`Self::take_activation`] describes for the activation. The acknowledge
    /// clears the field as [`RecoveryInterface::acknowledge_reset_request`]
    /// describes.
    ///
    /// # Errors
    ///
    /// `take_reset_request` returns [`FlowError::MalformedResponse`] for:
    ///
    /// - The status byte: a value that `FlowStatus` does not define.
    /// - [`ResetRequest`]: a take response with a body that is no
    ///   `ResetRequest`.
    /// - The acknowledge response: a response with a body.
    ///
    /// `take_reset_request` returns [`FlowError::Transport`] or
    /// [`FlowError::MalformedRequest`] as the variants describe.
    pub fn take_reset_request(&mut self) -> Result<Option<ResetRequest>, FlowError> {
        self.take_and_acknowledge(
            FlowOp::TakeResetRequest,
            |flow| &mut flow.unacknowledged_reset,
            |reset| AcknowledgeResetRequest {
                op: FlowOp::AcknowledgeReset,
                reset,
            },
        )
    }

    /// Writes `reported` into `DEVICE_STATUS`, as
    /// [`RecoveryInterface::set_device_state`] describes.
    ///
    /// # Errors
    ///
    /// `set_device_state` returns [`FlowError::MalformedResponse`] for a
    /// response with an undefined status byte or with a body, and
    /// [`FlowError::Transport`] or [`FlowError::MalformedRequest`] as the
    /// variants describe.
    pub fn set_device_state(&mut self, reported: ReportedState) -> Result<(), FlowError> {
        let mut device_status = DeviceStatus::status_pending();
        device_status.set_device_status(reported);
        let set = SetDeviceStateRequest {
            op: FlowOp::SetDeviceState,
            device_status,
        };
        let mut response = [0; MAX_FLOW_RESPONSE_LEN];
        empty_body(self.request(set.as_bytes(), &mut response)?)
    }

    /// Writes `device_recovery_status` for the image at
    /// `recovery_image_index` into `RECOVERY_STATUS`, as
    /// [`RecoveryInterface::set_recovery_status`] describes.
    ///
    /// # Errors
    ///
    /// `set_recovery_status` returns [`FlowError::MalformedResponse`] for a
    /// response with an undefined status byte or with a body, and
    /// [`FlowError::Transport`] or [`FlowError::MalformedRequest`] as the
    /// variants describe.
    pub fn set_recovery_status(
        &mut self,
        device_recovery_status: DeviceRecoveryStatus,
        recovery_image_index: RecoveryImageIndex,
    ) -> Result<(), FlowError> {
        let mut recovery_status = RecoveryStatus::default();
        recovery_status.set(device_recovery_status, recovery_image_index);
        let set = SetRecoveryStatusRequest {
            op: FlowOp::SetRecoveryStatus,
            recovery_status,
        };
        let mut response = [0; MAX_FLOW_RESPONSE_LEN];
        empty_body(self.request(set.as_bytes(), &mut response)?)
    }

    /// Sends the take op `take` while the field that `unacknowledged` returns
    /// holds no request, and stores the request that the take returned. Then
    /// sends the acknowledge that `acknowledge` builds from the request, and
    /// clears the field after the acknowledge succeeds.
    ///
    /// `unacknowledged` returns the field, not a `&mut` held across the
    /// calls, because each `self.request` borrows the whole handle.
    ///
    /// # Errors
    ///
    /// `take_and_acknowledge` returns the errors of [`Self::request`], and
    /// [`FlowError::MalformedResponse`] for a take body that is no `R` and for
    /// an acknowledge response with a body.
    fn take_and_acknowledge<R, A>(
        &mut self,
        take: FlowOp,
        unacknowledged: fn(&mut Self) -> &mut Option<R>,
        acknowledge: fn(R) -> A,
    ) -> Result<Option<R>, FlowError>
    where
        R: TryFromBytes + Copy,
        A: IntoBytes + Immutable,
    {
        if unacknowledged(self).is_none() {
            let mut response = [0; MAX_FLOW_RESPONSE_LEN];
            let body = self.request(take.as_bytes(), &mut response)?;
            let taken = optional_body(body)?;
            *unacknowledged(self) = taken;
        }
        let Some(taken) = *unacknowledged(self) else {
            return Ok(None);
        };
        let mut response = [0; MAX_FLOW_RESPONSE_LEN];
        empty_body(self.request(acknowledge(taken).as_bytes(), &mut response)?)?;
        *unacknowledged(self) = None;
        Ok(Some(taken))
    }

    /// Sends `request` and returns the body of the response.
    ///
    /// # Errors
    ///
    /// - [`FlowError::Transport`]: the transport did not complete the round
    ///   trip.
    /// - [`FlowError::MalformedRequest`]: the serving loop refused the
    ///   request.
    /// - [`FlowError::MalformedResponse`]: the response has no defined
    ///   status byte, or the transport returned a length above the buffer.
    fn request<'r>(
        &mut self,
        request: &[u8],
        response: &'r mut [u8; MAX_FLOW_RESPONSE_LEN],
    ) -> Result<&'r [u8], FlowError> {
        let len = self.transport.transact(request, response)?;
        let response = response.get(..len).ok_or(FlowError::MalformedResponse)?;
        let (status, body) =
            FlowStatus::try_read_from_prefix(response).map_err(|_| FlowError::MalformedResponse)?;
        match status {
            FlowStatus::Done => Ok(body),
            FlowStatus::MalformedRequest => Err(FlowError::MalformedRequest),
        }
    }
}

/// Decodes the body of a take op: empty for no request, else 1 `R`.
fn optional_body<R: TryFromBytes>(body: &[u8]) -> Result<Option<R>, FlowError> {
    if body.is_empty() {
        return Ok(None);
    }
    R::try_read_from_bytes(body)
        .map(Some)
        .map_err(|_| FlowError::MalformedResponse)
}

/// Checks that the body of a set op or an acknowledge op is empty.
fn empty_body(body: &[u8]) -> Result<(), FlowError> {
    if body.is_empty() {
        Ok(())
    } else {
        Err(FlowError::MalformedResponse)
    }
}

/// A [`Transport`] that passes each flow request to
/// [`RecoveryDeviceServer::serve_flow`] in the same thread, so a host test runs
/// the serving loop and the recovery flow without IPC.
///
/// The serving loop and the `FlowLoopback` share the server through the
/// `RefCell`, and the serving loop drops the borrow after each register
/// access.
pub struct FlowLoopback<'server, S: FifoSink> {
    server: &'server RefCell<RecoveryDeviceServer<S>>,
}

impl<'server, S: FifoSink> FlowLoopback<'server, S> {
    /// Serves each flow request on `server`.
    pub fn new(server: &'server RefCell<RecoveryDeviceServer<S>>) -> Self {
        Self { server }
    }
}

impl<S: FifoSink> Transport for FlowLoopback<'_, S> {
    /// Returns [`TransportError::TooLarge`] for a `resp` shorter than
    /// [`MAX_FLOW_RESPONSE_LEN`], and [`TransportError::Failed`] while the
    /// serving loop holds the borrow of the server. `transact` checks both
    /// before `serve_flow` runs, so a failed `transact` changes no register.
    fn transact(&mut self, req: &[u8], resp: &mut [u8]) -> Result<usize, TransportError> {
        let response = resp
            .first_chunk_mut::<MAX_FLOW_RESPONSE_LEN>()
            .ok_or(TransportError::TooLarge)?;
        // `BorrowMutError` belongs to `core`, so no `From` impl can convert
        // the error into `TransportError`.
        let mut server = self
            .server
            .try_borrow_mut()
            .map_err(|_| TransportError::Failed)?;
        Ok(server.serve_flow(req, response))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ram_staging::RamStaging;
    use crate::registers::RecoveryDeviceConfig;
    use core::mem::offset_of;
    use openprot_ocp_recovery_api::command::{self, RecoveryCommand, MAX_REGISTER_RESPONSE};
    use openprot_ocp_recovery_api::regs::{
        Capabilities, ComponentMemorySpace, DeviceReset, DeviceResetControl, DeviceState,
        FifoEntryCount, FifoSize, ForcedRecovery, HeartbeatPeriod, IndirectFifoStatus,
        InterfaceControl, MaxResponseTime, MaxTransferSize, RecoveryCtrl, RecoveryImageActivation,
        RecoveryImageSelection, RecoveryReason, RecoveryReasonCode, RecoveryRegister,
    };

    /// The length of the fixed fields of `DEVICE_ID`, with no vendor data:
    /// the shortest `DEVICE_ID` that `RecoveryInterface::new` accepts.
    const DEVICE_ID_LEN: usize = 24;

    const DEVICE_ID: &[u8; DEVICE_ID_LEN] = &[0; DEVICE_ID_LEN];

    /// A FIFO size that `IndirectFifoStatus::code_region` accepts with
    /// `MAX_TRANSFER`. The tests push no image, so each pair of sizes that
    /// `code_region` accepts fits the tests.
    const FIFO_SIZE: FifoSize = FifoSize {
        entry_count: FifoEntryCount::new(64),
    };

    /// A max transfer size below `FIFO_SIZE`.
    const MAX_TRANSFER: MaxTransferSize = MaxTransferSize {
        entry_count: FifoEntryCount::new(8),
    };

    /// The offset of the state byte in a `SetDeviceStateRequest`: the op
    /// byte, then byte 0 of `DEVICE_STATUS`.
    const STATE_OFFSET: usize = offset_of!(SetDeviceStateRequest, device_status);

    /// The offset of the protocol error byte in a `SetDeviceStateRequest`:
    /// byte 1 of `DEVICE_STATUS`.
    const PROTOCOL_ERROR_OFFSET: usize = STATE_OFFSET + 1;

    /// The `PROT_CAP` bits that `RECOVERY_STATUS` and `DEVICE_RESET` check.
    const CAPABILITIES: Capabilities = Capabilities::IDENTIFICATION
        .union(Capabilities::DEVICE_STATUS)
        .union(Capabilities::PUSH_C_IMAGE_SUPPORT)
        .union(Capabilities::DEVICE_RESET)
        .union(Capabilities::FORCED_RECOVERY);

    /// The test pushes no image, so the staging memory holds no byte.
    const STAGING_CAPACITY: usize = 0;

    /// The CMS count in `PROT_CAP`. A Recovery Agent write that changes the
    /// activation between a take and the acknowledge selects `SECOND_CMS`.
    const CMS_COUNT: u8 = 2;

    /// The component memory space the activation selects.
    const CMS: ComponentMemorySpace = ComponentMemorySpace::new(0);

    /// The last component memory space below `CMS_COUNT`.
    const SECOND_CMS: ComponentMemorySpace = ComponentMemorySpace::new(CMS_COUNT - 1);

    const REASON: RecoveryReasonCode =
        RecoveryReasonCode::spec(RecoveryReason::FlashlessStreamingBoot);

    /// The response of `FlowLoopback` to a refused request: the status byte
    /// alone.
    const MALFORMED_REQUEST_RESPONSE: [u8; 1] = [FlowStatus::MalformedRequest as u8];

    /// The op byte before the first `FlowOp`. The `FlowOp` values run from
    /// `TakeActivation` to `AcknowledgeReset` without a gap.
    const OP_BELOW_FIRST: u8 = FlowOp::TakeActivation as u8 - 1;

    /// The op byte after the last `FlowOp`.
    const OP_ABOVE_LAST: u8 = FlowOp::AcknowledgeReset as u8 + 1;

    /// A `Done` response with a body of 1 byte, which no op returns.
    const DONE_WITH_1_BYTE_BODY: [u8; 2] = [FlowStatus::Done as u8, 0x00];

    type Server = RecoveryDeviceServer<RamStaging<STAGING_CAPACITY>>;

    fn server() -> RefCell<Server> {
        let indirect_fifo_status = IndirectFifoStatus::code_region(FIFO_SIZE, MAX_TRANSFER)
            .expect("the sizes are a valid code region");
        let config = RecoveryDeviceConfig {
            capabilities: CAPABILITIES,
            cms_count: CMS_COUNT,
            max_response_time: MaxResponseTime { exponent: 0 },
            heartbeat_period: HeartbeatPeriod::NOT_SUPPORTED,
            device_id: DEVICE_ID,
            indirect_fifo_status,
        };
        RefCell::new(RecoveryDeviceServer::new(config, RamStaging::new()))
    }

    fn first_image() -> RecoveryImageIndex {
        RecoveryImageIndex::new(0).expect("the image index 0 fits")
    }

    /// Reads the register `R` as the Recovery Agent does.
    fn read<R: RecoveryRegister>(server: &RefCell<Server>) -> R {
        let mut resp = [0u8; MAX_REGISTER_RESPONSE];
        let len = server
            .borrow_mut()
            .dispatch_read(R::COMMAND as u8, &mut resp)
            .expect("`CAPABILITIES` cover the register");
        R::parse(&resp[..len]).expect("the response parses as the register")
    }

    /// Reads `command` as the Recovery Agent does, for a register that has no
    /// `RecoveryRegister` impl, such as `RECOVERY_CTRL` and `DEVICE_RESET`.
    fn read_command<R: TryFromBytes + KnownLayout + Immutable>(
        server: &RefCell<Server>,
        command: RecoveryCommand,
    ) -> R {
        let mut resp = [0u8; MAX_REGISTER_RESPONSE];
        let len = server
            .borrow_mut()
            .dispatch_read(command as u8, &mut resp)
            .expect("`CAPABILITIES` cover the register");
        let bytes = resp.get(..len).expect("dispatch_read fits the response");
        R::try_read_from_bytes(bytes).expect("the response parses as the register")
    }

    /// Writes `bytes` to `command` as the Recovery Agent does.
    fn write(server: &RefCell<Server>, command: RecoveryCommand, bytes: &[u8]) {
        server
            .borrow_mut()
            .dispatch_write(command as u8, bytes, command::Transport::Smbus);
    }

    /// The bytes of a `SetDeviceStateRequest` that writes `RecoveryMode`.
    fn set_device_state_bytes() -> [u8; size_of::<SetDeviceStateRequest>()] {
        let mut device_status = DeviceStatus::status_pending();
        device_status.set_device_status(ReportedState::RecoveryMode(REASON));
        let set = SetDeviceStateRequest {
            op: FlowOp::SetDeviceState,
            device_status,
        };
        let mut bytes = [0; size_of::<SetDeviceStateRequest>()];
        bytes.copy_from_slice(set.as_bytes());
        bytes
    }

    /// Passes `request` to `serve_flow` and returns the response.
    fn serve(server: &RefCell<Server>, request: &[u8]) -> ([u8; MAX_FLOW_RESPONSE_LEN], usize) {
        let mut response = [0; MAX_FLOW_RESPONSE_LEN];
        let len = server.borrow_mut().serve_flow(request, &mut response);
        (response, len)
    }

    /// A `Transport` that returns `response` for each request.
    struct FixedResponse<'a>(&'a [u8]);

    impl Transport for FixedResponse<'_> {
        fn transact(&mut self, _req: &[u8], resp: &mut [u8]) -> Result<usize, TransportError> {
            let dst = resp
                .get_mut(..self.0.len())
                .ok_or(TransportError::TooLarge)?;
            dst.copy_from_slice(self.0);
            Ok(self.0.len())
        }
    }

    /// A `Transport` that passes each request to `FlowLoopback` and loses the
    /// response to the request at index `lost_response_index`, as an IPC
    /// channel that breaks after the serving loop answered. `sent_ops` records
    /// the op byte of each request, and `None` for an empty request.
    struct LostResponse<'s> {
        loopback: FlowLoopback<'s, RamStaging<STAGING_CAPACITY>>,
        lost_response_index: usize,
        sent_ops: Vec<Option<u8>>,
    }

    impl<'s> LostResponse<'s> {
        fn new(server: &'s RefCell<Server>, lost_response_index: usize) -> Self {
            Self {
                loopback: FlowLoopback::new(server),
                lost_response_index,
                sent_ops: Vec::new(),
            }
        }
    }

    impl Transport for LostResponse<'_> {
        fn transact(&mut self, req: &[u8], resp: &mut [u8]) -> Result<usize, TransportError> {
            let index = self.sent_ops.len();
            self.sent_ops.push(req.first().copied());
            let len = self.loopback.transact(req, resp)?;
            if index == self.lost_response_index {
                return Err(TransportError::Failed);
            }
            Ok(len)
        }
    }

    /// The index of the take request in the sequence of `take_activation`
    /// and `take_reset_request`.
    const TAKE_INDEX: usize = 0;

    /// The index of the acknowledge request, which follows the take.
    const ACKNOWLEDGE_INDEX: usize = 1;

    /// The activation that `write_activation` requests for `cms`.
    fn activation(cms: ComponentMemorySpace) -> ActivationRequest {
        ActivationRequest {
            cms,
            selection: RecoveryImageSelection::UseRecoveryImageFromCms,
        }
    }

    /// Writes `RECOVERY_CTRL` as the Recovery Agent does, activating the
    /// image in `cms`.
    fn write_activation(server: &RefCell<Server>, cms: ComponentMemorySpace) {
        write(
            server,
            RecoveryCommand::RecoveryCtrl,
            &RecoveryCtrl::agent_write(
                cms,
                RecoveryImageSelection::UseRecoveryImageFromCms,
                RecoveryImageActivation::ActivateRecoveryImage,
            ),
        );
    }

    /// The reset that the Recovery Agent writes in the reset tests.
    const RESET: ResetRequest = ResetRequest {
        control: DeviceResetControl::ResetDevice,
        forced_recovery: ForcedRecovery::EnterRecoveryMode,
    };

    /// `RESET` with another forced recovery value.
    const RESET_NO_FORCED_RECOVERY: ResetRequest = ResetRequest {
        control: RESET.control,
        forced_recovery: ForcedRecovery::NoForcedRecovery,
    };

    /// Writes `DEVICE_RESET` as the Recovery Agent does, requesting `reset`.
    fn write_reset(server: &RefCell<Server>, reset: ResetRequest) {
        write(
            server,
            RecoveryCommand::DeviceReset,
            &DeviceReset::agent_write(
                reset.control,
                reset.forced_recovery,
                InterfaceControl::DisableInterfaceMastering,
            ),
        );
    }

    /// The bytes of an `AcknowledgeActivation` request for `activation`.
    fn acknowledge_activation_bytes(
        activation: ActivationRequest,
    ) -> [u8; size_of::<AcknowledgeActivationRequest>()] {
        let acknowledge = AcknowledgeActivationRequest {
            op: FlowOp::AcknowledgeActivation,
            activation,
        };
        let mut bytes = [0; size_of::<AcknowledgeActivationRequest>()];
        bytes.copy_from_slice(acknowledge.as_bytes());
        bytes
    }

    /// The bytes of an `AcknowledgeReset` request for `reset`.
    fn acknowledge_reset_bytes(reset: ResetRequest) -> [u8; size_of::<AcknowledgeResetRequest>()] {
        let acknowledge = AcknowledgeResetRequest {
            op: FlowOp::AcknowledgeReset,
            reset,
        };
        let mut bytes = [0; size_of::<AcknowledgeResetRequest>()];
        bytes.copy_from_slice(acknowledge.as_bytes());
        bytes
    }

    /// The offset of the image selection byte in an
    /// `AcknowledgeActivationRequest`.
    const SELECTION_OFFSET: usize = offset_of!(AcknowledgeActivationRequest, activation)
        + offset_of!(ActivationRequest, selection);

    /// The offset of the reset control byte in an `AcknowledgeResetRequest`.
    const RESET_CONTROL_OFFSET: usize =
        offset_of!(AcknowledgeResetRequest, reset) + offset_of!(ResetRequest, control);

    /// The response of `FlowLoopback` to an applied request with no body.
    const DONE_RESPONSE: [u8; 1] = [FlowStatus::Done as u8];

    /// A `Transport` whose round trip fails.
    struct BrokenChannel;

    impl Transport for BrokenChannel {
        fn transact(&mut self, _req: &[u8], _resp: &mut [u8]) -> Result<usize, TransportError> {
            Err(TransportError::Failed)
        }
    }

    #[test]
    fn set_device_state_and_set_recovery_status_write_the_registers_the_recovery_agent_reads() {
        let server = server();
        let mut flow = RecoveryFlow::new(FlowLoopback::new(&server));

        flow.set_device_state(ReportedState::RecoveryPending(REASON))
            .expect("the loopback serves the device state");
        flow.set_recovery_status(DeviceRecoveryStatus::BootingRecoveryImage, first_image())
            .expect("the loopback serves the recovery status");

        let device_status: DeviceStatus = read(&server);
        assert_eq!(
            device_status.reported(),
            ReportedState::RecoveryPending(REASON)
        );
        let recovery_status: RecoveryStatus = read(&server);
        assert_eq!(
            recovery_status.device_recovery_status(),
            Ok(DeviceRecoveryStatus::BootingRecoveryImage)
        );
        assert_eq!(recovery_status.recovery_image_index(), first_image());
    }

    #[test]
    fn take_activation_returns_the_activation_once_and_none_before_the_write() {
        let server = server();
        let mut flow = RecoveryFlow::new(FlowLoopback::new(&server));
        assert_eq!(flow.take_activation(), Ok(None));

        write(
            &server,
            RecoveryCommand::RecoveryCtrl,
            &RecoveryCtrl::agent_write(
                CMS,
                RecoveryImageSelection::UseRecoveryImageFromCms,
                RecoveryImageActivation::ActivateRecoveryImage,
            ),
        );

        assert_eq!(
            flow.take_activation(),
            Ok(Some(ActivationRequest {
                cms: CMS,
                selection: RecoveryImageSelection::UseRecoveryImageFromCms,
            }))
        );
        assert_eq!(flow.take_activation(), Ok(None));
    }

    #[test]
    fn take_reset_request_returns_the_reset_with_the_forced_recovery_field_once() {
        let server = server();
        let mut flow = RecoveryFlow::new(FlowLoopback::new(&server));
        assert_eq!(flow.take_reset_request(), Ok(None));

        write(
            &server,
            RecoveryCommand::DeviceReset,
            &DeviceReset::agent_write(
                DeviceResetControl::ResetDevice,
                ForcedRecovery::EnterRecoveryMode,
                InterfaceControl::DisableInterfaceMastering,
            ),
        );

        assert_eq!(
            flow.take_reset_request(),
            Ok(Some(ResetRequest {
                control: DeviceResetControl::ResetDevice,
                forced_recovery: ForcedRecovery::EnterRecoveryMode,
            }))
        );
        assert_eq!(flow.take_reset_request(), Ok(None));
    }

    #[test]
    fn take_activation_after_a_lost_take_response_returns_the_activation_the_register_kept() {
        let server = server();
        write_activation(&server, CMS);
        let mut flow = RecoveryFlow::new(LostResponse::new(&server, TAKE_INDEX));

        assert_eq!(
            flow.take_activation(),
            Err(FlowError::Transport(TransportError::Failed))
        );
        let ctrl: RecoveryCtrl = read_command(&server, RecoveryCommand::RecoveryCtrl);
        assert_eq!(
            ctrl.activation(),
            RecoveryImageActivation::ActivateRecoveryImage
        );

        assert_eq!(flow.take_activation(), Ok(Some(activation(CMS))));
        assert_eq!(flow.take_activation(), Ok(None));
        let ctrl: RecoveryCtrl = read_command(&server, RecoveryCommand::RecoveryCtrl);
        assert_eq!(
            ctrl.activation(),
            RecoveryImageActivation::DoNotActivateRecoveryImage
        );
    }

    #[test]
    fn take_activation_after_a_lost_acknowledge_response_sends_only_the_acknowledge_and_returns_the_activation(
    ) {
        let server = server();
        write_activation(&server, CMS);
        let mut flow = RecoveryFlow::new(LostResponse::new(&server, ACKNOWLEDGE_INDEX));

        assert_eq!(
            flow.take_activation(),
            Err(FlowError::Transport(TransportError::Failed))
        );
        let ctrl: RecoveryCtrl = read_command(&server, RecoveryCommand::RecoveryCtrl);
        assert_eq!(
            ctrl.activation(),
            RecoveryImageActivation::DoNotActivateRecoveryImage
        );

        assert_eq!(flow.take_activation(), Ok(Some(activation(CMS))));
        assert_eq!(
            flow.transport.sent_ops,
            [
                Some(FlowOp::TakeActivation as u8),
                Some(FlowOp::AcknowledgeActivation as u8),
                Some(FlowOp::AcknowledgeActivation as u8),
            ]
        );
        assert_eq!(flow.take_activation(), Ok(None));
    }

    #[test]
    fn take_reset_request_after_a_lost_take_response_returns_the_reset_the_register_kept() {
        let server = server();
        write_reset(&server, RESET);
        let mut flow = RecoveryFlow::new(LostResponse::new(&server, TAKE_INDEX));

        assert_eq!(
            flow.take_reset_request(),
            Err(FlowError::Transport(TransportError::Failed))
        );
        assert_eq!(flow.take_reset_request(), Ok(Some(RESET)));
        assert_eq!(flow.take_reset_request(), Ok(None));
        let device_reset: DeviceReset = read_command(&server, RecoveryCommand::DeviceReset);
        assert_eq!(device_reset.reset_control(), DeviceResetControl::NoReset);
    }

    #[test]
    fn take_reset_request_after_a_lost_acknowledge_response_sends_only_the_acknowledge_and_returns_the_reset(
    ) {
        let server = server();
        write_reset(&server, RESET);
        let mut flow = RecoveryFlow::new(LostResponse::new(&server, ACKNOWLEDGE_INDEX));

        assert_eq!(
            flow.take_reset_request(),
            Err(FlowError::Transport(TransportError::Failed))
        );
        assert_eq!(flow.take_reset_request(), Ok(Some(RESET)));
        assert_eq!(
            flow.transport.sent_ops,
            [
                Some(FlowOp::TakeResetRequest as u8),
                Some(FlowOp::AcknowledgeReset as u8),
                Some(FlowOp::AcknowledgeReset as u8),
            ]
        );
        assert_eq!(flow.take_reset_request(), Ok(None));
    }

    #[test]
    fn take_activation_after_a_lost_acknowledge_response_clears_an_identical_activation_the_recovery_agent_wrote_after_the_acknowledge(
    ) {
        let server = server();
        write_activation(&server, CMS);
        let mut flow = RecoveryFlow::new(LostResponse::new(&server, ACKNOWLEDGE_INDEX));
        assert_eq!(
            flow.take_activation(),
            Err(FlowError::Transport(TransportError::Failed))
        );

        write_activation(&server, CMS);

        assert_eq!(flow.take_activation(), Ok(Some(activation(CMS))));
        assert_eq!(flow.take_activation(), Ok(None));
    }

    #[test]
    fn take_reset_request_after_a_lost_acknowledge_response_clears_an_identical_reset_the_recovery_agent_wrote_after_the_acknowledge(
    ) {
        let server = server();
        write_reset(&server, RESET);
        let mut flow = RecoveryFlow::new(LostResponse::new(&server, ACKNOWLEDGE_INDEX));
        assert_eq!(
            flow.take_reset_request(),
            Err(FlowError::Transport(TransportError::Failed))
        );

        write_reset(&server, RESET);

        assert_eq!(flow.take_reset_request(), Ok(Some(RESET)));
        assert_eq!(flow.take_reset_request(), Ok(None));
    }

    #[test]
    fn serve_flow_returns_the_same_activation_for_a_repeated_take_op() {
        let server = server();
        write_activation(&server, CMS);

        let first = serve(&server, FlowOp::TakeActivation.as_bytes());
        let second = serve(&server, FlowOp::TakeActivation.as_bytes());

        assert_eq!(first, second);
        let (response, len) = first;
        let (status, body) = response
            .get(..len)
            .and_then(<[u8]>::split_first)
            .expect("the take response holds the status byte");
        assert_eq!(*status, FlowStatus::Done as u8);
        assert_eq!(body, activation(CMS).as_bytes());
    }

    #[test]
    fn acknowledge_activation_keeps_a_different_activation_the_recovery_agent_wrote_after_the_take()
    {
        let server = server();
        write_activation(&server, CMS);
        let (response, len) = serve(&server, FlowOp::TakeActivation.as_bytes());
        assert_eq!(
            response.get(..len).and_then(<[u8]>::split_first),
            Some((&(FlowStatus::Done as u8), activation(CMS).as_bytes()))
        );
        write_activation(&server, SECOND_CMS);

        let (response, len) = serve(&server, &acknowledge_activation_bytes(activation(CMS)));

        assert_eq!(response.get(..len), Some(&DONE_RESPONSE[..]));
        let mut flow = RecoveryFlow::new(FlowLoopback::new(&server));
        assert_eq!(flow.take_activation(), Ok(Some(activation(SECOND_CMS))));
    }

    #[test]
    fn acknowledge_activation_clears_an_identical_activation_the_recovery_agent_wrote_after_the_take(
    ) {
        let server = server();
        write_activation(&server, CMS);
        serve(&server, FlowOp::TakeActivation.as_bytes());
        write_activation(&server, CMS);

        let (response, len) = serve(&server, &acknowledge_activation_bytes(activation(CMS)));

        assert_eq!(response.get(..len), Some(&DONE_RESPONSE[..]));
        let mut flow = RecoveryFlow::new(FlowLoopback::new(&server));
        assert_eq!(flow.take_activation(), Ok(None));
    }

    #[test]
    fn serve_flow_returns_the_same_reset_for_a_repeated_take_op() {
        let server = server();
        write_reset(&server, RESET);

        let first = serve(&server, FlowOp::TakeResetRequest.as_bytes());
        let second = serve(&server, FlowOp::TakeResetRequest.as_bytes());

        assert_eq!(first, second);
        let (response, len) = first;
        assert_eq!(
            response.get(..len).and_then(<[u8]>::split_first),
            Some((&(FlowStatus::Done as u8), RESET.as_bytes()))
        );
    }

    #[test]
    fn acknowledge_reset_request_keeps_a_reset_with_another_forced_recovery_the_recovery_agent_wrote_after_the_take(
    ) {
        let server = server();
        write_reset(&server, RESET);
        let (response, len) = serve(&server, FlowOp::TakeResetRequest.as_bytes());
        assert_eq!(
            response.get(..len).and_then(<[u8]>::split_first),
            Some((&(FlowStatus::Done as u8), RESET.as_bytes()))
        );
        write_reset(&server, RESET_NO_FORCED_RECOVERY);

        let (response, len) = serve(&server, &acknowledge_reset_bytes(RESET));

        assert_eq!(response.get(..len), Some(&DONE_RESPONSE[..]));
        let mut flow = RecoveryFlow::new(FlowLoopback::new(&server));
        assert_eq!(
            flow.take_reset_request(),
            Ok(Some(RESET_NO_FORCED_RECOVERY))
        );
    }

    /// Writes an activation, passes `request` to `serve_flow` and checks that
    /// `serve_flow` refused the request and kept the activation byte set.
    #[track_caller]
    fn assert_acknowledge_activation_refused(request: &[u8]) {
        let server = server();
        write_activation(&server, CMS);

        let (response, len) = serve(&server, request);

        assert_eq!(response.get(..len), Some(&MALFORMED_REQUEST_RESPONSE[..]));
        let ctrl: RecoveryCtrl = read_command(&server, RecoveryCommand::RecoveryCtrl);
        assert_eq!(
            ctrl.activation(),
            RecoveryImageActivation::ActivateRecoveryImage
        );
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_a_short_acknowledge_activation_and_keeps_the_activation(
    ) {
        let bytes = acknowledge_activation_bytes(activation(CMS));
        let (_, short) = bytes.split_last().expect("the request has bytes");
        assert_acknowledge_activation_refused(short);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_an_acknowledge_activation_with_a_trailing_byte() {
        let mut long = [0; size_of::<AcknowledgeActivationRequest>() + 1];
        let (_, head) = long.split_last_mut().expect("the request has bytes");
        head.copy_from_slice(&acknowledge_activation_bytes(activation(CMS)));
        assert_acknowledge_activation_refused(&long);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_an_acknowledge_activation_with_an_undefined_selection(
    ) {
        let mut bytes = acknowledge_activation_bytes(activation(CMS));
        // 0x3 lies above `UseRecoveryImageStoredOnDevice`, where OCP Recovery
        // 1.2 defines no image selection.
        *bytes
            .get_mut(SELECTION_OFFSET)
            .expect("the request holds the selection") = 0x03;
        assert_acknowledge_activation_refused(&bytes);
    }

    /// Writes `RESET`, passes `request` to `serve_flow` and checks that
    /// `serve_flow` refused the request and kept the reset control byte set.
    #[track_caller]
    fn assert_acknowledge_reset_refused(request: &[u8]) {
        let server = server();
        write_reset(&server, RESET);

        let (response, len) = serve(&server, request);

        assert_eq!(response.get(..len), Some(&MALFORMED_REQUEST_RESPONSE[..]));
        let device_reset: DeviceReset = read_command(&server, RecoveryCommand::DeviceReset);
        assert_eq!(device_reset.reset_control(), RESET.control);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_a_short_acknowledge_reset_and_keeps_the_reset() {
        let bytes = acknowledge_reset_bytes(RESET);
        let (_, short) = bytes.split_last().expect("the request has bytes");
        assert_acknowledge_reset_refused(short);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_an_acknowledge_reset_with_a_trailing_byte() {
        let mut long = [0; size_of::<AcknowledgeResetRequest>() + 1];
        let (_, head) = long.split_last_mut().expect("the request has bytes");
        head.copy_from_slice(&acknowledge_reset_bytes(RESET));
        assert_acknowledge_reset_refused(&long);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_an_acknowledge_reset_with_an_undefined_reset_control(
    ) {
        let mut bytes = acknowledge_reset_bytes(RESET);
        // 0x3 lies above `ResetManagement`, where OCP Recovery 1.2 defines no
        // reset control.
        *bytes
            .get_mut(RESET_CONTROL_OFFSET)
            .expect("the request holds the reset control") = 0x03;
        assert_acknowledge_reset_refused(&bytes);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_an_empty_request_and_an_undefined_op_byte() {
        let server = server();
        for request in [&[][..], &[OP_BELOW_FIRST], &[OP_ABOVE_LAST]] {
            let (response, len) = serve(&server, request);
            assert_eq!(
                response.get(..len),
                Some(&MALFORMED_REQUEST_RESPONSE[..]),
                "{request:?}"
            );
        }
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_a_take_op_with_a_body_and_keeps_the_activation() {
        let server = server();
        write(
            &server,
            RecoveryCommand::RecoveryCtrl,
            &RecoveryCtrl::agent_write(
                CMS,
                RecoveryImageSelection::UseRecoveryImageFromCms,
                RecoveryImageActivation::ActivateRecoveryImage,
            ),
        );

        let (response, len) = serve(&server, &[FlowOp::TakeActivation as u8, 0x00]);

        assert_eq!(response.get(..len), Some(&MALFORMED_REQUEST_RESPONSE[..]));
        let mut flow = RecoveryFlow::new(FlowLoopback::new(&server));
        assert_eq!(
            flow.take_activation(),
            Ok(Some(ActivationRequest {
                cms: CMS,
                selection: RecoveryImageSelection::UseRecoveryImageFromCms,
            }))
        );
    }

    /// Passes `request` to `serve_flow` and checks that `serve_flow` refused
    /// the request and kept the `StatusPending` that `new` wrote.
    #[track_caller]
    fn assert_set_device_state_refused(request: &[u8]) {
        let server = server();

        let (response, len) = serve(&server, request);

        assert_eq!(response.get(..len), Some(&MALFORMED_REQUEST_RESPONSE[..]));
        assert_eq!(server.borrow().device_state(), DeviceState::StatusPending);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_a_short_set_device_state_and_keeps_the_state() {
        let bytes = set_device_state_bytes();
        let (_, short) = bytes.split_last().expect("the request has bytes");
        assert_set_device_state_refused(short);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_a_set_device_state_with_a_trailing_byte() {
        let mut long = [0; size_of::<SetDeviceStateRequest>() + 1];
        let (_, head) = long.split_last_mut().expect("the request has bytes");
        head.copy_from_slice(&set_device_state_bytes());
        assert_set_device_state_refused(&long);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_an_undefined_device_state() {
        let mut bytes = set_device_state_bytes();
        // 0x6 lies between `RunningRecoveryImage` and `BootFailure`, where
        // OCP Recovery 1.2 defines no device state.
        *bytes
            .get_mut(STATE_OFFSET)
            .expect("the request holds the state") = 0x06;
        assert_set_device_state_refused(&bytes);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_an_undefined_protocol_error_it_does_not_write() {
        let mut bytes = set_device_state_bytes();
        // 0x5 lies between `CrcError` and `GeneralProtocolError`, where OCP
        // Recovery 1.2 defines no protocol error.
        *bytes
            .get_mut(PROTOCOL_ERROR_OFFSET)
            .expect("the request holds the protocol error") = 0x05;
        assert_set_device_state_refused(&bytes);
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_a_set_recovery_status_with_a_trailing_byte() {
        let server = server();
        let mut recovery_status = RecoveryStatus::default();
        recovery_status.set(DeviceRecoveryStatus::AwaitingRecoveryImage, first_image());
        let set = SetRecoveryStatusRequest {
            op: FlowOp::SetRecoveryStatus,
            recovery_status,
        };
        let mut long = [0; size_of::<SetRecoveryStatusRequest>() + 1];
        let (_, head) = long.split_last_mut().expect("the request has bytes");
        head.copy_from_slice(set.as_bytes());

        let (response, len) = serve(&server, &long);

        assert_eq!(response.get(..len), Some(&MALFORMED_REQUEST_RESPONSE[..]));
        let recovery_status: RecoveryStatus = read(&server);
        assert_eq!(
            recovery_status.device_recovery_status(),
            Ok(DeviceRecoveryStatus::NotInRecoveryMode)
        );
    }

    #[test]
    fn serve_flow_answers_malformed_request_for_an_undefined_device_recovery_status() {
        let server = server();
        // 0x4 lies between `RecoverySuccessful` and `RecoveryFailed`, where
        // OCP Recovery 1.2 defines no Device Recovery Status.
        let request = [FlowOp::SetRecoveryStatus as u8, 0x04, 0x00];

        let (response, len) = serve(&server, &request);

        assert_eq!(response.get(..len), Some(&MALFORMED_REQUEST_RESPONSE[..]));
        let recovery_status: RecoveryStatus = read(&server);
        assert_eq!(
            recovery_status.device_recovery_status(),
            Ok(DeviceRecoveryStatus::NotInRecoveryMode)
        );
    }

    #[test]
    fn recovery_flow_returns_malformed_request_for_the_malformed_request_status() {
        let mut flow = RecoveryFlow::new(FixedResponse(&MALFORMED_REQUEST_RESPONSE));
        assert_eq!(flow.take_activation(), Err(FlowError::MalformedRequest));
    }

    #[test]
    fn recovery_flow_returns_malformed_response_for_an_undefined_status_or_body() {
        let mut undefined_status = RecoveryFlow::new(FixedResponse(&[0x02]));
        assert_eq!(
            undefined_status.take_activation(),
            Err(FlowError::MalformedResponse)
        );
        let mut empty = RecoveryFlow::new(FixedResponse(&[]));
        assert_eq!(empty.take_activation(), Err(FlowError::MalformedResponse));
        let mut short_body = RecoveryFlow::new(FixedResponse(&DONE_WITH_1_BYTE_BODY));
        assert_eq!(
            short_body.take_reset_request(),
            Err(FlowError::MalformedResponse)
        );
        let mut set_with_body = RecoveryFlow::new(FixedResponse(&DONE_WITH_1_BYTE_BODY));
        assert_eq!(
            set_with_body.set_device_state(ReportedState::DeviceHealthy),
            Err(FlowError::MalformedResponse)
        );
    }

    #[test]
    fn recovery_flow_returns_the_transport_error_of_a_broken_channel() {
        let mut flow = RecoveryFlow::new(BrokenChannel);
        assert_eq!(
            flow.set_recovery_status(DeviceRecoveryStatus::AwaitingRecoveryImage, first_image()),
            Err(FlowError::Transport(TransportError::Failed))
        );
    }

    #[test]
    fn flow_loopback_returns_failed_while_the_serving_loop_holds_the_server() {
        let server = server();
        let mut loopback = FlowLoopback::new(&server);
        let _serving_loop = server.borrow_mut();
        let mut response = [0; MAX_FLOW_RESPONSE_LEN];

        assert_eq!(
            loopback.transact(FlowOp::TakeActivation.as_bytes(), &mut response),
            Err(TransportError::Failed)
        );
    }

    #[test]
    fn flow_loopback_returns_too_large_for_a_short_response_buffer_and_keeps_the_activation() {
        let server = server();
        write(
            &server,
            RecoveryCommand::RecoveryCtrl,
            &RecoveryCtrl::agent_write(
                CMS,
                RecoveryImageSelection::UseRecoveryImageFromCms,
                RecoveryImageActivation::ActivateRecoveryImage,
            ),
        );
        let mut loopback = FlowLoopback::new(&server);
        let mut short = [0; MAX_FLOW_RESPONSE_LEN - 1];

        assert_eq!(
            loopback.transact(FlowOp::TakeActivation.as_bytes(), &mut short),
            Err(TransportError::TooLarge)
        );

        let mut flow = RecoveryFlow::new(loopback);
        assert_eq!(
            flow.take_activation(),
            Ok(Some(ActivationRequest {
                cms: CMS,
                selection: RecoveryImageSelection::UseRecoveryImageFromCms,
            }))
        );
    }
}
