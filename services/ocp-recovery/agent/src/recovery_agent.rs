// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoveryAgent`], and the [`AgentStep`] and [`SequenceStatus`] that
//! [`RecoveryAgent`] reports to the caller.

use openprot_ocp_recovery_api::regs::FIFO_ENTRY_BYTES;

use crate::{
    ActivationCount, RecoveryAgentBoardParameters, RecoveryImageSource, RecoverySequence,
    RegisterAccess, SequenceError, SequenceOutcome, SequenceProgress, StepError,
};
#[cfg(doc)]
use crate::{FifoChunkCap, FifoImagePush, FifoPushError};

/// What [`RecoveryAgent::step`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStep {
    /// No sequence runs, or the sequence has ended. `step` ran no step of the
    /// sequence and made no register access. After the next
    /// [`RecoveryAgent::start`], `step` runs the first step of the new
    /// sequence.
    Idle,
    /// `step` ran 1 step of the sequence, and the step returned the
    /// [`SequenceProgress`] that `Stepped` carries.
    Stepped(SequenceProgress),
    /// `step` ran 1 step of the sequence, and the step returned an error.
    /// The caller reads [`RecoveryAgent::sequence_status`]:
    /// [`SequenceStatus::Repeating`] means that the next step repeats the
    /// step that failed, and [`SequenceStatus::Ended`] means that every
    /// later step returns [`AgentStep::Idle`] until the next start.
    Error,
}

/// The status of the sequence after the last [`RecoveryAgent::step`].
///
/// [`SequenceProgress`] says what 1 step did, and `SequenceStatus` keeps
/// what stays true between steps: the error of the last failed step, or the
/// end of the sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceStatus<E> {
    /// The sequence has not ended. No step has run since the start, or the
    /// last step succeeded.
    Running,
    /// The last step returned [`StepError::Repeating`] with the error, so the
    /// next step repeats the step that failed.
    Repeating(SequenceError<E>),
    /// The sequence ended, with a [`SequenceOutcome`] or with the error of a
    /// step that returned [`StepError::Ended`].
    Ended(Result<SequenceOutcome, SequenceError<E>>),
}

/// Starts, steps and stops 1 [`RecoverySequence`] at a time for the OCP
/// Recovery Agent role, and keeps the status of the sequence between steps.
/// A caller such as the Recovery Agent process decides when each method
/// runs.
///
/// [`RecoveryAgent::new`] takes the bus access `regs`, the
/// [`RecoveryImageSource`] and the [`RecoveryAgentBoardParameters`].
/// `MAX_CHUNK_BYTES` caps the length of each chunk of the push, as
/// [`RecoveryAgent::new`] describes. `RecoveryAgent` holds a scratch buffer of
/// `MAX_CHUNK_BYTES` bytes for the chunk, so `MAX_CHUNK_BYTES` adds to the size
/// of `RecoveryAgent`.
/// [`RecoveryAgent::start`] builds each new sequence from the image source
/// and the board parameters. The caller runs the loop around
/// [`RecoveryAgent::step`], decides how long to wait between steps, and
/// bounds the steps. Each `step` returns after at most 1 register access.
///
/// `RecoveryAgent` borrows the image source as a `&dyn RecoveryImageSource`
/// without a `Sync` bound, so `RecoveryAgent` is not `Send`, and the task
/// that builds `RecoveryAgent` runs every step.
///
/// # Examples
///
/// The caller builds `RecoveryAgent`, starts a sequence, then calls
/// [`RecoveryAgent::step`] until `step` returns [`AgentStep::Idle`], and
/// bounds the step count. After a start, `step` returns `Idle` only after
/// the sequence has ended, and [`RecoveryAgent::sequence_status`] then
/// returns [`SequenceStatus::Ended`].
///
/// ```
/// # use openprot_ocp_recovery_agent::{
/// #     AgentStep, MaxActivationCount, RecoveryAgent, RecoveryAgentBoardParameters,
/// #     RecoveryImageSource, RegisterAccess, SequenceOutcome, SequenceProgress, SequenceStatus,
/// # };
/// # use openprot_ocp_recovery_api::regs::ComponentMemorySpace;
/// /// The cap on the length of each chunk of the push, 64 FIFO entries of 4
/// /// bytes.
/// const MAX_CHUNK_BYTES: usize = 256;
///
/// /// The component memory space that receives each image.
/// const CMS: ComponentMemorySpace = ComponentMemorySpace::new(0);
///
/// /// 1 activation for the image that the Device of the board boots from,
/// /// plus 1 for a repeated request for the image.
/// const MAX_ACTIVATIONS: MaxActivationCount = MaxActivationCount::new(2);
///
/// /// The most steps `run` makes before it returns `None`.
/// const MAX_STEP_COUNT: u32 = 10_000;
///
/// /// Builds the `RecoveryAgent` of the board, with the defaults of
/// /// `RecoveryAgentBoardParameters` and `MAX_ACTIVATIONS`.
/// fn build<R: RegisterAccess>(
///     regs: R,
///     source: &dyn RecoveryImageSource,
/// ) -> RecoveryAgent<'_, R, MAX_CHUNK_BYTES> {
///     let board = RecoveryAgentBoardParameters::with_defaults(CMS, MAX_ACTIVATIONS);
///     RecoveryAgent::new(regs, source, board)
/// }
///
/// /// Starts a sequence on `agent` and returns the outcome of the sequence.
/// /// `None` means that the sequence ended with an error, which
/// /// `sequence_status` returns, or did not end within `MAX_STEP_COUNT`
/// /// steps.
/// fn run<R: RegisterAccess>(
///     agent: &mut RecoveryAgent<'_, R, MAX_CHUNK_BYTES>,
/// ) -> Option<SequenceOutcome> {
///     agent.start();
///     for _ in 0..MAX_STEP_COUNT {
///         match agent.step() {
///             AgentStep::Idle => {
///                 let Some(SequenceStatus::Ended(Ok(outcome))) = agent.sequence_status() else {
///                     return None;
///                 };
///                 return Some(*outcome);
///             }
///             // A real caller waits before the next step, for example on a
///             // timer.
///             AgentStep::Stepped(SequenceProgress::Waiting(_)) => {}
///             AgentStep::Stepped(_) => {}
///             // `sequence_status` returns the error. After `Repeating` the
///             // next step repeats the step, and after `Ended` the next
///             // step returns `Idle`.
///             AgentStep::Error => {}
///         }
///     }
///     None
/// }
/// ```
pub struct RecoveryAgent<'a, R: RegisterAccess, const MAX_CHUNK_BYTES: usize> {
    regs: R,
    source: &'a dyn RecoveryImageSource,
    /// A push step fills `scratch` with 1 chunk of the image and writes the
    /// chunk to `INDIRECT_FIFO_DATA` before the step returns, so no later
    /// step reads the bytes.
    scratch: [u8; MAX_CHUNK_BYTES],
    board: RecoveryAgentBoardParameters,
    /// The sequence of the last start and the status after the last step,
    /// until the next start or stop.
    started: Option<StartedSequence<'a, R::Error>>,
}

