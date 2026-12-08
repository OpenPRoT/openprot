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
//! Each expected reply is written out as literal bytes rather than built by the
//! crate under test, with clause and table numbers from DSP0236 1.3.1. Byte 0
//! of a request is the request bit, the datagram bit, a reserved bit, then a
//! 5-bit instance ID that the reply repeats with the request bit cleared, so
//! each case uses its own number as the instance ID.

#![no_main]
#![no_std]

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

/// DSP0236 Table 18 reply for the base and control protocols' own versions:
/// header, Success, an entry count of 4, then the versions. Clause 12.6.3 fixes
/// the control protocol's own entries, which for 1.3.1 match these.
const fn version_reply(instance: u8) -> [u8; 20] {
    [
        instance, 0x04, 0x00, 0x04, //
        0xf1, 0xf0, 0xff, 0x00, //
        0xf1, 0xf1, 0xff, 0x00, //
        0xf1, 0xf2, 0xff, 0x00, //
        0xf1, 0xf3, 0xf1, 0x00,
    ]
}

static BASE_VERSIONS_REPLY: [u8; 20] = version_reply(0x01);
static CONTROL_VERSIONS_REPLY: [u8; 20] = version_reply(0x02);

/// One request and the reply it must draw.
struct Case {
    request: &'static [u8],
    expected: &'static [u8],
}

static CASES: [Case; 8] = [
    // Get Endpoint ID. The responder is static at EID 8 and holds it, so
    // Table 15 reports EID 8, a simple endpoint with EID type 10b (static EID
    // supported, current value matches), then medium-specific information 0.
    Case {
        request: &[0x80, 0x02],
        expected: &[0x00, 0x02, 0x00, 0x08, 0x02, 0x00],
    },
    // Message type 0xff asks for the MCTP base specification version.
    Case {
        request: &[0x81, 0x04, 0xff],
        expected: &BASE_VERSIONS_REPLY,
    },
    // Message type 0x00 asks for the control protocol's own version.
    Case {
        request: &[0x82, 0x04, 0x00],
        expected: &CONTROL_VERSIONS_REPLY,
    },
    // Table 19 counts the types in addition to control itself. The image
    // carries no upper-layer service, so the list is empty.
    Case {
        request: &[0x83, 0x05],
        expected: &[0x03, 0x05, 0x00, 0x00],
    },
    // SPDM is not listed, so Table 18 answers 0x80, "message type number not
    // supported".
    Case {
        request: &[0x84, 0x04, 0x05],
        expected: &[0x04, 0x04, 0x80],
    },
    // Get Endpoint UUID is not implemented, so it answers
    // ERROR_UNSUPPORTED_CMD under its own command code rather than silence.
    Case {
        request: &[0x85, 0x03],
        expected: &[0x05, 0x03, 0x05],
    },
    // Set Endpoint ID assigning the null EID, which Table 14 marks illegal:
    // ERROR_INVALID_DATA. The EID stays put, so nothing later changes.
    Case {
        request: &[0x86, 0x01, 0x00, 0x00],
        expected: &[0x06, 0x01, 0x02],
    },
    // The closing request, instance ID 0x1f, which device A recognizes as the
    // last one and ends its run on. It repeats case 0 and so also shows that
    // the endpoint still reports EID 8 after the illegal assignment.
    Case {
        request: &[0x9f, 0x02],
        expected: &[0x1f, 0x02, 0x00, 0x08, 0x02, 0x00],
    },
];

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
