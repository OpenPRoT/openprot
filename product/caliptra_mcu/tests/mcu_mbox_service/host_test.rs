// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Sends commands to the two MCU mailboxes and checks the answers of the MCU
//! mailbox service in `service.rs`, which answers `MC_FIRMWARE_VERSION` in
//! both mailboxes and `MC_DEVICE_CAPABILITIES` in mailbox 1 only.
//!
//! The host takes the place of the SoC agent and writes the registers of a
//! mailbox itself. On the emulator and on the VCK190 the hardware model
//! reaches the mailboxes with the AXI user of the MCU, so the MCI does not
//! raise its notification for a command. The test raises it through the
//! MCI's trigger register after it starts each command.

use std::time::{Duration, Instant};

use caliptra_mcu_hw_model::{McuHwModel, McuManager};
use caliptra_mcu_mbox_common::messages::{calc_checksum, CommandId};
use test_boot_files::BootFiles;

/// `FIRMWARE_MAILBOX_READY` in the milestone half of the MCI's firmware flow
/// status.
const MAILBOX_READY: u32 = 1 << 25;

const FIRMWARE_VERSION: u32 = CommandId::MC_FIRMWARE_VERSION.0;
const DEVICE_CAPABILITIES: u32 = CommandId::MC_DEVICE_CAPABILITIES.0;
/// A command that the service does not know.
const UNKNOWN: u32 = 0x4d58_5858;

/// Values of `mbox_cmd_status`.
const CMD_BUSY: u32 = 0;
const CMD_COMPLETE: u32 = 2;
const CMD_FAILURE: u32 = 3;

/// The version of the MCU runtime that `service.rs` reports.
const RUNTIME_VERSION: &str = "1.2.3";

/// `MCI_MAILBOX_SERVICE` in the MCU runtime capabilities.
const MCI_MAILBOX_SERVICE: u32 = 1 << 6;

/// The largest answer of the test, in bytes.
const MAX_LENGTH: usize = 256;

const TIMEOUT: Duration = Duration::from_secs(120);

/// How long the test waits for the lock of a mailbox or for an answer.
const MAILBOX_TIMEOUT: Duration = Duration::from_secs(30);

/// Calls the closure with the registers of MCU mailbox `$index`. The two
/// mailboxes have register blocks of different types with the same methods.
macro_rules! with_mbox {
    ($hw:expr, $index:expr, |$mbox:ident| $body:expr) => {
        match $index {
            0 => $hw.mcu_manager().with_mbox0(|$mbox| $body),
            1 => $hw.mcu_manager().with_mbox1(|$mbox| $body),
            index => panic!("there is no MCU mailbox {index}"),
        }
    };
}

/// The answer of the MCU to a command.
#[derive(Debug, PartialEq)]
struct Answer {
    /// `mbox_cmd_status`.
    status: u32,
    /// The first `mbox_dlen` bytes of the SRAM.
    data: Vec<u8>,
}

impl Answer {
    fn failure() -> Self {
        Self {
            status: CMD_FAILURE,
            data: Vec::new(),
        }
    }
}

/// Runs the model until `done` returns true or [`TIMEOUT`] passes, and
/// returns what the MCU logged.
fn run_until<M: McuHwModel>(hw: &mut M, mut done: impl FnMut(&mut M, &str) -> bool) -> String {
    let start = Instant::now();
    let mut log = String::new();
    hw.step_until(|m| {
        let out = m.output().take(usize::MAX);
        print!("{out}");
        log.push_str(&out);
        done(m, &log) || start.elapsed() > TIMEOUT
    });
    log
}

/// A request for `command`: its checksum, then `payload`.
fn request(command: u32, payload: &[u8]) -> Vec<u8> {
    let mut request = calc_checksum(command, payload).to_le_bytes().to_vec();
    request.extend_from_slice(payload);
    request
}

