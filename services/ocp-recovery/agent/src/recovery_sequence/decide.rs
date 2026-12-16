// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoverySequence::decide`] with the [`Observation`] that the function
//! takes, the [`Transition`] that the function returns, and the [`Action`]
//! that names the access of each phase.

use openprot_ocp_recovery_api::regs::{
    DeviceRecoveryStatus, ProtCap, ProtocolError, RecoveryImageActivation, RecoveryImageIndex,
    ReportedState,
};
use openprot_ocp_recovery_api::Capabilities;

use super::{is_failure, Phase, RecoverySequence, SequenceOutcome, SequenceWait};
use crate::{
    ActivationCount, AgentError, FifoImagePush, FifoPushError, FifoPushProgress, ImageLookup,
    SequenceError, SequenceProgress, StepError,
};

/// The answer to the access that an [`Action`] names.
/// `RecoverySequence::execute` returns the answer and
/// [`RecoverySequence::decide`] reads the answer.
pub(super) enum Observation<'a, E> {
    /// A `PROT_CAP` read that parsed.
    ProtCap(ProtCap),
    /// A `DEVICE_STATUS` read that parsed.
    DeviceStatus {
        state: ReportedState,
        protocol_error: ProtocolError,
    },
    /// A `RECOVERY_STATUS` read that parsed.
    RecoveryStatus {
        state: DeviceRecoveryStatus,
        image: RecoveryImageIndex,
    },
    /// A `RECOVERY_CTRL` write that completed.
    RecoveryCtrlWritten,
    /// The register read or write of the phase failed.
    AccessFailed(AgentError<E>),
    /// A push step. For an `Err` with `failed` set to `true`, `decide` ends
    /// the sequence before `RecoverySequence::step` returns the error, so
    /// `RecoverySequence::has_ended` returns `true` after the error.
    Push {
        /// The result of [`FifoImagePush::step`].
        result: Result<FifoPushProgress, FifoPushError<E>>,
        /// [`FifoImagePush::has_failed`] after the step: `true` when this
        /// step or an earlier step ended the push with an error.
        failed: bool,
    },
    /// The answer of the image source to the lookup of `SelectImage`.
    Image(ImageLookup<'a>),
    /// `Done` and `EndedWithError` make no access. `execute` also returns
    /// `NoAccess` in `PushImage` when the sequence has no stored push, and
    /// `decide` then ends the sequence with [`SequenceError::Inconsistent`].
    NoAccess,
}

/// The register read or write, the image lookup or the push step that
/// `step` runs in a phase.
///
/// [`Phase::action`] computes the action from the phase, so the sequence
/// stores no action. The step result (`Continue`, `Waiting`, `Done` or an
/// error) is part of [`Transition`] and not an action, because `step` returns
/// the result to the caller and `execute` runs no part of the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    ReadProtCap,
    ReadDeviceStatus,
    ReadRecoveryStatus,
    /// Write `RECOVERY_CTRL` with the component memory space of the sequence,
    /// `UseRecoveryImageFromCms` and the activation.
    WriteRecoveryCtrl(RecoveryImageActivation),
    /// Look up the image for the index in the image source.
    LookUpImage(RecoveryImageIndex),
    /// Run 1 step of the stored [`FifoImagePush`].
    StepPush,
}

impl Phase {
    /// The action of a step in the phase, or `None` for `Done` and
    /// `EndedWithError`, which make no access.
    ///
    /// [`RecoverySequence::decide`] returns no action, because `step`
    /// computes the action from the next phase.
    #[must_use]
    pub(super) const fn action(self) -> Option<Action> {
        match self {
            Phase::ReadProtCap | Phase::ReadProtCapForPush => Some(Action::ReadProtCap),
            Phase::ReadDeviceStatus
            | Phase::ConfirmRecoveryCtrl(_)
            | Phase::WaitForRecoveryPending
            | Phase::ActivateReadDeviceStatus => Some(Action::ReadDeviceStatus),
            Phase::WaitForRecoveryStatus | Phase::ActivateReadRecoveryStatus => {
                Some(Action::ReadRecoveryStatus)
            }
            Phase::WriteRecoveryCtrl(activation) => Some(Action::WriteRecoveryCtrl(activation)),
            Phase::SelectImage(index) => Some(Action::LookUpImage(index)),
            Phase::PushImage => Some(Action::StepPush),
            Phase::Done(_) | Phase::EndedWithError => None,
        }
    }
}

