// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoveryFlow`], [`FlowLoopback`] and the flow requests that
//! [`RecoveryDeviceServer::serve_flow`] serves.
//!
//! A flow request holds a [`FlowOp`] byte and the body of the op. A flow
//! response holds a [`FlowStatus`] byte and the body of the reply.

use core::cell::RefCell;

use openprot_ocp_recovery_api::regs::{
    DeviceRecoveryStatus, DeviceResetControl, DeviceStatus, ForcedRecovery, RecoveryImageIndex,
    RecoveryStatus, ReportedState, UndefinedDeviceRecoveryStatus,
};
use util_transport::{Transport, TransportError};
use zerocopy::{ConvertError, Immutable, IntoBytes, KnownLayout, TryFromBytes};

use crate::recovery_device_server::RecoveryDeviceServer;
use crate::registers::{ActivationRequest, RecoveryInterface};
use crate::staging::FifoSink;

/// The operation of a flow request, in the first byte.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
enum FlowOp {
    /// [`RecoveryInterface::take_activation`]. The request has no body.
    TakeActivation = 0x01,
    /// [`RecoveryInterface::take_reset_request`]. The request has no body.
    TakeResetRequest = 0x02,
    /// [`RecoveryInterface::set_device_state`], with a
    /// [`SetDeviceStateRequest`].
    SetDeviceState = 0x03,
    /// [`RecoveryInterface::set_recovery_status`], with a
    /// [`SetRecoveryStatusRequest`].
    SetRecoveryStatus = 0x04,
}

/// The result of a flow request, in the first byte of the response.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
enum FlowStatus {
    /// `serve_flow` applied the request. The body holds the
    /// [`ActivationRequest`] or the [`ResetRequest`] that a take op returned,
    /// and is empty for a take op that found no request and for a set op.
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

/// A reset the Recovery Agent requested through `DEVICE_RESET`, with the
/// forced recovery field of the same write.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct ResetRequest {
    /// The reset the Recovery Agent requested.
    pub control: DeviceResetControl,
    /// Whether the Device enters recovery mode after the reset.
    pub forced_recovery: ForcedRecovery,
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
    /// call can return the error. After a take op, the serving loop may have
    /// cleared the request that the lost response carried.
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
    /// A set op, or a take op that found no request.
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
            .take_activation()
            .map_or(FlowReply::Empty, FlowReply::Activation)),
        FlowOp::TakeResetRequest if body.is_empty() => {
            let forced_recovery = iface.forced_recovery();
            Ok(iface
                .take_reset_request()
                .map_or(FlowReply::Empty, |control| {
                    FlowReply::Reset(ResetRequest {
                        control,
                        forced_recovery,
                    })
                }))
        }
        FlowOp::TakeActivation | FlowOp::TakeResetRequest => Err(MalformedRequest),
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
/// and writes the state and the status that the Recovery Agent reads, each
/// through 1 flow request on `T`.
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
}

impl<T: Transport> RecoveryFlow<T> {
    /// Sends each flow request through `transport`.
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    /// Returns the activation that the Recovery Agent wrote to
    /// `RECOVERY_CTRL` and clears the activation field, as
    /// [`RecoveryInterface::take_activation`] describes. Returns `None` while
    /// no activation is pending.
    ///
    /// # Errors
    ///
    /// `take_activation` returns [`FlowError::MalformedResponse`] for a
    /// response with an undefined status byte or a body that is no
    /// [`ActivationRequest`], and [`FlowError::Transport`] or
    /// [`FlowError::MalformedRequest`] as the variants describe.
    pub fn take_activation(&mut self) -> Result<Option<ActivationRequest>, FlowError> {
        let mut response = [0; MAX_FLOW_RESPONSE_LEN];
        let body = self.request(FlowOp::TakeActivation.as_bytes(), &mut response)?;
        optional_body(body)
    }

    /// Returns the reset that the Recovery Agent wrote to `DEVICE_RESET` and
    /// clears the reset control field, as
    /// [`RecoveryInterface::take_reset_request`] describes. Returns `None`
    /// while no reset is pending.
    ///
    /// # Errors
    ///
    /// `take_reset_request` returns [`FlowError::MalformedResponse`] for a
    /// response with an undefined status byte or a body that is no
    /// [`ResetRequest`], and [`FlowError::Transport`] or
    /// [`FlowError::MalformedRequest`] as the variants describe.
    pub fn take_reset_request(&mut self) -> Result<Option<ResetRequest>, FlowError> {
        let mut response = [0; MAX_FLOW_RESPONSE_LEN];
        let body = self.request(FlowOp::TakeResetRequest.as_bytes(), &mut response)?;
        optional_body(body)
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

/// Checks that the body of a set op is empty.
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
    /// before `serve_flow` runs, so a take op that fails clears no request.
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
