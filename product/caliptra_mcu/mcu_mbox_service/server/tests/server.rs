// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Host tests of `Server`: framing, routes, requesters and handler errors.

use std::cell::RefCell;
use std::rc::Rc;

use caliptra_mcu_mbox_common::messages::{calc_checksum, CommandId};
use openprot_mcu_mbox_server::{
    CommandError, Error, Handler, MailboxId, Mailboxes, Request, Requesters, Route, Server,
    TransportError,
};

/// A command for mailbox 0 only.
const ZERO: CommandId = CommandId(0x5a45_524f);
/// A command for both mailboxes.
const BOTH: CommandId = CommandId(0x424f_5448);
/// A command for mailbox 1 and two AXI users only.
const LIMITED: CommandId = CommandId(0x4c49_4d54);
/// A command that the handler rejects.
const REJECTED: CommandId = CommandId(0x524a_4354);
/// A command that the handler answers with too long a response.
const OVERLONG: CommandId = CommandId(0x4f56_4552);
/// A command that the handler answers with a header and four bytes that
/// it does not write.
const UNWRITTEN: CommandId = CommandId(0x554e_5752);
/// A command that the handler answers with less than a response header.
const SHORT: CommandId = CommandId(0x5348_5254);
/// A command without a route.
const UNROUTED: CommandId = CommandId(0x4e4f_5045);

const USERS: &[u32] = &[0x10, 0x20];

const ROUTES: &[Route<'static>] = &[
    Route {
        command: ZERO,
        mailboxes: Mailboxes::MBOX0,
        requesters: Requesters::Any,
    },
    Route {
        command: BOTH,
        mailboxes: Mailboxes::BOTH,
        requesters: Requesters::Any,
    },
    Route {
        command: LIMITED,
        mailboxes: Mailboxes::MBOX1,
        requesters: Requesters::Only(USERS),
    },
    // Only the first route of a command that includes the mailbox counts.
    Route {
        command: LIMITED,
        mailboxes: Mailboxes::BOTH,
        requesters: Requesters::Any,
    },
    Route {
        command: REJECTED,
        mailboxes: Mailboxes::BOTH,
        requesters: Requesters::Any,
    },
    Route {
        command: OVERLONG,
        mailboxes: Mailboxes::BOTH,
        requesters: Requesters::Any,
    },
    Route {
        command: UNWRITTEN,
        mailboxes: Mailboxes::BOTH,
        requesters: Requesters::Any,
    },
    Route {
        command: SHORT,
        mailboxes: Mailboxes::BOTH,
        requesters: Requesters::Any,
    },
];

/// Size of the buffers of the server in words.
const WORDS: usize = 8;

/// Length of a response header: the checksum and the FIPS status.
const HEADER: usize = 8;

/// Answers with the request payload reversed after a header of zeros.
/// Records the commands and their payloads.
#[derive(Default)]
struct Reverse {
    calls: Vec<(CommandId, Vec<u8>)>,
}

impl Handler for Reverse {
    fn handle(
        &mut self,
        command: CommandId,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, CommandError> {
        let payload = &request[4..];
        self.calls.push((command, payload.to_vec()));
        match command {
            REJECTED => Err(CommandError::InvalidRequest),
            OVERLONG => {
                response.fill(0xee);
                Ok(response.len() + 1)
            }
            UNWRITTEN => Ok(HEADER + 4),
            SHORT => Ok(HEADER - 1),
            _ => {
                let out = response
                    .get_mut(HEADER..HEADER + payload.len())
                    .ok_or(CommandError::InvalidRequest)?;
                for (to, from) in out.iter_mut().zip(payload.iter().rev()) {
                    *to = *from;
                }
                Ok(HEADER + payload.len())
            }
        }
    }
}

/// How a request was answered.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Complete(Vec<u8>),
    Failed,
}

/// A request in memory.
struct FakeRequest {
    command: u32,
    user: u32,
    data: Vec<u8>,
    /// The read fails, as after a release.
    released: bool,
    answer: Rc<RefCell<Option<Answer>>>,
}

impl Request for FakeRequest {
    fn command(&self) -> u32 {
        self.command
    }

    fn user(&self) -> u32 {
        self.user
    }

    fn len(&self) -> usize {
        self.data.len()
    }

