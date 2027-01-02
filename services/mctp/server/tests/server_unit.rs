// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Server unit tests — exercise `Server` methods directly with mock transport.
//!
//! Each test constructs a `Server` with `DroppingBufferSender` (or
//! `BufferSender` when outbound packets are needed) and calls the
//! server API directly. No transport hardware is involved.

mod common;

use std::cell::RefCell;

use mctp::Eid;
use openprot_mctp_api::{Handle, ResponseCode};
use openprot_mctp_server::{RecvResult, Server, ServerConfig};

use common::{transfer, BufferSender, DroppingBufferSender};

/// Collect every handle resolved by one `Server::update` call, discarding
/// the per-handle payload (tests here only need the handle/result pairs).
fn collect_ready<S: mctp_lib::Sender, const N: usize>(
    server: &mut Server<S, N>,
    now_millis: u64,
    recv_buf: &mut [u8],
) -> Vec<(Handle, RecvResult)> {
    let mut ready = Vec::new();
    server.update(now_millis, recv_buf, |handle, result, _payload| {
        ready.push((handle, result));
    });
    ready
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Deliver a message from a sender EID to a receiver server by routing it
/// through a real `Server::send()` call, avoiding any direct Fragmenter API.
///
/// Creates a temporary sender server (EID `src`) with a `BufferSender`, sends
/// one message of `msg_type` to `dst_eid`, then feeds the captured packets
/// into `dest` via `inbound`.
fn deliver_to<S: mctp_lib::Sender, const N: usize>(
    src: u8,
    dst_eid: u8,
    msg_type: u8,
    payload: &[u8],
    dest: &mut Server<S, N>,
) {
    let buf = RefCell::new(Vec::new());
    let mut sender_server: Server<BufferSender<'_>, 16> =
        Server::new(Eid(src), 0, BufferSender { packets: &buf });

    let req_handle = sender_server.req(dst_eid).unwrap();
    sender_server
        .send(Some(req_handle), msg_type, None, None, false, payload)
        .unwrap();

    transfer(&buf, dest);
}

// ---------------------------------------------------------------------------
// EID management
// ---------------------------------------------------------------------------

/// `get_eid` returns the EID passed to `Server::new`.
#[test]
fn eid_initial_value() {
    let sender = DroppingBufferSender;
    let server: Server<_, 16> = Server::new(Eid(8), 0, sender);
    assert_eq!(server.get_eid(), 8);
}

/// `set_eid` + `get_eid` round-trip.
#[test]
fn eid_set_get_roundtrip() {
    let sender = DroppingBufferSender;
    let mut server: Server<_, 16> = Server::new(Eid(0), 0, sender);
    server.set_eid(42).expect("set_eid should succeed");
    assert_eq!(server.get_eid(), 42);
}

// ---------------------------------------------------------------------------
// Handle allocation / deallocation
// ---------------------------------------------------------------------------

/// `req()` succeeds and `unbind()` releases the handle cleanly.
#[test]
fn req_handle_alloc_and_unbind() {
    let sender = DroppingBufferSender;
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, sender);
    let handle = server.req(42).expect("req should succeed");
    server.unbind(handle).expect("unbind should succeed");
}

/// `listener()` succeeds and `unbind()` releases the handle cleanly.
#[test]
fn listener_handle_alloc_and_unbind() {
    let sender = DroppingBufferSender;
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, sender);
    let handle = server.listener(1).expect("listener should succeed");
    server.unbind(handle).expect("unbind should succeed");
}

/// Registering a second listener for the same `msg_type` returns `AddrInUse`.
#[test]
fn listener_duplicate_msg_type_returns_addr_in_use() {
    let sender = DroppingBufferSender;
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, sender);
    server.listener(1).expect("first listener should succeed");
    let err = server
        .listener(1)
        .expect_err("duplicate listener should fail");
    assert_eq!(err.code, ResponseCode::AddrInUse);
}

