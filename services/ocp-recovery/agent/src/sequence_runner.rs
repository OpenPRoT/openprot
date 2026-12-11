// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Starts, steps and stops 1 [`RecoverySequence`] at a time, and keeps the
//! status of the sequence between steps.

use crate::{
    ActivationCount, BoardParameters, ImageSource, RecoverySequence, RegisterAccess, SequenceError,
    SequenceOutcome, SequenceProgress,
};

/// What [`SequenceRunner::step`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerStep {
    /// No sequence runs, or the sequence has ended. `step` ran no step of the
    /// sequence and made no register access. After the next
    /// [`SequenceRunner::start`], `step` runs the first step of the new
    /// sequence.
    Idle,
    /// `step` ran 1 step of the sequence, and the step returned the
    /// [`SequenceProgress`] that `Stepped` holds.
    Stepped(SequenceProgress),
    /// `step` ran 1 step of the sequence, and the step returned an error.
    /// [`SequenceRunner::sequence_status`] returns the error in
    /// [`SequenceStatus::Repeating`] until the next step, start or stop, or
    /// in [`SequenceStatus::Ended`] until the next start or stop.
    Failed,
}

/// The status of the sequence after the last [`SequenceRunner::step`].
///
/// [`SequenceProgress`] says what 1 step did, and `SequenceStatus` holds
/// what stays true between steps: the error of the last failed step, or the
/// end of the sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceStatus<E> {
    /// The sequence has not ended. No step has run since the start, or the
    /// last step succeeded.
    Running,
    /// The last step failed and the sequence did not advance, so the next
    /// step repeats the failed step.
    Repeating(SequenceError<E>),
    /// The sequence ended, with a [`SequenceOutcome`] or with an error from
    /// the end list in the [`RecoverySequence`] doc.
    Ended(Result<SequenceOutcome, SequenceError<E>>),
}

/// Runs 1 [`RecoverySequence`] at a time through `regs`, and keeps the
/// status of the sequence until the next start or stop.
///
/// `SequenceRunner` holds what each new sequence starts with: the
/// [`ImageSource`], the scratch buffer and the [`BoardParameters`]. The
/// caller decides when a sequence starts or stops and how long to wait
/// between steps, and each [`SequenceRunner::step`] returns after at most 1
/// register access.
pub struct SequenceRunner<'a, R: RegisterAccess> {
    regs: R,
    source: &'a dyn ImageSource,
    scratch: &'a mut [u8],
    board: BoardParameters,
    /// The sequence of the last start and the status after the last step,
    /// until the next start or stop.
    run: Option<Run<'a, R::Error>>,
}

/// The sequence of [`SequenceRunner`] and the status after the last step.
struct Run<'a, E> {
    sequence: RecoverySequence<'a>,
    status: SequenceStatus<E>,
}

impl<'a, R: RegisterAccess> SequenceRunner<'a, R> {
    /// The runner that pushes the images of `source` through `regs`.
    /// `scratch` holds each chunk of the push, as in
    /// [`RecoverySequence::step`], and `board` holds the values that each
    /// sequence starts with. No sequence runs until
    /// [`SequenceRunner::start`].
    pub fn new(
        regs: R,
        source: &'a dyn ImageSource,
        scratch: &'a mut [u8],
        board: BoardParameters,
    ) -> Self {
        Self {
            regs,
            source,
            scratch,
            board,
            run: None,
        }
    }

    /// Drops any sequence of an earlier start, whether or not that sequence
    /// has ended, and builds a new sequence from the [`BoardParameters`].
    /// The next [`SequenceRunner::step`] makes the first `PROT_CAP` read of
    /// the new sequence, and the new sequence pushes each image from the
    /// first byte. `start` makes no register access.
    pub fn start(&mut self) {
        let board = self.board;
        self.run = Some(Run {
            sequence: RecoverySequence::with_source(
                self.source,
                board.cms,
                board.alignment,
                board.chunk_cap,
            )
            .with_image_limit(board.max_images),
            status: SequenceStatus::Running,
        });
    }

    /// Drops the sequence of the last start and the status of the sequence.
    /// `stop` makes no register access.
    pub fn stop(&mut self) {
        self.run = None;
    }

