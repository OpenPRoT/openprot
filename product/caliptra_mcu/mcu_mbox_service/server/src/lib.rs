// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Answers the commands that requesters send through the MCU mailboxes.
//!
//! [`Server::serve`] takes one command from a mailbox, as a [`Request`]:
//!
//! 1. It reads the request into its buffer and checks the checksum.
//! 2. It looks for the first [`Route`] of the command that includes the
//!    mailbox, and checks that the route allows the requester.
//! 3. It passes the request to the [`Handler`], which writes the response.
//! 4. It writes the checksum of the response and answers the command with
//!    the response.
//!
//! Requests and responses have the format of caliptra-mcu-sw's MCU mailbox
//! commands, which `caliptra_mcu_mbox_common::messages` defines: a request
//! starts with a [`MailboxReqHeader`], which holds the checksum, and a
//! response starts with a [`MailboxRespHeader`], which holds the checksum
//! and the FIPS status. The checksum is [`calc_checksum`] of the command, 0
//! for a response, and of the bytes after the checksum word.
//!
//! If any step fails, the command fails without response data. This is
//! what caliptra-mcu-sw's MCU mailbox service does for every error.
//!
//! A route assigns a command to mailbox 0, mailbox 1 or both, and can limit
//! it to some AXI users. A command that has no route for the mailbox fails.
//!
//! The crate does not depend on the mailbox hardware or on the kernel.
//!
//! [`MailboxReqHeader`]: caliptra_mcu_mbox_common::messages::MailboxReqHeader

#![no_std]

use caliptra_mcu_mbox_common::messages::{
    calc_checksum, verify_checksum, CommandId, MailboxRespHeader,
};
use zerocopy::IntoBytes;

/// Length in bytes of the checksum word at the start of a request and of a
/// response.
const CHECKSUM_LEN: usize = 4;

/// One of the two MCU mailboxes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailboxId {
    /// MCU mailbox 0.
    Mbox0,
    /// MCU mailbox 1.
    Mbox1,
}

/// A set of MCU mailboxes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mailboxes(u8);

impl Mailboxes {
    /// Mailbox 0.
    pub const MBOX0: Self = Self(1 << 0);
    /// Mailbox 1.
    pub const MBOX1: Self = Self(1 << 1);
    /// Both mailboxes.
    pub const BOTH: Self = Self(Self::MBOX0.0 | Self::MBOX1.0);

    /// Whether the set includes `mailbox`.
    pub const fn contains(self, mailbox: MailboxId) -> bool {
        let bit = match mailbox {
            MailboxId::Mbox0 => Self::MBOX0.0,
            MailboxId::Mbox1 => Self::MBOX1.0,
        };
        self.0 & bit != 0
    }
}

/// The requesters that may send a command, by the AXI user that holds the
/// lock of the mailbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Requesters<'a> {
    /// Every requester that the MCI lets use the mailbox.
    Any,
    /// Only these AXI users.
    Only(&'a [u32]),
}

impl Requesters<'_> {
    /// Whether the AXI user `user` may send the command.
    pub fn allows(self, user: u32) -> bool {
        match self {
            Requesters::Any => true,
            Requesters::Only(users) => users.contains(&user),
        }
    }
}

/// Where a command may arrive and who may send it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route<'a> {
    /// The command.
    pub command: CommandId,
    /// The mailboxes in which the server answers the command.
    pub mailboxes: Mailboxes,
    /// The requesters for which the server answers the command.
    pub requesters: Requesters<'a>,
}

/// The transport failed: the server could not read the request or write
/// the answer. On the MCU mailbox this is a requester that released the
/// mailbox, or an ECC error in its SRAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransportError;

/// A command in a mailbox that has not been answered.
///
/// [`complete`](Self::complete) and [`fail`](Self::fail) take the request
/// by value, so the server answers it once.
pub trait Request {
    /// The command register.
    fn command(&self) -> u32;
    /// The AXI user of the requester.
    fn user(&self) -> u32;
    /// Length of the request in bytes, header included.
    fn len(&self) -> usize;
    /// Whether the request has no data.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Reads `buf.len()` bytes of the request, starting at `offset`. The
    /// server reads only inside the first [`len`](Self::len) bytes.
    fn read(&self, offset: usize, buf: &mut [u8]) -> Result<(), TransportError>;
    /// Answers the command as successful, with `response` as the response
    /// data.
    fn complete(self, response: &[u8]) -> Result<(), TransportError>;
    /// Answers the command as failed, without response data.
    fn fail(self);
}

/// Why a handler did not answer a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandError {
    /// The handler does not carry the command.
    Unsupported,
    /// The request payload has the wrong length or a field has a value
    /// that the command does not accept.
    InvalidRequest,
    /// The device could not carry out the command.
    Failed,
}

