// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Boots the runtime image and checks that it has read the handoff table of
//! the MCU ROM, read the reset reason, recorded its milestone in the MCI and
//! left the watchdog that the ROM starts running.
//!
//! The test then makes Caliptra's request for an MCU reset pending through
//! the MCI's trigger register and checks that the image resets the MCU: the
//! ROM runs again.
//!
//! A second test makes an error event of the MCI pending in the same way and
//! checks that the image reports a fatal firmware error, stops the watchdog
//! and stops.
//!
//! The ROM's timer 1 period is 800 million clock cycles. The watchdog tests
//! write a shorter period to the MCI, which the hardware model can do
//! because it has the AXI user of the MCU. With a period of two restart
//! intervals the watchdog does not time out. With a period shorter than the
//! interval it raises the NMI, and on the VCK190 the test checks that the
//! image does not run again. The emulator does not take the NMI vector from
//! the MCI, so the NMI does not reach the ROM there.
//!
//! In the last two tests the test program is the I3C controller. It sends the
//! MCTP control requests Get Endpoint ID, Get Message Type Support and Get
//! MCTP Version Support for SPDM to the image and checks the responses of the
//! MCTP control service, and it sends the SPDM request `GET_VERSION` and
//! checks the response of the SPDM responder.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use caliptra_mcu_hw_model::{DefaultHwModel, McuHwModel, McuManager};
use caliptra_mcu_testing_common::i3c_socket::BufferedStream;
use mctp_i3c_ids::{HOST_EID, OWN_EID};
use run_until::run_until;
use test_boot_files::BootFiles;

/// Logged by `target.rs` when the kernel has started and the image has set up
/// the hardware.
const KERNEL_STARTED: &str = "kernel started";

/// Start of the line that `target.rs` logs when it has read a valid handoff
/// table.
const HANDOFF_READ: &str = "ROM handoff table 1.";

/// The line that `target.rs` logs for the reset reason. The ROM starts the
/// first image after a power-on with this reason.
const RESET_REASON: &str = "MCU reset reason: firmware boot";

/// `FIRMWARE_OS_INITIALIZED` in the milestone half of the MCI's firmware flow
/// status.
const OS_INITIALIZED: u32 = 1 << 24;

/// Start of every line that the ROM logs.
const ROM_LOG: &str = "[mcu-rom]";

/// `FATAL_HARDWARE_ERROR` in `target.rs`.
const FATAL_HARDWARE_ERROR: u32 = 0xf000_0001;

/// The internal error event of the MCI in `error0_internal_intr_r`.
const INTERNAL_ERROR: u32 = 1 << 1;

/// How long a test lets a stopped image run.
const STOPPED_TIME: Duration = Duration::from_secs(2);

/// Start of a line that the kernel logs when it starts.
const KERNEL_WELCOME: &str = "Welcome to";

/// Start of the line that the MCTP control service logs when it listens for
/// requests.
const MCTP_CONTROL_READY: &str = "mctp control: responder ready";

/// The line that the SPDM responder logs when it waits for requests.
const SPDM_READY: &str = "spdm responder: waiting for request";

/// Start of the line that the partition server logs when it serves its
/// channels.
const PARTITION_SERVER_READY: &str = "Partition server: serving";

/// Start of the line that the partition server logs when it stops.
const PARTITION_SERVER_STOPPED: &str = "Partition server stopped";

/// The MCTP message tag of the request in the MCTP tests.
const MCTP_TAG: u8 = 5;

/// MCTP message type of SPDM (DSP0275).
const MCTP_MSG_TYPE_SPDM: u8 = 0x05;

/// SPDM version 1.0, which `GET_VERSION` and `VERSION` use.
const SPDM_10: u8 = 0x10;

/// SPDM version 1.2, which the responder supports.
const SPDM_12: u8 = 0x12;

/// The request code of `GET_VERSION` and the response code of `VERSION`.
const GET_VERSION: u8 = 0x84;
const VERSION: u8 = 0x04;

/// The instance ID of the MCTP control requests in the MCTP test.
const MCTP_INSTANCE_ID: u8 = 0x15;

/// Whether the test runs on the VCK190.
fn on_fpga() -> bool {
    std::env::var("CALIPTRA_INTERFACE").as_deref() == Ok("fpga")
}

/// Clock cycles in a second of the image's time: `SYSTEM_CLOCK_HZ` in
/// `product/caliptra_mcu/chip/config.rs`. The watchdog and `mtime` count these cycles.
fn clock_hz() -> u64 {
    if on_fpga() {
        20_000_000
    } else {
        1_000_000
    }
}

