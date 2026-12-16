// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Process of the service-stop test. It stands in for the MCTP server and
//! answers every request with one byte, which is too short to be a response.
//! The MCTP control responder then cannot set its endpoint ID.

#![no_main]
#![no_std]

use pw_status::Result;
use refuser_codegen::handle;
use userspace::process_entry;
use userspace::syscall::{self, Signals};
use userspace::time::Instant;

/// Shorter than the header of a response of the MCTP server.
const TRUNCATED_RESPONSE: [u8; 1] = [0];

#[process_entry("refuser")]
fn entry() -> Result<()> {
    let mut request = [0u8; 64];
    loop {
        syscall::object_wait(handle::MCTP, Signals::READABLE, Instant::MAX)?;
        // The request is not used. A request longer than the buffer is an
        // error of the read, and it gets the same answer.
        let _ = syscall::channel_read(handle::MCTP, 0, &mut request);
        syscall::channel_respond(handle::MCTP, &TRUNCATED_RESPONSE)?;
    }
}
