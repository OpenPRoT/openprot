// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Caliptra mailbox service. Its process owns the Caliptra mailbox and
//! sends the commands of its clients to the Caliptra core, one at a time.
//!
//! The server process (`server_main.rs`) maps the mailbox registers and
//! answers each request with a [`Server`]. A process with a channel to it
//! uses `veer_caliptra_mailbox_client::MailboxClient`, which is a
//! [`CaliptraMailbox`], so the drivers of the commands work in a client as
//! they do in a process that has the registers.
//!
//! Each channel has a [`Policy`]: the commands that its client may send.
//! The service refuses any other command without sending it.
//!
//! # Wire format
//!
//! Words are little-endian.
//!
//! A request is the operation, the command code, the number of response
//! bytes that the client has space for, and the body of the Caliptra
//! request: the request without its first word, the checksum, which the
//! service computes. The length of the body is a multiple of 4.
//!
//! | Operation | The service |
//! |---|---|
//! | 0 | Sends the command and waits for its response. |
//! | 1 | Sends the command without waiting for its response. The mailbox stays locked, and every later command fails with `Busy`. |
//!
//! A response is a result code, its detail and, when the result code is 0
//! and the operation is 0, the start of the Caliptra response, which begins
//! with its checksum and FIPS status words. The service returns the Caliptra
//! response to the end of its last word, or as many bytes as the client has
//! space for if that is less. The FIPS status of the command is a different
//! value: the second word of the Caliptra response.
//!
//! | Result code | `MailboxError` | Detail |
//! |---|---|---|
//! | 0 | None: the command completed, or was sent for operation 1 | The length of the Caliptra response in bytes, or 0 for operation 1 |
//! | 1 | `RequestTooLarge` | 0 |
//! | 2 | `Busy` | 0 |
//! | 3 | `Unreadable` | 0 |
//! | 4 | `Timeout` | 0 |
//! | 5 | `CommandFailed` | Caliptra's error code |
//! | 6 | `NoResponse` | 0 |
//! | 7 | `UnknownStatus` | The mailbox status register |
//! | 8 | `InvalidChecksum` | 0 |
//! | 9 | `NotPermitted` | 0 |
//! | 10 | `ServiceFailed` | 0 |
//!
//! The service answers with `RequestTooLarge` when the request fills its
//! request buffer or the client asks for more response bytes than its
//! response buffer holds, with `NotPermitted` when the policy of the channel
//! does not have the command, and with `ServiceFailed` when the request does
//! not have this format. In these cases it does not send the command. The
//! other errors come from the mailbox driver.

#![cfg_attr(not(test), no_std)]

use core::ops::Range;

use caliptra_api::mailbox::CommandId;
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};

/// Size in bytes of the header of a request: the operation, the command
/// code and the number of response bytes that the client has space for.
pub const REQUEST_HEADER_SIZE: usize = 12;

/// Size in bytes of the header of a response: the result code and its detail.
pub const RESPONSE_HEADER_SIZE: usize = 8;

/// What a request asks the service to do with its command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Send the command and wait for its response.
    Execute = 0,
    /// Send the command without waiting for its response.
    Send = 1,
}

/// Returns the header of a request for `operation` of command `cmd`, from a
/// client that has space for `space` bytes of the response.
pub fn request_header(operation: Operation, cmd: u32, space: u32) -> [u8; REQUEST_HEADER_SIZE] {
    let [o0, o1, o2, o3] = (operation as u32).to_le_bytes();
    let [c0, c1, c2, c3, s0, s1, s2, s3] = words(cmd, space);
    [o0, o1, o2, o3, c0, c1, c2, c3, s0, s1, s2, s3]
}

/// The commands that the client of a channel may send.
#[derive(Debug, Clone)]
pub struct Policy<'a> {
    /// Commands that the client may send and wait for, with the request in
    /// the mailbox. The external mailbox command in this list has no
    /// effect: `external` decides what the client may send in it.
    pub execute: &'a [u32],
    /// Commands that the client may send and wait for in the external
    /// mailbox command, with the request in `external_memory`.
    pub external: &'a [u32],
    /// The addresses on Caliptra's AXI bus that the request of an external
    /// command may be in.
    pub external_memory: Range<u64>,
    /// Commands that the client may send without waiting for the response.
    /// The mailbox stays locked after such a command, for every client. The
    /// external mailbox command in this list has no effect.
    pub send: &'a [u32],
}

