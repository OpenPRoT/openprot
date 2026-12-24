// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use openprot_ocp_recovery_agent::{
    AgentError, FifoPushError, SequenceError, SequenceOutcome, SequenceStatus,
};
use openprot_ocp_recovery_agent_ipc_api::{AgentStatus, EndState, ErrorCause};

/// The status that a response carries for the [`SequenceStatus`] after a
/// step.
///
/// `None` for [`SequenceError::SequenceEnded`] and
/// [`FifoPushError::PushFailed`], because `RecoveryAgent::sequence_status`
/// keeps neither. `RecoveryAgent::step` returns `Idle` without a step once the
/// sequence has ended, and `RecoverySequence::step` returns
/// [`SequenceError::Inconsistent`] in place of `PushFailed`. The match in
/// [`cause`] needs an arm for each variant of the error type, so the `None`
/// arm stays.
pub(crate) fn agent_status<E>(status: &SequenceStatus<E>) -> Option<AgentStatus> {
    match status {
        SequenceStatus::Running => Some(AgentStatus::Running),
        SequenceStatus::Repeating(error) => cause(error).map(AgentStatus::Repeating),
        SequenceStatus::Ended(Ok(outcome)) => Some(AgentStatus::Ended(end_state(*outcome))),
        SequenceStatus::Ended(Err(error)) => {
            cause(error).map(|cause| AgentStatus::Ended(EndState::Error(cause)))
        }
    }
}

/// Whether a step that failed with `cause` failed before the step made a
/// register access, so the next step repeats the failed step without a
/// register access.
///
/// The push reads the image and checks the scratch buffer in the step that
/// writes `INDIRECT_FIFO_DATA`, before the write, and keeps the step for the
/// next call after these errors. [`cause`] maps only these `write_chunk`
/// errors to [`ErrorCause::ScratchTooShort`] and [`ErrorCause::ImageRead`].
/// The repeated step reads no register, so the state of the downstream device
/// cannot end the repeats, and [`AgentServer`](crate::AgentServer) bounds the
/// repeats with [`MaxRepeats`](crate::MaxRepeats).
pub(crate) fn repeats_without_access(cause: ErrorCause) -> bool {
    match cause {
        ErrorCause::ScratchTooShort | ErrorCause::ImageRead => true,
        ErrorCause::RegisterAccess
        | ErrorCause::RegisterResponse
        | ErrorCause::Protocol
        | ErrorCause::MissingCapabilities
        | ErrorCause::NoImageForIndex
        | ErrorCause::ImageSize
        | ErrorCause::ActivationLimit
        | ErrorCause::FifoCtrlReadback
        | ErrorCause::FifoStatus
        | ErrorCause::RegisterAtActivation
        | ErrorCause::Inconsistent => false,
    }
}

fn end_state(outcome: SequenceOutcome) -> EndState {
    match outcome {
        SequenceOutcome::DeviceHealthy => EndState::DeviceHealthy,
        SequenceOutcome::Recovered => EndState::Recovered,
        SequenceOutcome::Failed { state, image } => EndState::Failed { state, image },
        SequenceOutcome::DeviceFailed { state } => EndState::DeviceFailed {
            state: state.device_status(),
            reason: state.recovery_reason_code(),
        },
    }
}

/// The [`ErrorCause`] of `error`, without the error of the transport. `None`
/// for the errors that [`agent_status`] maps to no status.
fn cause<E>(error: &SequenceError<E>) -> Option<ErrorCause> {
    Some(match error {
        SequenceError::Register(error) | SequenceError::Push(FifoPushError::Register(error)) => {
            register_cause(error)
        }
        SequenceError::RegisterAtActivation(_) => ErrorCause::RegisterAtActivation,
        SequenceError::Protocol { .. } | SequenceError::Push(FifoPushError::Protocol { .. }) => {
            ErrorCause::Protocol
        }
        SequenceError::MissingCapabilities(_) => ErrorCause::MissingCapabilities,
        SequenceError::NoImageForIndex(_) => ErrorCause::NoImageForIndex,
        SequenceError::ImageSize { .. } => ErrorCause::ImageSize,
        SequenceError::ActivationLimit(_) => ErrorCause::ActivationLimit,
        SequenceError::Push(
            FifoPushError::CmsMismatch { .. } | FifoPushError::ImageSizeMismatch { .. },
        ) => ErrorCause::FifoCtrlReadback,
        SequenceError::Push(
            FifoPushError::RegionNotWritable(_)
            | FifoPushError::ZeroMaxTransferSize
            | FifoPushError::ZeroUsableCapacity
            | FifoPushError::ZeroFifoSize
            | FifoPushError::MaxTransferSizeBelowFifoSize { .. }
            | FifoPushError::ImageNotFifoMultiple { .. },
        ) => ErrorCause::FifoStatus,
        SequenceError::Push(
            FifoPushError::ScratchTooShort | FifoPushError::ScratchBelowFifoSize,
        ) => ErrorCause::ScratchTooShort,
        SequenceError::Push(FifoPushError::ImageRead(_)) => ErrorCause::ImageRead,
        SequenceError::Inconsistent => ErrorCause::Inconsistent,
        SequenceError::Push(FifoPushError::PushFailed) | SequenceError::SequenceEnded => {
            return None
        }
    })
}

