// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Device B of the MCTP control pair over I3C: the I3C controller and bus owner.
//!
//! Brings up I3C bus 2 as the controller, as `tests/peripherals/i3c/i3c_irq`
//! does, waits for device A's Hot-Join, gives it dynamic address 8, and then
//! plays the part a BMC would. It sends MCTP control requests to the responder
//! on A as DSP0233 frames, a private write holding one MCTP packet and its PEC,
//! and collects each reply the way the standard says: A raises an IBI when it
//! has staged one, and this side reads it with a private read.
//!
//! There is no MCTP server here. The request packets are built by hand, one
//! DSP0236 header and the control message each, and each reply is checked field
//! by field: the header, then every byte of the control message. The cases and
//! their expected replies are those of `tests/mctp/control_pair`, so both
//! transports are held to the same answers.
//!
//! Boot order matches the paired runner: this image is uploaded first and A,
//! which takes longer to upload, boots later and raises the Hot-Join, which this
//! side answers.

#![no_std]
#![no_main]

use ast10x0_board::{Ast10x0Board, Ast10x0BoardDescriptor};
use ast10x0_peripherals::i3c::{
    i3c_ibi_workq_consumer, Ast1060I3c, I3cConfig, I3cController, IbiConsumer, IbiWork, Ready,
};
use ast10x0_peripherals::scu::pinctrl;
use codegen as _;
use console_backend::console_backend_write_all;
use cortex_m::peripheral::NVIC;
use entry as _;
use kernel::Kernel;
use openprot_mctp_transport_i3c::transfer_pec;
use target_common::{declare_target, TargetInterface};

pub struct Target {}

/// One driver type serves every bus; the instance is selected at runtime.
type I3cHw = Ast1060I3c<fn(u32)>;
type I3c2Controller<'c> = I3cController<'c, I3cHw, Ready>;

/// Bus index under test (PAC `I3c2`, HV pads).
const I3C_BUS: u8 = 2;

/// PID of the target, which A presents. It comes from the driver's target
/// configuration, which A shares with the `i3c_irq` target image.
const TARGET_PID: u64 = 0x07ec_a003_2000;

/// The dynamic address this side gives A.
const TARGET_DA: u8 = 8;

/// EIDs: the responder on A, and this side.
const RESPONDER_EID: u8 = 8;
const REQUESTER_EID: u8 = 9;

/// Idle spins to wait for A's Hot-Join. A boots well after this image, so this
/// is long: about as many spins as a `u32` counter allows below overflow.
const HOT_JOIN_WAIT_SPINS: u32 = 0x8000_0000;

/// Idle spins to wait for a reply to one request before sending it again, about
/// three seconds (the loop runs about 1.3 million spins a second). A reply takes
/// milliseconds once the responder is up. The first request can arrive before
/// A's control app has registered its listener, and an MCTP endpoint drops a
/// message nobody listens for, so the retry is how that request is answered.
const REPLY_WAIT_SPINS: u32 = 0x0040_0000;

/// Times one request is sent before the run gives up on it.
const MAX_ATTEMPTS: u32 = 6;

/// DSP0236 message type of the control protocol.
const MCTP_MSG_TYPE_CONTROL: u8 = 0x00;

/// DSP0236 packet header (4 bytes) and the message type byte that follows it.
const HEADER_LEN: usize = 4;
const PREFIX_LEN: usize = HEADER_LEN + 1;

/// Header version 1; SOM and EOM set, packet sequence 0, tag owner set.
const FLAGS_REQUEST: u8 = 0xc8;
/// SOM and EOM set and the tag owner bit clear, which marks a response.
const FLAGS_RESPONSE: u8 = 0xc0;
/// Mask of SOM, EOM, tag owner and the tag. The packet sequence bits are left
/// out: a one-packet message may start at any sequence number, and the stack
/// starts at 1.
const FLAGS_MASK: u8 = 0xcf;

/// One request and the control reply it must draw. Request byte 0 carries the
/// instance ID, which the reply repeats.
struct Case {
    request: &'static [u8],
    expected: &'static [u8],
}

/// Table 18's reply for the base and control protocols' own versions.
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

static CASES: [Case; 8] = [
    // Get Endpoint ID: EID 8, a simple endpoint with EID type 10b (static EID
    // that matches), then medium-specific information 0.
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
    // The image carries no upper-layer service, so the type list is empty.
    Case {
        request: &[0x83, 0x05],
        expected: &[0x03, 0x05, 0x00, 0x00],
    },
    // SPDM is not listed: 0x80, "message type number not supported".
    Case {
        request: &[0x84, 0x04, 0x05],
        expected: &[0x04, 0x04, 0x80],
    },
    // Get Endpoint UUID is not implemented: ERROR_UNSUPPORTED_CMD.
    Case {
        request: &[0x85, 0x03],
        expected: &[0x05, 0x03, 0x05],
    },
    // Set Endpoint ID with the null EID is illegal: ERROR_INVALID_DATA.
    Case {
        request: &[0x86, 0x01, 0x00, 0x00],
        expected: &[0x06, 0x01, 0x02],
    },
    // The closing request, instance ID 0x1f, which A ends its run on. It also
    // shows that the endpoint still reports EID 8.
    Case {
        request: &[0x9f, 0x02],
        expected: &[0x1f, 0x02, 0x00, 0x08, 0x02, 0x00],
    },
];

