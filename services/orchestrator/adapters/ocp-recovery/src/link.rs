// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use core::cell::Cell;

use openprot_ocp_recovery_agent_ipc_api::{Op, StatusPayload};

/// The state that [`RecoveryAgentBootControl`], [`RecoveryAgentClient`] and
/// [`RecoveryAgentStatusReader`] share for 1 downstream device.
///
/// Each part keeps a shared reference to the link. A link serves 1
/// [`RecoveryAgentClient`]. The link drops a `Start` response while a newer
/// control request waits in the link. A second client can take the newer
/// request before the `Start` response arrives, and the link then keeps the
/// status of a boot that the newer request ended. A [`Cell`] wraps
/// each field, so the link is not `Sync`: a `static` cannot keep the link,
/// and the compiler keeps the parts in the thread that owns the link.
///
/// [`RecoveryAgentClient`] hands each `Applied` response to the link, and
/// `store_response` decides which status the link stores. Each status that the
/// link stores is the [`StatusPayload`] of the response: the `AgentStatus` and
/// the count of activated images.
///
/// [`RecoveryAgentBootControl`]: crate::RecoveryAgentBootControl
/// [`RecoveryAgentClient`]: crate::RecoveryAgentClient
/// [`RecoveryAgentStatusReader`]: crate::RecoveryAgentStatusReader
#[derive(Debug)]
pub struct RecoveryAgentLink {
    /// The control request that `RecoveryAgentClient` has not sent yet:
    /// `Start` or `Stop`. A newer control request replaces an unsent control
    /// request, because the newer request matches the reset line as the
    /// orchestrator set the line last.
    control: Cell<Option<Op>>,
    /// Whether `RecoveryAgentClient` sends a `QueryStatus` request after the
    /// queued control request.
    query: Cell<bool>,
    /// The status of the sequence that the last `Start` request started.
    reported: Cell<Reported>,
}

/// The status that [`RecoveryAgentLink`] stores for the current boot of the
/// downstream device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reported {
    /// The link has stored no status since the last `request_start` or
    /// `request_stop`. A `QueryStatus` response that arrives in `NoStatus` can
    /// describe the sequence of the previous boot, so the link drops each
    /// `QueryStatus` response until the `Start` response.
    NoStatus,
    /// The status and the count of activated images from the `Start`
    /// response, or from a later `QueryStatus` response.
    Status(StatusPayload),
}

impl RecoveryAgentLink {
    /// A link with no control request, no query and no status.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            control: Cell::new(None),
            query: Cell::new(false),
            reported: Cell::new(Reported::NoStatus),
        }
    }

    /// Queues a `Start` request and clears the status of the previous boot.
    /// `take_request` removes the `Start` request from the link.
    pub(crate) fn request_start(&self) {
        self.request_control(Op::Start);
    }

    /// Queues a `Stop` request and clears the status of the previous boot.
    /// `take_request` removes the `Stop` request from the link.
    pub(crate) fn request_stop(&self) {
        self.request_control(Op::Stop);
    }

    fn request_control(&self, op: Op) {
        self.control.set(Some(op));
        self.reported.set(Reported::NoStatus);
    }

    /// Queues a `QueryStatus` request, which `take_request` returns after a
    /// queued control request. A second call before the next `take_request`
    /// queues no second `QueryStatus` request.
    pub(crate) fn request_status(&self) {
        self.query.set(true);
    }

    /// The next request to send: the queued control request first, then the
    /// queued `QueryStatus` request. `take_request` removes the request it
    /// returns from the link: the request that `request_start`,
    /// `request_stop`, `request_status` or `requeue` queued.
    #[must_use]
    pub(crate) fn take_request(&self) -> Option<Op> {
        if let Some(op) = self.control.take() {
            return Some(op);
        }
        if self.query.replace(false) {
            return Some(Op::QueryStatus);
        }
        None
    }

    /// Queues `op` again for [`take_request`](Self::take_request) after the
    /// round-trip of `op` ended with an error. A control request that
    /// `request_start` or `request_stop` queued since the send stays queued.
    pub(crate) fn requeue(&self, op: Op) {
        match op {
            Op::Start | Op::Stop => {
                if self.control.get().is_none() {
                    self.control.set(Some(op));
                }
            }
            Op::QueryStatus => self.request_status(),
        }
    }

    /// Stores `payload` from the `Applied` response to `op`.
    ///
    /// `store_response` stores a `Start` response only while
    /// `RecoveryAgentClient` has no newer control request to send, stores a
    /// `QueryStatus` response only after the link stored a status, and drops
    /// each `Stop` response, because `request_stop` already cleared the status.
    pub(crate) fn store_response(&self, op: Op, payload: StatusPayload) {
        let store = match op {
            Op::Start => self.control.get().is_none(),
            Op::Stop => false,
            Op::QueryStatus => matches!(self.reported.get(), Reported::Status(_)),
        };
        if store {
            self.reported.set(Reported::Status(payload));
        }
    }

    /// The status that `store_response` stored last, or
    /// [`Reported::NoStatus`] after `request_start` or `request_stop`.
    #[must_use]
    pub(crate) fn reported(&self) -> Reported {
        self.reported.get()
    }
}

impl Default for RecoveryAgentLink {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_agent_ipc_api::AgentStatus;

    use super::*;
    use crate::fake_channel::status_payload;

    #[test]
    fn a_new_link_has_no_request() {
        assert_eq!(RecoveryAgentLink::new().take_request(), None);
    }

    #[test]
    fn the_control_request_goes_before_the_query() {
        let link = RecoveryAgentLink::new();
        link.request_status();
        link.request_start();
        assert_eq!(link.take_request(), Some(Op::Start));
        assert_eq!(link.take_request(), Some(Op::QueryStatus));
        assert_eq!(link.take_request(), None);
    }

    #[test]
    fn stop_replaces_an_unsent_start() {
        let link = RecoveryAgentLink::new();
        link.request_start();
        link.request_stop();
        assert_eq!(link.take_request(), Some(Op::Stop));
        assert_eq!(link.take_request(), None);
    }

    #[test]
    fn start_replaces_an_unsent_stop() {
        let link = RecoveryAgentLink::new();
        link.request_stop();
        link.request_start();
        assert_eq!(link.take_request(), Some(Op::Start));
        assert_eq!(link.take_request(), None);
    }

    #[test]
    fn a_requeued_start_does_not_replace_a_newer_stop() {
        let link = RecoveryAgentLink::new();
        link.request_start();
        let sent = link.take_request().expect("request_start queued a request");
        link.request_stop();
        link.requeue(sent);
        assert_eq!(link.take_request(), Some(Op::Stop));
        assert_eq!(link.take_request(), None);
    }

    #[test]
    fn the_link_drops_a_query_response_that_arrives_before_the_start_response() {
        let link = RecoveryAgentLink::new();
        link.request_start();
        link.store_response(Op::QueryStatus, status_payload(AgentStatus::Running));
        assert_eq!(link.reported(), Reported::NoStatus);
    }
}
