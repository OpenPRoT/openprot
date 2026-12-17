// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! A scripted device for the unit tests. A test lists the accesses it
//! expects from the Recovery Agent, in order, with the response of each read.
//!
//! The constants, step results, access scripts and the [`TestSource`] below
//! the banner serve both the [`RecoverySequence`] tests and the
//! `RecoveryAgent` tests.

use std::cell::Cell;
use std::collections::VecDeque;

use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, DeviceRecoveryStatus, DeviceStatus, FifoEntryCount, FifoRegionType,
    FifoReset, FifoSize, FifoStatusBits, HeartbeatPeriod, MaxResponseTime, MaxTransferSize,
    ProtCap, ProtocolError, RecoveryImageIndex, RecoveryReasonCode, ReportedState,
    FIFO_ENTRY_BYTES,
};
use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};
use util_io::{ByteReadError, ByteSource};
use zerocopy::IntoBytes;

use crate::{
    AgentError, FifoChunkCap, FifoPushWait, ImageLookup, ImageSizeAlignment, MaxActivationCount,
    RecoveryAgentBoardParameters, RecoveryImageSource, RecoverySequence, RegisterAccess,
    SequenceError, SequenceOutcome, SequenceProgress, SequenceWait, StepError,
};

/// The transport lost the device during the access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusFault;

impl core::fmt::Display for BusFault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("bus fault")
    }
}

/// An access the test expects from the Recovery Agent.
#[derive(Debug, Clone)]
pub enum ExpectedRegisterAccess {
    /// A read of the command, and the bytes of the response the device
    /// returns.
    Read(RecoveryCommand, Vec<u8>),
    /// A write to the command, and the bytes the test expects the Recovery
    /// Agent to write.
    Write(RecoveryCommand, Vec<u8>),
    /// An access to the command that fails with [`BusFault`].
    BusFault(RecoveryCommand),
}

/// Serves the accesses of a test in the order the test lists them.
///
/// An access the test did not list next fails the test.
pub struct ScriptedDevice {
    expected: VecDeque<ExpectedRegisterAccess>,
}

impl ScriptedDevice {
    pub fn new(expected: impl IntoIterator<Item = ExpectedRegisterAccess>) -> Self {
        Self {
            expected: expected.into_iter().collect(),
        }
    }

    /// Fails the test if the Recovery Agent skipped an access the test
    /// listed.
    pub fn assert_done(&self) {
        assert!(
            self.expected.is_empty(),
            "accesses left: {:?}",
            self.expected
        );
    }

    fn next(&mut self, command: RecoveryCommand) -> ExpectedRegisterAccess {
        let expected = self
            .expected
            .pop_front()
            .expect("the test lists no further access");
        let listed = match &expected {
            ExpectedRegisterAccess::Read(listed, _)
            | ExpectedRegisterAccess::Write(listed, _)
            | ExpectedRegisterAccess::BusFault(listed) => *listed,
        };
        assert_eq!(
            command, listed,
            "the Recovery Agent accessed another command"
        );
        expected
    }
}

impl RegisterAccess for ScriptedDevice {
    type Error = BusFault;

    // `ScriptedDevice` models no transport, and `write` compares `bytes`
    // with the script at any length.
    const MAX_WRITE_PAYLOAD_BYTES: usize = usize::MAX;

    fn write(&mut self, command: RecoveryCommand, bytes: &[u8]) -> Result<(), BusFault> {
        match self.next(command) {
            ExpectedRegisterAccess::Write(_, expected) => {
                assert_eq!(
                    bytes, expected,
                    "the Recovery Agent wrote other bytes to {command:?}"
                );
                Ok(())
            }
            ExpectedRegisterAccess::Read(..) => {
                panic!("the test lists a read of {command:?}, not a write")
            }
            ExpectedRegisterAccess::BusFault(_) => Err(BusFault),
        }
    }