/// Calibrated busy-wait used as the driver's yield/delay hook.
fn yield_delay(ns: u32) {
    for _ in 0..(ns / 100) {
        core::hint::spin_loop();
    }
}

/// Build the controller configuration in its own frame so the builder
/// temporaries are freed on return: the kernel bootstrap stack is small.
#[inline(never)]
fn build_config() -> Result<I3cConfig, &'static str> {
    let mut config = I3cConfig::new()
        .core_clk_hz(200_000_000)
        .secondary(false)
        .i2c_scl_hz(1_000_000)
        .i3c_scl_hz(12_500_000)
        .i3c_pp_scl_hi_period_ns(250)
        .i3c_pp_scl_lo_period_ns(250)
        .i3c_od_scl_hi_period_ns(0)
        .i3c_od_scl_lo_period_ns(0)
        .sda_tx_hold_ns(20);
    config.init_runtime_fields();
    config
        .validate_clock()
        .map_err(|_| "invalid clock configuration")?;
    Ok(config)
}

/// Frame one request: the MCTP packet (header, message type, control message)
/// followed by the PEC of a controller write to `TARGET_DA`. Returns the length.
fn build_request(case: &Case, tag: u8, out: &mut [u8]) -> Option<usize> {
    let packet_len = PREFIX_LEN + case.request.len();
    let header = [
        0x01,
        RESPONDER_EID,
        REQUESTER_EID,
        FLAGS_REQUEST | (tag & 0x07),
        MCTP_MSG_TYPE_CONTROL,
    ];
    out.get_mut(..HEADER_LEN + 1)?.copy_from_slice(&header);
    out.get_mut(PREFIX_LEN..packet_len)?
        .copy_from_slice(case.request);
    let pec = transfer_pec(TARGET_DA << 1, out.get(..packet_len)?);
    *out.get_mut(packet_len)? = pec;
    Some(packet_len + 1)
}

/// Why a reply was refused, as a code for the log.
#[derive(Clone, Copy)]
enum Refused {
    TooShort = 1,
    BadPec = 2,
    Header = 3,
    Payload = 4,
}

/// Check one reply frame, a packet and its PEC, against `case`.
fn check_reply(frame: &[u8], case: &Case, tag: u8) -> Result<(), Refused> {
    let Some((&pec, packet)) = frame.split_last() else {
        return Err(Refused::TooShort);
    };
    if packet.len() < PREFIX_LEN {
        return Err(Refused::TooShort);
    }
    // The PEC of a controller read of A covers the address byte with R/W# set.
    if transfer_pec((TARGET_DA << 1) | 1, packet) != pec {
        return Err(Refused::BadPec);
    }
    let want_flags = FLAGS_RESPONSE | (tag & 0x07);
    let header_ok = packet.first() == Some(&0x01)
        && packet.get(1) == Some(&REQUESTER_EID)
        && packet.get(2) == Some(&RESPONDER_EID)
        && packet.get(3).map(|f| f & FLAGS_MASK) == Some(want_flags)
        && packet.get(HEADER_LEN) == Some(&MCTP_MSG_TYPE_CONTROL);
    if !header_ok {
        return Err(Refused::Header);
    }
    if packet.get(PREFIX_LEN..) != Some(case.expected) {
        return Err(Refused::Payload);
    }
    Ok(())
}

/// Wait for an SIR from the target, acknowledge it, and read the reply frame
/// into `rx`. Returns the frame length, or `None` if nothing came in time.
fn collect_reply(
    ctrl: &mut I3c2Controller<'_>,
    ibi: &mut IbiConsumer,
    rx: &mut [u8],
) -> Result<Option<usize>, &'static str> {
    let mut spins = 0u32;
    loop {
        let Some(work) = ibi.dequeue() else {
            core::hint::spin_loop();
            spins = spins.wrapping_add(1);
            if spins >= REPLY_WAIT_SPINS {
                return Ok(None);
            }
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::Sirq { addr, .. } => {
                ctrl.acknowledge_ibi(addr)
                    .map_err(|_| "acknowledge_ibi failed")?;
                let len = ctrl
                    .priv_read(TARGET_PID, rx)
                    .map_err(|_| "private read failed")?;
                return Ok(Some((len as usize).min(rx.len())));
            }
            // A Hot-Join repeated by the target, or its address notice: not a
            // reply.
            IbiWork::HotJoin | IbiWork::TargetDaAssignment => {}
            IbiWork::TargetMasterWrite { .. } => {}
        }
    }
}

