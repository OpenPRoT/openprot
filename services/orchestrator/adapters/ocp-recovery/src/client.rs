// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use openprot_ocp_recovery_agent_ipc_api::{MalformedFrame, Op, Request, Response, ResponseCode};
use util_transport::{AsyncTransport, TransportError};

use crate::RecoveryAgentLink;

/// Why [`RecoveryAgentClient::poll`] ended a round-trip without a status.
///
/// The `# Errors` section of `poll` says when the client queues the request of
/// the ended round-trip again. When the Recovery Agent process already
/// received the first `Start` request, the resent `Start` request restarts the
/// sequence. After [`ClientError::MalformedRequest`], the client drops the
/// request, because the encoder builds the same frame again.
#[must_use]
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientError {
    /// The channel broke: `start` or `poll` of the transport returned an
    /// error.
    Transport(TransportError),
    /// The response frame did not decode.
    Response(MalformedFrame),
    /// The Recovery Agent process answered `ResponseCode::Malformed`, because
    /// the request frame did not decode on the receiving side.
    MalformedRequest,
}

impl From<TransportError> for ClientError {
    fn from(err: TransportError) -> Self {
        Self::Transport(err)
    }
}

impl From<MalformedFrame> for ClientError {
    fn from(err: MalformedFrame) -> Self {
        Self::Response(err)
    }
}

impl core::fmt::Display for ClientError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Transport(err) => write!(f, "Recovery Agent channel: {err}"),
            Self::Response(err) => write!(f, "Recovery Agent response: {err}"),
            Self::MalformedRequest => f.write_str("Recovery Agent refused the request frame"),
        }
    }
}

impl core::error::Error for ClientError {}

/// Whether the round-trip in flight finished at a transport poll.
enum RoundTrip {
    /// The response is still outstanding.
    Outstanding,
    /// The response arrived, and the link stores the status.
    Finished,
}

/// Sends the requests that [`RecoveryAgentLink`] queues to the Recovery Agent
/// process, 1 round-trip at a time, and hands each response to the link, which
/// decides which status to keep.
#[derive(Debug)]
pub struct RecoveryAgentClient<'link, T> {
    link: &'link RecoveryAgentLink,
    transport: T,
    /// The request of the round-trip in flight.
    in_flight: Option<Op>,
}

impl<'link, T: AsyncTransport> RecoveryAgentClient<'link, T> {
    /// The [`RecoveryAgentBootControl`] and the [`RecoveryAgentStatusReader`]
    /// of the downstream device share the same `link`.
    ///
    /// [`RecoveryAgentBootControl`]: crate::RecoveryAgentBootControl
    /// [`RecoveryAgentStatusReader`]: crate::RecoveryAgentStatusReader
    #[must_use]
    pub const fn new(link: &'link RecoveryAgentLink, transport: T) -> Self {
        Self {
            link,
            transport,
            in_flight: None,
        }
    }

    /// Queues a `QueryStatus` request. The caller calls `request_status` when
    /// the Recovery Agent process raises the user signal of the channel. The
    /// process keeps the signal raised while the status differs from the
    /// status of the last `Ok` response.
    pub fn request_status(&mut self) {
        self.link.request_status();
    }

