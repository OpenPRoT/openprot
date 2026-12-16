// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The constants, step results, expected register accesses and access
//! scripts that the tests of the sequence share.

use super::*;
use crate::ImageLookup;

/// The component memory space the tests push into.
pub(super) const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

/// The max transfer size the scripted device reports, so the push of
/// [`IMAGE`] writes 1 chunk.
pub(super) const MAX_TRANSFER_ENTRY_COUNT: u32 = 1;

/// An image of 1 entry.
pub(super) const IMAGE: [u8; FIFO_ENTRY_BYTES as usize] = [1, 2, 3, 4];

pub(super) const IMAGE_ENTRY_COUNT: u32 = (IMAGE.len() as u64 / FIFO_ENTRY_BYTES) as u32;

/// An image of 2 entries with other bytes than [`IMAGE`], so the size in
/// the `INDIRECT_FIFO_CTRL` write and the chunk writes show which image
/// the sequence pushed.
pub(super) const FURTHER_IMAGE: [u8; 2 * FIFO_ENTRY_BYTES as usize] = [5, 6, 7, 8, 9, 10, 11, 12];

/// An image of 3 bytes, which [`FifoImagePush::new`] refuses because 3
/// bytes fill no whole FIFO entry.
pub(super) const PARTIAL_ENTRY_IMAGE: [u8; 3] = [1, 2, 3];

/// [`MAX_TRANSFER_ENTRY_COUNT`] in bytes, the length of each chunk the
/// push writes.
pub(super) const MAX_TRANSFER_BYTES: usize =
    (MAX_TRANSFER_ENTRY_COUNT as u64 * FIFO_ENTRY_BYTES) as usize;

/// A chunk passes through the scratch buffer between the image read and
/// the FIFO write. The max transfer size limits each chunk, so every chunk
/// of [`IMAGE`] and [`FURTHER_IMAGE`] fits a buffer of the max transfer
/// size.
pub(super) const SCRATCH_BYTES: usize = MAX_TRANSFER_BYTES;

/// `RECOVERY_CTRL` byte 2 for "do not activate". The tests write the spec
/// value as a literal, so a wrong discriminant in
/// [`RecoveryImageActivation`] fails a test.
pub(super) const DO_NOT_ACTIVATE_BYTE: u8 = 0x0;

/// `RECOVERY_CTRL` byte 2 for "activate recovery image", as a literal for
/// the reason [`DO_NOT_ACTIVATE_BYTE`] gives.
pub(super) const ACTIVATE_BYTE: u8 = 0xf;

// The tests build each `PROT_CAP` read from a required set, so a
// script follows a change to a set and still passes. The asserts name
// each required bit, so a bit added to or removed from a set fails the
// test build until the asserts change too.
const _: () =
    assert!(RecoverySequence::CAPABILITIES_FOR_STATUS.bits() == Capabilities::DEVICE_STATUS.bits());

const _: () = assert!(
    RecoverySequence::CAPABILITIES_FOR_PUSH.bits()
        == Capabilities::FIFO_CMS_SUPPORT
            .union(Capabilities::PUSH_C_IMAGE_SUPPORT)
            .bits()
);

/// The result of 1 [`RecoverySequence::step`] with the error type of
/// [`ScriptedDevice`].
pub(super) type StepResult = Result<SequenceProgress, StepError<BusFault>>;

/// The result of a step that makes the next access.
pub(super) const CONTINUE: StepResult = Ok(SequenceProgress::Continue);

// ========================================================================
// Step results
// ========================================================================

/// The result of a step that reads a state the sequence waits to
/// change.
pub(super) fn waiting(wait: SequenceWait) -> StepResult {
    Ok(SequenceProgress::Waiting(wait))
}

/// The result of a step at or after the end of the sequence with
/// `outcome`.
pub(super) fn done(outcome: SequenceOutcome) -> StepResult {
    Ok(SequenceProgress::Done(outcome))
}

/// The result of a step that reads `state` from a Device that failed.
pub(super) fn device_failed(state: ReportedState) -> StepResult {
    done(SequenceOutcome::DeviceFailed { state })
}

/// The result of a step after an error that ended the sequence.
pub(super) fn ended() -> StepResult {
    ended_with(SequenceError::SequenceEnded)
}

/// The result of a step that ends the sequence with `error`.
pub(super) fn ended_with(error: SequenceError<BusFault>) -> StepResult {
    Err(StepError::Ended(error))
}