/// Two listeners for *different* `msg_type` values both succeed.
#[test]
fn listener_different_types_both_succeed() {
    let sender = DroppingBufferSender;
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, sender);
    let h1 = server.listener(1).expect("listener type 1 should succeed");
    let h2 = server.listener(2).expect("listener type 2 should succeed");
    assert_ne!(h1, h2);
}

// ---------------------------------------------------------------------------
// try_recv before inbound
// ---------------------------------------------------------------------------

/// `try_recv` returns `None` when no message has been fed via `inbound`.
#[test]
fn try_recv_before_inbound_returns_none() {
    let sender = DroppingBufferSender;
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, sender);
    let handle = server.listener(1).unwrap();
    let mut buf = [0u8; 255];
    assert!(server.try_recv(handle, &mut buf).is_none());
}

// ---------------------------------------------------------------------------
// inbound → try_recv routing
// ---------------------------------------------------------------------------

/// A raw packet fed via `inbound` is delivered to the matching listener.
#[test]
fn inbound_then_try_recv_delivers_message() {
    let buf_out = RefCell::new(Vec::new());
    let sender = BufferSender { packets: &buf_out };
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, sender);

    let listener = server.listener(1).unwrap();

    let payload = b"hello";
    deliver_to(42, 8, 1, payload, &mut server);

    let mut recv_buf = [0u8; 255];
    let meta = server
        .try_recv(listener, &mut recv_buf)
        .expect("message should be available after inbound");

    assert_eq!(meta.msg_type, 1);
    assert_eq!(meta.remote_eid, 42);
    assert_eq!(meta.payload_size, payload.len());
    assert_eq!(&recv_buf[..meta.payload_size], payload);
}

/// A packet for msg_type 2 is not delivered to a listener for msg_type 1.
#[test]
fn inbound_wrong_type_not_delivered() {
    let sender = DroppingBufferSender;
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, sender);
    let listener = server.listener(1).unwrap();

    deliver_to(42, 8, 2, b"wrong type", &mut server);

    let mut buf = [0u8; 255];
    assert!(server.try_recv(listener, &mut buf).is_none());
}

// ---------------------------------------------------------------------------
// send with oversized payload
// ---------------------------------------------------------------------------

/// `send` with a payload larger than `MAX_PAYLOAD` returns `NoSpace`.
#[test]
fn send_oversized_payload_returns_no_space() {
    let sender = DroppingBufferSender;
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, sender);
    let req_handle = server.req(42).unwrap();

    let big_payload = vec![0u8; ServerConfig::MAX_PAYLOAD + 1];
    let err = server
        .send(Some(req_handle), 1, None, None, false, &big_payload)
        .expect_err("oversized send should fail");
    assert_eq!(err.code, ResponseCode::NoSpace);
}

// ---------------------------------------------------------------------------
// register_recv + update timeout
// ---------------------------------------------------------------------------

/// A registered recv with a timeout fires `RecvResult::TimedOut` after the deadline.
#[test]
fn pending_recv_times_out() {
    let sender = DroppingBufferSender;
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, sender);
    let listener = server.listener(1).unwrap();

    // Register a recv with a 100 ms timeout, starting at t=0.
    server
        .register_recv(listener, 100, 0)
        .expect("register_recv should succeed");

    let mut recv_buf = [0u8; 255];

    // At t=50 ms: not yet timed out, no message.
    let ready = collect_ready(&mut server, 50, &mut recv_buf);
    assert!(ready.is_empty(), "should not fire before deadline");

    // At t=100 ms: deadline reached.
    let ready = collect_ready(&mut server, 100, &mut recv_buf);
    assert_eq!(ready.len(), 1);
    assert!(
        matches!(ready[0], (h, RecvResult::TimedOut) if h == listener),
        "expected TimedOut for listener handle"
    );
}

