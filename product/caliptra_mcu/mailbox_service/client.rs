// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The client of the Caliptra mailbox service: a [`CaliptraMailbox`] for a
//! process that has a channel to the service and not the mailbox registers.
//!
//! The client gives the kernel the buffers of a command as they are, so it
//! has no buffer of its own and copies nothing.

#![no_std]

use caliptra_api::mailbox::MAX_CMB_DATA_SIZE;
use util_ipc::{Instant, IpcHandle, IpcInitiator};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};
use veer_caliptra_mailbox_service::{
    request_header, response_result, Operation, RESPONSE_HEADER_SIZE,
};
use zerocopy::IntoBytes;

/// Largest number of buffers that the client gives the kernel for a request
/// or for a response. The header is one. A part is one, and a part of bytes
/// that does not end at the end of a word is two.
const MAX_BUFFERS: usize = 16;

/// The zeros of a `RequestPart::Zeros`, and the bytes after a part of bytes
/// that does not end at the end of a word.
static ZEROS: [u8; 256] = [0; 256];

/// The Caliptra mailbox, through the mailbox service.
pub struct MailboxClient {
    channel: IpcHandle,
    max_cm_data_size: usize,
}

impl MailboxClient {
    /// `channel` is the handle of a channel initiator whose handler is a
    /// channel of the mailbox service.
    pub const fn new(channel: u32) -> Self {
        Self {
            channel: IpcHandle::new(channel),
            max_cm_data_size: MAX_CMB_DATA_SIZE,
        }
    }

    /// Sets the most bytes of data that the service takes in one command of
    /// the cryptographic mailbox, for a service whose buffers are smaller
    /// than `veer_caliptra_mailbox_server::CM_BUFFER_SIZE`. The client
    /// reports it as [`CaliptraMailbox::max_cm_data_size`] and does not
    /// check a command against it.
    pub const fn with_max_cm_data_size(mut self, size: usize) -> Self {
        self.max_cm_data_size = size;
        self
    }
}

/// Stores `buffer` in `buffers` at `*count` and adds 1 to `*count`. An empty
/// buffer is not stored. Returns `None` if `buffers` is full.
fn push<T: AsRef<[u8]>>(buffers: &mut [T], count: &mut usize, buffer: T) -> Option<()> {
    if !buffer.as_ref().is_empty() {
        *buffers.get_mut(*count)? = buffer;
        *count += 1;
    }
    Some(())
}

/// Number of bytes from `len` to the next multiple of 4.
const fn padding(len: usize) -> usize {
    len.wrapping_neg() % 4
}

impl MailboxClient {
    /// Sends the request for `operation` of command `cmd` with the body
    /// `body` to the service and waits for its answer, with no deadline.
    ///
    /// `space` is the number of response bytes that `receive` has space for
    /// after its first buffer, which takes the header of the response.
    fn request(
        &self,
        operation: Operation,
        cmd: u32,
        space: u32,
        body: &[RequestPart<'_>],
        receive: &mut [&mut [u8]],
    ) -> Result<(), MailboxError> {
        // The header, then the parts as the words that the mailbox driver
        // sends for them.
        let full = MailboxError::RequestTooLarge;
        let request_header = request_header(operation, cmd, space);
        let mut send: [&[u8]; MAX_BUFFERS] = [&[]; MAX_BUFFERS];
        let mut send_count = 0;
        push(&mut send, &mut send_count, &request_header).ok_or(full)?;
        for part in body {
            match *part {
                RequestPart::Words(words) => {
                    push(&mut send, &mut send_count, words.as_bytes()).ok_or(full)?;
                }
                RequestPart::Bytes(bytes) => {
                    push(&mut send, &mut send_count, bytes).ok_or(full)?;
                    let zeros = ZEROS.get(..padding(bytes.len())).unwrap_or(&[]);
                    push(&mut send, &mut send_count, zeros).ok_or(full)?;
                }
                RequestPart::Zeros(count) => {
                    let mut left = count.checked_mul(4).ok_or(full)?;
                    while left > 0 {
                        let zeros = ZEROS.get(..left.min(ZEROS.len())).unwrap_or(&[]);
                        push(&mut send, &mut send_count, zeros).ok_or(full)?;
                        left = left.saturating_sub(zeros.len());
                    }
                }
            }
        }

        let send = send.get(..send_count).unwrap_or(&[]);
        match self.channel.transact(send, receive, Instant::MAX) {
            Ok(len) if len >= RESPONSE_HEADER_SIZE => Ok(()),
            _ => Err(MailboxError::ServiceFailed),
        }
    }
}

/// The service sends a command if the policy of the channel has it, after
/// the commands that other clients sent before. The wait for the answer of
/// the service has no deadline.
///
/// Both methods return [`MailboxError::RequestTooLarge`] without sending
/// the command if `body` or `response` needs more than 16 buffers, counted
/// as for `MAX_BUFFERS`: one for the header, one for each part that is not
/// empty and one more for each part of bytes whose length is not a multiple
/// of 4. A `RequestPart::Zeros` counts one for each 64 words.
impl CaliptraMailbox for MailboxClient {
    fn max_cm_data_size(&self) -> usize {
        self.max_cm_data_size
    }

    /// The service answers when the mailbox driver has completed the command
    /// or reached its poll limit.
    fn execute(
        &self,
        cmd: u32,
        body: &[RequestPart<'_>],
        response: &mut [ResponsePart<'_>],
    ) -> Result<usize, MailboxError> {
        // The response: its header, then the parts. After a part of bytes
        // that does not end at the end of a word, the rest of the word goes
        // to `discarded`.
        let mut header = [0u8; RESPONSE_HEADER_SIZE];
        let mut discarded = [[0u8; 3]; MAX_BUFFERS];
        let mut discarded = discarded.iter_mut();
        let mut receive: [&mut [u8]; MAX_BUFFERS] = core::array::from_fn(|_| Default::default());
        let mut receive_count = 0;
        let mut space: usize = 0;
        let full = MailboxError::RequestTooLarge;
        push(&mut receive, &mut receive_count, &mut header).ok_or(full)?;
        for part in response.iter_mut() {
            let (bytes, rest): (&mut [u8], usize) = match part {
                ResponsePart::Words(words) => (words.as_mut_bytes(), 0),
                ResponsePart::Bytes(bytes) => {
                    let rest = padding(bytes.len());
                    (bytes, rest)
                }
            };
            space = space.saturating_add(bytes.len()).saturating_add(rest);
            push(&mut receive, &mut receive_count, bytes).ok_or(full)?;
            let rest = discarded.next().and_then(|word| word.get_mut(..rest));
            push(&mut receive, &mut receive_count, rest.ok_or(full)?).ok_or(full)?;
        }
        let space = u32::try_from(space).map_err(|_| full)?;
        let receive = receive.get_mut(..receive_count).unwrap_or(&mut []);
        self.request(Operation::Execute, cmd, space, body, receive)?;
        response_result(header)
    }

    /// The service answers when the mailbox driver has sent the command.
    fn send(&self, cmd: u32, body: &[RequestPart<'_>]) -> Result<(), MailboxError> {
        let mut header = [0u8; RESPONSE_HEADER_SIZE];
        self.request(Operation::Send, cmd, 0, body, &mut [&mut header])?;
        response_result(header).map(|_| ())
    }
}
