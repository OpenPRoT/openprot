// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0
#![no_std]

//! Serves a [`PartitionService`] on kernel channels.

use hal_flash::Flash;
use pw_status::{Error, Result};
use userspace::time::Instant;
use util_error::ErrorCode;
use util_service::{Channel, Event, ServiceLoop};
use veer_partition_service::PartitionService;

/// Serves `service` on `channels` through the WaitGroup `wg`: a request on
/// `channels[i]` goes to the service's channel `i`.
///
/// `channels` must have one channel for each of the service's channels, with
/// distinct handles.
///
/// `buf` holds one request and its reply. The kernel cuts a request longer
/// than `buf` to `buf.len()` bytes without saying so, so `buf` must be longer
/// than any request a client is expected to send: more than
/// `veer_boot_config_ipc::wire::MAX_REQUEST_LEN` bytes for a table request,
/// and the largest flash request for a window.
///
/// Each request is answered before the next one is read. A reply that does
/// not fit the client's receive buffer is replaced by an empty one, as
/// `ServiceLoop::reply` does. The service logs why it refused a table request.
/// Only a mismatch of `channels` with the service, or a failure to set up or
/// wait on the WaitGroup, returns.
pub fn run<F: Flash<Error = ErrorCode>>(
    wg: u32,
    channels: &mut [Channel],
    service: &mut PartitionService<'_, F>,
    buf: &mut [u8],
) -> Result<()> {
    if channels.len() != service.channel_count() {
        return Err(Error::InvalidArgument);
    }
    let mut service_loop = ServiceLoop::new(wg, channels)?;
    loop {
        if let Event::Request { channel, len } = service_loop.next(Instant::MAX, buf)? {
            let index = channel.index();
            let reply_len = service.handle_frame(index, buf, len);
            let reply = buf.get(..reply_len).unwrap_or(&[]);
            if let Some(reason) = service.refusal(index, reply) {
                pw_log::warn!(
                    "Partition service: channel {} refused a request: {}",
                    index as u32,
                    reason as &str
                );
            }
            if service_loop.reply(channel, reply).is_err() {
                pw_log::error!("Partition service: reply failed");
            }
        }
    }
}
