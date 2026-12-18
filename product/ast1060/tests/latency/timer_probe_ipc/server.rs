// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! IPC probe, server side: owns a RAM register file and applies the
//! `(index, value)` writes the client sends.

#![no_main]
#![no_std]

use core::ptr::write_volatile;

use app_ipc_server::handle;
use pw_status::{Error, Result};
use userspace::entry;
use userspace::syscall::{self, Signals};
use userspace::time::Instant;

static mut REGFILE: [u32; 64] = [0; 64];

fn serve() -> Result<()> {
    loop {
        syscall::object_wait(handle::IPC, Signals::READABLE, Instant::MAX)?;
        let mut req = [0u8; 8];
        let len = syscall::channel_read(handle::IPC, 0, &mut req)?;
        if len != req.len() {
            return Err(Error::OutOfRange);
        }
        let index = u32::from_ne_bytes([req[0], req[1], req[2], req[3]]) as usize & 63;
        let value = u32::from_ne_bytes([req[4], req[5], req[6], req[7]]);
        // SAFETY: index is masked into the array; only this thread uses it.
        unsafe { write_volatile((&raw mut REGFILE as *mut u32).add(index), value) };
        syscall::channel_respond(handle::IPC, &value.to_ne_bytes())?;
    }
}

#[entry]
fn entry() {
    let _ = serve();
    loop {}
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}
