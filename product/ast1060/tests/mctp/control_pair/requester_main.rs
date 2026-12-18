// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! MCTP control requester app for device B of the control pair.
//!
//! Plays the bus owner a BMC would be: it sends MCTP control requests (message
//! type `0x00`) to the responder on device A at EID 8 and checks every byte of
//! each reply, then reports `PASS` or `FAIL` through `debug_shutdown`.
//!
//! The runner uploads this image first, so it starts well before device A has
//! booted: a request sent before then fails at the I2C layer with a NACK. It
//! waits `STARTUP_DELAY_MS`, then retries each case until it draws a reply or
//! runs out of attempts, since a reply can also be lost as A comes up. Every
//! case is idempotent, which is why a retry is safe.
//!
//! The requests and expected replies are in the `control_cases` crate, which the
//! I3C variant of this test shares.

#![no_main]
#![no_std]

use control_cases::CASES;
use openprot_mctp_api::{MctpReqChannel, Stack};
use openprot_mctp_client_ipc::IpcMctpClient;
use openprot_mctp_control::MCTP_MSG_TYPE_CONTROL;
use pw_status::Error;
use userspace::entry;
use userspace::syscall;
use userspace::time::{sleep_until, Clock, Duration, Instant, SystemClock};

/// The responder's static EID, the `OWN_EID` of the MCTP server on device A.
const RESPONDER_EID: u8 = 8;

/// How long one receive waits for a reply.
const RECV_TIMEOUT_MS: u32 = 1000;

/// How long to wait before the first request, to spare the bus a long run of
/// NACKed writes while device A is still absent.
const STARTUP_DELAY_MS: u64 = 45_000;

/// Pause after a send fails, so a busy bus is not hammered. The userspace
/// clock moves in steps of about 20 ms, so this is no finer than that.
const RETRY_DELAY_MS: u64 = 1000;

/// Attempts per case once the startup delay has passed.
///
/// The runner uploads this image first and device A's after it, and on the
/// fixture A answers about 110 s after this image starts. The delay and the
/// attempts together give B a window of about 150 s for the first case. A
/// shorter window (240 attempts of 250 ms, 60 s) gave up before A booted, so
/// B's FAIL sentinel went out before the runner had begun reading.
const MAX_ATTEMPTS: u32 = 105;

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

/// Log a byte string, the expected reply or the one received.
fn log_bytes(expected: bool, bytes: &[u8]) {
    if expected {
        pw_log::error!("expected len={}", bytes.len() as u32);
    } else {
        pw_log::error!("got len={}", bytes.len() as u32);
    }
    for (i, b) in bytes.iter().enumerate() {
        pw_log::error!("  [{}] = 0x{:02x}", i as u32, *b as u32);
    }
}

#[entry]
fn entry() {
    let stack = Stack::new(IpcMctpClient::new(app_mctp_control_requester::handle::MCTP));
    let mut reply_buf = [0u8; 128];

    sleep_ms(STARTUP_DELAY_MS);

    pw_log::info!(
        "control requester starting, {} cases to EID {}",
        CASES.len() as u32,
        RESPONDER_EID as u32
    );

    for (n, case) in CASES.iter().enumerate() {
        let mut got: Option<usize> = None;
        let mut sent_ok: u32 = 0;
        let mut timeouts: u32 = 0;

        for attempt in 0..MAX_ATTEMPTS {
            let mut channel = match stack.req(RESPONDER_EID, RECV_TIMEOUT_MS) {
                Ok(channel) => channel,
                Err(e) => {
                    pw_log::error!("req channel failed: code={}", e.code as u32);
                    sleep_ms(RETRY_DELAY_MS);
                    continue;
                }
            };

            if let Err(e) = channel.send(MCTP_MSG_TYPE_CONTROL, case.request) {
                // Device A is not on the bus yet, or the bus is busy.
                if attempt % 20 == 0 {
                    pw_log::info!(
                        "case {} send attempt {} failed: code={}",
                        n as u32,
                        attempt as u32,
                        e.code as u32
                    );
                }
                sleep_ms(RETRY_DELAY_MS);
                continue;
            }

            if sent_ok < 5 || sent_ok % 20 == 0 {
                pw_log::info!("case {} sent ok, attempt {}", n as u32, attempt as u32);
            }
            sent_ok += 1;

            match channel.recv(&mut reply_buf) {
                Ok((_meta, payload)) => {
                    got = Some(payload.len());
                    break;
                }
                Err(e) => {
                    if !e.is_timeout() {
                        pw_log::error!("case {} recv failed: code={}", n as u32, e.code as u32);
                        sleep_ms(RETRY_DELAY_MS);
                    } else if timeouts < 5 || timeouts % 20 == 0 {
                        pw_log::info!("case {} reply timed out ({})", n as u32, timeouts as u32);
                    }
                    timeouts += 1;
                    // A timeout already waited RECV_TIMEOUT_MS, so retry now.
                }
            }
        }

        let Some(len) = got else {
            pw_log::error!("case {}: no reply", n as u32);
            fail();
        };

        if reply_buf[..len] != *case.expected {
            pw_log::error!("case {}: reply differs", n as u32);
            log_bytes(true, case.expected);
            log_bytes(false, &reply_buf[..len]);
            fail();
        }
        pw_log::info!("case {}: ok", n as u32);
    }

    pw_log::info!("all {} control cases passed", CASES.len() as u32);
    pass();
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