impl Policy<'_> {
    /// The policy that permits no command.
    pub const NONE: Self = Self {
        execute: &[],
        external: &[],
        external_memory: 0..0,
        send: &[],
    };

    /// Returns the command that the policy does not permit, if it does not
    /// permit `operation` for command `cmd` with the body `body`. For the
    /// external mailbox command, that is the command in its body.
    fn refused(&self, operation: Operation, cmd: u32, body: &[u8]) -> Option<u32> {
        if cmd != CommandId::EXTERNAL_MAILBOX_CMD.0 {
            let commands = match operation {
                Operation::Execute => self.execute,
                Operation::Send => self.send,
            };
            return (!commands.contains(&cmd)).then_some(cmd);
        }
        // The body of ExternalMailboxCmdReq: the command, the size of its
        // request and the address of its request.
        let [c0, c1, c2, c3, s0, s1, s2, s3, a0, a1, a2, a3, a4, a5, a6, a7] = *body else {
            return Some(cmd);
        };
        let inner = u32::from_le_bytes([c0, c1, c2, c3]);
        let size = u32::from_le_bytes([s0, s1, s2, s3]);
        let start = u64::from_le_bytes([a0, a1, a2, a3, a4, a5, a6, a7]);
        let memory = &self.external_memory;
        let permitted = operation == Operation::Execute
            && self.external.contains(&inner)
            && start >= memory.start
            && start
                .checked_add(size.into())
                .is_some_and(|end| end <= memory.end);
        (!permitted).then_some(inner)
    }
}

/// Returns the result that the header of a response holds. A result code
/// that the wire format does not have is [`MailboxError::ServiceFailed`].
pub fn response_result(header: [u8; RESPONSE_HEADER_SIZE]) -> Result<usize, MailboxError> {
    let [c0, c1, c2, c3, d0, d1, d2, d3] = header;
    let detail = u32::from_le_bytes([d0, d1, d2, d3]);
    Err(match u32::from_le_bytes([c0, c1, c2, c3]) {
        0 => return Ok(detail as usize),
        1 => MailboxError::RequestTooLarge,
        2 => MailboxError::Busy,
        3 => MailboxError::Unreadable,
        4 => MailboxError::Timeout,
        5 => MailboxError::CommandFailed(detail),
        6 => MailboxError::NoResponse,
        7 => MailboxError::UnknownStatus(detail),
        8 => MailboxError::InvalidChecksum,
        9 => MailboxError::NotPermitted,
        _ => MailboxError::ServiceFailed,
    })
}

/// Returns the header of the response for `result`.
fn response_header(result: Result<usize, MailboxError>) -> [u8; RESPONSE_HEADER_SIZE] {
    let (code, detail) = match result {
        Ok(len) => (0, len as u32),
        Err(MailboxError::RequestTooLarge) => (1, 0),
        Err(MailboxError::Busy) => (2, 0),
        Err(MailboxError::Unreadable) => (3, 0),
        Err(MailboxError::Timeout) => (4, 0),
        Err(MailboxError::CommandFailed(code)) => (5, code),
        Err(MailboxError::NoResponse) => (6, 0),
        Err(MailboxError::UnknownStatus(status)) => (7, status),
        Err(MailboxError::InvalidChecksum) => (8, 0),
        Err(MailboxError::NotPermitted) => (9, 0),
        Err(MailboxError::ServiceFailed) => (10, 0),
    };
    words(code, detail)
}

/// Returns `first` and `second` as little-endian bytes.
fn words(first: u32, second: u32) -> [u8; 8] {
    let [a0, a1, a2, a3] = first.to_le_bytes();
    let [b0, b1, b2, b3] = second.to_le_bytes();
    [a0, a1, a2, a3, b0, b1, b2, b3]
}

/// What [`Server::handle`] did with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reply {
    /// Length in bytes of the response in the response buffer.
    pub len: usize,
    /// The command that the policy of the channel does not permit, if the
    /// service refused the request for that reason. For the external mailbox
    /// command, it is the command in its body.
    pub refused: Option<u32>,
}

/// Answers the requests of the clients of a mailbox.
pub struct Server<'a, M> {
    mailbox: M,
    policies: &'a [Policy<'a>],
}