/// The phase after a step and the result that the step returns.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Transition<E> {
    pub(super) next: Phase,
    pub(super) result: Result<SequenceProgress, StepError<E>>,
}

impl<E> Transition<E> {
    fn advance(next: Phase) -> Self {
        Self {
            next,
            result: Ok(SequenceProgress::Continue),
        }
    }

    fn wait(next: Phase, wait: SequenceWait) -> Self {
        Self {
            next,
            result: Ok(SequenceProgress::Waiting(wait)),
        }
    }

    fn done(outcome: SequenceOutcome) -> Self {
        Self {
            next: Phase::Done(outcome),
            result: Ok(SequenceProgress::Done(outcome)),
        }
    }

    /// Ends the sequence with `error`. The step returns
    /// [`StepError::Ended`] with `error`, and every later step returns `Ended`
    /// with [`SequenceError::SequenceEnded`]. `end` is the only function that
    /// builds `Ended`.
    fn end(error: SequenceError<E>) -> Self {
        Self {
            next: Phase::EndedWithError,
            result: Err(StepError::Ended(error)),
        }
    }

    /// Keeps the phase and returns `progress`, so the next step runs the
    /// action of the phase again.
    fn stay(phase: Phase, progress: SequenceProgress) -> Self {
        Self {
            next: phase,
            result: Ok(progress),
        }
    }

    /// Keeps the phase and returns [`StepError::Repeating`] with `error`, so
    /// the next step repeats the step that failed.
    fn repeat(phase: Phase, error: SequenceError<E>) -> Self {
        Self {
            next: phase,
            result: Err(StepError::Repeating(error)),
        }
    }

    /// The transition for an observation that the phase does not accept, as
    /// the [`RecoverySequence::decide`] doc and the [`Phase`] doc list. The
    /// sequence ends with [`SequenceError::Inconsistent`].
    fn inconsistent() -> Self {
        Self::end(SequenceError::Inconsistent)
    }
}