/// The MCI's `mtime` counter.
fn mtime<M: McuHwModel>(hw: &mut M) -> u64 {
    hw.mcu_manager().with_mci(|mci| {
        let high = mci.mcu_rv_mtime_h().read();
        let low = mci.mcu_rv_mtime_l().read();
        (u64::from(high) << 32) | u64::from(low)
    })
}

/// Sets the period of watchdog timer 1 in clock cycles.
fn set_timer1_period<M: McuHwModel>(hw: &mut M, period: u64) {
    hw.mcu_manager().with_mci(|mci| {
        let reg = mci.wdt_timer1_timeout_period();
        reg.at(0).write(|_| period as u32);
        reg.at(1).write(|_| (period >> 32) as u32);
    });
}

/// The state of the watchdog and what the MCI recorded about it.
struct Watchdog {
    enabled: bool,
    timer1_period: u64,
    timer1_expired: bool,
    timer2_expired: bool,
    nmi: bool,
}

fn watchdog<M: McuHwModel>(hw: &mut M) -> Watchdog {
    hw.mcu_manager().with_mci(|mci| {
        let period = mci.wdt_timer1_timeout_period();
        let status = mci.wdt_status().read();
        Watchdog {
            enabled: mci.wdt_timer1_en().read().timer1_en(),
            timer1_period: (u64::from(period.at(1).read()) << 32) | u64::from(period.at(0).read()),
            timer1_expired: status.t1_timeout(),
            timer2_expired: status.t2_timeout(),
            nmi: mci.hw_error_fatal().read().nmi_pin(),
        }
    })
}

#[test]
fn sets_up_the_hardware_and_answers_a_reset_request() {
    let files = BootFiles::from_env();
    let mut hw =
        caliptra_mcu_hw_model::new(files.init_params()).expect("hardware model failed to boot");

    let log = run_until(&mut hw, |_, log| log.contains(KERNEL_STARTED));
    assert!(log.contains(KERNEL_STARTED), "the kernel did not start");
    assert!(
        log.contains(HANDOFF_READ),
        "the image did not read the ROM's handoff table"
    );
    assert!(
        log.contains(RESET_REASON),
        "the image did not log a firmware boot as the reset reason"
    );
    assert_ne!(
        hw.mci_flow_status() & OS_INITIALIZED,
        0,
        "the image did not record that the kernel started"
    );

    let wdt = watchdog(&mut hw);
    // The period is all ones after a reset, and the image does not change it.
    // Any other value is the period that the ROM set when it started the
    // watchdog.
    assert_ne!(
        wdt.timer1_period,
        u64::MAX,
        "the ROM did not start the watchdog"
    );
    assert!(wdt.enabled, "the image stopped the watchdog");
    assert!(!wdt.timer1_expired, "watchdog timer 1 timed out");
    assert!(!wdt.timer2_expired, "watchdog timer 2 timed out");
    assert!(!wdt.nmi, "the watchdog raised an NMI");
    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");

    hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .notif0_intr_trig_r()
            .write(|w| w.notif_cptra_mcu_reset_req_trig(true));
    });
    let log = run_until(&mut hw, |_, log| log.contains(ROM_LOG));
    assert!(
        log.contains(ROM_LOG),
        "the image did not reset the MCU at Caliptra's request"
    );
    let pending = hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .notif0_internal_intr_r()
            .read()
            .notif_cptra_mcu_reset_req_sts()
    });
    assert!(!pending, "the image did not acknowledge Caliptra's request");
}

#[test]
fn reports_a_fatal_hardware_error_and_stops() {
    let files = BootFiles::from_env();
    let mut hw =
        caliptra_mcu_hw_model::new(files.init_params()).expect("hardware model failed to boot");

    let log = run_until(&mut hw, |_, log| log.contains(KERNEL_STARTED));
    assert!(log.contains(KERNEL_STARTED), "the kernel did not start");
    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");

    hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .error0_intr_trig_r()
            .write(|w| w.error_internal_trig(true));
    });
    run_until(&mut hw, |m, _| m.mci_fw_fatal_error().is_some());
    assert_eq!(
        hw.mci_fw_fatal_error(),
        Some(FATAL_HARDWARE_ERROR),
        "the image did not report the fatal hardware error"
    );
    let (errors, aggregated) = hw.mcu_manager().with_mci(|mci| {
        let info = mci.fw_extended_error_info();
        (info.at(0).read(), info.at(1).read())
    });
    assert_eq!(errors, INTERNAL_ERROR, "the image reported other errors");
    assert_eq!(aggregated, 0, "the image reported aggregated errors");

    // A stopped image does not answer Caliptra's request for an MCU reset.
    hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .notif0_intr_trig_r()
            .write(|w| w.notif_cptra_mcu_reset_req_trig(true));
    });
    let start = Instant::now();
    let log = run_until(&mut hw, |_, _| start.elapsed() > STOPPED_TIME);
    assert!(!log.contains(ROM_LOG), "the image reset the MCU");
    let pending = hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .notif0_internal_intr_r()
            .read()
            .notif_cptra_mcu_reset_req_sts()
    });
    assert!(pending, "the image handled an event after it stopped");
    assert!(
        !watchdog(&mut hw).enabled,
        "the image left the watchdog running when it stopped"
    );
}