impl<'a, M: CaliptraMailbox> Server<'a, M> {
    /// Serves `mailbox`. `policies[i]` is the policy of channel `i`. A
    /// channel without a policy may send no command.
    pub const fn new(mailbox: M, policies: &'a [Policy<'a>]) -> Self {
        Self { mailbox, policies }
    }

    /// Answers the request of channel `channel`.
    ///
    /// `request` is the buffer that the request was read into, and `len` is
    /// the number of bytes read. A request that fills the buffer is refused:
    /// the kernel cuts a longer request to the buffer without saying so.
    ///
    /// The response is written to the start of `response`. A client can ask
    /// for at most `response.len() - RESPONSE_HEADER_SIZE` bytes of the
    /// Caliptra response. If `response` is shorter than
    /// [`RESPONSE_HEADER_SIZE`], nothing is written and the length of the
    /// reply is 0.
    ///
    /// The call returns when the mailbox has completed the command or
    /// reported an error, or has sent a command that the request does not
    /// wait for.
    pub fn handle(
        &mut self,
        channel: usize,
        request: &[u8],
        len: usize,
        response: &mut [u8],
    ) -> Reply {
        let Some((header, data)) = response.split_first_chunk_mut::<RESPONSE_HEADER_SIZE>() else {
            return Reply {
                len: 0,
                refused: None,
            };
        };
        let (result, data_len, refused) = self.run(channel, request, len, data);
        *header = response_header(result);
        Reply {
            len: RESPONSE_HEADER_SIZE + data_len,
            refused,
        }
    }

    /// Checks the request and sends its command. Returns the result, the
    /// number of bytes of the Caliptra response stored in `data`, and the
    /// command that the policy of the channel does not permit.
    fn run(
        &mut self,
        channel: usize,
        request: &[u8],
        len: usize,
        data: &mut [u8],
    ) -> (Result<usize, MailboxError>, usize, Option<u32>) {
        if len >= request.len() {
            return (Err(MailboxError::RequestTooLarge), 0, None);
        }
        let frame = request
            .get(..len)
            .and_then(|frame| frame.split_first_chunk::<REQUEST_HEADER_SIZE>());
        let Some((&[o0, o1, o2, o3, c0, c1, c2, c3, s0, s1, s2, s3], body)) = frame else {
            return (Err(MailboxError::ServiceFailed), 0, None);
        };
        let operation = match u32::from_le_bytes([o0, o1, o2, o3]) {
            0 => Operation::Execute,
            1 => Operation::Send,
            _ => return (Err(MailboxError::ServiceFailed), 0, None),
        };
        if !body.len().is_multiple_of(4) {
            return (Err(MailboxError::ServiceFailed), 0, None);
        }
        let cmd = u32::from_le_bytes([c0, c1, c2, c3]);
        let space = u32::from_le_bytes([s0, s1, s2, s3]) as usize;
        let refused = match self.policies.get(channel) {
            Some(policy) => policy.refused(operation, cmd, body),
            None => Some(cmd),
        };
        if refused.is_some() {
            return (Err(MailboxError::NotPermitted), 0, refused);
        }
        let body = [RequestPart::Bytes(body)];
        if operation == Operation::Send {
            return (self.mailbox.send(cmd, &body).map(|()| 0), 0, None);
        }
        let Some(data) = data.get_mut(..space) else {
            return (Err(MailboxError::RequestTooLarge), 0, None);
        };
        let result = self
            .mailbox
            .execute(cmd, &body, &mut [ResponsePart::Bytes(data)]);
        // The mailbox stores whole words, so the stored bytes end at the end
        // of the last word of the response or of the space.
        let stored = result.map_or(0, |len| len.div_ceil(4).saturating_mul(4).min(space));
        (result, stored, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const VERSION: u32 = 0x4650_5652;
    const CAPABILITIES: u32 = 0x4341_5053;
    const SELF_TEST: u32 = 0x4650_4C54;
    const ACTIVATE_FIRMWARE: u32 = 0x4143_5446;
    const FIRMWARE_VERIFY: u32 = 0x4657_5652;
    const EXTERNAL_MAILBOX_CMD: u32 = 0x4558_544D;

    /// A mailbox that records each request and answers with `result`.
    struct Fake {
        result: Result<Vec<u8>, MailboxError>,
        /// The operation, the command and the body of each request.
        requests: RefCell<Vec<(Operation, u32, Vec<u8>)>>,
    }

    impl Fake {
        fn new(result: Result<Vec<u8>, MailboxError>) -> Self {
            Self {
                result,
                requests: RefCell::new(Vec::new()),
            }
        }

        fn record(&self, operation: Operation, cmd: u32, body: &[RequestPart<'_>]) {
            let [RequestPart::Bytes(body)] = body else {
                panic!("the server sends the body as one part");
            };
            self.requests
                .borrow_mut()
                .push((operation, cmd, body.to_vec()));
        }
    }

    impl CaliptraMailbox for &Fake {
        fn execute(
            &self,
            cmd: u32,
            body: &[RequestPart<'_>],
            response: &mut [ResponsePart<'_>],
        ) -> Result<usize, MailboxError> {
            self.record(Operation::Execute, cmd, body);
            let data = self.result.clone()?;
            let [ResponsePart::Bytes(out)] = response else {
                panic!("the server takes the response in one part");
            };
            // As the driver does: whole words, zeros after the response.
            let mut padded = data.clone();
            padded.resize(data.len().next_multiple_of(4), 0);
            let stored = padded.len().min(out.len());
            out[..stored].copy_from_slice(&padded[..stored]);
            Ok(data.len())
        }

        fn send(&self, cmd: u32, body: &[RequestPart<'_>]) -> Result<(), MailboxError> {
            self.record(Operation::Send, cmd, body);
            self.result.clone().map(|_| ())
        }
    }

    /// Channel 0 has every kind of command, and channel 1 has one command.
    const POLICIES: &[Policy<'_>] = &[
        Policy {
            execute: &[VERSION, CAPABILITIES],
            external: &[FIRMWARE_VERIFY],
            external_memory: 0x1_0000_1000..0x1_0000_2000,
            send: &[ACTIVATE_FIRMWARE],
        },
        Policy {
            execute: &[SELF_TEST],
            ..Policy::NONE
        },
    ];

    /// A request buffer of 64 bytes that holds a request for `operation` of
    /// `cmd` with `body`, and the length of the request.
    fn request(operation: Operation, cmd: u32, space: u32, body: &[u8]) -> ([u8; 64], usize) {
        let mut buf = [0xee; 64];
        let len = REQUEST_HEADER_SIZE + body.len();
        buf[..REQUEST_HEADER_SIZE].copy_from_slice(&request_header(operation, cmd, space));
        buf[REQUEST_HEADER_SIZE..len].copy_from_slice(body);
        (buf, len)
    }

    /// Sends the request to a server for `fake` and returns the reply and
    /// the response buffer.
    fn handle_operation(
        fake: &Fake,
        channel: usize,
        operation: Operation,
        cmd: u32,
        space: u32,
        body: &[u8],
    ) -> (Reply, [u8; 32]) {
        let (buf, len) = request(operation, cmd, space, body);
        let mut response = [0xaa; 32];
        let reply = Server::new(fake, POLICIES).handle(channel, &buf, len, &mut response);
        (reply, response)
    }

    /// [`handle_operation`] for a request that waits for the response.
    fn handle(fake: &Fake, channel: usize, cmd: u32, space: u32, body: &[u8]) -> (Reply, [u8; 32]) {
        handle_operation(fake, channel, Operation::Execute, cmd, space, body)
    }

    /// The body of the external mailbox command for `cmd` with a request of
    /// `size` bytes at `address`.
    fn external(cmd: u32, size: u32, address: u64) -> Vec<u8> {
        [
            cmd.to_le_bytes().as_slice(),
            &size.to_le_bytes(),
            &address.to_le_bytes(),
        ]
        .concat()
    }

    fn result(response: &[u8]) -> Result<usize, MailboxError> {
        response_result(*response.first_chunk().unwrap())
    }

    #[test]
    fn sends_the_command_and_returns_the_response() {
        let fake = Fake::new(Ok(vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
        let (reply, response) = handle(&fake, 0, VERSION, 24, &[9, 8, 7, 6]);
        assert_eq!(
            *fake.requests.borrow(),
            [(Operation::Execute, VERSION, vec![9, 8, 7, 6])],
            "the command and the body reach the mailbox"
        );
        // 10 bytes end in the third word.
        assert_eq!(
            reply,
            Reply {
                len: RESPONSE_HEADER_SIZE + 12,
                refused: None
            }
        );
        assert_eq!(result(&response), Ok(10));
        assert_eq!(response[8..20], [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0, 0]);
    }

    #[test]
    fn returns_the_bytes_that_the_client_has_space_for() {
        let fake = Fake::new(Ok(vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
        let (reply, response) = handle(&fake, 0, VERSION, 6, &[]);
        assert_eq!(reply.len, RESPONSE_HEADER_SIZE + 6);
        assert_eq!(
            result(&response),
            Ok(10),
            "the length of the whole response"
        );
        assert_eq!(response[8..16], [1, 2, 3, 4, 5, 6, 0xaa, 0xaa]);
    }

    #[test]
    fn refuses_a_command_that_the_channel_may_not_send() {
        let fake = Fake::new(Ok(vec![]));
        for (channel, cmd) in [(0, SELF_TEST), (1, VERSION), (2, VERSION)] {
            let (reply, response) = handle(&fake, channel, cmd, 0, &[]);
            assert_eq!(
                reply,
                Reply {
                    len: RESPONSE_HEADER_SIZE,
                    refused: Some(cmd)
                }
            );
            assert_eq!(result(&response), Err(MailboxError::NotPermitted));
        }
        assert!(fake.requests.borrow().is_empty());
    }

    #[test]
    fn refuses_a_request_that_fills_the_buffer() {
        let fake = Fake::new(Ok(vec![]));
        let (buf, _) = request(Operation::Execute, VERSION, 0, &[0; 52]);
        let mut response = [0; 32];
        let reply = Server::new(&fake, POLICIES).handle(0, &buf, buf.len(), &mut response);
        assert_eq!(reply.len, RESPONSE_HEADER_SIZE);
        assert_eq!(result(&response), Err(MailboxError::RequestTooLarge));
        assert!(fake.requests.borrow().is_empty());
    }

    #[test]
    fn refuses_more_space_than_the_response_buffer_has() {
        let fake = Fake::new(Ok(vec![]));
        // The response buffer of `handle` has 24 bytes after the header.
        let (_, response) = handle(&fake, 0, VERSION, 25, &[]);
        assert_eq!(result(&response), Err(MailboxError::RequestTooLarge));
        assert!(fake.requests.borrow().is_empty());
        let (_, response) = handle(&fake, 0, VERSION, 24, &[]);
        assert_eq!(result(&response), Ok(0));
    }

    #[test]
    fn refuses_a_malformed_request() {
        let fake = Fake::new(Ok(vec![]));
        let (buf, _) = request(Operation::Execute, VERSION, 0, &[0; 8]);
        // Shorter than the header, and a body that is not whole words.
        for len in [0, 11, 13, 14, 15] {
            let mut response = [0; 32];
            let reply = Server::new(&fake, POLICIES).handle(0, &buf, len, &mut response);
            assert_eq!(reply.len, RESPONSE_HEADER_SIZE);
            assert_eq!(result(&response), Err(MailboxError::ServiceFailed));
        }
        assert!(fake.requests.borrow().is_empty());
    }

    #[test]
    fn refuses_an_unknown_operation() {
        let fake = Fake::new(Ok(vec![]));
        let (mut buf, len) = request(Operation::Execute, VERSION, 0, &[]);
        buf[0] = 2;
        let mut response = [0; 32];
        Server::new(&fake, POLICIES).handle(0, &buf, len, &mut response);
        assert_eq!(result(&response), Err(MailboxError::ServiceFailed));
        assert!(fake.requests.borrow().is_empty());
    }

    #[test]
    fn sends_a_command_without_waiting() {
        let fake = Fake::new(Ok(vec![1, 2, 3, 4]));
        // More space than the response buffer has is not an error: the
        // request takes no response.
        let (reply, response) =
            handle_operation(&fake, 0, Operation::Send, ACTIVATE_FIRMWARE, 100, &[5; 4]);
        assert_eq!(
            *fake.requests.borrow(),
            [(Operation::Send, ACTIVATE_FIRMWARE, vec![5; 4])]
        );
        assert_eq!(
            reply,
            Reply {
                len: RESPONSE_HEADER_SIZE,
                refused: None
            }
        );
        assert_eq!(result(&response), Ok(0));

        let fake = Fake::new(Err(MailboxError::Busy));
        let (_, response) = handle_operation(&fake, 0, Operation::Send, ACTIVATE_FIRMWARE, 0, &[]);
        assert_eq!(result(&response), Err(MailboxError::Busy));
    }

    #[test]
    fn keeps_the_two_lists_of_commands_apart() {
        let fake = Fake::new(Ok(vec![]));
        for (operation, cmd) in [
            (Operation::Send, VERSION),
            (Operation::Execute, ACTIVATE_FIRMWARE),
        ] {
            let (reply, response) = handle_operation(&fake, 0, operation, cmd, 0, &[]);
            assert_eq!(reply.refused, Some(cmd));
            assert_eq!(result(&response), Err(MailboxError::NotPermitted));
        }
        assert!(fake.requests.borrow().is_empty());
    }

    #[test]
    fn sends_an_external_command_for_a_request_in_the_memory() {
        // The first and the last request that fit in the memory.
        for (size, address) in [(0x1000, 0x1_0000_1000), (4, 0x1_0000_1ffc)] {
            let fake = Fake::new(Ok(vec![]));
            let body = external(FIRMWARE_VERIFY, size, address);
            let (reply, response) = handle(&fake, 0, EXTERNAL_MAILBOX_CMD, 0, &body);
            assert_eq!(reply.refused, None);
            assert_eq!(result(&response), Ok(0));
            assert_eq!(
                *fake.requests.borrow(),
                [(Operation::Execute, EXTERNAL_MAILBOX_CMD, body)]
            );
        }
    }

    #[test]
    fn refuses_an_external_command_that_the_policy_does_not_have() {
        let fake = Fake::new(Ok(vec![]));
        let inside = 0x1_0000_1000;
        let cases = [
            // A command that the channel may only send in the mailbox.
            (0, Operation::Execute, external(VERSION, 4, inside), VERSION),
            // A request that starts before the memory, ends after it, or
            // ends after the last address.
            (
                0,
                Operation::Execute,
                external(FIRMWARE_VERIFY, 8, inside - 4),
                FIRMWARE_VERIFY,
            ),
            (
                0,
                Operation::Execute,
                external(FIRMWARE_VERIFY, 0x1004, inside),
                FIRMWARE_VERIFY,
            ),
            (
                0,
                Operation::Execute,
                external(FIRMWARE_VERIFY, 8, u64::MAX - 3),
                FIRMWARE_VERIFY,
            ),
            // Without waiting for the response.
            (
                0,
                Operation::Send,
                external(FIRMWARE_VERIFY, 4, inside),
                FIRMWARE_VERIFY,
            ),
            // A body that is not the body of the external mailbox command.
            (0, Operation::Execute, vec![0; 12], EXTERNAL_MAILBOX_CMD),
            // A channel with no external command and no memory.
            (
                1,
                Operation::Execute,
                external(FIRMWARE_VERIFY, 0, 0),
                FIRMWARE_VERIFY,
            ),
        ];
        for (channel, operation, body, refused) in cases {
            let (reply, response) =
                handle_operation(&fake, channel, operation, EXTERNAL_MAILBOX_CMD, 0, &body);
            assert_eq!(reply.refused, Some(refused), "{body:?}");
            assert_eq!(result(&response), Err(MailboxError::NotPermitted));
        }
        assert!(fake.requests.borrow().is_empty());
    }

    #[test]
    fn writes_nothing_to_a_response_buffer_without_room_for_the_header() {
        let fake = Fake::new(Ok(vec![]));
        let (buf, len) = request(Operation::Execute, VERSION, 0, &[]);
        let mut response = [0xaa; RESPONSE_HEADER_SIZE - 1];
        let reply = Server::new(&fake, POLICIES).handle(0, &buf, len, &mut response);
        assert_eq!(
            reply,
            Reply {
                len: 0,
                refused: None
            }
        );
        assert_eq!(response, [0xaa; RESPONSE_HEADER_SIZE - 1]);
        assert!(fake.requests.borrow().is_empty());
    }

    #[test]
    fn carries_each_error_of_the_mailbox() {
        let errors = [
            MailboxError::RequestTooLarge,
            MailboxError::Busy,
            MailboxError::Unreadable,
            MailboxError::Timeout,
            MailboxError::CommandFailed(0x000e_0004),
            MailboxError::NoResponse,
            MailboxError::UnknownStatus(0x1234_5678),
            MailboxError::InvalidChecksum,
            MailboxError::NotPermitted,
            MailboxError::ServiceFailed,
        ];
        for error in errors {
            let fake = Fake::new(Err(error));
            let (reply, response) = handle(&fake, 0, VERSION, 16, &[]);
            assert_eq!(reply.len, RESPONSE_HEADER_SIZE, "no data after {error:?}");
            assert_eq!(result(&response), Err(error));
        }
    }

    #[test]
    fn reads_an_unknown_result_code_as_a_failure_of_the_service() {
        assert_eq!(
            response_result([11, 0, 0, 0, 0, 0, 0, 0]),
            Err(MailboxError::ServiceFailed)
        );
    }
}