/// The sequence of [`RecoveryAgent`] and the status after the last step.
struct StartedSequence<'a, E> {
    sequence: RecoverySequence<'a>,
    status: SequenceStatus<E>,
}

impl<'a, R: RegisterAccess, const MAX_CHUNK_BYTES: usize> RecoveryAgent<'a, R, MAX_CHUNK_BYTES> {
    /// Fails the build for a `MAX_CHUNK_BYTES` below 1 FIFO entry, because
    /// each chunk of the push is at least 1 entry, and for a `MAX_CHUNK_BYTES`
    /// above [`RegisterAccess::MAX_WRITE_PAYLOAD_BYTES`] of `R`, because the
    /// push writes each chunk in 1 write. [`RecoveryAgent::new`] reads
    /// `MAX_CHUNK_BYTES_CHECK`, so the compiler evaluates the asserts for each
    /// `R` and `MAX_CHUNK_BYTES` that a caller picks.
    const MAX_CHUNK_BYTES_CHECK: () = {
        assert!(
            MAX_CHUNK_BYTES as u64 >= FIFO_ENTRY_BYTES,
            "MAX_CHUNK_BYTES of RecoveryAgent is below 1 FIFO entry"
        );
        assert!(
            MAX_CHUNK_BYTES <= R::MAX_WRITE_PAYLOAD_BYTES,
            "MAX_CHUNK_BYTES of RecoveryAgent is above MAX_WRITE_PAYLOAD_BYTES of R"
        );
    };

