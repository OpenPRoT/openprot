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
    /// The result of [`FifoImagePush::step`], and `failed` from
    /// [`FifoImagePush::has_failed`] after the step. A failed push returns
    /// `PushFailed` from every later step, so `decide` ends the sequence
    /// when `failed` is true.
    Push {
        result: Result<FifoPushProgress, FifoPushError<E>>,
        failed: bool,
    },
    /// The answer of the image source to the lookup of `SelectImage`.
    Image(ImageLookup<'a>),
    /// `Done` and `EndedWithError` make no access. `execute` also returns
    /// `NoAccess` in `PushImage` when the sequence has no stored push, and
    /// `decide` then ends the sequence as [`SequenceError::SequenceEnded`]
    /// describes.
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

    /// Keeps the phase and returns `result`, so the next step runs the
    /// action of the phase again.
    fn stay(phase: Phase, result: Result<SequenceProgress, StepError<E>>) -> Self {
        Self {
            next: phase,
            result,
        }
    }

    /// The transition for an observation variant that the phase does not
    /// accept, as [`RecoverySequence::decide`] lists. The sequence ends with
    /// [`SequenceError::SequenceEnded`].
    fn unexpected() -> Self {
        Self::end(SequenceError::SequenceEnded)
    }
}

impl<'a> RecoverySequence<'a> {
    /// Returns the next phase and the result of the step for `observation`,
    /// without a register access or an image lookup.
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
    /// For any other variant, `decide` ends the sequence as
    /// [`SequenceError::SequenceEnded`] describes.
    ///
    /// `decide` reads the phase from the `phase` parameter and not from
    /// `self.phase`, because `step` calls `decide` a second time for
    /// `SelectImage` before `step` writes `self.phase`.
    ///
    /// [`Phase`] lists the next phase and the result for each observation.
    /// `decide` writes these fields of the sequence and no other:
    /// - `max_response_time`, from each `PROT_CAP` that parses
    /// - `activation_count`, raised in
    ///   `ConfirmRecoveryCtrl(ActivateRecoveryImage)` when the `DEVICE_STATUS`
    ///   read reports no protocol error
    /// - `push`, set in `SelectImage` when `FifoImagePush::new` takes the
    ///   image
    pub(super) fn decide<E>(
        &mut self,
        phase: Phase,
        observation: Observation<'a, E>,
    ) -> Transition<E> {
        use ReportedState as S;
        match phase {
            Phase::ReadProtCap => match observation {
                Observation::ProtCap(cap) => {
                    self.check_prot_cap(cap, Self::CAPABILITIES_FOR_STATUS, Phase::ReadDeviceStatus)
                }
                Observation::AccessFailed(error) => Transition::stay(phase, Err(error.into())),
                Observation::DeviceStatus { .. }
                | Observation::RecoveryStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::Push { .. }
                | Observation::Image(_)
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::ReadDeviceStatus => match observation {
                Observation::DeviceStatus { state, .. } => match state {
                    S::DeviceHealthy | S::RunningRecoveryImage => {
                        Transition::done(SequenceOutcome::DeviceHealthy)
                    }
                    S::RecoveryMode(_) => Transition::advance(Phase::ReadProtCapForPush),
                    S::BootFailure(_) | S::FatalError => {
                        Transition::done(SequenceOutcome::DeviceFailed { state })
                    }
                    S::StatusPending | S::DeviceError | S::RecoveryPending(_) => {
                        Transition::wait(phase, SequenceWait::ReadDeviceStatus(state))
                    }
                },
                Observation::AccessFailed(error) => Transition::stay(phase, Err(error.into())),
                Observation::ProtCap(_)
                | Observation::RecoveryStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::Push { .. }
                | Observation::Image(_)
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::ReadProtCapForPush => match observation {
                Observation::ProtCap(cap) => self.check_prot_cap(
                    cap,
                    Self::CAPABILITIES_FOR_PUSH,
                    Phase::WriteRecoveryCtrl(RecoveryImageActivation::DoNotActivateRecoveryImage),
                ),
                Observation::AccessFailed(error) => Transition::stay(phase, Err(error.into())),
                Observation::DeviceStatus { .. }
                | Observation::RecoveryStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::Push { .. }
                | Observation::Image(_)
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::WriteRecoveryCtrl(activation) => match observation {
                Observation::RecoveryCtrlWritten => {
                    Transition::advance(Phase::ConfirmRecoveryCtrl(activation))
                }
                Observation::AccessFailed(error) => match activation {
                    RecoveryImageActivation::DoNotActivateRecoveryImage => {
                        Transition::stay(phase, Err(error.into()))
                    }
                    RecoveryImageActivation::ActivateRecoveryImage => {
                        Transition::end(SequenceError::RegisterAtActivation(error))
                    }
                },
                Observation::ProtCap(_)
                | Observation::DeviceStatus { .. }
                | Observation::RecoveryStatus { .. }
                | Observation::Push { .. }
                | Observation::Image(_)
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::ConfirmRecoveryCtrl(activation) => match observation {
                Observation::DeviceStatus {
                    state,
                    protocol_error,
                } => self.confirm_recovery_ctrl(activation, state, protocol_error),
                Observation::AccessFailed(error) => Transition::end(match activation {
                    RecoveryImageActivation::DoNotActivateRecoveryImage => error.into(),
                    RecoveryImageActivation::ActivateRecoveryImage => {
                        SequenceError::RegisterAtActivation(error)
                    }
                }),
                Observation::ProtCap(_)
                | Observation::RecoveryStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::Push { .. }
                | Observation::Image(_)
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::WaitForRecoveryStatus => match observation {
                Observation::RecoveryStatus { state, image } => {
                    self.wait_for_recovery_status(state, image)
                }
                Observation::AccessFailed(error) => Transition::stay(phase, Err(error.into())),
                Observation::ProtCap(_)
                | Observation::DeviceStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::Push { .. }
                | Observation::Image(_)
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::SelectImage(index) => match observation {
                Observation::Image(ImageLookup::Ready(image)) => {
                    match FifoImagePush::new(image, self.cms, self.alignment, self.cap) {
                        Ok(push) => {
                            self.push = Some(push);
                            Transition::advance(Phase::PushImage)
                        }
                        Err(error) => Transition::end(SequenceError::ImageSize { index, error }),
                    }
                }
                Observation::Image(ImageLookup::NotReady) => Transition::wait(
                    Phase::WaitForRecoveryStatus,
                    SequenceWait::ImageNotReady(index),
                ),
                Observation::Image(ImageLookup::UnknownIndex) => {
                    Transition::end(SequenceError::NoImageForIndex(index))
                }
                Observation::ProtCap(_)
                | Observation::DeviceStatus { .. }
                | Observation::RecoveryStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::AccessFailed(_)
                | Observation::Push { .. }
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::PushImage => match observation {
                Observation::Push {
                    result: Ok(FifoPushProgress::Pushed),
                    ..
                } => Transition::advance(Phase::WaitForRecoveryPending),
                Observation::Push {
                    result: Ok(FifoPushProgress::Waiting(wait)),
                    ..
                } => Transition::wait(phase, SequenceWait::PushImage(wait)),
                Observation::Push {
                    result: Ok(FifoPushProgress::Continue),
                    ..
                } => Transition::stay(phase, Ok(SequenceProgress::Continue)),
                Observation::Push {
                    result: Ok(FifoPushProgress::ChunkWritten(entry_count)),
                    ..
                } => Transition::stay(phase, Ok(SequenceProgress::ChunkWritten(entry_count))),
                Observation::Push {
                    result: Err(error),
                    failed: true,
                } => Transition::end(SequenceError::Push(error)),
                Observation::Push {
                    result: Err(error),
                    failed: false,
                } => Transition::stay(phase, Err(StepError::Repeating(SequenceError::Push(error)))),
                Observation::ProtCap(_)
                | Observation::DeviceStatus { .. }
                | Observation::RecoveryStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::AccessFailed(_)
                | Observation::Image(_)
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::WaitForRecoveryPending => match observation {
                Observation::DeviceStatus { state, .. } => match state {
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
                    | S::RunningRecoveryImage => {
                        Transition::wait(phase, SequenceWait::WaitForRecoveryPending(state))
                    }
                },
                Observation::AccessFailed(error) => Transition::stay(phase, Err(error.into())),
                Observation::ProtCap(_)
                | Observation::RecoveryStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::Push { .. }
                | Observation::Image(_)
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::ActivateReadRecoveryStatus => match observation {
                Observation::RecoveryStatus {
                    state: DeviceRecoveryStatus::RecoverySuccessful,
                    ..
                } => Transition::done(SequenceOutcome::Recovered),
                Observation::RecoveryStatus { state, image } if is_failure(state) => {
                    Transition::done(SequenceOutcome::Failed { state, image })
                }
                Observation::RecoveryStatus { .. } => {
                    Transition::advance(Phase::ActivateReadDeviceStatus)
                }
                Observation::AccessFailed(error) => Transition::stay(phase, Err(error.into())),
                Observation::ProtCap(_)
                | Observation::DeviceStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::Push { .. }
                | Observation::Image(_)
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::ActivateReadDeviceStatus => match observation {
                Observation::DeviceStatus { state, .. } => match state {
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
                },
                Observation::AccessFailed(error) => Transition::stay(phase, Err(error.into())),
                Observation::ProtCap(_)
                | Observation::RecoveryStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::Push { .. }
                | Observation::Image(_)
                | Observation::NoAccess => Transition::unexpected(),
            },
            Phase::Done(outcome) => match observation {
                Observation::NoAccess => Transition::done(outcome),
                Observation::ProtCap(_)
                | Observation::DeviceStatus { .. }
                | Observation::RecoveryStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::AccessFailed(_)
                | Observation::Push { .. }
                | Observation::Image(_) => Transition::unexpected(),
            },
            Phase::EndedWithError => match observation {
                Observation::NoAccess => Transition::end(SequenceError::SequenceEnded),
                Observation::ProtCap(_)
                | Observation::DeviceStatus { .. }
                | Observation::RecoveryStatus { .. }
                | Observation::RecoveryCtrlWritten
                | Observation::AccessFailed(_)
                | Observation::Push { .. }
                | Observation::Image(_) => Transition::unexpected(),
            },
        }
    }

    // ========================================================================
    // Decisions that take more than a match arm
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
}

#[cfg(test)]
mod tests;