/// A registered recv that receives a message before the deadline resolves with
/// `RecvResult::Message`, not a timeout.
#[test]
fn pending_recv_fulfilled_before_timeout() {
    let buf_out = RefCell::new(Vec::new());
    let sender = BufferSender { packets: &buf_out };
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, sender);
    let listener = server.listener(1).unwrap();

    server
        .register_recv(listener, 1000, 0)
        .expect("register_recv should succeed");

    deliver_to(42, 8, 1, b"data", &mut server);

    let mut recv_buf = [0u8; 255];
    let ready = collect_ready(&mut server, 50, &mut recv_buf);

    assert_eq!(ready.len(), 1);
    assert!(
        matches!(ready[0], (h, RecvResult::Message(_)) if h == listener),
        "expected Message result"
    );
    if let (_, RecvResult::Message(meta)) = ready[0] {
        assert_eq!(meta.remote_eid, 42);
        assert_eq!(meta.msg_type, 1);
    }
}

// ---------------------------------------------------------------------------
// register_recv bookkeeping: one per handle, cancel, next deadline
// ---------------------------------------------------------------------------

/// A handle has at most one outstanding recv; a second is refused and the
/// first keeps its deadline.
#[test]
fn register_recv_twice_is_addr_in_use() {
    use openprot_mctp_api::ResponseCode;

    let mut server: Server<_, 16> = Server::new(Eid(8), 0, DroppingBufferSender);
    let listener = server.listener(1).unwrap();

    server.register_recv(listener, 100, 0).unwrap();
    let err = server.register_recv(listener, 500, 0).unwrap_err();
    assert_eq!(err.code, ResponseCode::AddrInUse);
    assert_eq!(server.next_recv_deadline(), Some(100));
}

/// `next_recv_deadline` is the earliest timeout among registered recvs and
/// ignores those that wait forever.
#[test]
fn next_recv_deadline_is_earliest_timeout() {
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, DroppingBufferSender);
    let forever = server.listener(1).unwrap();
    let late = server.listener(2).unwrap();
    let soon = server.listener(3).unwrap();
    assert_eq!(server.next_recv_deadline(), None);

    server.register_recv(forever, 0, 5).unwrap();
    assert_eq!(server.next_recv_deadline(), None);

    server.register_recv(late, 300, 10).unwrap();
    assert_eq!(server.next_recv_deadline(), Some(310));

    server.register_recv(soon, 100, 20).unwrap();
    assert_eq!(server.next_recv_deadline(), Some(120));

    // Once `soon` times out it no longer counts.
    let mut recv_buf = [0u8; 255];
    let ready = collect_ready(&mut server, 120, &mut recv_buf);
    assert_eq!(ready.len(), 1);
    assert_eq!(server.next_recv_deadline(), Some(310));
}

/// A timeout that would overflow the millisecond clock saturates instead.
#[test]
fn register_recv_deadline_saturates() {
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, DroppingBufferSender);
    let listener = server.listener(1).unwrap();
    server.register_recv(listener, 100, u64::MAX - 1).unwrap();
    assert_eq!(server.next_recv_deadline(), Some(u64::MAX));
}

/// A cancelled recv never fires and frees its handle for a new one.
#[test]
fn cancel_recv_withdraws_the_registration() {
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, DroppingBufferSender);
    let listener = server.listener(1).unwrap();

    server.register_recv(listener, 100, 0).unwrap();
    server.cancel_recv(listener);
    assert_eq!(server.next_recv_deadline(), None);

    let mut recv_buf = [0u8; 255];
    let ready = collect_ready(&mut server, 1_000, &mut recv_buf);
    assert!(ready.is_empty(), "a cancelled recv must not time out");

    server.register_recv(listener, 100, 1_000).unwrap();
    assert_eq!(server.next_recv_deadline(), Some(1_100));
}

// ---------------------------------------------------------------------------
// advance: the clock must be current before an event is handled
// ---------------------------------------------------------------------------