    /// The `RecoveryAgent` that pushes the images of `source` through `regs`.
    /// `board` sets the values that each sequence starts with. No sequence
    /// runs until [`RecoveryAgent::start`].
    ///
    /// `MAX_CHUNK_BYTES` caps the length in bytes of each chunk of the push,
    /// and `RecoveryAgent` holds a scratch buffer of `MAX_CHUNK_BYTES` bytes
    /// for the chunk. The build fails for a `MAX_CHUNK_BYTES` below 1 FIFO
    /// entry ([`FIFO_ENTRY_BYTES`] bytes) or above
    /// [`RegisterAccess::MAX_WRITE_PAYLOAD_BYTES`] of `R`. A chunk holds only
    /// whole FIFO entries, so the push rounds `MAX_CHUNK_BYTES` down to a
    /// whole number of entries. A larger `MAX_CHUNK_BYTES` makes longer
    /// chunks, up to the chunk limit of the push.
    ///
    /// When a chunk is longer than the maximum write length that the Device
    /// reports at run time, the write of the chunk fails and ends the
    /// sequence: the step returns [`AgentStep::Error`], and
    /// [`RecoveryAgent::sequence_status`] returns [`SequenceStatus::Ended`].
    /// With [`FifoChunkCap::FifoSize`] and a `MAX_CHUNK_BYTES` below the FIFO
    /// size that the Device reports, the step that would write the first
    /// chunk returns `AgentStep::Error`, and each step after that step
    /// returns `AgentStep::Error` too. `sequence_status` returns
    /// [`SequenceStatus::Repeating`] with
    /// [`FifoPushError::ScratchBelowFifoSize`] until the caller stops the
    /// sequence.
    ///
    /// ```compile_fail,E0080
    /// # use openprot_ocp_recovery_agent::{
    /// #     ImageLookup, MaxActivationCount, RecoveryAgent, RecoveryAgentBoardParameters,
    /// #     RecoveryImageSource, RegisterAccess,
    /// # };
    /// # use openprot_ocp_recovery_api::{RecoveryCommand, SMBUS_MAX_DATA_PAYLOAD};
    /// # use openprot_ocp_recovery_api::regs::{ComponentMemorySpace, RecoveryImageIndex};
    /// # struct Bus;
    /// # impl RegisterAccess for Bus {
    /// #     type Error = ();
    /// #     // An SMBus write limit, above a `MAX_CHUNK_BYTES` of 3, so only the
    /// #     // assert for 1 FIFO entry fails.
    /// #     const MAX_WRITE_PAYLOAD_BYTES: usize = SMBUS_MAX_DATA_PAYLOAD;
    /// #     fn write(&mut self, _: RecoveryCommand, _: &[u8]) -> Result<(), ()> {
    /// #         Ok(())
    /// #     }
    /// #     fn read<T>(
    /// #         &mut self,
    /// #         _: RecoveryCommand,
    /// #         parse: impl FnOnce(&[u8]) -> T,
    /// #     ) -> Result<T, ()> {
    /// #         Ok(parse(&[]))
    /// #     }
    /// # }
    /// # struct NoImages;
    /// # impl RecoveryImageSource for NoImages {
    /// #     fn image(&self, _: RecoveryImageIndex) -> ImageLookup<'_> {
    /// #         ImageLookup::UnknownIndex
    /// #     }
    /// # }
    /// let board = RecoveryAgentBoardParameters::with_defaults(
    ///     ComponentMemorySpace::new(0),
    ///     MaxActivationCount::new(1),
    /// );
    /// // A `MAX_CHUNK_BYTES` of 3, below 1 FIFO entry.
    /// let _agent: RecoveryAgent<'_, Bus, 3> = RecoveryAgent::new(Bus, &NoImages, board);
    /// ```
    ///
    /// ```compile_fail,E0080
    /// # use openprot_ocp_recovery_agent::{
    /// #     ImageLookup, MaxActivationCount, RecoveryAgent, RecoveryAgentBoardParameters,
    /// #     RecoveryImageSource, RegisterAccess,
    /// # };
    /// # use openprot_ocp_recovery_api::RecoveryCommand;
    /// # use openprot_ocp_recovery_api::regs::{
    /// #     ComponentMemorySpace, RecoveryImageIndex, FIFO_ENTRY_BYTES,
    /// # };
    /// # struct Bus;
    /// # impl RegisterAccess for Bus {
    /// #     type Error = ();
    /// #     // A transport that writes at most 1 FIFO entry.
    /// #     const MAX_WRITE_PAYLOAD_BYTES: usize = FIFO_ENTRY_BYTES as usize;
    /// #     fn write(&mut self, _: RecoveryCommand, _: &[u8]) -> Result<(), ()> {
    /// #         Ok(())
    /// #     }
    /// #     fn read<T>(
    /// #         &mut self,
    /// #         _: RecoveryCommand,
    /// #         parse: impl FnOnce(&[u8]) -> T,
    /// #     ) -> Result<T, ()> {
    /// #         Ok(parse(&[]))
    /// #     }
    /// # }
    /// # struct NoImages;
    /// # impl RecoveryImageSource for NoImages {
    /// #     fn image(&self, _: RecoveryImageIndex) -> ImageLookup<'_> {
    /// #         ImageLookup::UnknownIndex
    /// #     }
    /// # }
    /// let board = RecoveryAgentBoardParameters::with_defaults(
    ///     ComponentMemorySpace::new(0),
    ///     MaxActivationCount::new(1),
    /// );
    /// // A `MAX_CHUNK_BYTES` of 2 FIFO entries, above the write limit of `Bus`.
    /// let _agent: RecoveryAgent<'_, Bus, { 2 * FIFO_ENTRY_BYTES as usize }> =
    ///     RecoveryAgent::new(Bus, &NoImages, board);
    /// ```
    pub fn new(
        regs: R,
        source: &'a dyn RecoveryImageSource,
        board: RecoveryAgentBoardParameters,
    ) -> Self {
        let () = Self::MAX_CHUNK_BYTES_CHECK;
        Self {
            regs,
            source,
            scratch: [0; MAX_CHUNK_BYTES],
            board,
            started: None,
        }
    }