impl<'a> RecoverySequence<'a> {
    /// Returns the next phase and the result of the step for `observation`,
    /// without a register access or an image lookup.
    ///
    /// The diagram shows each transition that moves to another phase without
    /// an error. The text at an arrow is the register value, the lookup answer
    /// or the push progress for the transition:
    ///
    /// ```text
    /// ReadProtCap
    ///   | PROT_CAP sets CAPABILITIES_FOR_STATUS
    ///   v
    /// ReadDeviceStatus
    ///   | RecoveryMode
    ///   v
    /// ReadProtCapForPush
    ///   | PROT_CAP sets CAPABILITIES_FOR_PUSH
    ///   v
    /// WriteRecoveryCtrl(DoNotActivateRecoveryImage)
    ///   | write completes
    ///   v
    /// ConfirmRecoveryCtrl(DoNotActivateRecoveryImage)
    ///   | StatusPending, DeviceError, RecoveryMode or RecoveryPending
    ///   v
    /// WaitForRecoveryStatus <---------------------------------+---+
    ///   | AwaitingRecoveryImage below the activation limit    |   |
    ///   v                                                     |   |
    /// SelectImage ------------- ImageLookup::NotReady --------+   |
    ///   | ImageLookup::Ready                                      |
    ///   v                                                         |
    /// PushImage                                                   |
    ///   | FifoPushProgress::Pushed                                |
    ///   v                                                         |
    /// WaitForRecoveryPending                                      |
    ///   | RecoveryPending                                         |
    ///   v                                                         |
    /// WriteRecoveryCtrl(ActivateRecoveryImage)                    |
    ///   | write completes                                         |
    ///   v                                                         |
    /// ConfirmRecoveryCtrl(ActivateRecoveryImage)                  |
    ///   | any state but BootFailure and FatalError                |
    ///   v                                                         |
    /// ActivateReadRecoveryStatus <----------------------------+   |
    ///   | NotInRecoveryMode, AwaitingRecoveryImage            |   |
    ///   | or BootingRecoveryImage                             |   |
    ///   v                                                     |   |
    /// ActivateReadDeviceStatus -- StatusPending, DeviceError -+   |
    ///   |                         or RecoveryPending              |
    ///   +------------------------ RecoveryMode -------------------+
    /// ```
    ///
    /// The diagram leaves out the results that keep the phase, the transitions
    /// to `Done` and the transitions to `EndedWithError`. Each phase that reads
    /// `DEVICE_STATUS` or `RECOVERY_STATUS` has a transition to `Done`.
    /// [`Phase`] lists the next phase and the result for each observation.
    ///
    /// In each phase, `decide` accepts the observation variants for the action
    /// of the phase:
    /// - for the register that the phase reads or writes, `ProtCap`,
    ///   `DeviceStatus`, `RecoveryStatus` or `RecoveryCtrlWritten`, and
    ///   `AccessFailed`
    /// - `Image` after the image lookup
    /// - `Push` after the push step
    /// - `NoAccess` in `Done` and `EndedWithError`
    ///
    /// For an observation that the phase does not accept, `decide` ends the
    /// sequence with [`SequenceError::Inconsistent`].
    ///
    /// `decide` reads the phase from the `phase` parameter and not from
    /// `self.phase`, because `step` calls `decide` a second time for
    /// `SelectImage` before `step` writes `self.phase`.
    ///
    /// `decide` writes these fields of the sequence and no other:
    /// - `max_response_time`, from each `PROT_CAP` that parses
    /// - `activation_count`, raised in
    ///   `ConfirmRecoveryCtrl(ActivateRecoveryImage)` when the `DEVICE_STATUS`
    ///   read reports no protocol error
    /// - `push`, set in `SelectImage` when `FifoImagePush::new` takes the
    ///   image, and cleared on each transition to a phase other than
    ///   `PushImage`
    pub(super) fn decide<E>(
        &mut self,
        phase: Phase,
        observation: Observation<'a, E>,
    ) -> Transition<E> {
        use Observation as O;
        use RecoveryImageActivation::{ActivateRecoveryImage, DoNotActivateRecoveryImage};
        let transition = match (phase, observation) {
            // The answer to the action of the phase.
            (Phase::ReadProtCap, O::ProtCap(cap)) => {
                self.check_prot_cap(cap, Self::CAPABILITIES_FOR_STATUS, Phase::ReadDeviceStatus)
            }
            (Phase::ReadDeviceStatus, O::DeviceStatus { state, .. }) => {
                Self::read_device_status(state)
            }
            (Phase::ReadProtCapForPush, O::ProtCap(cap)) => self.check_prot_cap(
                cap,
                Self::CAPABILITIES_FOR_PUSH,
                Phase::WriteRecoveryCtrl(DoNotActivateRecoveryImage),
            ),
            (Phase::WriteRecoveryCtrl(activation), O::RecoveryCtrlWritten) => {
                Transition::advance(Phase::ConfirmRecoveryCtrl(activation))
            }
            (
                Phase::ConfirmRecoveryCtrl(activation),
                O::DeviceStatus {
                    state,
                    protocol_error,
                },
            ) => self.confirm_recovery_ctrl(activation, state, protocol_error),
            (Phase::WaitForRecoveryStatus, O::RecoveryStatus { state, image }) => {
                self.wait_for_recovery_status(state, image)
            }
            (Phase::SelectImage(index), O::Image(lookup)) => self.select_image(index, lookup),
            (Phase::PushImage, O::Push { result, failed }) => Self::push_image(result, failed),
            (Phase::WaitForRecoveryPending, O::DeviceStatus { state, .. }) => {
                Self::wait_for_recovery_pending(state)
            }
            (Phase::ActivateReadRecoveryStatus, O::RecoveryStatus { state, image }) => {
                Self::activate_read_recovery_status(state, image)
            }
            (Phase::ActivateReadDeviceStatus, O::DeviceStatus { state, .. }) => {
                Self::activate_read_device_status(state)
            }
            (Phase::Done(outcome), O::NoAccess) => Transition::done(outcome),
            (Phase::EndedWithError, O::NoAccess) => Transition::end(SequenceError::SequenceEnded),

            // A failed register access.
            (
                Phase::WriteRecoveryCtrl(ActivateRecoveryImage)
                | Phase::ConfirmRecoveryCtrl(ActivateRecoveryImage),
                O::AccessFailed(error),
            ) => Transition::end(SequenceError::RegisterAtActivation(error)),
            (Phase::ConfirmRecoveryCtrl(DoNotActivateRecoveryImage), O::AccessFailed(error)) => {
                Transition::end(error.into())
            }
            (
                Phase::ReadProtCap
                | Phase::ReadDeviceStatus
                | Phase::ReadProtCapForPush
                | Phase::WriteRecoveryCtrl(DoNotActivateRecoveryImage)
                | Phase::WaitForRecoveryStatus
                | Phase::WaitForRecoveryPending
                | Phase::ActivateReadRecoveryStatus
                | Phase::ActivateReadDeviceStatus,
                O::AccessFailed(error),
            ) => Transition::repeat(phase, error.into()),

            // An observation that the phase does not accept.
            _ => Transition::inconsistent(),
        };
        // Only `PushImage` steps the push.
        if transition.next != Phase::PushImage {
            self.push = None;
        }
        transition
    }