/// Sends `command` with `data` to mailbox `index`, raises the MCI's
/// notification for it and returns the answer.
fn execute<M: McuHwModel>(hw: &mut M, index: usize, command: u32, data: &[u8]) -> Answer {
    let start = Instant::now();
    while with_mbox!(hw, index, |mbox| mbox.mbox_lock().read().lock()) {
        assert!(
            start.elapsed() < MAILBOX_TIMEOUT,
            "the lock of mailbox {index} was not released"
        );
        hw.step();
    }
    with_mbox!(hw, index, |mbox| {
        mbox.mbox_cmd().write(|_| command);
        mbox.mbox_dlen().write(|_| data.len() as u32);
        for (i, chunk) in data.chunks(4).enumerate() {
            let mut word = [0u8; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            mbox.mbox_sram().at(i).write(|_| u32::from_le_bytes(word));
        }
        mbox.mbox_execute().write(|w| w.execute(true));
    });
    hw.mcu_manager().with_mci(|mci| {
        mci.intr_block_rf()
            .notif0_intr_trig_r()
            .write(|w| match index {
                0 => w.notif_mbox0_cmd_avail_trig(true),
                _ => w.notif_mbox1_cmd_avail_trig(true),
            })
    });

    let start = Instant::now();
    let status = loop {
        let status = with_mbox!(hw, index, |mbox| u32::from(
            mbox.mbox_cmd_status().read().status()
        ));
        if status != CMD_BUSY {
            break status;
        }
        assert!(
            start.elapsed() < MAILBOX_TIMEOUT,
            "the command in mailbox {index} was not answered"
        );
        hw.step();
    };
    let data = with_mbox!(hw, index, |mbox| {
        let length = mbox.mbox_dlen().read() as usize;
        assert!(length <= MAX_LENGTH, "the answer has {length} bytes");
        let mut data = Vec::new();
        for i in 0..length.div_ceil(4) {
            data.extend_from_slice(&mbox.mbox_sram().at(i).read().to_le_bytes());
        }
        data.truncate(length);
        mbox.mbox_execute().write(|w| w.execute(false));
        data
    });
    Answer { status, data }
}

/// Checks the header of a successful response and returns its payload.
fn payload(answer: Answer) -> Vec<u8> {
    assert_eq!(answer.status, CMD_COMPLETE, "answer: {answer:02x?}");
    assert!(answer.data.len() >= 8, "answer: {answer:02x?}");
    let (header, payload) = answer.data.split_at(8);
    let sum = u32::from_le_bytes(header[..4].try_into().unwrap());
    assert_eq!(
        sum,
        calc_checksum(0, &answer.data[4..]),
        "response checksum: {answer:02x?}"
    );
    assert_eq!(header[4..], [0; 4], "FIPS status");
    payload.to_vec()
}

/// The version text of a `MC_FIRMWARE_VERSION` payload.
fn version_text(payload: &[u8]) -> String {
    let (len, text) = payload.split_at(4);
    let len = u32::from_le_bytes(len.try_into().unwrap()) as usize;
    assert_eq!(text.len(), len, "version payload: {payload:02x?}");
    String::from_utf8(text.to_vec()).expect("the version is not UTF-8")
}

#[test]
fn answers_commands_and_rejects_bad_requests() {
    let files = BootFiles::from_env();
    let mut hw =
        caliptra_mcu_hw_model::new(files.init_params()).expect("hardware model failed to boot");

    run_until(&mut hw, |m, _| m.mci_flow_status() & MAILBOX_READY != 0);
    assert_ne!(
        hw.mci_flow_status() & MAILBOX_READY,
        0,
        "the service did not record that it is ready"
    );

    for index in [0, 1] {
        let answer = execute(
            &mut hw,
            index,
            FIRMWARE_VERSION,
            &request(FIRMWARE_VERSION, &1u32.to_le_bytes()),
        );
        assert_eq!(
            version_text(&payload(answer)),
            RUNTIME_VERSION,
            "MCU runtime version in mailbox {index}"
        );

        // The Caliptra runtime version comes from Caliptra.
        let answer = execute(
            &mut hw,
            index,
            FIRMWARE_VERSION,
            &request(FIRMWARE_VERSION, &0u32.to_le_bytes()),
        );
        let text = version_text(&payload(answer));
        assert_eq!(
            text.split('.').count(),
            3,
            "Caliptra runtime version {text:?}"
        );

        // The SoC version is not supported, and there is no index 3.
        for firmware in [2u32, 3] {
            assert_eq!(
                execute(
                    &mut hw,
                    index,
                    FIRMWARE_VERSION,
                    &request(FIRMWARE_VERSION, &firmware.to_le_bytes()),
                ),
                Answer::failure(),
                "firmware index {firmware} in mailbox {index}"
            );
        }
    }

    let caps = payload(execute(
        &mut hw,
        1,
        DEVICE_CAPABILITIES,
        &request(DEVICE_CAPABILITIES, &[]),
    ));
    assert_eq!(caps.len(), 64, "capabilities: {caps:02x?}");
    assert_eq!(
        caps[20..24],
        MCI_MAILBOX_SERVICE.to_be_bytes(),
        "MCU runtime capabilities"
    );
    assert_eq!(caps[24..], [0; 40], "the other capabilities");

    assert_eq!(
        execute(
            &mut hw,
            0,
            DEVICE_CAPABILITIES,
            &request(DEVICE_CAPABILITIES, &[])
        ),
        Answer::failure(),
        "device capabilities in mailbox 0"
    );

    let mut bad_checksum = request(FIRMWARE_VERSION, &1u32.to_le_bytes());
    bad_checksum[0] ^= 1;
    let short = request(FIRMWARE_VERSION, &[1, 0]);
    for (name, command, data) in [
        ("a wrong checksum", FIRMWARE_VERSION, bad_checksum),
        ("a short request", FIRMWARE_VERSION, short),
        ("no checksum", FIRMWARE_VERSION, Vec::new()),
        ("an unknown command", UNKNOWN, request(UNKNOWN, &[])),
    ] {
        assert_eq!(
            execute(&mut hw, 0, command, &data),
            Answer::failure(),
            "{name}"
        );
    }

    // The service still answers after the failures.
    let answer = execute(
        &mut hw,
        0,
        FIRMWARE_VERSION,
        &request(FIRMWARE_VERSION, &1u32.to_le_bytes()),
    );
    assert_eq!(version_text(&payload(answer)), RUNTIME_VERSION);
    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");
}