    fn read(&self, offset: usize, buf: &mut [u8]) -> Result<(), TransportError> {
        if self.released {
            return Err(TransportError);
        }
        let end = offset + buf.len();
        assert!(end <= self.data.len(), "read outside the request");
        buf.copy_from_slice(&self.data[offset..end]);
        Ok(())
    }

    fn complete(self, response: &[u8]) -> Result<(), TransportError> {
        let previous = self
            .answer
            .borrow_mut()
            .replace(Answer::Complete(response.to_vec()));
        assert!(previous.is_none(), "answered twice");
        Ok(())
    }

    fn fail(self) {
        let previous = self.answer.borrow_mut().replace(Answer::Failed);
        assert!(previous.is_none(), "answered twice");
    }
}

/// A request for `command` with `payload` and a correct checksum.
fn request(command: CommandId, payload: &[u8]) -> Vec<u8> {
    let mut data = calc_checksum(command.0, payload).to_le_bytes().to_vec();
    data.extend_from_slice(payload);
    data
}

/// The response with `payload`: checksum, FIPS status 0 and the payload.
fn response(payload: &[u8]) -> Vec<u8> {
    let mut rest = vec![0, 0, 0, 0];
    rest.extend_from_slice(payload);
    let mut data = calc_checksum(0, &rest).to_le_bytes().to_vec();
    data.extend_from_slice(&rest);
    data
}

/// Has `server` serve `command` with `data` from `user` in `mailbox`.
fn serve(
    server: &mut Server<'_, Reverse, WORDS>,
    mailbox: MailboxId,
    command: CommandId,
    user: u32,
    data: Vec<u8>,
    released: bool,
) -> (Result<(), Error>, Answer) {
    let answer = Rc::new(RefCell::new(None));
    let result = server.serve(
        mailbox,
        FakeRequest {
            command: command.0,
            user,
            data,
            released,
            answer: answer.clone(),
        },
    );
    let answer = answer.borrow_mut().take().expect("no answer");
    (result, answer)
}

fn server() -> Server<'static, Reverse, WORDS> {
    Server::new(ROUTES, Reverse::default())
}

#[test]
fn answers_a_command_in_its_mailbox() {
    let mut server = server();
    let (result, answer) = serve(
        &mut server,
        MailboxId::Mbox0,
        ZERO,
        1,
        request(ZERO, &[1, 2, 3]),
        false,
    );
    assert_eq!(result, Ok(()));
    assert_eq!(answer, Answer::Complete(response(&[3, 2, 1])));
    assert_eq!(server.handler().calls, vec![(ZERO, vec![1, 2, 3])]);
}

#[test]
fn a_route_for_both_mailboxes_serves_each() {
    let mut server = server();
    // Without a payload, the response is only its header.
    for mailbox in [MailboxId::Mbox0, MailboxId::Mbox1] {
        let (result, answer) = serve(&mut server, mailbox, BOTH, 1, request(BOTH, &[]), false);
        assert_eq!(result, Ok(()), "{mailbox:?}");
        assert_eq!(answer, Answer::Complete(response(&[])), "{mailbox:?}");
    }
}

#[test]
fn a_command_without_a_route_for_the_mailbox_fails() {
    let mut server = server();
    for (mailbox, command) in [(MailboxId::Mbox1, ZERO), (MailboxId::Mbox0, UNROUTED)] {
        let (result, answer) = serve(
            &mut server,
            mailbox,
            command,
            1,
            request(command, &[]),
            false,
        );
        assert_eq!(result, Err(Error::NotRouted), "{command:?}");
        assert_eq!(answer, Answer::Failed);
    }
    assert!(server.handler().calls.is_empty());
}

#[test]
fn a_route_limits_the_requesters() {
    let mut server = server();
    for user in USERS {
        let (result, answer) = serve(
            &mut server,
            MailboxId::Mbox1,
            LIMITED,
            *user,
            request(LIMITED, &[5]),
            false,
        );
        assert_eq!(result, Ok(()), "user {user:#x}");
        assert_eq!(answer, Answer::Complete(response(&[5])), "user {user:#x}");
    }

    // The later route of the command for both mailboxes does not let
    // another requester through mailbox 1.
    let (result, answer) = serve(
        &mut server,
        MailboxId::Mbox1,
        LIMITED,
        0x30,
        request(LIMITED, &[5]),
        false,
    );
    assert_eq!(result, Err(Error::Denied));
    assert_eq!(answer, Answer::Failed);
    assert_eq!(server.handler().calls.len(), USERS.len());

    // In mailbox 0 the later route applies.
    let (result, _) = serve(
        &mut server,
        MailboxId::Mbox0,
        LIMITED,
        0x30,
        request(LIMITED, &[5]),
        false,
    );
    assert_eq!(result, Ok(()));
}