/// Carries out the commands that the routes let through.
pub trait Handler {
    /// Carries out `command`. `request` is the whole request, header
    /// included, and its checksum is correct. The handler writes the whole
    /// response to the start of `response`, header included, and returns its
    /// length. The length is at least the size of a [`MailboxRespHeader`] and
    /// at most `response.len()`. `response` is all zeros when the call
    /// starts. The server writes the checksum of the response over the first
    /// word and leaves the FIPS status that the handler wrote.
    ///
    /// # Errors
    ///
    /// The command fails. The server ignores what the handler wrote to
    /// `response`.
    fn handle(
        &mut self,
        command: CommandId,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, CommandError>;
}

/// Why a command failed. [`Server::serve`] returns it so that the caller
/// can log it. The command has already been answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The request is longer than the request buffer of the server.
    RequestTooLarge,
    /// The request is shorter than a
    /// [`MailboxReqHeader`](caliptra_mcu_mbox_common::messages::MailboxReqHeader).
    RequestTooShort,
    /// The checksum of the request is wrong.
    Checksum,
    /// No route lets the command arrive in this mailbox.
    NotRouted,
    /// The route of the command does not allow the requester.
    Denied,
    /// The handler failed.
    Command(CommandError),
    /// The handler returned a length shorter than a [`MailboxRespHeader`] or
    /// larger than the response buffer.
    ResponseLength,
    /// The transport failed.
    Transport,
}

/// Answers commands with the routes `routes` and the handler `H`.
///
/// `N` is the size of the request buffer and of the response buffer in
/// words. A request or a response longer than `4 * N` bytes fails. The
/// buffers keep the last request and response until the next command.
pub struct Server<'a, H, const N: usize> {
    routes: &'a [Route<'a>],
    handler: H,
    request: [u32; N],
    response: [u32; N],
}

impl<'a, H: Handler, const N: usize> Server<'a, H, N> {
    /// A server with `routes` and `handler`.
    pub const fn new(routes: &'a [Route<'a>], handler: H) -> Self {
        Self {
            routes,
            handler,
            request: [0; N],
            response: [0; N],
        }
    }

    /// The handler.
    pub fn handler(&self) -> &H {
        &self.handler
    }

    /// Answers `request`, which is in `mailbox`. See the crate
    /// documentation.
    ///
    /// # Errors
    ///
    /// Returns why the command failed. The command has been answered as
    /// failed, except after [`Error::Transport`], when it may have no
    /// answer.
    pub fn serve<R: Request>(&mut self, mailbox: MailboxId, request: R) -> Result<(), Error> {
        match self.respond(mailbox, &request) {
            Ok(len) => {
                let response = self.response.as_bytes().get(..len).unwrap_or(&[]);
                request.complete(response).map_err(|_| Error::Transport)
            }
            Err(error) => {
                request.fail();
                Err(error)
            }
        }
    }

    /// Checks `request`, has the handler carry it out, and writes the
    /// response to the response buffer. Returns the length of the response.
    fn respond<R: Request>(&mut self, mailbox: MailboxId, request: &R) -> Result<usize, Error> {
        let command = CommandId(request.command());
        let buf = self
            .request
            .as_mut_bytes()
            .get_mut(..request.len())
            .ok_or(Error::RequestTooLarge)?;
        request.read(0, buf).map_err(|_| Error::Transport)?;
        let Some((sum, rest)) = buf.split_first_chunk::<CHECKSUM_LEN>() else {
            return Err(Error::RequestTooShort);
        };
        if !verify_checksum(u32::from_le_bytes(*sum), command.0, rest) {
            return Err(Error::Checksum);
        }

        let route = self
            .routes
            .iter()
            .find(|route| route.command == command && route.mailboxes.contains(mailbox))
            .ok_or(Error::NotRouted)?;
        if !route.requesters.allows(request.user()) {
            return Err(Error::Denied);
        }

        let response = self.response.as_mut_bytes();
        // No bytes of an earlier response reach this requester.
        response.fill(0);
        let len = self
            .handler
            .handle(command, buf, response)
            .map_err(Error::Command)?;
        if len < size_of::<MailboxRespHeader>() {
            return Err(Error::ResponseLength);
        }
        let response = response.get_mut(..len).ok_or(Error::ResponseLength)?;
        let Some((sum, rest)) = response.split_first_chunk_mut::<CHECKSUM_LEN>() else {
            return Err(Error::ResponseLength);
        };
        *sum = calc_checksum(0, rest).to_le_bytes();
        Ok(len)
    }
}