    /// Finishes the round-trip in flight and starts the next queued request,
    /// until a response is outstanding or the link has no queued request.
    ///
    /// The caller polls the client after each wake, before the caller polls
    /// the checkpoint walk of the downstream device, so the walk reads a
    /// status that arrived on the same wake. A request that
    /// [`RecoveryAgentBootControl`] queues after `poll` returned waits for the
    /// next `poll`, so the caller polls the client again after each `release`
    /// and each `hold_in_reset`. A request that `poll` queued again after an
    /// error waits for the next `poll` as well, and the caller decides when to
    /// retry: on a channel that stays broken, each retry fails again.
    ///
    /// The client sets no deadline on a response and does not call `cancel` of
    /// the transport, so a queued `Stop` request waits for the response to the
    /// `Start` request in flight. The Recovery Agent process answers a request
    /// without a register access, after at most 1 step of the sequence, and the
    /// `RegisterAccess` implementor of the Recovery Agent process bounds the
    /// time of each step.
    ///
    /// # Errors
    ///
    /// `poll` returns the error that ended the round-trip:
    ///
    /// - [`ClientError::Transport`]: `start` or `poll` of the transport
    ///   returned an error.
    /// - [`ClientError::Response`]: the response frame did not decode.
    /// - [`ClientError::MalformedRequest`]: the Recovery Agent process
    ///   answered `ResponseCode::Malformed`.
    ///
    /// After `Transport` and `Response`, `poll` queues the request of the
    /// round-trip again, unless a `release` or a `hold_in_reset` of
    /// [`RecoveryAgentBootControl`] queued a newer control request. After
    /// `MalformedRequest`, `poll` drops the request. After a dropped `Start`
    /// request, the walk reads `Booting` until the next `release` of the
    /// downstream device queues a new `Start` request. After a dropped `Stop`
    /// request, the Recovery Agent process keeps running the sequence, and the
    /// next `release` or `hold_in_reset` queues a new control request.
    ///
    /// [`RecoveryAgentBootControl`]: crate::RecoveryAgentBootControl
    pub fn poll(&mut self) -> Result<(), ClientError> {
        loop {
            if let Some(op) = self.in_flight {
                match self.finish_round_trip(op) {
                    Ok(RoundTrip::Outstanding) => return Ok(()),
                    Ok(RoundTrip::Finished) => self.in_flight = None,
                    Err(err) => {
                        self.in_flight = None;
                        match err {
                            ClientError::Transport(_) | ClientError::Response(_) => {
                                self.link.requeue(op);
                            }
                            ClientError::MalformedRequest => {}
                        }
                        return Err(err);
                    }
                }
            }
            let Some(op) = self.link.take_request() else {
                return Ok(());
            };
            if let Err(err) = self.transport.start(&Request { op }.encode()) {
                self.link.requeue(op);
                return Err(err.into());
            }
            self.in_flight = Some(op);
        }
    }

    /// Reads the response to `op` from the transport and hands the status to
    /// the link.
    fn finish_round_trip(&mut self, op: Op) -> Result<RoundTrip, ClientError> {
        let mut frame = [0; Response::WIRE_LEN];
        let Some(len) = self.transport.poll(&mut frame)? else {
            return Ok(RoundTrip::Outstanding);
        };
        // A transport that reports more than `Response::WIRE_LEN` bytes gets
        // the `MalformedFrame::Length` error that `decode` returns for every
        // other wrong length.
        let bytes = frame.get(..len).ok_or(MalformedFrame::Length(len))?;
        let response = Response::decode(bytes)?;
        match response.code {
            ResponseCode::Ok => {
                self.link.store_response(op, response.payload.status);
                Ok(RoundTrip::Finished)
            }
            ResponseCode::Malformed => Err(ClientError::MalformedRequest),
        }
    }
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_agent_ipc_api::AgentStatus;

    use super::*;
    use crate::fake_channel::{FakeChannel, Step, DEVICE_HEALTHY};
    use crate::link::Reported;

    /// What `poll` returns after the channel broke.
    const BROKEN_CHANNEL: Result<(), ClientError> =
        Err(ClientError::Transport(TransportError::Failed));

    fn client(link: &RecoveryAgentLink) -> (RecoveryAgentClient<'_, FakeChannel>, FakeChannel) {
        let channel = FakeChannel::default();
        (RecoveryAgentClient::new(link, channel.clone()), channel)
    }

