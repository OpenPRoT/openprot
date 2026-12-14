// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The system info server process. It answers requests on its channel from
//! the ROM table, which its system config maps.
//!
//! The system config gives the process a wait group `wg` and a channel
//! handler `system_info`.

#![no_main]
#![no_std]

use kernel_config::HANDOFF_BASE;
use pw_status::Result;
use system_info_server_codegen::handle;
use userspace::process_entry;
use userspace::time::Instant;
use util_service::{Channel, Event, ServiceLoop};
use util_transport::Dispatch;
use veer_handoff::Handoff;
use veer_system_info::{Server, REQUEST_SIZE, RESPONSE_SIZE};

fn serve(server: &mut Server<'_>, channels: &mut [Channel]) -> Result<()> {
    let mut service = ServiceLoop::new(handle::WG, channels)?;
    // One byte longer than a request, so that the server sees a longer
    // request as too long.
    let mut request = [0; REQUEST_SIZE + 1];
    let mut response = [0; RESPONSE_SIZE];
    loop {
        let Event::Request { channel, len } = service.next(Instant::MAX, &mut request)? else {
            continue;
        };
        let request = request.get(..len).unwrap_or(&[]);
        let len = server.dispatch(request, &mut response).unwrap_or(0);
        let response = response.get(..len).unwrap_or(&[]);
        if service.reply(channel, response).is_err() {
            // If the response did not fit, `reply` has answered with an
            // empty one.
            pw_log::error!("system info server: reply failed");
        }
    }
}

#[process_entry("system_info_server")]
fn entry() {
    // SAFETY: the system config maps the ROM table into this process, and no
    // code in the image writes it.
    let mut server = Server::new(unsafe { Handoff::at(HANDOFF_BASE) });
    let mut channels = [Channel::new(handle::SYSTEM_INFO)];
    if let Err(e) = serve(&mut server, &mut channels) {
        pw_log::error!("system info server stopped: {}", e as u32);
    }
}