/// The result of a step whose access the next step repeats.
pub(super) fn repeating(error: SequenceError<BusFault>) -> StepResult {
    Err(StepError::Repeating(error))
}

/// The error of a step whose access to `command` fails with
/// [`BusFault`].
pub(super) fn access_failed(command: RecoveryCommand) -> SequenceError<BusFault> {
    SequenceError::Register(AgentError::Access {
        command,
        error: BusFault,
    })
}

/// The error of the `RECOVERY_CTRL` write with the activation, or of
/// the `DEVICE_STATUS` read after that write, when the access to
/// `command` fails with [`BusFault`].
pub(super) fn access_failed_at_activation(command: RecoveryCommand) -> SequenceError<BusFault> {
    SequenceError::RegisterAtActivation(AgentError::Access {
        command,
        error: BusFault,
    })
}

// ========================================================================
// Expected register accesses
// ========================================================================

/// The image index `value`, which the tests keep at or below
/// [`RecoveryImageIndex::MAX`].
pub(super) fn index(value: u8) -> RecoveryImageIndex {
    RecoveryImageIndex::new(value).expect("the test index is at or below RecoveryImageIndex::MAX")
}

/// A `PROT_CAP` read of `capabilities` and `max_response_time`.
pub(super) fn prot_cap_read_with_time(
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
pub(super) fn recovery_status(state: DeviceRecoveryStatus, index: u8) -> ExpectedRegisterAccess {
    ExpectedRegisterAccess::Read(
        RecoveryCommand::RecoveryStatus,
        // Byte 0 holds the image index in bits 4 to 7 and the state in
        // bits 0 to 3. Byte 1 is the vendor status.
        vec![(index << 4) | state as u8, 0],
    )
}

/// The `RECOVERY_CTRL` write: the CMS in byte 0, the recovery image
/// selection 0x1 (the image in the CMS of byte 0) in byte 1, and
/// `activation` in byte 2.
pub(super) fn recovery_ctrl_write(activation: u8) -> ExpectedRegisterAccess {
    ExpectedRegisterAccess::Write(
        RecoveryCommand::RecoveryCtrl,
        vec![CMS.get(), 0x1, activation],
    )
}

// ========================================================================
// Access scripts
// ========================================================================

/// 1 step of a test: the access the step makes, or `None` for a step
/// without access, and the result the step returns.
pub(super) type ScriptedStep = (Option<ExpectedRegisterAccess>, StepResult);

/// The steps from the first `PROT_CAP` read to the `DEVICE_STATUS` read
/// of `RecoveryMode`, before the read in `ReadProtCapForPush`. The
/// first read reports only the status bit, so the script fails if the
/// first read checks a push bit.
pub(super) fn until_second_prot_cap_read() -> Vec<ScriptedStep> {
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
pub(super) fn until_first_write() -> Vec<ScriptedStep> {
    let mut steps = until_second_prot_cap_read();
    steps.push((
        Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_PUSH)),
        CONTINUE,
    ));
    steps
}

