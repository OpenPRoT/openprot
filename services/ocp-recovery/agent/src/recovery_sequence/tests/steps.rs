// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The constants, step results, expected register accesses and access
//! scripts that the tests of the sequence share.

use super::*;

/// The component memory space the tests push into.
pub(super) const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

/// The max transfer size the scripted device reports, so the push of
/// [`IMAGE`] writes 1 chunk.
pub(super) const MAX_TRANSFER_ENTRY_COUNT: u32 = 1;

/// An image of 1 entry.
pub(super) const IMAGE: [u8; FIFO_ENTRY_BYTES as usize] = [1, 2, 3, 4];

pub(super) const IMAGE_ENTRY_COUNT: u32 = (IMAGE.len() as u64 / FIFO_ENTRY_BYTES) as u32;

/// Room for the whole of [`IMAGE`], so the scratch buffer caps no chunk.
pub(super) const SCRATCH_BYTES: usize = IMAGE.len();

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

/// The result of a step that makes the next access.
pub(super) const CONTINUE: Result<SequenceProgress, SequenceError<BusFault>> =
    Ok(SequenceProgress::Continue);

// ========================================================================
// Step results
// ========================================================================

/// The result of a step that reads a state the sequence waits to
/// change.
pub(super) fn waiting(wait: SequenceWait) -> Result<SequenceProgress, SequenceError<BusFault>> {
    Ok(SequenceProgress::Waiting(wait))
}

/// The result of a step at or after the end of the sequence with
/// `outcome`.
pub(super) fn done(outcome: SequenceOutcome) -> Result<SequenceProgress, SequenceError<BusFault>> {
    Ok(SequenceProgress::Done(outcome))
}

/// The result of a step that reads `state` from a Device that failed.
pub(super) fn device_failed(
    state: ReportedState,
) -> Result<SequenceProgress, SequenceError<BusFault>> {
    done(SequenceOutcome::DeviceFailed { state })
}

/// The result of a step after an error that ended the sequence.
pub(super) fn ended() -> Result<SequenceProgress, SequenceError<BusFault>> {
    Err(SequenceError::SequenceEnded)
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
pub(super) type ScriptedStep = (
    Option<ExpectedRegisterAccess>,
    Result<SequenceProgress, SequenceError<BusFault>>,
);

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

/// The steps of the push of [`IMAGE`]: the `INDIRECT_FIFO_CTRL` write,
/// the `DEVICE_STATUS` read, the readback, an `INDIRECT_FIFO_STATUS`
/// read of a FIFO that is not empty and 1 of an empty FIFO, the chunk
/// write and the `DEVICE_STATUS` read that confirms the chunk.
pub(super) fn push() -> Vec<ScriptedStep> {
    vec![
        (
            Some(ExpectedRegisterAccess::Write(
                RecoveryCommand::IndirectFifoCtrl,
                indirect_fifo_ctrl_bytes(CMS, FifoReset::Reset, IMAGE_ENTRY_COUNT),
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
                indirect_fifo_ctrl_bytes(CMS, FifoReset::Idle, IMAGE_ENTRY_COUNT),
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
                IMAGE.to_vec(),
            )),
            Ok(SequenceProgress::ChunkWritten(FifoEntryCount::new(
                IMAGE_ENTRY_COUNT,
            ))),
        ),
        (
            Some(device_status_no_error(ReportedState::RecoveryMode(
                RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
            ))),
            CONTINUE,
        ),
    ]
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

/// A new sequence for [`IMAGE`] with `cap`.
pub(super) fn sequence_with(cap: FifoChunkCap) -> RecoverySequence<'static> {
    static IMAGE_SOURCE: LazyLock<VecImage> = LazyLock::new(|| VecImage(IMAGE.to_vec()));
    RecoverySequence::new(&*IMAGE_SOURCE, CMS, ImageSizeAlignment::ENTRY, cap)
        .expect("the test image holds whole entries")
}

/// Runs each step of `steps` on a new sequence for [`IMAGE`] with `cap`,
/// checks the result of each step, fails the test on an access `steps`
/// does not list, and returns the sequence.
pub(super) fn run_with(
    cap: FifoChunkCap,
    steps: impl IntoIterator<Item = ScriptedStep>,
) -> RecoverySequence<'static> {
    let mut sequence = sequence_with(cap);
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
        Err(SequenceError::Register(AgentError::Response(
            ResponseError::ProtCapMagicMismatch([0; PROT_CAP_MAGIC.len()]),
        ))),
    )
}
