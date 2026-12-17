// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The constants, step results, access scripts and run helpers that only
//! the tests of the sequence share. The helpers that the `RecoveryAgent`
//! tests also run are in `crate::script`.

use super::*;

pub(super) const IMAGE_ENTRY_COUNT: u32 = (IMAGE.len() as u64 / FIFO_ENTRY_BYTES) as u32;

/// An image of 3 bytes, which [`FifoImagePush::new`] refuses because 3
/// bytes fill no whole FIFO entry.
pub(super) const PARTIAL_ENTRY_IMAGE: [u8; 3] = [1, 2, 3];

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

// ========================================================================
// Step results
// ========================================================================

/// The result of a step that reads `state` from a Device that failed.
pub(super) fn device_failed(state: ReportedState) -> StepResult {
    done(SequenceOutcome::DeviceFailed { state })
}

/// The result of a step after an error that ended the sequence.
pub(super) fn ended() -> StepResult {
    ended_with(SequenceError::SequenceEnded)
}

/// The result of a step whose access the next step repeats.
pub(super) fn repeating(error: SequenceError<BusFault>) -> StepResult {
    Err(StepError::Repeating(error))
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
// Access scripts
// ========================================================================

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

pub(super) fn from_source(source: &TestSource) -> RecoverySequence<'_> {
    from_source_with(
        source,
        TEST_BOARD.chunk_cap,
        TEST_BOARD.max_activation_count,
    )
}

pub(super) fn from_source_with(
    source: &TestSource,
    cap: FifoChunkCap,
    limit: MaxActivationCount,
) -> RecoverySequence<'_> {
    RecoverySequence::new(source, TEST_BOARD.cms, TEST_BOARD.alignment, cap, limit)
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
