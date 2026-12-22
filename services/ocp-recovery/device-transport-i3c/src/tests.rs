// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::frame::WRITE_FRAMING_LEN;
use core::cell::RefCell;
use openprot_hal_blocking::i3c_hardware::DynamicAddress;
use openprot_ocp_recovery_api::command::{RecoveryCommand, MAX_REGISTER_RESPONSE};
use openprot_ocp_recovery_api::regs::{
    Capabilities, ComponentMemorySpace, DeviceRecoveryStatus, DeviceStatus, FifoEntryCount,
    FifoReset, FifoSize, HeartbeatPeriod, IndirectFifoCtrl, IndirectFifoStatus, MaxResponseTime,
    MaxTransferSize, ProtocolError, RecoveryCtrl, RecoveryImageActivation, RecoveryImageIndex,
    RecoveryReason, RecoveryReasonCode, RecoveryRegister, ReportedState, FIFO_ENTRY_BYTES,
};
use openprot_ocp_recovery_server::{
    FlowLoopback, RamStaging, RecoveryDeviceConfig, RecoveryDeviceServer, RecoveryFlow,
};
use util_io::ByteSource;
use util_pec::SoftwarePec;
use zerocopy::little_endian::U16;
use zerocopy::{IntoBytes, TryFromBytes};

/// The address of the vectors below.
const ADDRESS: u8 = 0x52;

/// The address byte of a private write to `ADDRESS`, with the R/W# bit at 0.
const WRITE_ADDRESS_BYTE: u8 = 0xa4;

/// The address byte of a private read from `ADDRESS`, with the R/W# bit at 1.
const READ_ADDRESS_BYTE: u8 = 0xa5;

const STAGING_CAPACITY: usize = 0x100;

/// The number of component memory spaces `PROT_CAP` reports.
const CMS_COUNT: u8 = 1;

/// The component memory space of the code region, the only index below
/// `CMS_COUNT`.
const CODE_CMS: ComponentMemorySpace = ComponentMemorySpace::new(0);

/// An image of 1 FIFO entry, which holds the 4-byte payloads of the writes
/// below.
const ANNOUNCED_ENTRIES: u32 = 1;

/// The FIFO entries of 1 `INDIRECT_FIFO_DATA` write the interface accepts.
const MAX_TRANSFER_ENTRIES: u32 = 20;

const REASON: RecoveryReasonCode = RecoveryReasonCode::spec(RecoveryReason::FlashlessStreamingBoot);

/// The image the Device waits for in `RECOVERY_STATUS`.
const FIRST_IMAGE: RecoveryImageIndex =
    RecoveryImageIndex::new(0).expect("the image index 0 fits the field");

type Staging = RamStaging<STAGING_CAPACITY>;

/// The Device that a test passes to `serve_private_write`.
type Device = RecoveryDeviceServer<Staging>;

/// The max write length of the mock bus, the minimum of OCP Recovery 1.2.
const MOCK_MAX_WRITE_LENGTH: usize = MIN_MAX_WRITE_LENGTH;

/// The payload limit of the mock bus: the max write length without the command
/// code, the length field and the PEC. The limit is below the `MaxTransferSize`
/// of `device_with`, so that a test can make the bus limit the smaller one.
const MOCK_MAX_WRITE_PAYLOAD: usize = MOCK_MAX_WRITE_LENGTH - WRITE_FRAMING_LEN;

const _: () = assert!(
    (MOCK_MAX_WRITE_PAYLOAD as u64) < MAX_TRANSFER_ENTRIES as u64 * FIFO_ENTRY_BYTES,
    "the mock bus limit has to be below MaxTransferSize"
);

fn address() -> DynamicAddress {
    DynamicAddress::try_from(ADDRESS).expect("ADDRESS is a valid dynamic address")
}

