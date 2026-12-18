// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! MCTP control responder app for device A of the control pair.
//!
//! Serves the same responder as `tests/mctp/control`, at the static EID 8 of
//! the bus 2 MCTP server, and ends the run so the paired runner sees a
//! sentinel from both boards. The runner passes only when both print one, and
//! this responder otherwise never stops.
//!
//! It reports `PASS` once it has answered the requester's closing request,
//! `FAIL` if no request arrives for `IDLE_LIMIT_TICKS` receive timeouts.
//! Whether each reply is correct is the requester's check; this side only
//! proves the requests reached it.

#![no_main]
#![no_std]

use app_mctp_control_responder::handle;
use mctp_lib::config;
use openprot_mctp_api::{MctpListener, MctpRespChannel, Stack};
use openprot_mctp_client_ipc::IpcMctpClient;
use openprot_mctp_control::{
    ControlConfig, ControlResponder, MsgTypeVersions, MAX_RESPONSE_LEN, MCTP_MSG_TYPE_CONTROL,
};
use pw_status::Error;
use userspace::entry;
use userspace::syscall;
use userspace::time::{sleep_until, Clock, Duration, Instant, SystemClock};

/// No upper-layer service runs beside the responder, so Get Message Type
/// Support reports an empty list.
static SUPPORTED_MSG_TYPES: [MsgTypeVersions<'static>; 0] = [];

/// The `OWN_EID` of the MCTP server this image shares with `tests/mctp/server`.
const CONFIGURED_EID: u8 = 8;

/// How long one receive waits before it counts as an idle tick.
const RECV_TIMEOUT_MS: u32 = 1000;

/// Idle ticks allowed before the run fails.
///
/// The runner boots the peer first and uploads this image about a minute
/// later, so the requester starts early. This image starts counting at its own
/// boot, so the limit only has to cover the requester's whole exchange.
const IDLE_LIMIT_TICKS: u32 = 120;

/// Instance-ID byte of the requester's closing request: request bit set,
/// instance ID 0x1f. The requester sends it last, so answering it ends the run.
const CLOSING_REQUEST_BYTE0: u8 = 0x9f;

/// Time to let the closing reply leave before the run ends. The reply goes
/// through the MCTP and I2C servers, and `debug_shutdown` stops all of them.
const FLUSH_MS: u64 = 500;

fn sleep_ms(ms: u64) {
    let deadline = SystemClock::now()
        .checked_add_duration(Duration::from_millis(ms))
        .unwrap_or(Instant::MAX);
    let _ = sleep_until(deadline);
}

fn pass() -> ! {
    let _ = syscall::debug_shutdown(Ok(()));
    loop {}
}

fn fail() -> ! {
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}

#[entry]
fn entry() {
    let stack = Stack::new(IpcMctpClient::new(handle::MCTP));
    let config = ControlConfig::simple_endpoint(&SUPPORTED_MSG_TYPES);
    let responder = match ControlResponder::try_new_with_static_eid(&stack, config, CONFIGURED_EID)
    {
        Ok(responder) => responder,
        Err(e) => {
            pw_log::error!(
                "control static EID refused: code=0x{:08x}",
                u32::from(e) as u32
            );
            fail();
        }
    };

    let mut listener = match stack.listener(MCTP_MSG_TYPE_CONTROL, RECV_TIMEOUT_MS) {
        Ok(listener) => listener,
        Err(e) => {
            pw_log::error!("control listener failed: code={}", e.code as u32);
            fail();
        }
    };

    pw_log::info!(
        "MCTP control responder ready at EID {}",
        CONFIGURED_EID as u32
    );

    let mut request_buf = [0u8; config::MAX_PAYLOAD];
    let mut response_buf = [0u8; MAX_RESPONSE_LEN];
    let mut idle_ticks: u32 = 0;
    let mut handled: u32 = 0;

    loop {
        let (_meta, request, mut reply) = match listener.recv(&mut request_buf) {
            Ok(received) => received,
            Err(e) => {
                if e.is_timeout() {
                    idle_ticks += 1;
                    if idle_ticks % 10 == 0 {
                        pw_log::info!("responder idle {}", idle_ticks as u32);
                    }
                    if idle_ticks >= IDLE_LIMIT_TICKS {
                        pw_log::error!("no control request in time; handled {}", handled as u32);
                        fail();
                    }
                } else {
                    pw_log::error!("control recv failed: code={}", e.code as u32);
                    sleep_ms(100);
                }
                continue;
            }
        };
        idle_ticks = 0;

        let closing = request.first() == Some(&CLOSING_REQUEST_BYTE0);

        let len = match responder.handle(&stack, request, &mut response_buf) {
            Ok(Some(len)) => len,
            Ok(None) => continue,
            Err(e) => {
                pw_log::error!("control request failed: code=0x{:08x}", u32::from(e) as u32);
                continue;
            }
        };

        if let Err(e) = reply.send(&response_buf[..len]) {
            pw_log::error!("control reply failed: code={}", e.code as u32);
            continue;
        }
        handled += 1;
        pw_log::info!("control request {} answered", handled as u32);

        if closing {
            sleep_ms(FLUSH_MS);
            pw_log::info!("closing request answered; handled {}", handled as u32);
            pass();
        }
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