#[test]
fn a_wrong_checksum_fails() {
    let mut server = server();
    let mut data = request(ZERO, &[1, 2, 3]);
    data[4] ^= 1;
    let (result, answer) = serve(&mut server, MailboxId::Mbox0, ZERO, 1, data, false);
    assert_eq!(result, Err(Error::Checksum));
    assert_eq!(answer, Answer::Failed);
    assert!(server.handler().calls.is_empty());

    // The checksum covers the command.
    let (result, _) = serve(
        &mut server,
        MailboxId::Mbox0,
        BOTH,
        1,
        request(ZERO, &[]),
        false,
    );
    assert_eq!(result, Err(Error::Checksum));
}

#[test]
fn a_request_shorter_than_its_header_fails() {
    let mut server = server();
    for len in 0..4 {
        let (result, answer) = serve(&mut server, MailboxId::Mbox0, ZERO, 1, vec![0; len], false);
        assert_eq!(result, Err(Error::RequestTooShort), "{len} bytes");
        assert_eq!(answer, Answer::Failed);
    }
}

#[test]
fn a_request_larger_than_the_buffer_fails() {
    let mut server = server();
    let payload = vec![7; 4 * WORDS - 4];
    let (result, _) = serve(
        &mut server,
        MailboxId::Mbox0,
        ZERO,
        1,
        request(ZERO, &payload),
        false,
    );
    // The response buffer is too small for the handler's answer, but the
    // request fits.
    assert_eq!(
        result,
        Err(Error::Command(CommandError::InvalidRequest)),
        "a request that fills the buffer"
    );

    let payload = vec![7; 4 * WORDS - 3];
    let (result, answer) = serve(
        &mut server,
        MailboxId::Mbox0,
        ZERO,
        1,
        request(ZERO, &payload),
        false,
    );
    assert_eq!(result, Err(Error::RequestTooLarge));
    assert_eq!(answer, Answer::Failed);
}

#[test]
fn a_handler_error_fails_the_command() {
    let mut server = server();
    let (result, answer) = serve(
        &mut server,
        MailboxId::Mbox0,
        REJECTED,
        1,
        request(REJECTED, &[1]),
        false,
    );
    assert_eq!(result, Err(Error::Command(CommandError::InvalidRequest)));
    assert_eq!(answer, Answer::Failed);
}

#[test]
fn a_response_longer_than_the_buffer_fails() {
    let mut server = server();
    let (result, answer) = serve(
        &mut server,
        MailboxId::Mbox0,
        OVERLONG,
        1,
        request(OVERLONG, &[]),
        false,
    );
    assert_eq!(result, Err(Error::ResponseLength));
    assert_eq!(answer, Answer::Failed);
}

#[test]
fn a_response_shorter_than_its_header_fails() {
    let mut server = server();
    let (result, answer) = serve(
        &mut server,
        MailboxId::Mbox0,
        SHORT,
        1,
        request(SHORT, &[]),
        false,
    );
    assert_eq!(result, Err(Error::ResponseLength));
    assert_eq!(answer, Answer::Failed);
}

#[test]
fn a_released_request_fails() {
    let mut server = server();
    let (result, answer) = serve(
        &mut server,
        MailboxId::Mbox0,
        ZERO,
        1,
        request(ZERO, &[1]),
        true,
    );
    assert_eq!(result, Err(Error::Transport));
    assert_eq!(answer, Answer::Failed);
    assert!(server.handler().calls.is_empty());
}

#[test]
fn a_response_holds_no_bytes_of_the_last_one() {
    let mut server = server();
    let (result, _) = serve(
        &mut server,
        MailboxId::Mbox0,
        ZERO,
        1,
        request(ZERO, &[1, 2, 3, 4]),
        false,
    );
    assert_eq!(result, Ok(()));
    let (result, answer) = serve(
        &mut server,
        MailboxId::Mbox1,
        UNWRITTEN,
        2,
        request(UNWRITTEN, &[]),
        false,
    );
    assert_eq!(result, Ok(()));
    assert_eq!(answer, Answer::Complete(response(&[0; 4])));
}