    /// Runs the next step of the sequence, which makes at most 1 register
    /// access, and keeps the status after the step for
    /// [`SequenceRunner::sequence_status`].
    ///
    /// `step` returns [`RunnerStep::Idle`] and makes no register access
    /// before the first start, after a stop, and after the sequence has
    /// ended. The status of an ended sequence stays until the next start or
    /// stop. A failed step returns [`RunnerStep::Failed`] and moves the
    /// error into the status, and [`SequenceRunner::sequence_status`] returns
    /// the error.
    pub fn step(&mut self) -> RunnerStep {
        let Some(run) = self.run.as_mut() else {
            return RunnerStep::Idle;
        };
        if run.sequence.has_ended() {
            return RunnerStep::Idle;
        }
        match run.sequence.step(&mut self.regs, self.scratch) {
            Ok(progress) => {
                run.status = match progress {
                    SequenceProgress::Done(outcome) => SequenceStatus::Ended(Ok(outcome)),
                    SequenceProgress::Continue
                    | SequenceProgress::ChunkWritten(_)
                    | SequenceProgress::Waiting(_) => SequenceStatus::Running,
                };
                RunnerStep::Stepped(progress)
            }
            Err(error) => {
                run.status = if run.sequence.has_ended() {
                    SequenceStatus::Ended(Err(error))
                } else {
                    SequenceStatus::Repeating(error)
                };
                RunnerStep::Failed
            }
        }
    }

    /// The status after the last step. `None` means that no sequence exists:
    /// no start has run since [`SequenceRunner::new`], or a stop has run
    /// after the last start.
    pub fn sequence_status(&self) -> Option<&SequenceStatus<R::Error>> {
        self.run.as_ref().map(|run| &run.status)
    }