/// A fragmented message whose fragments arrive in separate events after a
/// quiet period is reassembled, provided the clock is advanced before each
/// packet is fed. Fed with a clock still at the previous event, the first
/// fragment is dated before the quiet period and the reassembly is expired
/// the moment the clock catches up.
#[test]
fn fragments_in_separate_events_after_a_quiet_period_are_reassembled() {
    let mut a: Server<_, 16> = Server::new(Eid(8), 0, DroppingBufferSender);
    let listener = a.listener(5).unwrap();

    let buf_b = RefCell::new(Vec::new());
    let sender_b = common::SmallMtuBufferSender {
        packets: &buf_b,
        mtu: 68,
    };
    let mut b: Server<_, 16> = Server::new(Eid(42), 0, sender_b);
    let req = b.req(8).unwrap();
    let payload = [0xA5u8; 200];
    b.send(Some(req), 5, None, None, false, &payload).unwrap();
    let fragments = buf_b.borrow().clone();
    assert!(fragments.len() >= 2, "payload must fragment");

    let mut recv_buf = [0u8; 255];

    // Ten seconds of quiet, well past the six-second reassembly expiry.
    // Event 1: the first fragment.
    a.advance(10_000);
    a.inbound(&fragments[0]).unwrap();
    let ready = collect_ready(&mut a, 10_000, &mut recv_buf);
    assert!(ready.is_empty());

    // Event 2, a millisecond later: the rest.
    a.advance(10_001);
    for fragment in &fragments[1..] {
        a.inbound(fragment).unwrap();
    }
    let _ = collect_ready(&mut a, 10_001, &mut recv_buf);

    let meta = a
        .try_recv(listener, &mut recv_buf)
        .expect("message must survive the quiet period");
    assert_eq!(&recv_buf[..meta.payload_size], &payload[..]);
}

// ---------------------------------------------------------------------------
// register_recv_any: one receive that completes on whichever handle fires
// ---------------------------------------------------------------------------

/// A group resolves once, on the handle that got a message, and every member's
/// registration goes with it.
#[test]
fn recv_any_resolves_on_the_handle_that_got_a_message() {
    let buf_out = RefCell::new(Vec::new());
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, BufferSender { packets: &buf_out });
    let first = server.listener(1).unwrap();
    let second = server.listener(2).unwrap();

    let key = server.register_recv_any(&[first, second], 1000, 0).unwrap();
    assert_eq!(key, first, "the reply path is keyed by the first handle");

    deliver_to(42, 8, 2, b"cmd", &mut server);

    let mut recv_buf = [0u8; 255];
    let ready = collect_ready(&mut server, 50, &mut recv_buf);
    assert_eq!(ready.len(), 1, "one result for the whole group");
    match ready[0] {
        (k, RecvResult::MessageOn { handle, meta }) => {
            assert_eq!(k, first);
            assert_eq!(handle, second);
            assert_eq!(meta.msg_type, 2);
            assert_eq!(meta.remote_eid, 42);
            assert_eq!(&recv_buf[..meta.payload_size], b"cmd");
        }
        other => panic!("expected MessageOn, got {other:?}"),
    }
    // Both registrations are gone: no deadline, and both handles can register again.
    assert_eq!(server.next_recv_deadline(), None);
    server.register_recv(first, 10, 50).unwrap();
    server.register_recv(second, 10, 50).unwrap();
}