fn run_controller() -> Result<(), &'static str> {
    pw_log::info!("####### I3C control pair: controller #######");

    let board = Ast10x0Board::new(Ast10x0BoardDescriptor {
        pinctrl_groups: &[pinctrl::PINCTRL_HVI3C2],
        i2c_buses: &[],
    });
    // SAFETY: single call at boot with exclusive access to the board.
    unsafe { board.init() }.map_err(|_| "board init failed")?;

    let mut config = build_config()?;
    // SAFETY: the test owns I3C bus 2 and uses the matching PAC blocks.
    let hw = unsafe { I3cHw::new(I3C_BUS, yield_delay) }.ok_or("invalid I3C bus index")?;
    let mut ctrl = I3cController::new(hw, &mut config)
        .start()
        .map_err(|_| "controller start failed")?;
    let bus = ctrl.bus_num() as usize;
    let mut ibi = i3c_ibi_workq_consumer(bus).ok_or("IBI consumer unavailable")?;

    // The kernel vector (system.json5 IRQ 104 -> `i3c2_irq`) is in place and the
    // handler is registered; unmask the line the bus uses.
    // SAFETY: handler registered and hardware initialized (Ready state).
    unsafe { NVIC::unmask(ast1060_pac::Interrupt::i3c2) };

    ctrl.attach_i3c_dev(TARGET_PID, TARGET_DA, 0)
        .map_err(|_| "attach_i3c_dev failed")?;
    pw_log::info!("controller ready; waiting for the responder's Hot-Join");

    // Wait for A.
    let mut spins = 0u32;
    loop {
        let Some(work) = ibi.dequeue() else {
            core::hint::spin_loop();
            spins = spins.wrapping_add(1);
            if spins >= HOT_JOIN_WAIT_SPINS {
                return Err("no Hot-Join from the responder");
            }
            continue;
        };
        match work {
            IbiWork::Overflow => return Err("IBI queue overflow"),
            IbiWork::HotJoin => {
                ctrl.handle_hot_join()
                    .map_err(|_| "handle_hot_join failed")?;
                ctrl.assign_dynamic_address(TARGET_DA)
                    .map_err(|_| "assign_dynamic_address failed")?;
                pw_log::info!("responder joined; address {} assigned", TARGET_DA as u32);
                break;
            }
            _ => {}
        }
    }

    // A starts serving a moment after it is addressed: it lets the bus settle
    // for a second first. Requests sent earlier wait in its queue, and the
    // retry below covers one that does not.
    let mut frame = [0u8; 64];
    let mut rx = [0u8; 128];

    for (n, case) in CASES.iter().enumerate() {
        let tag = (n as u8 % 7) + 1;
        let mut done = false;
        for attempt in 0..MAX_ATTEMPTS {
            let len = build_request(case, tag, &mut frame).ok_or("request too large")?;
            ctrl.priv_write(
                TARGET_PID,
                frame.get_mut(..len).ok_or("request frame length")?,
            )
            .map_err(|_| "private write failed")?;

            let Some(got) = collect_reply(&mut ctrl, &mut ibi, &mut rx)? else {
                pw_log::info!("case {}: no reply to attempt {}", n as u32, attempt as u32);
                continue;
            };
            match check_reply(rx.get(..got).unwrap_or(&[]), case, tag) {
                Ok(()) => {
                    pw_log::info!("case {}: ok", n as u32);
                    done = true;
                    break;
                }
                Err(why) => {
                    pw_log::error!(
                        "case {}: reply refused, reason {}, {} bytes",
                        n as u32,
                        why as u32,
                        got as u32
                    );
                    for (i, b) in rx.iter().take(got.min(24)).enumerate() {
                        pw_log::error!("  [{}] = 0x{:02x}", i as u32, *b as u32);
                    }
                    return Err("reply did not match");
                }
            }
        }
        if !done {
            return Err("no reply after retries");
        }
    }

    pw_log::info!("all {} control cases passed over I3C", CASES.len() as u32);
    Ok(())
}

pub fn i3c2_irq<K: Kernel>(_k: K) {
    ast10x0_peripherals::i3c::dispatch_i3c_irq(2);
}

codegen::declare_kernel_interrupt_handlers!();

impl TargetInterface for Target {
    const NAME: &'static str = "AST10x0 MCTP Control Pair I3C (controller)";

    fn main() -> ! {
        let sentinel: &[u8] = match run_controller() {
            Ok(()) => b"TEST_RESULT:PASS\n",
            Err(error) => {
                pw_log::error!("I3C control pair controller failed: {}", error as &str);
                b"TEST_RESULT:FAIL\n"
            }
        };
        if console_backend_write_all(sentinel).is_err() {
            pw_log::error!("failed to write the result sentinel");
        }
        #[expect(clippy::empty_loop)]
        loop {}
    }
}

declare_target!(Target);
