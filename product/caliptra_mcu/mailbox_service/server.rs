// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The loop of a Caliptra mailbox server process. The process owns the
//! Caliptra mailbox and sends the commands of its clients to the Caliptra
//! core, one at a time.
//!
//! An image has its own server process, because the image decides which
//! clients the service has, what each may send and how large a command may
//! be. The process maps the Caliptra mailbox and SoC interface registers,
//! makes the [`Mailbox`] and calls [`serve`] with its channels, their
//! policies and its buffers.
//!
//! The mailbox driver polls for the response, so the thread of the process
//! runs while Caliptra executes a command. Its priority is above the
//! priorities of its clients and below the priority of every server that an
//! interrupt wakes.

#![no_std]

use caliptra_api::mailbox::MAX_CMB_DATA_SIZE;
use pw_status::Result;
use userspace::time::Instant;
use util_service::{Channel, Event, ServiceLoop};
use veer_caliptra_mailbox::Mailbox;
use veer_caliptra_mailbox_service::{Policy, Server, REQUEST_HEADER_SIZE};

/// Size in bytes of a request buffer or a response buffer for the commands
/// of the cryptographic mailbox that have at most `data` bytes of data: a
/// header of the service, the data, and the fields of the command around
/// the data.
///
/// The clients of a server with such buffers are made with
/// `MailboxClient::with_max_cm_data_size(data)`.
pub const fn cm_buffer_size(data: usize) -> usize {
    REQUEST_HEADER_SIZE.saturating_add(data).saturating_add(512)
}

/// Size in bytes of a request buffer or a response buffer for the commands
/// of the cryptographic mailbox with the largest data, 4096 bytes.
pub const CM_BUFFER_SIZE: usize = cm_buffer_size(MAX_CMB_DATA_SIZE);

/// Answers the clients of `mailbox`. `wait_group` is the handle of a wait
/// group of the process, `channels` are the handles of its channel
/// handlers, and `policies[i]` is the policy of `channels[i]`.
///
/// `request` and `response` are the buffers of the server, and their sizes
/// set the largest command that a client can send. The server refuses a
/// request, header included, that is not shorter than `request`. A client
/// can ask for at most `response.len() - RESPONSE_HEADER_SIZE` bytes of a
/// response. If `response` is shorter than the response header, every
/// answer is empty, which a client reads as `ServiceFailed`.
/// [`CM_BUFFER_SIZE`] is the size for the commands of the cryptographic
/// mailbox, and [`cm_buffer_size`] the size for those with less data.
///
/// Returns only if setting up or waiting on the wait group fails, after
/// logging the error.
pub fn serve<const N: usize>(
    mailbox: Mailbox,
    wait_group: u32,
    channels: [u32; N],
    policies: &[Policy<'_>; N],
    request: &mut [u8],
    response: &mut [u8],
) -> Result<()> {
    let result = run(
        mailbox,
        wait_group,
        &mut channels.map(Channel::new),
        policies,
        request,
        response,
    );
    if let Err(e) = result {
        pw_log::error!("Mailbox server stopped: {}", e as u32);
    }
    result
}

fn run(
    mailbox: Mailbox,
    wait_group: u32,
    channels: &mut [Channel],
    policies: &[Policy<'_>],
    request: &mut [u8],
    response: &mut [u8],
) -> Result<()> {
    let mut server = Server::new(mailbox, policies);
    pw_log::info!("Mailbox server: serving {} channels", channels.len() as u32);
    let mut service = ServiceLoop::new(wait_group, channels)?;
    loop {
        let Event::Request { channel, len } = service.next(Instant::MAX, request)? else {
            continue;
        };
        let reply = server.handle(channel.index(), request, len, response);
        if let Some(cmd) = reply.refused {
            pw_log::warn!(
                "Mailbox server: channel {} may not send command {:#x}",
                channel.index() as u32,
                cmd as u32
            );
        }
        let response = response.get(..reply.len).unwrap_or(&[]);
        if service.reply(channel, response).is_err() {
            // If the response did not fit, `reply` has answered with an
            // empty one.
            pw_log::error!("Mailbox server: reply failed");
        }
    }
}