    /// The [`ActivationCount`] of the sequence, `None` when no sequence
    /// exists, as for [`SequenceRunner::sequence_status`].
    pub fn activated_images(&self) -> Option<ActivationCount> {
        self.run.as_ref().map(|run| run.sequence.activation_count())
    }
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_api::regs::{
        ComponentMemorySpace, FifoEntryCount, FifoRegionType, ImageIndex, ProtocolError,
        ReasonCode, RecoveryImageActivation, RecoveryState, ReportedState, FIFO_ENTRY_BYTES,
    };
    use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};
    use zerocopy::IntoBytes;

    use super::*;
    use crate::script::{
        device_status, fifo_size, fifo_status_with, max_transfer_size, prot_cap_with_test_defaults,
        BusFault, ExpectedRegisterAccess, FifoFill, ScriptedDevice, VecImage,
        FIFO_SIZE_ENTRY_COUNT,
    };
    use crate::{
        AgentError, FifoChunkCap, FifoPushWait, ImageLookup, ImageSizeAlignment, MaxImages,
        SequenceWait,
    };

    /// The component memory space the tests push into.
    const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

    /// The max transfer size the scripted device reports, so each chunk
    /// holds 1 entry and the push of [`IMAGE`] writes more than 1 chunk.
    const MAX_TRANSFER_ENTRIES: u32 = 1;

    /// The bytes of 1 chunk of [`MAX_TRANSFER_ENTRIES`] entries.
    const CHUNK_BYTES: usize = MAX_TRANSFER_ENTRIES as usize * FIFO_ENTRY_BYTES as usize;

    /// An image of 2 chunks, so a test can start or stop the sequence after
    /// the first chunk and before the last.
    const IMAGE: [u8; 2 * CHUNK_BYTES] = [1, 2, 3, 4, 5, 6, 7, 8];

    /// The size of the scratch buffer in bytes: the FIFO size that the
    /// scripted device reports, so each chunk fits the scratch buffer.
    const SCRATCH_BYTES: usize = FIFO_SIZE_ENTRY_COUNT as usize * FIFO_ENTRY_BYTES as usize;

    /// The board of each test: the push into [`CMS`] in chunks of whole
    /// entries, up to the usable FIFO capacity.
    const BOARD: BoardParameters = BoardParameters {
        cms: CMS,
        alignment: ImageSizeAlignment::ENTRY,
        chunk_cap: FifoChunkCap::UsableCapacity,
        max_images: MaxImages::DEFAULT,
    };

    /// [`SequenceProgress::Continue`]: the register access of the step
    /// succeeded, and the next step makes the next access of the sequence.
    const CONTINUE: RunnerStep = RunnerStep::Stepped(SequenceProgress::Continue);

    const CHUNK_WRITTEN: RunnerStep = RunnerStep::Stepped(SequenceProgress::ChunkWritten(
        FifoEntryCount::new(MAX_TRANSFER_ENTRIES),
    ));

    /// Holds 1 image at image index 0 and no other image.
    struct OneImage(VecImage);

    impl ImageSource for OneImage {
        fn image(&self, index: ImageIndex) -> ImageLookup<'_> {
            if index.get() == 0 {
                ImageLookup::Ready(&self.0)
            } else {
                ImageLookup::NotHeld
            }
        }
    }

    fn prot_cap_read(capabilities: Capabilities) -> ExpectedRegisterAccess {
        ExpectedRegisterAccess::Read(
            RecoveryCommand::ProtCap,
            prot_cap_with_test_defaults(capabilities)
                .as_bytes()
                .to_vec(),
        )
    }

    fn device_status_read(state: ReportedState) -> ExpectedRegisterAccess {
        device_status(state, ProtocolError::NoError)
    }

    fn recovery_mode_ready() -> ExpectedRegisterAccess {
        device_status_read(ReportedState::RecoveryModeReady(ReasonCode::NO_FAILURE))
    }

    fn recovery_pending() -> ExpectedRegisterAccess {
        device_status_read(ReportedState::RecoveryPending(ReasonCode::NO_FAILURE))
    }

    /// A code region with the FIFO size and the max transfer size of the
    /// tests.
    fn fifo_status(fill: FifoFill) -> ExpectedRegisterAccess {
        fifo_status_with(
            fill,
            FifoRegionType::Code,
            fifo_size(FIFO_SIZE_ENTRY_COUNT),
            max_transfer_size(MAX_TRANSFER_ENTRIES),
        )
    }

    /// A `RECOVERY_CTRL` write of the CMS, image selection 0x1 (from the
    /// CMS) and `activation`.
    fn recovery_ctrl_write(activation: RecoveryImageActivation) -> ExpectedRegisterAccess {
        ExpectedRegisterAccess::Write(
            RecoveryCommand::RecoveryCtrl,
            vec![CMS.get(), 0x1, activation as u8],
        )
    }

    /// The accesses of a sequence from the first `PROT_CAP` read up to the
    /// write of the first chunk of [`IMAGE`], with the result of each step.
    ///
    /// The `INDIRECT_FIFO_CTRL` write carries reset 0x1, so the downstream
    /// device drops the FIFO entries of an earlier push. The accesses end with
    /// the first chunk because
    /// `a_start_during_a_push_drops_the_sequence_and_pushes_from_the_first_byte`
    /// and `a_start_after_a_stop_pushes_from_the_first_byte` run the accesses
    /// again after the restart, and check that the push writes the first
    /// bytes of [`IMAGE`] again.
    fn until_first_chunk() -> Vec<(ExpectedRegisterAccess, RunnerStep)> {
        let size = FifoEntryCount::from_bytes_rounded_up(IMAGE.len() as u64)
            .unwrap()
            .get()
            .to_le_bytes();
        vec![
            (
                prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS),
                CONTINUE,
            ),
            (recovery_mode_ready(), CONTINUE),
            (
                prot_cap_read(RecoverySequence::CAPABILITIES_FOR_PUSH),
                CONTINUE,
            ),
            (
                recovery_ctrl_write(RecoveryImageActivation::DoNotActivate),
                CONTINUE,
            ),
            (recovery_mode_ready(), CONTINUE),
            (
                ExpectedRegisterAccess::Read(
                    RecoveryCommand::RecoveryStatus,
                    vec![RecoveryState::AwaitingImage as u8, 0],
                ),
                CONTINUE,
            ),
            // `INDIRECT_FIFO_CTRL`: the CMS, reset 0x1 and the image size in
            // entries.
            (
                ExpectedRegisterAccess::Write(
                    RecoveryCommand::IndirectFifoCtrl,
                    [[CMS.get(), 0x1].as_slice(), &size].concat(),
                ),
                CONTINUE,
            ),
            (recovery_mode_ready(), CONTINUE),
            // The readback: the downstream device has cleared the reset byte
            // to 0x0 after the reset.
            (
                ExpectedRegisterAccess::Read(
                    RecoveryCommand::IndirectFifoCtrl,
                    [[CMS.get(), 0x0].as_slice(), &size].concat(),
                ),
                CONTINUE,
            ),
            (
                fifo_status(FifoFill::NotEmpty),
                RunnerStep::Stepped(SequenceProgress::Waiting(SequenceWait::PushImage(
                    FifoPushWait::FifoNotEmpty,
                ))),
            ),
            (fifo_status(FifoFill::Empty), CONTINUE),
            (
                ExpectedRegisterAccess::Write(
                    RecoveryCommand::IndirectFifoData,
                    IMAGE[..CHUNK_BYTES].to_vec(),
                ),
                CHUNK_WRITTEN,
            ),
        ]
    }

    /// The accesses of [`until_first_chunk`], then the push of the second
    /// chunk, the `RECOVERY_CTRL` write with activation 0xf and the
    /// `DEVICE_STATUS` read that confirms the activation.
    fn until_activation() -> Vec<(ExpectedRegisterAccess, RunnerStep)> {
        let mut steps = until_first_chunk();
        steps.extend([
            (recovery_mode_ready(), CONTINUE),
            (fifo_status(FifoFill::Empty), CONTINUE),
            (
                ExpectedRegisterAccess::Write(
                    RecoveryCommand::IndirectFifoData,
                    IMAGE[CHUNK_BYTES..].to_vec(),
                ),
                CHUNK_WRITTEN,
            ),
            (recovery_mode_ready(), CONTINUE),
            (recovery_pending(), CONTINUE),
            (
                recovery_ctrl_write(RecoveryImageActivation::Activate),
                CONTINUE,
            ),
            (recovery_pending(), CONTINUE),
        ]);
        steps
    }

    /// The accesses of a sequence for a healthy downstream device.
    fn healthy() -> [(ExpectedRegisterAccess, RunnerStep); 2] {
        [
            (
                prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS),
                CONTINUE,
            ),
            (
                device_status_read(ReportedState::Healthy),
                RunnerStep::Stepped(SequenceProgress::Done(SequenceOutcome::DeviceHealthy)),
            ),
        ]
    }

    /// A scripted device that expects the accesses of each step list in
    /// order.
    fn device<'s>(
        steps: impl IntoIterator<Item = &'s [(ExpectedRegisterAccess, RunnerStep)]>,
    ) -> ScriptedDevice {
        ScriptedDevice::new(
            steps
                .into_iter()
                .flatten()
                .map(|(access, _)| access.clone()),
        )
    }

    fn run(
        runner: &mut SequenceRunner<'_, ScriptedDevice>,
        steps: &[(ExpectedRegisterAccess, RunnerStep)],
    ) {
        for (access, result) in steps {
            assert_eq!(runner.step(), *result, "step with {access:?}");
        }
    }

    #[test]
    fn a_step_before_the_first_start_makes_no_register_access() {
        let source = OneImage(VecImage(IMAGE.to_vec()));
        let mut scratch = [0; SCRATCH_BYTES];
        let mut runner = SequenceRunner::new(device([]), &source, &mut scratch, BOARD);

        assert_eq!(runner.step(), RunnerStep::Idle);
        runner.regs.assert_done();
    }

    #[test]
    fn a_stop_during_a_push_makes_no_register_access() {
        let source = OneImage(VecImage(IMAGE.to_vec()));
        let mut scratch = [0; SCRATCH_BYTES];
        let steps = until_first_chunk();
        let mut runner =
            SequenceRunner::new(device([steps.as_slice()]), &source, &mut scratch, BOARD);

        runner.start();
        run(&mut runner, &steps);
        runner.stop();

        assert_eq!(runner.step(), RunnerStep::Idle);
        assert_eq!(runner.sequence_status(), None);
        runner.regs.assert_done();
    }

    #[test]
    fn a_start_during_a_push_drops_the_sequence_and_pushes_from_the_first_byte() {
        let source = OneImage(VecImage(IMAGE.to_vec()));
        let mut scratch = [0; SCRATCH_BYTES];
        let steps = until_first_chunk();
        let mut runner = SequenceRunner::new(
            device([steps.as_slice(), steps.as_slice()]),
            &source,
            &mut scratch,
            BOARD,
        );

        runner.start();
        run(&mut runner, &steps);
        runner.start();
        assert_eq!(runner.sequence_status(), Some(&SequenceStatus::Running));
        run(&mut runner, &steps);
        runner.regs.assert_done();
    }

    #[test]
    fn a_start_after_a_stop_pushes_from_the_first_byte() {
        let source = OneImage(VecImage(IMAGE.to_vec()));
        let mut scratch = [0; SCRATCH_BYTES];
        let steps = until_first_chunk();
        let mut runner = SequenceRunner::new(
            device([steps.as_slice(), steps.as_slice()]),
            &source,
            &mut scratch,
            BOARD,
        );

        runner.start();
        run(&mut runner, &steps);
        runner.stop();
        assert_eq!(runner.step(), RunnerStep::Idle);
        runner.start();
        run(&mut runner, &steps);
        runner.regs.assert_done();
    }

    #[test]
    fn a_step_after_the_sequence_ended_keeps_the_outcome() {
        let source = OneImage(VecImage(IMAGE.to_vec()));
        let mut scratch = [0; SCRATCH_BYTES];
        let steps = healthy();
        let mut runner =
            SequenceRunner::new(device([steps.as_slice()]), &source, &mut scratch, BOARD);

        runner.start();
        run(&mut runner, &steps);

        assert_eq!(runner.step(), RunnerStep::Idle);
        assert_eq!(
            runner.sequence_status(),
            Some(&SequenceStatus::Ended(Ok(SequenceOutcome::DeviceHealthy)))
        );
        runner.regs.assert_done();
    }

    #[test]
    fn a_start_after_the_sequence_ended_sets_the_status_to_running_and_reads_prot_cap() {
        let source = OneImage(VecImage(IMAGE.to_vec()));
        let mut scratch = [0; SCRATCH_BYTES];
        let steps = healthy();
        let first_read = &steps[..1];
        let mut runner = SequenceRunner::new(
            device([steps.as_slice(), first_read]),
            &source,
            &mut scratch,
            BOARD,
        );

        runner.start();
        run(&mut runner, &steps);
        runner.start();

        assert_eq!(runner.sequence_status(), Some(&SequenceStatus::Running));
        run(&mut runner, first_read);
        runner.regs.assert_done();
    }

    #[test]
    fn a_step_after_an_error_that_ends_the_sequence_keeps_the_error() {
        let source = OneImage(VecImage(IMAGE.to_vec()));
        let mut scratch = [0; SCRATCH_BYTES];
        let missing = Capabilities::DEVICE_STATUS;
        let steps = [(prot_cap_read(Capabilities::empty()), RunnerStep::Failed)];
        let mut runner =
            SequenceRunner::new(device([steps.as_slice()]), &source, &mut scratch, BOARD);

        runner.start();
        run(&mut runner, &steps);

        assert_eq!(runner.step(), RunnerStep::Idle);
        assert_eq!(
            runner.sequence_status(),
            Some(&SequenceStatus::Ended(Err(
                SequenceError::MissingCapabilities(missing)
            )))
        );
        runner.regs.assert_done();
    }

    #[test]
    fn a_failed_access_that_the_next_step_repeats_sets_the_status_to_repeating() {
        let source = OneImage(VecImage(IMAGE.to_vec()));
        let mut scratch = [0; SCRATCH_BYTES];
        let mut runner = SequenceRunner::new(
            ScriptedDevice::new([
                ExpectedRegisterAccess::BusFault(RecoveryCommand::ProtCap),
                prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS),
            ]),
            &source,
            &mut scratch,
            BOARD,
        );
        let fault = SequenceError::Register(AgentError::Access {
            command: RecoveryCommand::ProtCap,
            error: BusFault,
        });

        runner.start();
        assert_eq!(runner.step(), RunnerStep::Failed);
        assert_eq!(
            runner.sequence_status(),
            Some(&SequenceStatus::Repeating(fault))
        );
        // The repeated `PROT_CAP` read succeeds, and the status is `Running`
        // again.
        assert_eq!(runner.step(), CONTINUE);
        assert_eq!(runner.sequence_status(), Some(&SequenceStatus::Running));
        runner.regs.assert_done();
    }

    #[test]
    fn activated_images_counts_the_activation_until_the_next_start() {
        let source = OneImage(VecImage(IMAGE.to_vec()));
        let mut scratch = [0; SCRATCH_BYTES];
        let steps = until_activation();
        let mut runner =
            SequenceRunner::new(device([steps.as_slice()]), &source, &mut scratch, BOARD);

        runner.start();
        run(&mut runner, &steps);
        assert_eq!(runner.activated_images().map(ActivationCount::get), Some(1));
        runner.start();
        assert_eq!(runner.activated_images().map(ActivationCount::get), Some(0));
        runner.regs.assert_done();
    }

    #[test]
    fn sequence_status_with_no_sequence_returns_none() {
        let source = OneImage(VecImage(IMAGE.to_vec()));
        let mut scratch = [0; SCRATCH_BYTES];
        let mut runner = SequenceRunner::new(device([]), &source, &mut scratch, BOARD);

        assert_eq!(runner.sequence_status(), None);
        assert_eq!(runner.activated_images(), None);
        runner.start();
        assert_eq!(runner.sequence_status(), Some(&SequenceStatus::Running));
        runner.stop();
        assert_eq!(runner.sequence_status(), None);
        assert_eq!(runner.activated_images(), None);
        runner.regs.assert_done();
    }
}