#[test]
fn restarts_the_watchdog() {
    let files = BootFiles::from_env();
    let mut hw =
        caliptra_mcu_hw_model::new(files.init_params()).expect("hardware model failed to boot");

    let log = run_until(&mut hw, |_, log| log.contains(KERNEL_STARTED));
    assert!(log.contains(KERNEL_STARTED), "the kernel did not start");

    // Two restart intervals of the image.
    let period = 2 * clock_hz();
    set_timer1_period(&mut hw, period);
    let start = mtime(&mut hw);
    let mut steps = 0u32;
    let log = run_until(&mut hw, |m, _| {
        steps = steps.wrapping_add(1);
        steps.is_multiple_of(1000) && mtime(m).wrapping_sub(start) > 2 * period
    });
    assert!(
        mtime(&mut hw).wrapping_sub(start) > 2 * period,
        "two periods of the watchdog did not pass"
    );

    let wdt = watchdog(&mut hw);
    assert!(wdt.enabled, "the image stopped the watchdog");
    assert!(!wdt.timer1_expired, "watchdog timer 1 timed out");
    assert!(!wdt.timer2_expired, "watchdog timer 2 timed out");
    assert!(!wdt.nmi, "the watchdog raised an NMI");
    assert!(!log.contains(ROM_LOG), "the ROM ran again");
    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");
}

#[test]
fn stops_after_the_watchdog_nmi() {
    if !on_fpga() {
        return;
    }
    let files = BootFiles::from_env();
    let mut hw =
        caliptra_mcu_hw_model::new(files.init_params()).expect("hardware model failed to boot");

    let log = run_until(&mut hw, |_, log| log.contains(KERNEL_STARTED));
    assert!(log.contains(KERNEL_STARTED), "the kernel did not start");

    // A hundredth of the image's restart interval. Timer 1 reaches it after
    // the image next restarts the watchdog.
    set_timer1_period(&mut hw, clock_hz() / 100);
    let log = run_until(&mut hw, |_, log| log.contains(ROM_LOG));
    assert!(
        log.contains(ROM_LOG),
        "the NMI did not start the ROM: {log}"
    );
    let wdt = watchdog(&mut hw);
    assert!(wdt.timer2_expired, "watchdog timer 2 did not time out");
    assert!(wdt.nmi, "the MCI did not record the NMI");

    let start = Instant::now();
    let log = run_until(&mut hw, |_, _| start.elapsed() > STOPPED_TIME);
    assert!(
        !log.contains(KERNEL_WELCOME),
        "the kernel started again after the NMI"
    );
}

/// Boots the image with the test program as the I3C controller, and returns
/// the model, the controller's stream and the image's I3C address.
fn boot_with_i3c_controller() -> (DefaultHwModel, BufferedStream, u8) {
    // A free port for the I3C socket of the model.
    let i3c_port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let files = BootFiles::from_env();
    let mut params = files.init_params();
    params.i3c_port = Some(i3c_port);
    let mut hw = caliptra_mcu_hw_model::new(params).expect("hardware model failed to boot");
    hw.start_i3c_controller();
    let target_addr = hw.i3c_address().unwrap();
    let addr = SocketAddr::from(([127, 0, 0, 1], hw.i3c_port().unwrap()));
    let stream = TcpStream::connect(addr).expect("failed to connect to the I3C socket");
    (hw, BufferedStream::new(stream), target_addr)
}

/// Writes one MCTP packet to the image and returns the packet that the
/// image sends back.
fn exchange_packet<M: McuHwModel>(
    hw: &mut M,
    stream: &mut BufferedStream,
    target_addr: u8,
    request: Vec<u8>,
) -> Vec<u8> {
    assert!(
        stream.send_private_write(target_addr, request),
        "I3C socket closed before the write"
    );

    // The image raises an in-band interrupt when it has a packet for the
    // controller, and the controller then reads the packet.
    let mut interrupted = false;
    let mut response = None;
    run_until(hw, |_, _| {
        if !interrupted {
            interrupted = stream.receive_ibi(target_addr);
        } else if response.is_none() {
            response = stream.receive_private_read(target_addr);
        }
        response.is_some()
    });
    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");
    assert!(interrupted, "the image raised no in-band interrupt");
    response.expect("the controller read no response packet")
}