    fn read<T>(
        &mut self,
        command: RecoveryCommand,
        parse: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, BusFault> {
        match self.next(command) {
            ExpectedRegisterAccess::Read(_, response) => Ok(parse(&response)),
            ExpectedRegisterAccess::Write(..) => {
                panic!("the test lists a write of {command:?}, not a read")
            }
            ExpectedRegisterAccess::BusFault(_) => Err(BusFault),
        }
    }
}

/// An image in RAM. A read past the end returns
/// [`ByteReadError::OutOfRange`].
pub struct VecImage(pub Vec<u8>);

impl ByteSource for VecImage {
    fn len(&self) -> u64 {
        u64::try_from(self.0.len()).unwrap_or(u64::MAX)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ByteReadError> {
        let start = usize::try_from(offset).map_err(|_| ByteReadError::OutOfRange)?;
        let bytes = start
            .checked_add(buf.len())
            .and_then(|end| self.0.get(start..end))
            .ok_or(ByteReadError::OutOfRange)?;
        buf.copy_from_slice(bytes);
        Ok(())
    }
}

/// An image of `len_bytes` bytes whose storage fails every read.
pub struct BrokenImage {
    pub len_bytes: u64,
}

impl ByteSource for BrokenImage {
    fn len(&self) -> u64 {
        self.len_bytes
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> Result<(), ByteReadError> {
        Err(ByteReadError::Storage)
    }
}

/// The CMS count of each `PROT_CAP` from [`prot_cap_with_response_time`].
/// The Recovery Agent does not read the CMS count, so any count works.
const TEST_CMS_COUNT: u8 = 1;

/// The maximum response time in each `PROT_CAP` from
/// [`prot_cap_with_test_defaults`]. The `RecoverySequence` tests compare
/// `RecoverySequence::max_response_time` after the read of such a `PROT_CAP`
/// with `TEST_MAX_RESPONSE_TIME`, so any exponent works.
pub const TEST_MAX_RESPONSE_TIME: MaxResponseTime = MaxResponseTime { exponent: 0 };

/// A `PROT_CAP` that advertises `capabilities` and holds a fixed test value
/// in every other field.
pub fn prot_cap_with_test_defaults(capabilities: Capabilities) -> ProtCap {
    prot_cap_with_response_time(capabilities, TEST_MAX_RESPONSE_TIME)
}

/// A `PROT_CAP` that advertises `capabilities` and `max_response_time` and
/// holds a fixed test value in every other field.
pub fn prot_cap_with_response_time(
    capabilities: Capabilities,
    max_response_time: MaxResponseTime,
) -> ProtCap {
    ProtCap::new(
        capabilities,
        TEST_CMS_COUNT,
        max_response_time,
        HeartbeatPeriod::NOT_SUPPORTED,
    )
}

/// A read of `DEVICE_STATUS` with the state and the reason code of
/// `reported`, `error` in the protocol error field, and the other fields of
/// [`DeviceStatus::status_pending`].
pub fn device_status(reported: ReportedState, error: ProtocolError) -> ExpectedRegisterAccess {
    let mut status = DeviceStatus::status_pending();
    status.set_device_status(reported);
    status.set_protocol_error(error);
    ExpectedRegisterAccess::Read(RecoveryCommand::DeviceStatus, status.as_bytes().to_vec())
}

/// A `PROT_CAP` read of `capabilities`.
pub fn prot_cap_read(capabilities: Capabilities) -> ExpectedRegisterAccess {
    ExpectedRegisterAccess::Read(
        RecoveryCommand::ProtCap,
        prot_cap_with_test_defaults(capabilities)
            .as_bytes()
            .to_vec(),
    )
}

/// [`device_status`] of `reported` without a protocol error.
pub fn device_status_no_error(reported: ReportedState) -> ExpectedRegisterAccess {
    device_status(reported, ProtocolError::NoProtocolError)
}

/// The FIFO size the scripted device reports.
pub const FIFO_SIZE_ENTRY_COUNT: u32 = 16;

/// The empty bit of the `INDIRECT_FIFO_STATUS` status byte that the scripted
/// device reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FifoFill {
    /// The empty bit is set.
    Empty,
    /// The empty bit is clear, so the FIFO holds entries the Device has not
    /// read yet.
    NotEmpty,
}

impl FifoFill {
    /// The status byte bits for `self`. `FifoStatusBits::empty()` is the
    /// bitflags value with no bit set, which here means a FIFO that is not
    /// empty.
    const fn status_bits(self) -> FifoStatusBits {
        match self {
            Self::Empty => FifoStatusBits::EMPTY,
            Self::NotEmpty => FifoStatusBits::empty(),
        }
    }
}

/// A FIFO size of `entry_count` entries.
pub const fn fifo_size(entry_count: u32) -> FifoSize {
    FifoSize {
        entry_count: FifoEntryCount::new(entry_count),
    }
}

/// A max transfer size of `entry_count` entries.
pub const fn max_transfer_size(entry_count: u32) -> MaxTransferSize {
    MaxTransferSize {
        entry_count: FifoEntryCount::new(entry_count),
    }
}

/// A read of `INDIRECT_FIFO_STATUS` with the empty bit from `fill`, the region
/// type, the FIFO size and the max transfer size as given, and both indices
/// at 0.
///
/// The push refusal tests need region types other than code and a max
/// transfer size of 0 or above the usable capacity.
/// `IndirectFifoStatus::code_region` builds only a code region and refuses
/// those sizes, so `indirect_fifo_status_with` writes the bytes itself.
pub fn indirect_fifo_status_with(
    fill: FifoFill,
    region: FifoRegionType,
    fifo_size: FifoSize,
    max_transfer_size: MaxTransferSize,
) -> ExpectedRegisterAccess {
    // The status byte, the region type and 2 reserved bytes, then the write
    // index, the read index, the FIFO size and the max transfer size, each a
    // little-endian u32.
    let mut bytes = vec![fill.status_bits().bits(), region as u8, 0, 0];
    let write_index = 0u32;
    let read_index = 0u32;
    for field in [
        write_index,
        read_index,
        fifo_size.entry_count.get(),
        max_transfer_size.entry_count.get(),
    ] {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
    ExpectedRegisterAccess::Read(RecoveryCommand::IndirectFifoStatus, bytes)
}

/// `INDIRECT_FIFO_CTRL` bytes: the CMS in byte 0, the reset byte, then the
/// image size in entries, little endian.
pub fn indirect_fifo_ctrl_bytes(
    cms: ComponentMemorySpace,
    reset: FifoReset,
    image_size: u32,
) -> Vec<u8> {
    let mut bytes = vec![cms.get(), reset as u8];
    bytes.extend_from_slice(&image_size.to_le_bytes());
    bytes
}

// ========================================================================
// Constants, step results and access scripts of a sequence
// ========================================================================

/// The component memory space the tests push into.
pub const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

/// An image of 1 entry.
pub const IMAGE: [u8; FIFO_ENTRY_BYTES as usize] = [1, 2, 3, 4];

/// The max transfer size the scripted device reports, so the push of
/// [`IMAGE`] writes 1 chunk.
pub const MAX_TRANSFER_ENTRY_COUNT: u32 = 1;

/// An image of 2 entries with other bytes than [`IMAGE`], so the size in
/// the `INDIRECT_FIFO_CTRL` write and the chunk writes show which image
/// the sequence pushed.
pub const FURTHER_IMAGE: [u8; 2 * FIFO_ENTRY_BYTES as usize] = [5, 6, 7, 8, 9, 10, 11, 12];

/// [`MAX_TRANSFER_ENTRY_COUNT`] in bytes, the length of each chunk the
/// push writes.
pub const MAX_TRANSFER_BYTES: usize = (MAX_TRANSFER_ENTRY_COUNT as u64 * FIFO_ENTRY_BYTES) as usize;

/// A chunk passes through the scratch buffer between the image read and
/// the FIFO write. The max transfer size limits each chunk, so every chunk
/// of [`IMAGE`] and [`FURTHER_IMAGE`] fits a buffer of the max transfer
/// size.
pub const SCRATCH_BYTES: usize = MAX_TRANSFER_BYTES;

/// `RECOVERY_CTRL` byte 2 for "do not activate". The tests write the spec
/// value as a literal, so a wrong discriminant in
/// [`RecoveryImageActivation`] fails a test.
pub const DO_NOT_ACTIVATE_BYTE: u8 = 0x0;

/// `RECOVERY_CTRL` byte 2 for "activate recovery image", as a literal for
/// the reason [`DO_NOT_ACTIVATE_BYTE`] gives.
pub const ACTIVATE_BYTE: u8 = 0xf;

/// The result of 1 [`RecoverySequence::step`] with the error type of
/// [`ScriptedDevice`].
pub type StepResult = Result<SequenceProgress, StepError<BusFault>>;

/// The result of a step that makes the next access.
pub const CONTINUE: StepResult = Ok(SequenceProgress::Continue);

/// The result of a step that reads a state the sequence waits to
/// change.
pub fn waiting(wait: SequenceWait) -> StepResult {
    Ok(SequenceProgress::Waiting(wait))
}

/// The result of a step at or after the end of the sequence with
/// `outcome`.
pub fn done(outcome: SequenceOutcome) -> StepResult {
    Ok(SequenceProgress::Done(outcome))
}

/// The result of a step that ends the sequence with `error`.
pub fn ended_with(error: SequenceError<BusFault>) -> StepResult {
    Err(StepError::Ended(error))
}

/// The error of a step whose access to `command` fails with
/// [`BusFault`].
pub fn access_failed(command: RecoveryCommand) -> SequenceError<BusFault> {
    SequenceError::Register(AgentError::Access {
        command,
        error: BusFault,
    })
}

/// The image index `value`, which the tests keep at or below
/// [`RecoveryImageIndex::MAX`].
pub fn index(value: u8) -> RecoveryImageIndex {
    RecoveryImageIndex::new(value).expect("the test index is at or below RecoveryImageIndex::MAX")
}

/// A `PROT_CAP` read of `capabilities` and `max_response_time`.
pub fn prot_cap_read_with_time(
    capabilities: Capabilities,
    max_response_time: MaxResponseTime,
) -> ExpectedRegisterAccess {
    ExpectedRegisterAccess::Read(
        RecoveryCommand::ProtCap,
        prot_cap_with_response_time(capabilities, max_response_time)
            .as_bytes()
            .to_vec(),
    )
}

/// A `RECOVERY_STATUS` read of `state` for the image at `index`.
pub fn recovery_status(state: DeviceRecoveryStatus, index: u8) -> ExpectedRegisterAccess {
    ExpectedRegisterAccess::Read(
        RecoveryCommand::RecoveryStatus,
        // Bits 4 to 7 of byte 0 carry the image index, and bits 0 to 3
        // carry the state. Byte 1 is the vendor status.
        vec![(index << 4) | state as u8, 0],
    )
}

/// The `RECOVERY_CTRL` write: the CMS in byte 0, the recovery image
/// selection 0x1 (the image in the CMS of byte 0) in byte 1, and
/// `activation` in byte 2.
pub fn recovery_ctrl_write(activation: u8) -> ExpectedRegisterAccess {
    ExpectedRegisterAccess::Write(
        RecoveryCommand::RecoveryCtrl,
        vec![CMS.get(), 0x1, activation],
    )
}

/// 1 step of a test: the access the step makes, or `None` for a step
/// without access, and the result the step returns.
pub type ScriptedStep = (Option<ExpectedRegisterAccess>, StepResult);

/// The steps from the first `PROT_CAP` read to the `DEVICE_STATUS` read
/// of `RecoveryMode`, before the read in `ReadProtCapForPush`. The
/// first read reports only the status bit, so the script fails if the
/// first read checks a push bit.
pub fn until_second_prot_cap_read() -> Vec<ScriptedStep> {
    vec![
        (
            Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
            CONTINUE,
        ),
        (
            Some(device_status_no_error(ReportedState::RecoveryMode(
                RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
            ))),
            CONTINUE,
        ),
    ]
}

/// The steps from the first `PROT_CAP` read to the second `PROT_CAP`
/// read, before the first `RECOVERY_CTRL` write. The second read reports
/// only push C-image support and FIFO CMS support, so the script fails if
/// the second read checks the device status capability again.
pub fn until_first_write() -> Vec<ScriptedStep> {
    let mut steps = until_second_prot_cap_read();
    steps.push((
        Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_PUSH)),
        CONTINUE,
    ));
    steps
}

/// The steps from the first `PROT_CAP` read to the `RECOVERY_STATUS` read
/// that requests the image at index 0.
pub fn until_request() -> Vec<ScriptedStep> {
    let mut steps = until_first_write();
    steps.extend([
        (Some(recovery_ctrl_write(DO_NOT_ACTIVATE_BYTE)), CONTINUE),
        (
            Some(device_status_no_error(ReportedState::RecoveryMode(
                RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
            ))),
            CONTINUE,
        ),
        (
            Some(recovery_status(
                DeviceRecoveryStatus::AwaitingRecoveryImage,
                0,
            )),
            CONTINUE,
        ),
    ]);
    steps
}

/// The steps of the push of `image`: the `INDIRECT_FIFO_CTRL` write, the
/// `DEVICE_STATUS` read, the readback, an `INDIRECT_FIFO_STATUS` read of
/// a FIFO that is not empty, and then for each chunk of
/// [`MAX_TRANSFER_ENTRY_COUNT`] entries 1 read of an empty FIFO, the chunk
/// write and the `DEVICE_STATUS` read that confirms the chunk. `image`
/// has a multiple of [`MAX_TRANSFER_ENTRY_COUNT`] entries, so each chunk
/// fills the max transfer size.
pub fn push_of(image: &[u8]) -> Vec<ScriptedStep> {
    let image_entry_count = FifoEntryCount::from_bytes_rounded_up(image.len() as u64)
        .expect("the test image length fits a FifoEntryCount")
        .get();
    assert!(
        image.len().is_multiple_of(MAX_TRANSFER_BYTES),
        "push_of scripts only chunks of MAX_TRANSFER_ENTRY_COUNT entries, and the image has {} bytes",
        image.len()
    );
    let mut steps = vec![
        (
            Some(ExpectedRegisterAccess::Write(
                RecoveryCommand::IndirectFifoCtrl,
                indirect_fifo_ctrl_bytes(CMS, FifoReset::Reset, image_entry_count),
            )),
            CONTINUE,
        ),
        (
            Some(device_status_no_error(ReportedState::RecoveryMode(
                RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
            ))),
            CONTINUE,
        ),
        (
            Some(ExpectedRegisterAccess::Read(
                RecoveryCommand::IndirectFifoCtrl,
                indirect_fifo_ctrl_bytes(CMS, FifoReset::Idle, image_entry_count),
            )),
            CONTINUE,
        ),
        (
            Some(indirect_fifo_status_with(
                FifoFill::NotEmpty,
                FifoRegionType::Code,
                fifo_size(FIFO_SIZE_ENTRY_COUNT),
                max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
            )),
            waiting(SequenceWait::PushImage(FifoPushWait::FifoNotEmpty)),
        ),
    ];
    for chunk in image.chunks(MAX_TRANSFER_BYTES) {
        steps.extend([
            (
                Some(indirect_fifo_status_with(
                    FifoFill::Empty,
                    FifoRegionType::Code,
                    fifo_size(FIFO_SIZE_ENTRY_COUNT),
                    max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                )),
                CONTINUE,
            ),
            (
                Some(ExpectedRegisterAccess::Write(
                    RecoveryCommand::IndirectFifoData,
                    chunk.to_vec(),
                )),
                Ok(SequenceProgress::ChunkWritten(FifoEntryCount::new(
                    MAX_TRANSFER_ENTRY_COUNT,
                ))),
            ),
            (
                Some(device_status_no_error(ReportedState::RecoveryMode(
                    RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
                ))),
                CONTINUE,
            ),
        ]);
    }
    steps
}

/// A [`RecoveryImageSource`] for the tests: the image for each listed index.
/// The first `not_ready` lookups return [`ImageLookup::NotReady`].
pub struct TestSource {
    pub images: Vec<(RecoveryImageIndex, VecImage)>,
    pub not_ready: Cell<u32>,
}

impl TestSource {
    pub fn new<'i>(images: impl IntoIterator<Item = (u8, &'i [u8])>) -> Self {
        Self {
            images: images
                .into_iter()
                .map(|(value, image)| (index(value), VecImage(image.to_vec())))
                .collect(),
            not_ready: Cell::new(0),
        }
    }
}