/// The steps from the first `PROT_CAP` read to the `RECOVERY_STATUS` read
/// that requests the image at index 0.
pub(super) fn until_request() -> Vec<ScriptedStep> {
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

/// The steps of [`until_request`] without the last step, and the
/// `RECOVERY_STATUS` read of the request that the last step makes, for a
/// test that scripts another result or another index for the read.
pub(super) fn until_request_read() -> (Vec<ScriptedStep>, Option<ExpectedRegisterAccess>) {
    let mut steps = until_request();
    let (request, _) = steps
        .pop()
        .expect("until_request ends with the RECOVERY_STATUS read of the request");
    (steps, request)
}

/// The steps of the push of [`IMAGE`].
pub(super) fn push() -> Vec<ScriptedStep> {
    push_of(&IMAGE)
}

/// The steps of the push of `image`: the `INDIRECT_FIFO_CTRL` write, the
/// `DEVICE_STATUS` read, the readback, an `INDIRECT_FIFO_STATUS` read of
/// a FIFO that is not empty, and then for each chunk of
/// [`MAX_TRANSFER_ENTRY_COUNT`] entries 1 read of an empty FIFO, the chunk
/// write and the `DEVICE_STATUS` read that confirms the chunk. `image`
/// has a multiple of [`MAX_TRANSFER_ENTRY_COUNT`] entries, so each chunk
/// fills the max transfer size.
pub(super) fn push_of(image: &[u8]) -> Vec<ScriptedStep> {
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

/// The steps of a sequence that pushes [`IMAGE`] with
/// [`FifoChunkCap::FifoSize`], ending with the `INDIRECT_FIFO_STATUS` reads
/// that report a max transfer size below the FIFO size. The step of each
/// of those reads returns [`SequenceError::Push`] with
/// [`FifoPushError::MaxTransferSizeBelowFifoSize`].
pub(super) fn max_transfer_below_fifo_size_steps() -> Vec<ScriptedStep> {
    // The steps need a max transfer size below the FIFO size, so the push
    // returns `MaxTransferSizeBelowFifoSize`.
    const _: () = assert!(MAX_TRANSFER_ENTRY_COUNT < FIFO_SIZE_ENTRY_COUNT);
    // With `FifoChunkCap::UsableCapacity`, the step that reads this empty
    // FIFO returns `SequenceProgress::Continue`, as in the steps of
    // `push()`. The error below comes only from `FifoChunkCap::FifoSize`.
    let fifo_status_step = || {
        (
            Some(indirect_fifo_status_with(
                FifoFill::Empty,
                FifoRegionType::Code,
                fifo_size(FIFO_SIZE_ENTRY_COUNT),
                max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
            )),
            repeating(SequenceError::Push(
                FifoPushError::MaxTransferSizeBelowFifoSize {
                    max_transfer_size: max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                    fifo_size: fifo_size(FIFO_SIZE_ENTRY_COUNT),
                },
            )),
        )
    };
    let mut steps = until_request();
    steps.extend(push().into_iter().take_while(|(access, _)| {
        !matches!(
            access,
            Some(ExpectedRegisterAccess::Read(
                RecoveryCommand::IndirectFifoStatus,
                _
            ))
        )
    }));
    // The second read shows that the error does not end the sequence:
    // the push stays in the phase that reads `INDIRECT_FIFO_STATUS`.
    steps.extend([fifo_status_step(), fifo_status_step()]);
    steps
}

/// The steps from the `PROT_CAP` read to the `DEVICE_STATUS` read that
/// confirms the `RECOVERY_CTRL` write with the activation.
pub(super) fn until_activation() -> Vec<ScriptedStep> {
    let mut steps = until_activation_write();
    steps.extend([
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

/// The steps from the `PROT_CAP` read to the `DEVICE_STATUS` read of
/// `RecoveryPending`, before the `RECOVERY_CTRL` write with the
/// activation.
pub(super) fn until_activation_write() -> Vec<ScriptedStep> {
    let mut steps = until_request();
    steps.extend(push());
    steps.push((
        Some(device_status_no_error(ReportedState::RecoveryPending(
            RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
        ))),
        CONTINUE,
    ));
    steps
}

/// 1 tuple per `RECOVERY_CTRL` write: the `RecoveryImageActivation` that
/// the write carries, the steps before the write, and the write.
pub(super) fn before_each_recovery_ctrl_write() -> [(
    RecoveryImageActivation,
    Vec<ScriptedStep>,
    ExpectedRegisterAccess,
); 2] {
    [
        (
            RecoveryImageActivation::DoNotActivateRecoveryImage,
            until_first_write(),
            recovery_ctrl_write(DO_NOT_ACTIVATE_BYTE),
        ),
        (
            RecoveryImageActivation::ActivateRecoveryImage,
            until_activation_write(),
            recovery_ctrl_write(ACTIVATE_BYTE),
        ),
    ]
}

// ========================================================================
// Runners
// ========================================================================

/// [`run_with`] with [`FifoChunkCap::UsableCapacity`], the default cap. A
/// test calls [`run_with`] directly only to set another cap.
pub(super) fn run(steps: impl IntoIterator<Item = ScriptedStep>) -> RecoverySequence<'static> {
    run_with(FifoChunkCap::UsableCapacity, steps)
}

/// [`sequence_with`] with [`FifoChunkCap::UsableCapacity`], the default
/// cap.
pub(super) fn default_sequence() -> RecoverySequence<'static> {
    sequence_with(FifoChunkCap::UsableCapacity)
}

/// A new sequence with `cap`, from a source with [`IMAGE`] at index 0.
pub(super) fn sequence_with(cap: FifoChunkCap) -> RecoverySequence<'static> {
    // `TestSource` has a `Cell`, so no `static` can store the source, and
    // the leak gives the `'static` borrow that the callers of `run` keep.
    let source = Box::leak(Box::new(TestSource::new([(0, IMAGE.as_slice())])));
    from_source_with(source, cap, TEST_MAX_ACTIVATION_COUNT)
}

/// Runs each step of `steps` on a new sequence for [`IMAGE`] with `cap`,
/// as [`run_sequence`] describes.
pub(super) fn run_with(
    cap: FifoChunkCap,
    steps: impl IntoIterator<Item = ScriptedStep>,
) -> RecoverySequence<'static> {
    run_sequence(sequence_with(cap), steps)
}

/// Runs each step of `steps` on `sequence`, asserts the result of each
/// step, and returns the sequence. [`ScriptedDevice`] fails the test on an
/// access that `steps` does not list, on a write with bytes other than the
/// listed bytes, and on a listed access that the sequence skips.
pub(super) fn run_sequence<'a>(
    mut sequence: RecoverySequence<'a>,
    steps: impl IntoIterator<Item = ScriptedStep>,
) -> RecoverySequence<'a> {
    let (accesses, results): (Vec<_>, Vec<_>) = steps.into_iter().unzip();
    let mut device = ScriptedDevice::new(accesses.into_iter().flatten());
    let mut scratch = [0u8; SCRATCH_BYTES];
    for (step, expected) in results.into_iter().enumerate() {
        assert_eq!(
            sequence.step(&mut device, &mut scratch),
            expected,
            "step {step}"
        );
    }
    device.assert_done();
    sequence
}