/// CRC-8, polynomial 0x07, seed 0, written bitwise so that a test does not
/// check `SoftwarePec` against itself.
fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in bytes {
        crc ^= byte;
        for _ in 0..u8::BITS {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// A frame whose PEC covers `address_byte` and then `body`.
fn frame_with_pec(address_byte: u8, body: &[u8]) -> Vec<u8> {
    let mut covered = vec![address_byte];
    covered.extend_from_slice(body);
    let mut frame = body.to_vec();
    frame.push(crc8(&covered));
    frame
}

fn read_select_frame(command: RecoveryCommand) -> Vec<u8> {
    frame_with_pec(WRITE_ADDRESS_BYTE, &[command as u8])
}

/// A write frame whose length field says `declared_length`.
fn write_frame_declaring(
    command: RecoveryCommand,
    declared_length: u16,
    payload: &[u8],
) -> Vec<u8> {
    let header = WriteHeader {
        command: command as u8,
        length: U16::new(declared_length),
    };
    let mut body = header.as_bytes().to_vec();
    body.extend_from_slice(payload);
    frame_with_pec(WRITE_ADDRESS_BYTE, &body)
}

fn write_frame(command: RecoveryCommand, payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len()).expect("the payload length fits the length field");
    write_frame_declaring(command, length, payload)
}

/// `frame` with bit 0 of the PEC flipped.
fn with_wrong_pec(mut frame: Vec<u8>) -> Vec<u8> {
    *frame.last_mut().expect("a frame ends with the PEC byte") ^= 0x01;
    frame
}

/// The `INDIRECT_FIFO_CTRL` write that announces an image of `entries` FIFO
/// entries.
fn announce_frame(entries: u32) -> Vec<u8> {
    let announce =
        IndirectFifoCtrl::agent_write(CODE_CMS, FifoReset::Reset, FifoEntryCount::new(entries));
    write_frame(RecoveryCommand::IndirectFifoCtrl, &announce)
}

/// A bus call that the mock recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BusCall {
    Staged(Vec<u8>),
    Discarded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MockBusError {
    Stage,
    Discard,
}

#[derive(Default)]
struct MockBus {
    calls: Vec<BusCall>,
    stage_fails: bool,
    discard_fails: bool,
}

impl MockBus {
    fn staged(&self) -> Vec<&[u8]> {
        self.calls
            .iter()
            .filter_map(|call| match call {
                BusCall::Staged(frame) => Some(frame.as_slice()),
                BusCall::Discarded => None,
            })
            .collect()
    }
}

impl I3cTargetBus for MockBus {
    type Error = MockBusError;
    const MAX_WRITE_LENGTH: usize = MOCK_MAX_WRITE_LENGTH;

    fn stage_private_read(&mut self, frame: &[u8]) -> Result<(), MockBusError> {
        if self.stage_fails {
            return Err(MockBusError::Stage);
        }
        self.calls.push(BusCall::Staged(frame.to_vec()));
        Ok(())
    }

    fn discard_staged_private_read(&mut self) -> Result<(), MockBusError> {
        if self.discard_fails {
            return Err(MockBusError::Discard);
        }
        self.calls.push(BusCall::Discarded);
        Ok(())
    }
}

/// A Device in `RecoveryMode` that advertises `capabilities` and the
/// component memory spaces below `CMS_COUNT`.
fn device_with(capabilities: Capabilities) -> Device {
    const DEVICE_ID: &[u8; 24] = b"ABCDEFGHIJKLMNOPQRSTUVWX";
    device_with_device_id(capabilities, DEVICE_ID)
}

/// Like `device_with`, with a `DEVICE_ID` response of the caller.
fn device_with_device_id<const N: usize>(
    capabilities: Capabilities,
    device_id: &'static [u8; N],
) -> Device {
    let max_transfer_size = FifoEntryCount::new(MAX_TRANSFER_ENTRIES);
    let indirect_fifo_status = IndirectFifoStatus::code_region(
        FifoSize {
            entry_count: FifoEntryCount::new(
                max_transfer_size.get() + IndirectFifoStatus::RESERVED_ENTRY_COUNT,
            ),
        },
        MaxTransferSize {
            entry_count: max_transfer_size,
        },
    )
    .expect("the sizes are a valid code region");
    let config = RecoveryDeviceConfig {
        capabilities,
        cms_count: CMS_COUNT,
        max_response_time: MaxResponseTime { exponent: 0 },
        heartbeat_period: HeartbeatPeriod::NOT_SUPPORTED,
        device_id,
        indirect_fifo_status,
    };
    let device = RefCell::new(RecoveryDeviceServer::new(config, Staging::new()));
    let mut flow = RecoveryFlow::new(FlowLoopback::new(&device));
    flow.set_device_state(ReportedState::RecoveryMode(REASON))
        .expect("the loopback serves the device state");
    flow.set_recovery_status(DeviceRecoveryStatus::AwaitingRecoveryImage, FIRST_IMAGE)
        .expect("the loopback serves the recovery status");
    device.into_inner()
}

fn fifo_device() -> Device {
    device_with(Capabilities::PUSH_C_IMAGE_SUPPORT | Capabilities::FIFO_CMS_SUPPORT)
}

/// Reads the register `T` through `dispatch_read`, as the Recovery Agent
/// reads the register.
fn read_register<T: RecoveryRegister>(device: &mut Device) -> T {
    let mut resp = [0u8; MAX_REGISTER_RESPONSE];
    let len = device
        .dispatch_read(T::COMMAND as u8, &mut resp)
        .expect("the Device serves the register in recovery mode");
    T::parse(&resp[..len]).expect("the Device serves a register that parses")
}

/// Reads `RECOVERY_CTRL` through `dispatch_read`. The Recovery Agent writes
/// `RECOVERY_CTRL` and reads the register nowhere, so `RecoveryCtrl` has no
/// `RecoveryRegister` impl, and the test decodes the response with zerocopy.
fn read_recovery_ctrl(device: &mut Device) -> RecoveryCtrl {
    let mut resp = [0u8; MAX_REGISTER_RESPONSE];
    let len = device
        .dispatch_read(RecoveryCommand::RecoveryCtrl as u8, &mut resp)
        .expect("`RECOVERY_CTRL` has scope A");
    RecoveryCtrl::try_read_from_bytes(&resp[..len])
        .expect("the `RECOVERY_CTRL` read returns `RecoveryCtrl::SIZE` defined bytes")
}

/// Reads the protocol error through `dispatch_read`, which clears the
/// protocol error byte.
fn protocol_error(device: &mut Device) -> ProtocolError {
    read_register::<DeviceStatus>(device).take_protocol_error()
}

fn staged_image(sink: &Staging) -> Vec<u8> {
    let mut bytes = vec![0u8; sink.staged_len()];
    sink.read_at(0, &mut bytes)
        .expect("the sink holds `staged_len` bytes from offset 0");
    bytes
}

/// The Device and the mock bus that a test passes to `serve_private_write`.
struct Harness {
    device: Device,
    bus: MockBus,
}

impl Harness {
    fn new(device: Device) -> Self {
        Self {
            device,
            bus: MockBus::default(),
        }
    }

    fn fifo() -> Self {
        Self::new(fifo_device())
    }

    fn serve(&mut self, frame: &[u8]) -> Result<FrameOutcome, MockBusError> {
        serve_private_write(
            &mut self.device,
            &mut self.bus,
            &SoftwarePec,
            address(),
            frame,
        )
    }

    fn protocol_error(&mut self) -> ProtocolError {
        protocol_error(&mut self.device)
    }

    /// Announces an image of `entries` FIFO entries through
    /// `INDIRECT_FIFO_CTRL`.
    fn announce_image_of(&mut self, entries: u32) {
        let frame = announce_frame(entries);
        assert_eq!(
            self.serve(&frame),
            Ok(FrameOutcome::WritePassedToDispatchWrite)
        );
    }

    /// Announces an image of `ANNOUNCED_ENTRIES` entries.
    fn announce_image(&mut self) {
        self.announce_image_of(ANNOUNCED_ENTRIES);
    }
}

/// The protocol error of the `DEVICE_STATUS` payload in a staged response
/// frame. The staged bytes hold the value from before `dispatch_read` cleared
/// the protocol error byte, and the helper does not call `dispatch_read`.
fn staged_protocol_error(staged: &[u8]) -> ProtocolError {
    let payload = &staged[size_of::<ReadResponseHeader>()..staged.len() - PEC_SIZE];
    DeviceStatus::parse(payload)
        .expect("the staged response holds a `DEVICE_STATUS` of the spec length")
        .take_protocol_error()
}

#[test]
fn the_test_helper_builds_a_prot_cap_read_select_with_the_pec_of_the_write_address_byte() {
    assert_eq!(read_select_frame(RecoveryCommand::ProtCap), [0x22, 0xa2]);
}

#[test]
fn the_test_helper_builds_a_device_status_read_select_with_the_pec_of_the_write_address_byte() {
    assert_eq!(
        read_select_frame(RecoveryCommand::DeviceStatus),
        [0x24, 0xb0]
    );
}

#[test]
fn the_test_helper_builds_a_recovery_ctrl_write_with_the_pec_over_the_address_byte_and_every_frame_byte(
) {
    let frame = write_frame(RecoveryCommand::RecoveryCtrl, &[0x00, 0x01, 0x0f]);
    assert_eq!(frame, [0x26, 0x03, 0x00, 0x00, 0x01, 0x0f, 0x0d]);
}

#[test]
fn a_device_status_read_select_of_the_pinned_bytes_stages_a_response() {
    let mut harness = Harness::fifo();

    let served = harness.serve(&[0x24, 0xb0]);

    assert_eq!(
        served,
        Ok(FrameOutcome::ReadStaged {
            payload_len: DeviceStatus::SIZE
        })
    );
    assert_eq!(harness.bus.staged().len(), 1);
}

#[test]
fn a_prot_cap_read_select_stages_the_response_with_the_pec_of_the_read_address_byte() {
    let mut harness = Harness::new(device_with(Capabilities::empty()));

    let served = harness.serve(&[0x22, 0xa2]);

    assert_eq!(served, Ok(FrameOutcome::ReadStaged { payload_len: 15 }));
    // The PEC 0x10 covers the read address byte and the `PROT_CAP`
    // response, which holds `CMS_COUNT`, so a new `CMS_COUNT` needs a new PEC.
    let expected = [
        0x0f, 0x00, b'O', b'C', b'P', b' ', b'R', b'E', b'C', b'V', 0x01, 0x01, 0x00, 0x00,
        CMS_COUNT, 0x00, 0x00, 0x10,
    ];
    assert_eq!(
        harness.bus.calls,
        [BusCall::Discarded, BusCall::Staged(expected.to_vec())]
    );
}

#[test]
fn serve_private_write_passes_a_recovery_ctrl_write_frame_to_dispatch_write_which_stores_the_activation(
) {
    let mut harness = Harness::new(device_with(Capabilities::empty()));
    let frame = [0x26, 0x03, 0x00, 0x00, 0x01, 0x0f, 0x0d];

    assert_eq!(
        harness.serve(&frame),
        Ok(FrameOutcome::WritePassedToDispatchWrite)
    );

    assert_eq!(
        read_recovery_ctrl(&mut harness.device).activation(),
        RecoveryImageActivation::ActivateRecoveryImage
    );
    assert_eq!(harness.protocol_error(), ProtocolError::NoProtocolError);
}

#[test]
fn a_recovery_ctrl_write_frame_with_the_pec_that_leaves_out_the_address_byte_sets_the_crc_error() {
    let mut harness = Harness::new(device_with(Capabilities::empty()));
    // The PEC of the frame bytes alone is 0x53.
    let frame = [0x26, 0x03, 0x00, 0x00, 0x01, 0x0f, 0x53];

    assert_eq!(
        harness.serve(&frame),
        Ok(FrameOutcome::Discarded(DiscardCause::PecMismatch))
    );

    assert_eq!(
        read_recovery_ctrl(&mut harness.device).activation(),
        RecoveryImageActivation::DoNotActivateRecoveryImage
    );
    assert_eq!(harness.protocol_error(), ProtocolError::CrcError);
}

#[test]
fn an_indirect_fifo_data_write_frame_stores_the_payload_in_the_sink() {
    let mut harness = Harness::fifo();
    harness.announce_image();
    let image = [0xde, 0xad, 0xbe, 0xef];

    let served = harness.serve(&write_frame(RecoveryCommand::IndirectFifoData, &image));

    assert_eq!(served, Ok(FrameOutcome::WritePassedToDispatchWrite));
    assert_eq!(staged_image(harness.device.sink()), image);
    assert_eq!(harness.protocol_error(), ProtocolError::NoProtocolError);
}

#[test]
fn frames_that_are_neither_a_read_select_nor_a_whole_write_set_the_length_write_error_and_serve_nothing(
) {
    let frames: [&[u8]; 3] = [&[], &[0x26], &[0x26, 0x00, 0x00]];
    for frame in frames {
        let mut harness = Harness::fifo();

        let served = harness.serve(frame);

        assert_eq!(
            served,
            Ok(FrameOutcome::Discarded(DiscardCause::FrameLength))
        );
        assert_eq!(harness.bus.calls, [BusCall::Discarded]);
        assert_eq!(harness.protocol_error(), ProtocolError::LengthWriteError);
    }
}

#[test]
fn a_length_field_larger_or_smaller_than_the_payload_sets_the_length_write_error_and_stores_no_byte(
) {
    let payload = [0xde, 0xad, 0xbe, 0xef];
    let length = u16::try_from(payload.len()).expect("the payload length fits the length field");
    for declared in [length + 1, length - 1] {
        let mut harness = Harness::fifo();
        harness.announce_image();
        // The PEC is correct for the bytes of the frame, so only the length
        // field is wrong.
        let frame = write_frame_declaring(RecoveryCommand::IndirectFifoData, declared, &payload);

        let served = harness.serve(&frame);

        assert_eq!(
            served,
            Ok(FrameOutcome::Discarded(DiscardCause::LengthFieldMismatch))
        );
        assert_eq!(harness.device.sink().staged_len(), 0);
        assert_eq!(harness.protocol_error(), ProtocolError::LengthWriteError);
    }
}

#[test]
fn a_wrong_pec_on_a_write_sets_the_crc_error_and_stores_no_byte() {
    let mut harness = Harness::fifo();
    harness.announce_image();
    let frame = with_wrong_pec(write_frame(
        RecoveryCommand::IndirectFifoData,
        &[1, 2, 3, 4],
    ));

    let served = harness.serve(&frame);

    assert_eq!(
        served,
        Ok(FrameOutcome::Discarded(DiscardCause::PecMismatch))
    );
    assert_eq!(harness.device.sink().staged_len(), 0);
    assert_eq!(harness.protocol_error(), ProtocolError::CrcError);
}

#[test]
fn the_length_field_check_comes_before_the_pec_check() {
    let mut harness = Harness::fifo();
    // The length field says 9 bytes and 4 arrive, and the PEC is wrong too.
    let frame = with_wrong_pec(write_frame_declaring(
        RecoveryCommand::IndirectFifoData,
        9,
        &[1, 2, 3, 4],
    ));

    let served = harness.serve(&frame);

    assert_eq!(
        served,
        Ok(FrameOutcome::Discarded(DiscardCause::LengthFieldMismatch))
    );
    assert_eq!(harness.protocol_error(), ProtocolError::LengthWriteError);
}

#[test]
fn a_wrong_pec_on_a_write_of_a_wrong_register_size_sets_the_crc_error() {
    let mut harness = Harness::fifo();
    // `RECOVERY_CTRL` takes 3 bytes, so `dispatch_write` would refuse 2 bytes.
    // The byte count equals the length field and the PEC is wrong.
    let frame = with_wrong_pec(write_frame(RecoveryCommand::RecoveryCtrl, &[0x00, 0x01]));

    let served = harness.serve(&frame);

    assert_eq!(
        served,
        Ok(FrameOutcome::Discarded(DiscardCause::PecMismatch))
    );
    assert_eq!(harness.protocol_error(), ProtocolError::CrcError);
}

#[test]
fn a_write_frame_with_an_empty_payload_passes_to_dispatch_write_which_sets_the_length_write_error()
{
    let mut harness = Harness::fifo();
    let frame = write_frame(RecoveryCommand::IndirectFifoData, &[]);
    assert_eq!(frame.len(), WRITE_FRAMING_LEN);

    let served = harness.serve(&frame);

    // `dispatch_write` refuses a write of 0 bytes to `INDIRECT_FIFO_DATA`,
    // which takes at least 1 byte, and sets the length write error.
    assert_eq!(served, Ok(FrameOutcome::WritePassedToDispatchWrite));
    assert_eq!(harness.device.sink().staged_len(), 0);
    assert_eq!(harness.protocol_error(), ProtocolError::LengthWriteError);
}

#[test]
fn a_wrong_pec_on_a_read_select_sets_the_crc_error_stages_nothing_and_discards_the_earlier_response(
) {
    let mut harness = Harness::fifo();
    let first = harness.serve(&read_select_frame(RecoveryCommand::ProtCap));
    assert!(matches!(first, Ok(FrameOutcome::ReadStaged { .. })));
    let frame = with_wrong_pec(read_select_frame(RecoveryCommand::ProtCap));

    let served = harness.serve(&frame);

    assert_eq!(
        served,
        Ok(FrameOutcome::Discarded(DiscardCause::PecMismatch))
    );
    assert_eq!(harness.bus.staged().len(), 1);
    assert_eq!(harness.bus.calls.last(), Some(&BusCall::Discarded));
    assert_eq!(harness.protocol_error(), ProtocolError::CrcError);
}

#[test]
fn a_second_read_select_discards_the_response_of_the_first_before_staging() {
    let mut harness = Harness::fifo();

    for command in [RecoveryCommand::ProtCap, RecoveryCommand::RecoveryStatus] {
        let served = harness.serve(&read_select_frame(command));
        assert!(matches!(served, Ok(FrameOutcome::ReadStaged { .. })));
    }

    assert!(matches!(
        harness.bus.calls.as_slice(),
        [
            BusCall::Discarded,
            BusCall::Staged(_),
            BusCall::Discarded,
            BusCall::Staged(_)
        ]
    ));
}

#[test]
fn a_write_discards_the_response_that_an_earlier_read_select_staged() {
    let mut harness = Harness::fifo();
    harness
        .serve(&read_select_frame(RecoveryCommand::ProtCap))
        .expect("the mock bus stages the `PROT_CAP` response");

    harness.announce_image();

    assert_eq!(harness.bus.calls.last(), Some(&BusCall::Discarded));
    assert_eq!(harness.bus.staged().len(), 1);
}

#[test]
fn a_refused_read_stages_nothing_and_sets_the_error_dispatch_read_gives() {
    let mut harness = Harness::fifo();

    let served = harness.serve(&read_select_frame(RecoveryCommand::IndirectFifoData));

    assert_eq!(served, Ok(FrameOutcome::ReadRefused));
    assert_eq!(harness.bus.calls, [BusCall::Discarded]);
    assert_eq!(harness.protocol_error(), ProtocolError::UnsupportedCommand);
}

#[test]
fn a_device_status_read_select_clears_the_earlier_protocol_error_when_serve_private_write_stages_the_response(
) {
    let mut harness = Harness::fifo();
    harness.device.set_length_write_error();

    let served = harness.serve(&read_select_frame(RecoveryCommand::DeviceStatus));

    assert!(matches!(served, Ok(FrameOutcome::ReadStaged { .. })));
    assert_eq!(
        staged_protocol_error(harness.bus.staged()[0]),
        ProtocolError::LengthWriteError
    );
    assert_eq!(harness.protocol_error(), ProtocolError::NoProtocolError);
}

#[test]
fn serve_private_write_returns_the_bus_error_of_stage_private_read() {
    let mut harness = Harness {
        bus: MockBus {
            stage_fails: true,
            ..MockBus::default()
        },
        ..Harness::fifo()
    };

    let served = harness.serve(&read_select_frame(RecoveryCommand::ProtCap));

    assert_eq!(served, Err(MockBusError::Stage));
}

#[test]
fn serve_private_write_returns_the_bus_error_of_discard_staged_private_read_and_calls_no_dispatch_write(
) {
    let mut harness = Harness {
        bus: MockBus {
            discard_fails: true,
            ..MockBus::default()
        },
        ..Harness::fifo()
    };

    let served = harness.serve(&announce_frame(ANNOUNCED_ENTRIES));

    assert_eq!(served, Err(MockBusError::Discard));
    assert!(harness.bus.calls.is_empty());
    assert_eq!(
        read_register::<IndirectFifoCtrl>(&mut harness.device).image_size(),
        FifoEntryCount::new(0),
        "a `dispatch_write` call would store the announced image size"
    );
    assert_eq!(harness.protocol_error(), ProtocolError::NoProtocolError);
}

#[test]
fn a_device_status_read_select_clears_the_earlier_protocol_error_although_the_staging_fails() {
    let mut harness = Harness {
        bus: MockBus {
            stage_fails: true,
            ..MockBus::default()
        },
        ..Harness::fifo()
    };
    harness.device.set_crc_error();

    let served = harness.serve(&read_select_frame(RecoveryCommand::DeviceStatus));

    assert_eq!(served, Err(MockBusError::Stage));
    assert_eq!(harness.protocol_error(), ProtocolError::NoProtocolError);
}

#[test]
fn a_second_device_status_read_select_stages_no_error_after_the_first_cleared_the_protocol_error() {
    let mut harness = Harness::fifo();
    harness.device.set_crc_error();

    for _ in 0..2 {
        let served = harness.serve(&read_select_frame(RecoveryCommand::DeviceStatus));
        assert!(matches!(served, Ok(FrameOutcome::ReadStaged { .. })));
    }

    let staged = harness.bus.staged();
    assert_eq!(staged_protocol_error(staged[0]), ProtocolError::CrcError);
    assert_eq!(
        staged_protocol_error(staged[1]),
        ProtocolError::NoProtocolError
    );
}

#[test]
fn a_write_above_the_bus_limit_with_a_correct_pec_and_length_field_passes_to_dispatch_write_which_sets_the_length_write_error(
) {
    let mut harness = Harness::fifo();
    // `MOCK_MAX_WRITE_PAYLOAD` is below `MaxTransferSize`, so the bus limit
    // binds.
    harness.announce_image_of(MAX_TRANSFER_ENTRIES);
    let payload = [0xa5; MOCK_MAX_WRITE_PAYLOAD + 1];

    let served = harness.serve(&write_frame(RecoveryCommand::IndirectFifoData, &payload));

    assert_eq!(served, Ok(FrameOutcome::WritePassedToDispatchWrite));
    assert_eq!(harness.device.sink().staged_len(), 0);
    assert_eq!(harness.protocol_error(), ProtocolError::LengthWriteError);
}

#[test]
fn a_device_id_read_select_stages_the_largest_register_response() {
    static DEVICE_ID: [u8; MAX_REGISTER_RESPONSE] = [0x5a; MAX_REGISTER_RESPONSE];
    let mut harness = Harness::new(device_with_device_id(Capabilities::empty(), &DEVICE_ID));

    let served = harness.serve(&read_select_frame(RecoveryCommand::DeviceId));

    assert_eq!(
        served,
        Ok(FrameOutcome::ReadStaged {
            payload_len: MAX_REGISTER_RESPONSE
        })
    );
    let staged = harness.bus.staged()[0];
    assert_eq!(staged.len(), MAX_READ_RESPONSE_FRAME);
    let covered = &staged[..staged.len() - PEC_SIZE];
    assert_eq!(
        staged,
        frame_with_pec(READ_ADDRESS_BYTE, covered).as_slice()
    );
    assert_eq!(&staged[..size_of::<ReadResponseHeader>()], [0xff, 0x00]);
}