impl RecoveryImageSource for TestSource {
    fn image(&self, requested: RecoveryImageIndex) -> ImageLookup<'_> {
        if let Some(left) = self.not_ready.get().checked_sub(1) {
            self.not_ready.set(left);
            return ImageLookup::NotReady;
        }
        self.images
            .iter()
            .find(|(known, _)| *known == requested)
            .map_or(ImageLookup::UnknownIndex, |(_, image)| {
                ImageLookup::Ready(image)
            })
    }
}

/// The activation limit of [`TEST_BOARD`]. A test where the Device
/// requests a second image, at the next index or at the same index again,
/// needs 2 activations, and a request after the second activation ends the
/// sequence with [`SequenceError::ActivationLimit`].
pub const TEST_MAX_ACTIVATION_COUNT: MaxActivationCount = MaxActivationCount::new(2);

/// The board of the tests. A sequence from `TEST_BOARD` makes the accesses
/// that the access scripts expect.
pub const TEST_BOARD: RecoveryAgentBoardParameters = RecoveryAgentBoardParameters {
    cms: CMS,
    alignment: ImageSizeAlignment::ENTRY,
    chunk_cap: FifoChunkCap::UsableCapacity,
    max_activation_count: TEST_MAX_ACTIVATION_COUNT,
};

/// The steps of the push of `image`, the `RECOVERY_CTRL` write with the
/// activation and the `DEVICE_STATUS` read that confirms the write.
pub fn push_and_activate(image: &[u8]) -> Vec<ScriptedStep> {
    let mut steps = push_of(image);
    steps.extend([
        (
            Some(device_status_no_error(ReportedState::RecoveryPending(
                RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
            ))),
            CONTINUE,
        ),
        (Some(recovery_ctrl_write(ACTIVATE_BYTE)), CONTINUE),
        (
            Some(device_status_no_error(ReportedState::RecoveryPending(
                RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
            ))),
            CONTINUE,
        ),
    ]);
    steps
}