    /// Drops any sequence of an earlier start, whether or not that sequence
    /// has ended, and builds a new sequence from the
    /// [`RecoveryAgentBoardParameters`].
    /// The next [`RecoveryAgent::step`] makes the first `PROT_CAP` read of
    /// the new sequence, and the new sequence pushes each image from the
    /// first byte. The new sequence counts activations from 0, so each
    /// `start` allows [`MaxActivationCount`] activations again. `start` makes
    /// no register access. [`RecoveryAgent::stop`] drops the sequence that
    /// `start` builds.
    ///
    /// [`MaxActivationCount`]: crate::MaxActivationCount
    pub fn start(&mut self) {
        // The pattern names each field, so the build fails for a new field
        // of `RecoveryAgent` until the patterns in `start` and `stop` name
        // the field. A value of 1 sequence belongs in `StartedSequence`,
        // which `start` replaces as a whole.
        let Self {
            regs: _,
            source,
            scratch: _,
            board,
            started,
        } = self;
        *started = Some(StartedSequence {
            sequence: RecoverySequence::new(
                *source,
                board.cms,
                board.alignment,
                board.chunk_cap,
                board.max_activation_count,
            ),
            status: SequenceStatus::Running,
        });
    }

    /// Drops the sequence of the last [`RecoveryAgent::start`] and the status
    /// of the sequence, so [`RecoveryAgent::sequence_status`] returns `None`
    /// after `stop`. A caller that needs the end status of the sequence reads
    /// `sequence_status` before `stop`. `stop` makes no register access, so
    /// the Device keeps the FIFO entries of a stopped push until the
    /// `INDIRECT_FIFO_CTRL` write of the next push resets the FIFO.
    pub fn stop(&mut self) {
        // The pattern names each field, as in `RecoveryAgent::start`.
        let Self {
            regs: _,
            source: _,
            scratch: _,
            board: _,
            started,
        } = self;
        *started = None;
    }

    /// Runs the next step of the sequence, which makes at most 1 register
    /// access, and keeps the status after the step for
    /// [`RecoveryAgent::sequence_status`].
    ///
    /// `step` returns [`AgentStep::Idle`] and makes no register access
    /// before the first start, after a stop, and after the sequence has
    /// ended. The status of an ended sequence stays until the next start or
    /// stop.
    ///
    /// A failed step returns [`AgentStep::Error`] and stores the error in the
    /// status, so the caller reads [`RecoveryAgent::sequence_status`] after
    /// `Error`. With [`SequenceStatus::Repeating`] the next step repeats the
    /// step that failed. `step` counts no repeats, so the caller bounds the
    /// repeats or the time they take. With [`SequenceStatus::Ended`] every
    /// later step returns `Idle` until the next start.
    pub fn step(&mut self) -> AgentStep {
        let Some(started) = self.started.as_mut() else {
            return AgentStep::Idle;
        };
        if matches!(started.status, SequenceStatus::Ended(_)) {
            return AgentStep::Idle;
        }
        match started.sequence.step(&mut self.regs, &mut self.scratch) {
            Ok(progress) => {
                started.status = match progress {
                    SequenceProgress::Done(outcome) => SequenceStatus::Ended(Ok(outcome)),
                    SequenceProgress::Continue
                    | SequenceProgress::ChunkWritten(_)
                    | SequenceProgress::Waiting(_) => SequenceStatus::Running,
                };
                AgentStep::Stepped(progress)
            }
            Err(StepError::Ended(error)) => {
                started.status = SequenceStatus::Ended(Err(error));
                AgentStep::Error
            }
            Err(StepError::Repeating(error)) => {
                started.status = SequenceStatus::Repeating(error);
                AgentStep::Error
            }
        }
    }

    /// The status after the last step. `None` means that no sequence exists:
    /// no start has run since [`RecoveryAgent::new`], or a stop has run
    /// after the last start.
    pub fn sequence_status(&self) -> Option<&SequenceStatus<R::Error>> {
        self.started.as_ref().map(|started| &started.status)
    }

    /// The [`ActivationCount`] of the sequence, `None` when no sequence
    /// exists, as for [`RecoveryAgent::sequence_status`].
    pub fn activation_count(&self) -> Option<ActivationCount> {
        self.started
            .as_ref()
            .map(|started| started.sequence.activation_count())
    }
}

#[cfg(test)]
mod tests;