/// Checks the header of a response packet of one MCTP packet, sent to the
/// test program in answer to a request with tag [`MCTP_TAG`].
fn check_response_header(response: &[u8]) {
    // The packet sequence number of a first packet can have any value.
    assert_eq!(
        (response[0] & 0x0f, response[1], response[2]),
        (0x01, HOST_EID, OWN_EID),
        "header version, destination and source"
    );
    assert_eq!(
        response[3] & 0xcf,
        0xc0 | MCTP_TAG,
        "start and end of message, no tag owner, the tag of the request"
    );
}

#[test]
fn answers_mctp_control_requests() {
    let (mut hw, mut stream, target_addr) = boot_with_i3c_controller();
    let log = run_until(&mut hw, |_, log| log.contains(MCTP_CONTROL_READY));
    assert!(
        log.contains(MCTP_CONTROL_READY),
        "the MCTP control service did not start"
    );

    // Sends a request and returns the response after its completion code.
    let mut control = |command: u8, data: &[u8]| {
        // One MCTP packet (DSP0236): header version 1, destination, source,
        // then the flags: start and end of message, packet sequence 0, tag
        // owner and the tag. The message is the control message type 0, then
        // the request bit with the instance ID, the command and its data.
        let mut request = vec![
            0x01,
            OWN_EID,
            HOST_EID,
            0xc8 | MCTP_TAG,
            0x00,
            0x80 | MCTP_INSTANCE_ID,
            command,
        ];
        request.extend_from_slice(data);
        let response = exchange_packet(&mut hw, &mut stream, target_addr, request);
        check_response_header(&response);
        // The control message type, the instance ID without the request bit,
        // the command and the completion code for success.
        assert_eq!(
            response[4..8],
            [0x00, MCTP_INSTANCE_ID, command, 0x00],
            "response to command {command}: {response:02x?}"
        );
        response[8..].to_vec()
    };

    // The endpoint ID, the endpoint type (a simple endpoint whose endpoint ID
    // is its static one) and the byte for the medium.
    assert_eq!(control(0x02, &[]), [OWN_EID, 0x02, 0x00], "Get Endpoint ID");
    // The number of message types, then the types.
    assert_eq!(
        control(0x05, &[]),
        [1, MCTP_MSG_TYPE_SPDM],
        "Get Message Type Support"
    );
    // The number of versions, then DSP0275 1.0.0, 1.0.1 and 1.0.2.
    assert_eq!(
        control(0x04, &[MCTP_MSG_TYPE_SPDM]),
        [3, 0xf1, 0xf0, 0xf0, 0x00, 0xf1, 0xf0, 0xf1, 0x00, 0xf1, 0xf0, 0xf2, 0x00],
        "Get MCTP Version Support for SPDM"
    );
}

#[test]
fn starts_the_partition_server() {
    let files = BootFiles::from_env();
    let mut hw =
        caliptra_mcu_hw_model::new(files.init_params()).expect("hardware model failed to boot");

    let log = run_until(&mut hw, |_, log| log.contains(PARTITION_SERVER_READY));
    assert!(
        log.contains(PARTITION_SERVER_READY),
        "the partition server did not start"
    );
    assert!(
        !log.contains(PARTITION_SERVER_STOPPED),
        "the partition server stopped"
    );
}

#[test]
fn answers_an_spdm_get_version_request() {
    let (mut hw, mut stream, target_addr) = boot_with_i3c_controller();
    let log = run_until(&mut hw, |_, log| log.contains(SPDM_READY));
    assert!(log.contains(SPDM_READY), "the SPDM responder did not start");

    // One MCTP packet with the SPDM message type, then GET_VERSION:
    // [version][code][param1][param2].
    let request = vec![
        0x01,
        OWN_EID,
        HOST_EID,
        0xc8 | MCTP_TAG,
        MCTP_MSG_TYPE_SPDM,
        SPDM_10,
        GET_VERSION,
        0,
        0,
    ];
    let response = exchange_packet(&mut hw, &mut stream, target_addr, request);

    check_response_header(&response);
    assert_eq!(response[4], MCTP_MSG_TYPE_SPDM, "MCTP message type");
    // VERSION: [version][code][param1][param2][reserved][count][entries...]
    let spdm = &response[5..];
    assert_eq!(spdm[..2], [SPDM_10, VERSION], "VERSION header: {spdm:02x?}");
    let count = usize::from(spdm[5]);
    assert_eq!(spdm.len(), 6 + 2 * count, "VERSION length: {spdm:02x?}");
    // Each entry is 16 bits, little-endian. The high byte has the major
    // version in its high four bits and the minor in its low four.
    assert!(
        spdm[6..].chunks(2).any(|entry| entry[1] == SPDM_12),
        "the responder does not support SPDM 1.2: {spdm:02x?}"
    );
}