    #[test]
    fn the_start_response_stores_the_status() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        channel.script([Step::Reply(AgentStatus::Running)]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::Start]);
        assert_eq!(link.reported(), Reported::Status(AgentStatus::Running));
    }

    #[test]
    fn the_query_follows_the_control_response() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        client.request_status();
        channel.script([
            Step::Reply(AgentStatus::Running),
            Step::Reply(DEVICE_HEALTHY),
        ]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::Start, Op::QueryStatus]);
        assert_eq!(link.reported(), Reported::Status(DEVICE_HEALTHY));
    }

    #[test]
    fn a_user_signal_while_a_round_trip_is_in_flight_queries_after_the_response() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        client.poll().expect("the fake channel reports no error");
        client.request_status();
        channel.script([
            Step::Reply(AgentStatus::Running),
            Step::Reply(DEVICE_HEALTHY),
        ]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::Start, Op::QueryStatus]);
        assert_eq!(link.reported(), Reported::Status(DEVICE_HEALTHY));
    }

    #[test]
    fn stop_while_start_is_in_flight_drops_the_start_response() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        client.poll().expect("the fake channel reports no error");
        link.request_stop();
        channel.script([
            Step::Reply(AgentStatus::Running),
            Step::Reply(AgentStatus::NoSequence),
        ]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::Start, Op::Stop]);
        assert_eq!(link.reported(), Reported::NoStatus);
    }

    #[test]
    fn start_while_stop_is_in_flight_follows_the_stop_response() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_stop();
        client.poll().expect("the fake channel reports no error");
        link.request_start();
        channel.script([
            Step::Reply(AgentStatus::NoSequence),
            Step::Reply(AgentStatus::Running),
        ]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::Stop, Op::Start]);
        assert_eq!(link.reported(), Reported::Status(AgentStatus::Running));
    }

    #[test]
    fn a_query_response_after_a_new_start_is_dropped() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        client.request_status();
        channel.script([Step::Reply(AgentStatus::Running)]);
        client.poll().expect("the fake channel reports no error");
        link.request_start();
        channel.script([
            Step::Reply(DEVICE_HEALTHY),
            Step::Reply(AgentStatus::Running),
        ]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::Start, Op::QueryStatus, Op::Start]);
        assert_eq!(link.reported(), Reported::Status(AgentStatus::Running));
    }

    #[test]
    fn a_broken_channel_resends_the_control_request() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        channel.script([Step::Break]);
        assert_eq!(client.poll(), BROKEN_CHANNEL);
        channel.script([Step::Reply(AgentStatus::Running)]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::Start, Op::Start]);
        assert_eq!(link.reported(), Reported::Status(AgentStatus::Running));
    }

    #[test]
    fn a_failed_send_queues_the_request_again() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        channel.break_next_start();
        assert_eq!(client.poll(), BROKEN_CHANNEL);
        channel.script([Step::Reply(AgentStatus::Running)]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::Start]);
        assert_eq!(link.reported(), Reported::Status(AgentStatus::Running));
    }

    #[test]
    fn a_broken_channel_resends_the_query() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        client.request_status();
        channel.script([Step::Break]);
        assert_eq!(client.poll(), BROKEN_CHANNEL);
        channel.script([Step::Reply(AgentStatus::NoSequence)]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::QueryStatus, Op::QueryStatus]);
    }

    #[test]
    fn a_refused_request_frame_returns_malformed_request_and_drops_the_request() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        channel.script([Step::Refuse]);
        assert_eq!(client.poll(), Err(ClientError::MalformedRequest));
        assert_eq!(link.take_request(), None);
    }

    #[test]
    fn a_short_response_frame_returns_response_length_and_queues_the_request_again() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        channel.script([Step::Short]);
        assert_eq!(
            client.poll(),
            Err(ClientError::Response(MalformedFrame::Length(
                FakeChannel::SHORT_LEN
            )))
        );
        assert_eq!(link.take_request(), Some(Op::Start));
    }

    #[test]
    fn a_long_response_frame_returns_response_length_and_queues_the_request_again() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        channel.script([Step::Long]);
        assert_eq!(
            client.poll(),
            Err(ClientError::Response(MalformedFrame::Length(
                FakeChannel::LONG_LEN
            )))
        );
        assert_eq!(link.take_request(), Some(Op::Start));
    }

    #[test]
    fn a_refused_start_with_a_newer_stop_queued_returns_malformed_request_and_sends_the_stop() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        client.poll().expect("the fake channel reports no error");
        link.request_stop();
        channel.script([Step::Refuse]);
        assert_eq!(client.poll(), Err(ClientError::MalformedRequest));
        channel.script([Step::Reply(AgentStatus::NoSequence)]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::Start, Op::Stop]);
        assert_eq!(link.take_request(), None);
    }

    #[test]
    fn a_broken_channel_with_a_newer_stop_queued_sends_the_stop_and_drops_the_start() {
        let link = RecoveryAgentLink::new();
        let (mut client, channel) = client(&link);
        link.request_start();
        client.poll().expect("the fake channel reports no error");
        link.request_stop();
        channel.script([Step::Break]);
        assert_eq!(client.poll(), BROKEN_CHANNEL);
        channel.script([Step::Reply(AgentStatus::NoSequence)]);
        client.poll().expect("the fake channel reports no error");
        assert_eq!(channel.sent(), [Op::Start, Op::Stop]);
        assert_eq!(link.take_request(), None);
    }
}