/// Returns the step for a `PROT_CAP` read of zeros. The zeros do not open
/// with `PROT_CAP_MAGIC`, so `read_prot_cap` returns
/// `ProtCapMagicMismatch`.
pub(super) fn prot_cap_that_does_not_parse() -> ScriptedStep {
    let zeros = [0; ProtCap::SIZE];
    (
        Some(ExpectedRegisterAccess::Read(
            RecoveryCommand::ProtCap,
            zeros.to_vec(),
        )),
        repeating(SequenceError::Register(AgentError::Response(
            ResponseError::ProtCapMagicMismatch([0; PROT_CAP_MAGIC.len()]),
        ))),
    )
}

/// A [`RecoveryImageSource`] for the tests: the image for each listed index.
/// The first `not_ready` lookups return [`ImageLookup::NotReady`].
pub(super) struct TestSource {
    pub(super) images: Vec<(RecoveryImageIndex, VecImage)>,
    pub(super) not_ready: Cell<u32>,
}

impl TestSource {
    pub(super) fn new<'i>(images: impl IntoIterator<Item = (u8, &'i [u8])>) -> Self {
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

/// The limit of a sequence from [`from_source`]. A test where the Device
/// requests a second image, at the next index or at the same index again,
/// needs 2 activations, and a request after the second activation ends the
/// sequence with [`SequenceError::ActivationLimit`].
pub(super) const TEST_MAX_ACTIVATION_COUNT: MaxActivationCount = MaxActivationCount::new(2);

pub(super) fn from_source(source: &TestSource) -> RecoverySequence<'_> {
    from_source_with(
        source,
        FifoChunkCap::UsableCapacity,
        TEST_MAX_ACTIVATION_COUNT,
    )
}

pub(super) fn from_source_with(
    source: &TestSource,
    cap: FifoChunkCap,
    limit: MaxActivationCount,
) -> RecoverySequence<'_> {
    RecoverySequence::new(source, CMS, ImageSizeAlignment::ENTRY, cap, limit)
}

/// The steps after an activation up to the `RECOVERY_STATUS` read that
/// requests the image at `requested`, which returns `result`.
pub(super) fn next_request(requested: u8, result: StepResult) -> Vec<ScriptedStep> {
    vec![
        (
            Some(recovery_status(
                DeviceRecoveryStatus::BootingRecoveryImage,
                0,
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
            Some(recovery_status(
                DeviceRecoveryStatus::AwaitingRecoveryImage,
                requested,
            )),
            result,
        ),
    ]
}

/// The steps of the push of `image`, the `RECOVERY_CTRL` write with the
/// activation and the `DEVICE_STATUS` read that confirms the write.
pub(super) fn push_and_activate(image: &[u8]) -> Vec<ScriptedStep> {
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