    // ========================================================================
    // The decision of a phase that takes more than a match arm. Each function
    // has the name of its phase, and `check_prot_cap` serves `ReadProtCap`
    // and `ReadProtCapForPush`.
    // ========================================================================

    fn check_prot_cap<E>(
        &mut self,
        cap: ProtCap,
        required: Capabilities,
        next: Phase,
    ) -> Transition<E> {
        self.max_response_time = Some(cap.max_response_time());
        let missing = required.difference(cap.capabilities());
        if !missing.is_empty() {
            return Transition::end(SequenceError::MissingCapabilities(missing));
        }
        Transition::advance(next)
    }

    fn read_device_status<E>(state: ReportedState) -> Transition<E> {
        use ReportedState as S;
        match state {
            S::DeviceHealthy | S::RunningRecoveryImage => {
                Transition::done(SequenceOutcome::DeviceHealthy)
            }
            S::RecoveryMode(_) => Transition::advance(Phase::ReadProtCapForPush),
            S::BootFailure(_) | S::FatalError => {
                Transition::done(SequenceOutcome::DeviceFailed { state })
            }
            S::StatusPending | S::DeviceError | S::RecoveryPending(_) => Transition::wait(
                Phase::ReadDeviceStatus,
                SequenceWait::ReadDeviceStatus(state),
            ),
        }
    }

    fn confirm_recovery_ctrl<E>(
        &mut self,
        activation: RecoveryImageActivation,
        state: ReportedState,
        error: ProtocolError,
    ) -> Transition<E> {
        use ReportedState as S;
        if error != ProtocolError::NoProtocolError {
            return Transition::end(SequenceError::Protocol { activation, error });
        }
        let next = match activation {
            RecoveryImageActivation::DoNotActivateRecoveryImage => Phase::WaitForRecoveryStatus,
            RecoveryImageActivation::ActivateRecoveryImage => {
                self.activation_count = self.activation_count.next();
                Phase::ActivateReadRecoveryStatus
            }
        };
        match state {
            S::BootFailure(_) | S::FatalError => {
                Transition::done(SequenceOutcome::DeviceFailed { state })
            }
            // Only the write before the first push carries
            // `DoNotActivateRecoveryImage`, so the Recovery Agent has pushed
            // no image yet.
            S::DeviceHealthy | S::RunningRecoveryImage
                if activation == RecoveryImageActivation::DoNotActivateRecoveryImage =>
            {
                Transition::done(SequenceOutcome::DeviceHealthy)
            }
            S::StatusPending
            | S::DeviceHealthy
            | S::DeviceError
            | S::RecoveryMode(_)
            | S::RecoveryPending(_)
            | S::RunningRecoveryImage => Transition::advance(next),
        }
    }

    fn wait_for_recovery_status<E>(
        &self,
        state: DeviceRecoveryStatus,
        image: RecoveryImageIndex,
    ) -> Transition<E> {
        let activated = self.activation_count != ActivationCount::NONE;
        match state {
            DeviceRecoveryStatus::AwaitingRecoveryImage => {
                if self.activation_count.get() >= self.limit.get() {
                    Transition::end(SequenceError::ActivationLimit(image))
                } else {
                    Transition::advance(Phase::SelectImage(image))
                }
            }
            // Before the first activation, the sequence waits on
            // `RecoverySuccessful` and on a failure state, as `ActivationCount`
            // describes.
            DeviceRecoveryStatus::RecoverySuccessful if activated => {
                Transition::done(SequenceOutcome::Recovered)
            }
            state if is_failure(state) && activated => {
                Transition::done(SequenceOutcome::Failed { state, image })
            }
            state => Transition::wait(
                Phase::WaitForRecoveryStatus,
                SequenceWait::WaitForRecoveryStatus { state, image },
            ),
        }
    }