fn register_cause<E>(error: &AgentError<E>) -> ErrorCause {
    match error {
        AgentError::Access { .. } => ErrorCause::RegisterAccess,
        AgentError::Response(_) => ErrorCause::RegisterResponse,
    }
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_api::regs::{
        ComponentMemorySpace, FifoRegionType, ProtocolError, RecoveryImageActivation,
        RecoveryImageIndex,
    };
    use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand, ResponseError};
    use util_io::ByteReadError;

    use super::*;

    #[test]
    fn an_error_maps_to_repeating_until_the_sequence_ends() {
        let error = SequenceError::<()>::Push(FifoPushError::ScratchTooShort);
        assert_eq!(
            agent_status(&SequenceStatus::Repeating(error)),
            Some(AgentStatus::Repeating(ErrorCause::ScratchTooShort))
        );
        assert_eq!(
            agent_status(&SequenceStatus::Ended(Err(error))),
            Some(AgentStatus::Ended(EndState::Error(
                ErrorCause::ScratchTooShort
            )))
        );
    }

    #[test]
    fn only_the_scratch_and_image_read_errors_repeat_without_access() {
        for error in [
            SequenceError::<()>::Push(FifoPushError::ScratchTooShort),
            SequenceError::Push(FifoPushError::ScratchBelowFifoSize),
            SequenceError::Push(FifoPushError::ImageRead(ByteReadError::Storage)),
        ] {
            let error_cause = cause(&error).expect("each error of the list maps to an ErrorCause");
            assert!(repeats_without_access(error_cause), "{error:?}");
        }
        let command = RecoveryCommand::DeviceStatus;
        for error in [
            SequenceError::Register(AgentError::Access { command, error: () }),
            SequenceError::Push(FifoPushError::Register(AgentError::Access {
                command,
                error: (),
            })),
            SequenceError::Push(FifoPushError::ZeroFifoSize),
        ] {
            let error_cause = cause(&error).expect("each error of the list maps to an ErrorCause");
            assert!(!repeats_without_access(error_cause), "{error:?}");
        }
    }

    #[test]
    fn inconsistent_maps_to_the_end_state_error_inconsistent() {
        assert_eq!(
            agent_status(&SequenceStatus::Ended(Err(
                SequenceError::<()>::Inconsistent
            ))),
            Some(AgentStatus::Ended(EndState::Error(
                ErrorCause::Inconsistent
            )))
        );
    }

    #[test]
    fn sequence_ended_and_push_failed_map_to_no_status() {
        for error in [
            SequenceError::<()>::SequenceEnded,
            SequenceError::Push(FifoPushError::PushFailed),
        ] {
            assert_eq!(agent_status(&SequenceStatus::Ended(Err(error))), None);
        }
    }

    #[test]
    fn running_maps_to_running_and_an_outcome_maps_to_the_end_state() {
        assert_eq!(
            agent_status::<()>(&SequenceStatus::Running),
            Some(AgentStatus::Running)
        );
        assert_eq!(
            agent_status::<()>(&SequenceStatus::Ended(Ok(SequenceOutcome::Recovered))),
            Some(AgentStatus::Ended(EndState::Recovered))
        );
    }

    /// Pins 1 error for each [`ErrorCause`] except
    /// [`ErrorCause::ImageSize`], because
    /// [`ImageSizeError`](openprot_ocp_recovery_agent::ImageSizeError) has no
    /// public constructor. The handler test
    /// `an_image_length_the_alignment_refuses_ends_the_sequence_with_image_size`
    /// covers `ImageSize`.
    #[test]
    fn each_step_error_maps_to_an_error_cause() {
        let command = RecoveryCommand::IndirectFifoCtrl;
        let index = RecoveryImageIndex::new(0).expect("index 0 is a valid RecoveryImageIndex");
        let cms = ComponentMemorySpace::new(0);
        let errors = [
            (
                SequenceError::Register(AgentError::Access { command, error: () }),
                ErrorCause::RegisterAccess,
            ),
            (
                SequenceError::RegisterAtActivation(AgentError::Access {
                    command: RecoveryCommand::RecoveryCtrl,
                    error: (),
                }),
                ErrorCause::RegisterAtActivation,
            ),
            (
                SequenceError::Push(FifoPushError::Register(AgentError::Response(
                    ResponseError::UndefinedValue(command),
                ))),
                ErrorCause::RegisterResponse,
            ),
            (
                SequenceError::Protocol {
                    activation: RecoveryImageActivation::DoNotActivateRecoveryImage,
                    error: ProtocolError::UnsupportedCommand,
                },
                ErrorCause::Protocol,
            ),
            (
                SequenceError::MissingCapabilities(Capabilities::empty()),
                ErrorCause::MissingCapabilities,
            ),
            (
                SequenceError::NoImageForIndex(index),
                ErrorCause::NoImageForIndex,
            ),
            (
                SequenceError::ActivationLimit(index),
                ErrorCause::ActivationLimit,
            ),
            (
                SequenceError::Push(FifoPushError::CmsMismatch {
                    written: cms,
                    read_back: ComponentMemorySpace::new(1),
                }),
                ErrorCause::FifoCtrlReadback,
            ),
            (
                SequenceError::Push(FifoPushError::RegionNotWritable(FifoRegionType::Log)),
                ErrorCause::FifoStatus,
            ),
            (
                SequenceError::Push(FifoPushError::ScratchBelowFifoSize),
                ErrorCause::ScratchTooShort,
            ),
            (
                SequenceError::Push(FifoPushError::ImageRead(ByteReadError::Storage)),
                ErrorCause::ImageRead,
            ),
        ];
        for (error, expected) in errors {
            assert_eq!(cause(&error), Some(expected), "{error:?}");
        }
    }
}