/// With a message waiting on more than one handle, the earliest in the list
/// wins, and the other message stays queued.
#[test]
fn recv_any_prefers_the_earlier_handle_and_leaves_the_other_queued() {
    let buf_out = RefCell::new(Vec::new());
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, BufferSender { packets: &buf_out });
    let first = server.listener(1).unwrap();
    let second = server.listener(2).unwrap();

    server.register_recv_any(&[second, first], 1000, 0).unwrap();
    deliver_to(42, 8, 1, b"for-first", &mut server);
    deliver_to(43, 8, 2, b"for-second", &mut server);

    let mut recv_buf = [0u8; 255];
    let ready = collect_ready(&mut server, 10, &mut recv_buf);
    assert_eq!(ready.len(), 1);
    match ready[0] {
        (_, RecvResult::MessageOn { handle, .. }) => {
            assert_eq!(handle, second, "list order is the priority")
        }
        other => panic!("expected MessageOn, got {other:?}"),
    }
    // The lower-priority message was not consumed.
    let meta = server.try_recv(first, &mut recv_buf).expect("still queued");
    assert_eq!(&recv_buf[..meta.payload_size], b"for-first");
}

/// List order stays the priority when removing another receive has moved the
/// members around in the outstanding table.
#[test]
fn recv_any_keeps_list_order_after_the_table_is_reordered() {
    let buf_out = RefCell::new(Vec::new());
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, BufferSender { packets: &buf_out });
    let other = server.listener(1).unwrap();
    let first = server.listener(2).unwrap();
    let second = server.listener(3).unwrap();

    // The table fills the slot of a removed entry with its last entry, so
    // cancelling `other` puts `second` in front of `first`.
    server.register_recv(other, 0, 0).unwrap();
    server.register_recv_any(&[first, second], 1000, 0).unwrap();
    server.cancel_recv(other);

    deliver_to(42, 8, 2, b"for-first", &mut server);
    deliver_to(43, 8, 3, b"for-second", &mut server);

    let mut recv_buf = [0u8; 255];
    let ready = collect_ready(&mut server, 10, &mut recv_buf);
    assert_eq!(ready.len(), 1);
    match ready[0] {
        (key, RecvResult::MessageOn { handle, .. }) => {
            assert_eq!(key, first);
            assert_eq!(handle, first, "list order is the priority");
        }
        other => panic!("expected MessageOn, got {other:?}"),
    }
    // The lower-priority message was not consumed.
    let meta = server
        .try_recv(second, &mut recv_buf)
        .expect("still queued");
    assert_eq!(&recv_buf[..meta.payload_size], b"for-second");
}

/// A message already waiting is returned at once by `try_recv_any`, earliest
/// handle first, taking only one.
#[test]
fn try_recv_any_takes_one_message_in_list_order() {
    let buf_out = RefCell::new(Vec::new());
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, BufferSender { packets: &buf_out });
    let first = server.listener(1).unwrap();
    let second = server.listener(2).unwrap();
    let mut recv_buf = [0u8; 255];

    assert!(server
        .try_recv_any(&[first, second], &mut recv_buf)
        .is_none());

    deliver_to(42, 8, 1, b"one", &mut server);
    deliver_to(42, 8, 2, b"two", &mut server);

    let (handle, meta) = server
        .try_recv_any(&[second, first], &mut recv_buf)
        .expect("a message is waiting");
    assert_eq!(handle, second);
    assert_eq!(&recv_buf[..meta.payload_size], b"two");
    let (handle, meta) = server
        .try_recv_any(&[second, first], &mut recv_buf)
        .expect("the other is still waiting");
    assert_eq!(handle, first);
    assert_eq!(&recv_buf[..meta.payload_size], b"one");
}

/// With no message, the group times out together, once.
#[test]
fn recv_any_times_out_as_a_group() {
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, DroppingBufferSender);
    let first = server.listener(1).unwrap();
    let second = server.listener(2).unwrap();
    server.register_recv_any(&[first, second], 100, 0).unwrap();
    assert_eq!(server.next_recv_deadline(), Some(100));

    let mut recv_buf = [0u8; 255];
    let ready = collect_ready(&mut server, 99, &mut recv_buf);
    assert!(ready.is_empty());

    let ready = collect_ready(&mut server, 100, &mut recv_buf);
    assert_eq!(ready.len(), 1);
    assert!(matches!(ready[0], (k, RecvResult::TimedOut) if k == first));
    assert_eq!(server.next_recv_deadline(), None);
    let ready = collect_ready(&mut server, 200, &mut recv_buf);
    assert!(ready.is_empty(), "no second timeout for the same group");
}