    fn select_image<E>(
        &mut self,
        index: RecoveryImageIndex,
        lookup: ImageLookup<'a>,
    ) -> Transition<E> {
        let image = match lookup {
            ImageLookup::Ready(image) => image,
            ImageLookup::NotReady => {
                return Transition::wait(
                    Phase::WaitForRecoveryStatus,
                    SequenceWait::ImageNotReady(index),
                );
            }
            ImageLookup::UnknownIndex => {
                return Transition::end(SequenceError::NoImageForIndex(index));
            }
        };
        match FifoImagePush::new(image, self.cms, self.alignment, self.cap) {
            Ok(push) => {
                self.push = Some(push);
                Transition::advance(Phase::PushImage)
            }
            Err(error) => Transition::end(SequenceError::ImageSize { index, error }),
        }
    }

    fn push_image<E>(
        result: Result<FifoPushProgress, FifoPushError<E>>,
        failed: bool,
    ) -> Transition<E> {
        let phase = Phase::PushImage;
        let progress = match result {
            Ok(progress) => progress,
            // `decide` ends the sequence at the step that ends the push with
            // an error and sets `push` to `None`, so a later `PushFailed`
            // means a bug in `RecoverySequence`.
            Err(FifoPushError::PushFailed) => return Transition::inconsistent(),
            Err(error) if failed => return Transition::end(error.into()),
            Err(error) => {
                return Transition::repeat(phase, error.into());
            }
        };
        match progress {
            FifoPushProgress::Pushed => Transition::advance(Phase::WaitForRecoveryPending),
            FifoPushProgress::Waiting(wait) => {
                Transition::wait(phase, SequenceWait::PushImage(wait))
            }
            FifoPushProgress::Continue => Transition::stay(phase, SequenceProgress::Continue),
            FifoPushProgress::ChunkWritten(entry_count) => {
                Transition::stay(phase, SequenceProgress::ChunkWritten(entry_count))
            }
        }
    }

    fn wait_for_recovery_pending<E>(state: ReportedState) -> Transition<E> {
        use ReportedState as S;
        match state {
            S::RecoveryPending(_) => Transition::advance(Phase::WriteRecoveryCtrl(
                RecoveryImageActivation::ActivateRecoveryImage,
            )),
            S::BootFailure(_) | S::FatalError => {
                Transition::done(SequenceOutcome::DeviceFailed { state })
            }
            S::StatusPending
            | S::DeviceHealthy
            | S::DeviceError
            | S::RecoveryMode(_)
            | S::RunningRecoveryImage => Transition::wait(
                Phase::WaitForRecoveryPending,
                SequenceWait::WaitForRecoveryPending(state),
            ),
        }
    }

    fn activate_read_recovery_status<E>(
        state: DeviceRecoveryStatus,
        image: RecoveryImageIndex,
    ) -> Transition<E> {
        match state {
            DeviceRecoveryStatus::RecoverySuccessful => {
                Transition::done(SequenceOutcome::Recovered)
            }
            state if is_failure(state) => {
                Transition::done(SequenceOutcome::Failed { state, image })
            }
            _ => Transition::advance(Phase::ActivateReadDeviceStatus),
        }
    }

    fn activate_read_device_status<E>(state: ReportedState) -> Transition<E> {
        use ReportedState as S;
        match state {
            S::DeviceHealthy | S::RunningRecoveryImage => {
                Transition::done(SequenceOutcome::Recovered)
            }
            S::BootFailure(_) | S::FatalError => {
                Transition::done(SequenceOutcome::DeviceFailed { state })
            }
            S::RecoveryMode(_) => Transition::advance(Phase::WaitForRecoveryStatus),
            S::StatusPending | S::DeviceError | S::RecoveryPending(_) => Transition::wait(
                Phase::ActivateReadRecoveryStatus,
                SequenceWait::Activate(state),
            ),
        }
    }
}

#[cfg(test)]
mod tests;