/// A message and the deadline in the same update: the message wins.
#[test]
fn recv_any_message_beats_a_simultaneous_timeout() {
    let buf_out = RefCell::new(Vec::new());
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, BufferSender { packets: &buf_out });
    let first = server.listener(1).unwrap();
    let second = server.listener(2).unwrap();
    server.register_recv_any(&[first, second], 100, 0).unwrap();
    deliver_to(42, 8, 2, b"late", &mut server);

    let mut recv_buf = [0u8; 255];
    let ready = collect_ready(&mut server, 100, &mut recv_buf);
    assert_eq!(ready.len(), 1);
    assert!(matches!(ready[0], (_, RecvResult::MessageOn { .. })));
}

/// Registration is all-or-nothing and rejects bad lists.
#[test]
fn register_recv_any_is_all_or_nothing() {
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, DroppingBufferSender);
    let first = server.listener(1).unwrap();
    let second = server.listener(2).unwrap();
    let third = server.listener(3).unwrap();

    // `second` already has a receive outstanding: nothing of the group registers.
    server.register_recv(second, 500, 0).unwrap();
    let err = server
        .register_recv_any(&[first, second], 100, 0)
        .unwrap_err();
    assert_eq!(err.code, ResponseCode::AddrInUse);
    assert_eq!(server.next_recv_deadline(), Some(500));
    server
        .register_recv(first, 50, 0)
        .expect("`first` was left unregistered");
    server.cancel_recv(first);

    // Empty list, repeated handle, too many handles.
    assert_eq!(
        server.register_recv_any(&[], 100, 0).unwrap_err().code,
        ResponseCode::BadArgument
    );
    assert_eq!(
        server
            .register_recv_any(&[first, first], 100, 0)
            .unwrap_err()
            .code,
        ResponseCode::BadArgument
    );
    let many = [first, third, Handle(90), Handle(91), Handle(92)];
    assert_eq!(
        server.register_recv_any(&many, 100, 0).unwrap_err().code,
        ResponseCode::BadArgument
    );
}

/// A full table refuses a group without registering part of it.
#[test]
fn register_recv_any_without_room_registers_nothing() {
    let mut server: Server<_, 2> = Server::new(Eid(8), 0, DroppingBufferSender);
    let first = server.listener(1).unwrap();
    let second = server.listener(2).unwrap();
    let third = server.listener(3).unwrap();

    server.register_recv(third, 0, 0).unwrap();
    let err = server
        .register_recv_any(&[first, second], 100, 0)
        .unwrap_err();
    assert_eq!(err.code, ResponseCode::NoSpace);
    // The one slot left is still free.
    server.register_recv(first, 100, 0).unwrap();
}

/// Cancelling the key, or unbinding any member, drops the whole group.
#[test]
fn cancel_or_unbind_drops_the_whole_group() {
    let mut server: Server<_, 16> = Server::new(Eid(8), 0, DroppingBufferSender);
    let first = server.listener(1).unwrap();
    let second = server.listener(2).unwrap();
    let mut recv_buf = [0u8; 255];

    server.register_recv_any(&[first, second], 100, 0).unwrap();
    server.cancel_recv(first);
    assert_eq!(server.next_recv_deadline(), None);
    let ready = collect_ready(&mut server, 1_000, &mut recv_buf);
    assert!(ready.is_empty(), "a cancelled group must not fire");

    server.register_recv_any(&[first, second], 100, 0).unwrap();
    server.unbind(second).unwrap();
    assert_eq!(server.next_recv_deadline(), None);
    let ready = collect_ready(&mut server, 2_000, &mut recv_buf);
    assert!(ready.is_empty(), "unbinding a member drops its group");
}
