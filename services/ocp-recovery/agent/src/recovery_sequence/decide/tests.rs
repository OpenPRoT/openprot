// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Tables of [`RecoverySequence::decide`] and [`Phase::action`] without a
//! `ScriptedDevice`. Each row of a `decide` table names the phase, the
//! observation, the next phase and the result of the step.

use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, DeviceRecoveryStatus, FifoEntryCount, MaxResponseTime, ProtocolError,
    RecoveryImageActivation, RecoveryImageIndex, RecoveryReason, RecoveryReasonCode, ReportedState,
    FIFO_ENTRY_BYTES,
};
use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};

use super::{Action, Observation, Transition};
use crate::recovery_sequence::Phase;
use crate::script::{prot_cap_with_response_time, BusFault, VecImage};
use crate::{
    ActivationCount, AgentError, FifoChunkCap, FifoImagePush, FifoPushError, FifoPushProgress,
    FifoPushWait, ImageLookup, ImageSizeAlignment, MaxActivationCount, RecoveryImageSource,
    RecoverySequence, SequenceError, SequenceOutcome, SequenceProgress, SequenceWait,
};

type StepResult = Result<SequenceProgress, SequenceError<BusFault>>;

/// The component memory space of the sequence. No row writes a register, so
/// any value serves.
const CMS: ComponentMemorySpace = ComponentMemorySpace::new(0);
/// The activation limit of the sequence. The rows activate at most once.
const MAX_ACTIVATIONS: MaxActivationCount = MaxActivationCount::new(1);
const REASON: RecoveryReasonCode = RecoveryReasonCode::spec(RecoveryReason::NoBootFailureDetected);
const NO_ERROR: ProtocolError = ProtocolError::NoProtocolError;
const PROTOCOL_ERROR: ProtocolError = ProtocolError::UnsupportedCommand;
const CONTINUE: StepResult = Ok(SequenceProgress::Continue);
const ENDED: Phase = Phase::EndedWithError;
const HEALTHY: SequenceOutcome = SequenceOutcome::DeviceHealthy;
const RECOVERED: SequenceOutcome = SequenceOutcome::Recovered;
/// The outcome after `DEVICE_STATUS` reads `BootFailure(REASON)`.
const BOOT_FAILURE: SequenceOutcome = SequenceOutcome::DeviceFailed {
    state: ReportedState::BootFailure(REASON),
};
/// The outcome after `DEVICE_STATUS` reads `FatalError`.
const FATAL_ERROR: SequenceOutcome = SequenceOutcome::DeviceFailed {
    state: ReportedState::FatalError,
};
const DO_NOT_ACTIVATE: RecoveryImageActivation =
    RecoveryImageActivation::DoNotActivateRecoveryImage;
const ACTIVATE: RecoveryImageActivation = RecoveryImageActivation::ActivateRecoveryImage;
/// An image of 1 FIFO entry, which `FifoImagePush::new` takes.
const IMAGE: [u8; FIFO_ENTRY_BYTES as usize] = [0; FIFO_ENTRY_BYTES as usize];
/// An image that ends inside the first FIFO entry, which
/// `FifoImagePush::new` refuses.
const PARTIAL_ENTRY_IMAGE: [u8; FIFO_ENTRY_BYTES as usize - 1] = [0; FIFO_ENTRY_BYTES as usize - 1];
/// A `PROT_CAP` response time other than the `None` of a new sequence, so a
/// row sees whether `decide` stored the value.
const RESPONSE_TIME: MaxResponseTime = MaxResponseTime { exponent: 5 };

/// An image source that knows no index. `decide` makes no lookup, and the
/// rows build each `Image` observation, so no row calls `NoImages::image`.
struct NoImages;

impl RecoveryImageSource for NoImages {
    fn image(&self, _index: RecoveryImageIndex) -> ImageLookup<'_> {
        ImageLookup::UnknownIndex
    }
}

fn from_source(source: &NoImages) -> RecoverySequence<'_> {
    RecoverySequence::new(
        source,
        CMS,
        ImageSizeAlignment::ENTRY,
        FifoChunkCap::UsableCapacity,
        MAX_ACTIVATIONS,
    )
}

fn done(outcome: SequenceOutcome) -> StepResult {
    Ok(SequenceProgress::Done(outcome))
}

/// A failed `INDIRECT_FIFO_STATUS` read, which keeps the push.
fn status_fault() -> FifoPushError<BusFault> {
    FifoPushError::Register(AgentError::Access {
        command: RecoveryCommand::IndirectFifoStatus,
        error: BusFault,
    })
}

/// A failed `INDIRECT_FIFO_DATA` write, which ends the push.
fn chunk_fault() -> FifoPushError<BusFault> {
    FifoPushError::Register(AgentError::Access {
        command: RecoveryCommand::IndirectFifoData,
        error: BusFault,
    })
}

#[test]
fn phase_action_returns_the_action_for_each_phase() {
    let index = RecoveryImageIndex::new(0).expect("index 0 is a valid image index");
    #[rustfmt::skip]
    let rows = [
        // phase                                      action
        (Phase::ReadProtCap,                          Some(Action::ReadProtCap)),
        (Phase::ReadDeviceStatus,                     Some(Action::ReadDeviceStatus)),
        (Phase::ReadProtCapForPush,                   Some(Action::ReadProtCap)),
        (Phase::WriteRecoveryCtrl(DO_NOT_ACTIVATE),   Some(Action::WriteRecoveryCtrl(DO_NOT_ACTIVATE))),
        (Phase::WriteRecoveryCtrl(ACTIVATE),          Some(Action::WriteRecoveryCtrl(ACTIVATE))),
        (Phase::ConfirmRecoveryCtrl(DO_NOT_ACTIVATE), Some(Action::ReadDeviceStatus)),
        (Phase::ConfirmRecoveryCtrl(ACTIVATE),        Some(Action::ReadDeviceStatus)),
        (Phase::WaitForRecoveryStatus,                Some(Action::ReadRecoveryStatus)),
        (Phase::SelectImage(index),                   Some(Action::LookUpImage(index))),
        (Phase::PushImage,                            Some(Action::StepPush)),
        (Phase::WaitForRecoveryPending,               Some(Action::ReadDeviceStatus)),
        (Phase::ActivateReadRecoveryStatus,           Some(Action::ReadRecoveryStatus)),
        (Phase::ActivateReadDeviceStatus,             Some(Action::ReadDeviceStatus)),
        (Phase::Done(SequenceOutcome::Recovered),     None),
        (Phase::EndedWithError,                       None),
    ];
    for (phase, action) in rows {
        assert_eq!(phase.action(), action, "phase {phase:?}");
    }
}

#[test]
fn decide_after_each_prot_cap_read_returns_the_transition_and_stores_max_response_time() {
    let status = RecoverySequence::CAPABILITIES_FOR_STATUS;
    let push = RecoverySequence::CAPABILITIES_FOR_PUSH;
    let after_push_check = Phase::WriteRecoveryCtrl(DO_NOT_ACTIVATE);
    let cap = |capabilities| {
        Observation::ProtCap(prot_cap_with_response_time(capabilities, RESPONSE_TIME))
    };
    let access = || AgentError::Access {
        command: RecoveryCommand::ProtCap,
        error: BusFault,
    };
    let access_failed = || Observation::AccessFailed(access());
    let register = || Err(SequenceError::Register(access()));
    let missing = |bits| Err(SequenceError::MissingCapabilities(bits));
    let stored = Some(RESPONSE_TIME);
    #[rustfmt::skip]
    let rows = [
        // phase                     observation                           next phase                  step result                                   max_response_time
        (Phase::ReadProtCap,         cap(Capabilities::all()),             Phase::ReadDeviceStatus,    CONTINUE,                                     stored),
        (Phase::ReadProtCap,         cap(Capabilities::empty()),           ENDED,                      missing(status),                              stored),
        (Phase::ReadProtCap,         access_failed(),                      Phase::ReadProtCap,         register(),                                   None),
        (Phase::ReadProtCapForPush,  cap(push),                            after_push_check,           CONTINUE,                                     stored),
        (Phase::ReadProtCapForPush,  cap(Capabilities::FIFO_CMS_SUPPORT),  ENDED,                      missing(Capabilities::PUSH_C_IMAGE_SUPPORT),  stored),
        (Phase::ReadProtCapForPush,  access_failed(),                      Phase::ReadProtCapForPush,  register(),                                   None),
    ];
    let source = NoImages;
    for (row, (phase, observation, next, result, max_response_time)) in rows.into_iter().enumerate()
    {
        let mut sequence = from_source(&source);
        let transition = sequence.decide(phase, observation);
        assert_eq!(
            transition,
            Transition { next, result },
            "row {row}, phase {phase:?}"
        );
        assert_eq!(
            sequence.max_response_time(),
            max_response_time,
            "row {row}, phase {phase:?}"
        );
    }
}

#[test]
fn decide_after_the_first_device_status_read_returns_the_transition_for_each_state() {
    use ReportedState as S;
    let read = Phase::ReadDeviceStatus;
    let waiting = |state| {
        Ok(SequenceProgress::Waiting(SequenceWait::ReadDeviceStatus(
            state,
        )))
    };
    let status = |state| Observation::DeviceStatus {
        state,
        protocol_error: NO_ERROR,
    };
    // The first `DEVICE_STATUS` read precedes every `RECOVERY_CTRL` write,
    // so `decide` matches only the state.
    let with_protocol_error = Observation::DeviceStatus {
        state: S::RecoveryMode(REASON),
        protocol_error: PROTOCOL_ERROR,
    };
    let access = || AgentError::Access {
        command: RecoveryCommand::DeviceStatus,
        error: BusFault,
    };
    #[rustfmt::skip]
    let rows = [
        // observation                         next phase                  step result
        (status(S::StatusPending),             read,                       waiting(S::StatusPending)),
        (status(S::DeviceHealthy),             Phase::Done(HEALTHY),       done(HEALTHY)),
        (status(S::DeviceError),               read,                       waiting(S::DeviceError)),
        (status(S::RecoveryMode(REASON)),      Phase::ReadProtCapForPush,  CONTINUE),
        (status(S::RecoveryPending(REASON)),   read,                       waiting(S::RecoveryPending(REASON))),
        (status(S::RunningRecoveryImage),      Phase::Done(HEALTHY),       done(HEALTHY)),
        (status(S::BootFailure(REASON)),       Phase::Done(BOOT_FAILURE),  done(BOOT_FAILURE)),
        (status(S::FatalError),                Phase::Done(FATAL_ERROR),   done(FATAL_ERROR)),
        (with_protocol_error,                  Phase::ReadProtCapForPush,  CONTINUE),
        (Observation::AccessFailed(access()),  read,                       Err(SequenceError::Register(access()))),
    ];
    let source = NoImages;
    for (row, (observation, next, result)) in rows.into_iter().enumerate() {
        let transition = from_source(&source).decide(read, observation);
        assert_eq!(transition, Transition { next, result }, "row {row}");
    }
}

#[test]
fn decide_after_each_recovery_ctrl_write_returns_the_transition_and_the_activation_count() {
    use ReportedState as S;
    let write = Phase::WriteRecoveryCtrl;
    let confirm = Phase::ConfirmRecoveryCtrl;
    let access = || AgentError::Access {
        command: RecoveryCommand::DeviceStatus,
        error: BusFault,
    };
    let access_failed = || Observation::AccessFailed(access());
    let status = |state| Observation::DeviceStatus {
        state,
        protocol_error: NO_ERROR,
    };
    let register = SequenceError::Register(access());
    let at_activation = SequenceError::RegisterAtActivation(access());
    let protocol = |activation| SequenceError::Protocol {
        activation,
        error: PROTOCOL_ERROR,
    };
    let rejected = || Observation::DeviceStatus {
        state: S::DeviceError,
        protocol_error: PROTOCOL_ERROR,
    };
    let wait_status = Phase::WaitForRecoveryStatus;
    let read_recovery = Phase::ActivateReadRecoveryStatus;
    let none = ActivationCount::NONE;
    let one = ActivationCount::NONE.next();
    #[rustfmt::skip]
    let rows = [
        // phase                    observation                          next phase                  step result                      activation count
        (write(DO_NOT_ACTIVATE),    Observation::RecoveryCtrlWritten,    confirm(DO_NOT_ACTIVATE),   CONTINUE,                        none),
        (write(DO_NOT_ACTIVATE),    access_failed(),                     write(DO_NOT_ACTIVATE),     Err(register),                   none),
        (write(ACTIVATE),           Observation::RecoveryCtrlWritten,    confirm(ACTIVATE),          CONTINUE,                        none),
        (write(ACTIVATE),           access_failed(),                     ENDED,                      Err(at_activation),              none),
        (confirm(DO_NOT_ACTIVATE),  access_failed(),                     ENDED,                      Err(register),                   none),
        (confirm(DO_NOT_ACTIVATE),  rejected(),                          ENDED,                      Err(protocol(DO_NOT_ACTIVATE)),  none),
        (confirm(DO_NOT_ACTIVATE),  status(S::DeviceHealthy),            Phase::Done(HEALTHY),       done(HEALTHY),                   none),
        (confirm(DO_NOT_ACTIVATE),  status(S::RunningRecoveryImage),     Phase::Done(HEALTHY),       done(HEALTHY),                   none),
        (confirm(DO_NOT_ACTIVATE),  status(S::RecoveryMode(REASON)),     wait_status,                CONTINUE,                        none),
        (confirm(DO_NOT_ACTIVATE),  status(S::StatusPending),            wait_status,                CONTINUE,                        none),
        (confirm(DO_NOT_ACTIVATE),  status(S::RecoveryPending(REASON)),  wait_status,                CONTINUE,                        none),
        (confirm(DO_NOT_ACTIVATE),  status(S::BootFailure(REASON)),      Phase::Done(BOOT_FAILURE),  done(BOOT_FAILURE),              none),
        (confirm(DO_NOT_ACTIVATE),  status(S::FatalError),               Phase::Done(FATAL_ERROR),   done(FATAL_ERROR),               none),
        (confirm(ACTIVATE),         access_failed(),                     ENDED,                      Err(at_activation),              none),
        (confirm(ACTIVATE),         rejected(),                          ENDED,                      Err(protocol(ACTIVATE)),         none),
        (confirm(ACTIVATE),         status(S::DeviceHealthy),            read_recovery,              CONTINUE,                        one),
        (confirm(ACTIVATE),         status(S::RunningRecoveryImage),     read_recovery,              CONTINUE,                        one),
        (confirm(ACTIVATE),         status(S::StatusPending),            read_recovery,              CONTINUE,                        one),
        (confirm(ACTIVATE),         status(S::RecoveryPending(REASON)),  read_recovery,              CONTINUE,                        one),
        (confirm(ACTIVATE),         status(S::BootFailure(REASON)),      Phase::Done(BOOT_FAILURE),  done(BOOT_FAILURE),              one),
        (confirm(ACTIVATE),         status(S::FatalError),               Phase::Done(FATAL_ERROR),   done(FATAL_ERROR),               one),
    ];
    let source = NoImages;
    for (row, (phase, observation, next, result, activation_count)) in rows.into_iter().enumerate()
    {
        let mut sequence = from_source(&source);
        let transition = sequence.decide(phase, observation);
        assert_eq!(
            transition,
            Transition { next, result },
            "row {row}, phase {phase:?}"
        );
        assert_eq!(
            sequence.activation_count(),
            activation_count,
            "row {row}, phase {phase:?}"
        );
    }
}

#[test]
fn decide_from_the_recovery_status_read_to_the_activation_write_returns_the_transition() {
    use ReportedState as S;
    let index = RecoveryImageIndex::new(0).expect("index 0 is a valid image index");
    let image = VecImage(IMAGE.to_vec());
    let partial = VecImage(PARTIAL_ENTRY_IMAGE.to_vec());
    let size_error = FifoImagePush::new(
        &partial,
        CMS,
        ImageSizeAlignment::ENTRY,
        FifoChunkCap::UsableCapacity,
    )
    .err()
    .expect("FifoImagePush::new refuses an image that ends inside a FIFO entry");
    let awaiting = || Observation::RecoveryStatus {
        state: DeviceRecoveryStatus::AwaitingRecoveryImage,
        image: index,
    };
    let lookup = Observation::Image;
    let push = |result| Observation::Push {
        result,
        failed: false,
    };
    let failed_push = |result| Observation::Push {
        result,
        failed: true,
    };
    let below_limit = ActivationCount::NONE;
    // `at_limit` is the count after the activation that `MAX_ACTIVATIONS`
    // allows.
    let at_limit = ActivationCount::NONE.next();
    // Any chunk length serves, because `decide` returns the length unchanged.
    let chunk = FifoEntryCount::new(1);
    let fifo_not_empty = FifoPushWait::FifoNotEmpty;
    let pending = Observation::DeviceStatus {
        state: S::RecoveryPending(REASON),
        protocol_error: NO_ERROR,
    };
    #[rustfmt::skip]
    let rows = [
        // phase                         activation count  observation                                           next phase                           step result
        (Phase::WaitForRecoveryStatus,   below_limit,      awaiting(),                                           Phase::SelectImage(index),           CONTINUE),
        (Phase::WaitForRecoveryStatus,   at_limit,         awaiting(),                                           ENDED,                               Err(SequenceError::ActivationLimit(index))),
        (Phase::SelectImage(index),      below_limit,      lookup(ImageLookup::Ready(&image)),                   Phase::PushImage,                    CONTINUE),
        (Phase::SelectImage(index),      below_limit,      lookup(ImageLookup::Ready(&partial)),                 ENDED,                               Err(SequenceError::ImageSize { index, error: size_error })),
        (Phase::SelectImage(index),      below_limit,      lookup(ImageLookup::NotReady),                        Phase::WaitForRecoveryStatus,        Ok(SequenceProgress::Waiting(SequenceWait::ImageNotReady(index)))),
        (Phase::SelectImage(index),      below_limit,      lookup(ImageLookup::UnknownIndex),                    ENDED,                               Err(SequenceError::NoImageForIndex(index))),
        (Phase::PushImage,               below_limit,      push(Ok(FifoPushProgress::Continue)),                 Phase::PushImage,                    CONTINUE),
        (Phase::PushImage,               below_limit,      push(Ok(FifoPushProgress::ChunkWritten(chunk))),      Phase::PushImage,                    Ok(SequenceProgress::ChunkWritten(chunk))),
        (Phase::PushImage,               below_limit,      push(Ok(FifoPushProgress::Waiting(fifo_not_empty))),  Phase::PushImage,                    Ok(SequenceProgress::Waiting(SequenceWait::PushImage(fifo_not_empty)))),
        (Phase::PushImage,               below_limit,      push(Ok(FifoPushProgress::Pushed)),                   Phase::WaitForRecoveryPending,       CONTINUE),
        (Phase::PushImage,               below_limit,      push(Err(status_fault())),                            Phase::PushImage,                    Err(SequenceError::Push(status_fault()))),
        (Phase::PushImage,               below_limit,      failed_push(Err(chunk_fault())),                      ENDED,                               Err(SequenceError::Push(chunk_fault()))),
        (Phase::PushImage,               below_limit,      failed_push(Err(FifoPushError::PushFailed)),          ENDED,                               Err(SequenceError::Inconsistent)),
        (Phase::WaitForRecoveryPending,  below_limit,      pending,                                              Phase::WriteRecoveryCtrl(ACTIVATE),  CONTINUE),
    ];
    let source = NoImages;
    for (row, (phase, activation_count, observation, next, result)) in rows.into_iter().enumerate()
    {
        let mut sequence = from_source(&source);
        sequence.activation_count = activation_count;
        let transition = sequence.decide(phase, observation);
        assert_eq!(
            transition,
            Transition { next, result },
            "row {row}, phase {phase:?}"
        );
    }
}

#[test]
fn decide_with_an_observation_the_phase_does_not_accept_returns_inconsistent() {
    let index = RecoveryImageIndex::new(0).expect("index 0 is a valid image index");
    let access = AgentError::Access {
        command: RecoveryCommand::RecoveryStatus,
        error: BusFault,
    };
    #[rustfmt::skip]
    let rows = [
        // phase                                  observation that the phase does not accept
        (Phase::ReadProtCap,                      Observation::RecoveryCtrlWritten),
        (Phase::Done(SequenceOutcome::Recovered), Observation::RecoveryCtrlWritten),
        (Phase::SelectImage(index),               Observation::AccessFailed(access)),
        // `execute` returns `NoAccess` for `StepPush` without a stored push.
        (Phase::PushImage,                        Observation::NoAccess),
    ];
    let source = NoImages;
    for (phase, observation) in rows {
        let transition = from_source(&source).decide(phase, observation);
        let expected = Transition {
            next: Phase::EndedWithError,
            result: Err(SequenceError::Inconsistent),
        };
        assert_eq!(transition, expected, "phase {phase:?}");
    }
}

#[test]
fn decide_in_select_image_stores_a_push_only_for_an_image_that_fifo_image_push_new_takes() {
    let index = RecoveryImageIndex::new(0).expect("index 0 is a valid image index");
    let image = VecImage(IMAGE.to_vec());
    let partial = VecImage(PARTIAL_ENTRY_IMAGE.to_vec());
    let source = NoImages;
    let rows = [(&image, true), (&partial, false)];
    for (row, (row_image, stored)) in rows.into_iter().enumerate() {
        let mut sequence = from_source(&source);
        let observation: Observation<'_, BusFault> =
            Observation::Image(ImageLookup::Ready(row_image));
        let _ = sequence.decide(Phase::SelectImage(index), observation);
        assert_eq!(sequence.push.is_some(), stored, "row {row}");
    }
}

#[test]
fn decide_in_push_image_sets_push_to_none_only_on_a_transition_out_of_push_image() {
    let index = RecoveryImageIndex::new(0).expect("index 0 is a valid image index");
    let image = VecImage(IMAGE.to_vec());
    let source = NoImages;
    #[rustfmt::skip]
    let rows = [
        // push step result                                          push failed  push stays `Some`
        (Ok(FifoPushProgress::Continue),                             false,       true),
        (Ok(FifoPushProgress::Waiting(FifoPushWait::FifoNotEmpty)),  false,       true),
        (Err(status_fault()),                                        false,       true),
        (Ok(FifoPushProgress::Pushed),                               false,       false),
        (Err(chunk_fault()),                                         true,        false),
        (Err(FifoPushError::PushFailed),                             true,        false),
    ];
    for (row, (result, failed, kept)) in rows.into_iter().enumerate() {
        let mut sequence = from_source(&source);
        let lookup: Observation<'_, BusFault> = Observation::Image(ImageLookup::Ready(&image));
        let _ = sequence.decide(Phase::SelectImage(index), lookup);
        assert!(
            sequence.push.is_some(),
            "row {row}: `decide` in `SelectImage` stored no push"
        );
        let _ = sequence.decide(Phase::PushImage, Observation::Push { result, failed });
        assert_eq!(sequence.push.is_some(), kept, "row {row}");
    }
}

#[test]
fn decide_in_wait_for_recovery_status_without_an_image_request_returns_the_transition() {
    use DeviceRecoveryStatus as R;
    let index = RecoveryImageIndex::new(0).expect("index 0 is a valid image index");
    let wait = Phase::WaitForRecoveryStatus;
    let status = |state| Observation::RecoveryStatus {
        state,
        image: index,
    };
    let waiting = |state| {
        Ok(SequenceProgress::Waiting(
            SequenceWait::WaitForRecoveryStatus {
                state,
                image: index,
            },
        ))
    };
    let failed = |state| SequenceOutcome::Failed {
        state,
        image: index,
    };
    let access = || AgentError::Access {
        command: RecoveryCommand::RecoveryStatus,
        error: BusFault,
    };
    let none = ActivationCount::NONE;
    let one = ActivationCount::NONE.next();
    #[rustfmt::skip]
    let rows = [
        // activation count  observation                                   next phase                                                 step result
        (none,               status(R::RecoverySuccessful),                wait,                                                      waiting(R::RecoverySuccessful)),
        (one,                status(R::RecoverySuccessful),                Phase::Done(RECOVERED),                                    done(RECOVERED)),
        (none,               status(R::RecoveryFailed),                    wait,                                                      waiting(R::RecoveryFailed)),
        (one,                status(R::RecoveryFailed),                    Phase::Done(failed(R::RecoveryFailed)),                    done(failed(R::RecoveryFailed))),
        (one,                status(R::RecoveryImageAuthenticationError),  Phase::Done(failed(R::RecoveryImageAuthenticationError)),  done(failed(R::RecoveryImageAuthenticationError))),
        (one,                status(R::ErrorEnteringRecoveryMode),         Phase::Done(failed(R::ErrorEnteringRecoveryMode)),         done(failed(R::ErrorEnteringRecoveryMode))),
        (one,                status(R::InvalidComponentAddressSpace),      Phase::Done(failed(R::InvalidComponentAddressSpace)),      done(failed(R::InvalidComponentAddressSpace))),
        (none,               status(R::NotInRecoveryMode),                 wait,                                                      waiting(R::NotInRecoveryMode)),
        (one,                status(R::BootingRecoveryImage),              wait,                                                      waiting(R::BootingRecoveryImage)),
        (none,               Observation::AccessFailed(access()),          wait,                                                      Err(SequenceError::Register(access()))),
    ];
    let source = NoImages;
    for (row, (activation_count, observation, next, result)) in rows.into_iter().enumerate() {
        let mut sequence = from_source(&source);
        sequence.activation_count = activation_count;
        let transition = sequence.decide(wait, observation);
        assert_eq!(transition, Transition { next, result }, "row {row}");
    }
}

#[test]
fn decide_in_wait_for_recovery_pending_and_both_activate_reads_returns_the_transition() {
    use DeviceRecoveryStatus as R;
    use ReportedState as S;
    let index = RecoveryImageIndex::new(0).expect("index 0 is a valid image index");
    let pending = Phase::WaitForRecoveryPending;
    let read_recovery = Phase::ActivateReadRecoveryStatus;
    let read_device = Phase::ActivateReadDeviceStatus;
    let device = |state| Observation::DeviceStatus {
        state,
        protocol_error: NO_ERROR,
    };
    let recovery = |state| Observation::RecoveryStatus {
        state,
        image: index,
    };
    let failed = SequenceOutcome::Failed {
        state: R::RecoveryFailed,
        image: index,
    };
    let waiting = |wait| Ok(SequenceProgress::Waiting(wait));
    let access_failed = |command| {
        Observation::AccessFailed(AgentError::Access {
            command,
            error: BusFault,
        })
    };
    let register = |command| {
        Err(SequenceError::Register(AgentError::Access {
            command,
            error: BusFault,
        }))
    };
    let device_command = RecoveryCommand::DeviceStatus;
    let recovery_command = RecoveryCommand::RecoveryStatus;
    #[rustfmt::skip]
    let rows = [
        // phase         observation                          next phase                     step result
        (pending,        device(S::BootFailure(REASON)),      Phase::Done(BOOT_FAILURE),     done(BOOT_FAILURE)),
        (pending,        device(S::FatalError),               Phase::Done(FATAL_ERROR),      done(FATAL_ERROR)),
        (pending,        device(S::StatusPending),            pending,                       waiting(SequenceWait::WaitForRecoveryPending(S::StatusPending))),
        (pending,        device(S::RecoveryMode(REASON)),     pending,                       waiting(SequenceWait::WaitForRecoveryPending(S::RecoveryMode(REASON)))),
        (pending,        access_failed(device_command),       pending,                       register(device_command)),
        (read_recovery,  recovery(R::RecoverySuccessful),     Phase::Done(RECOVERED),        done(RECOVERED)),
        (read_recovery,  recovery(R::RecoveryFailed),         Phase::Done(failed),           done(failed)),
        (read_recovery,  recovery(R::BootingRecoveryImage),   read_device,                   CONTINUE),
        (read_recovery,  recovery(R::AwaitingRecoveryImage),  read_device,                   CONTINUE),
        (read_recovery,  access_failed(recovery_command),     read_recovery,                 register(recovery_command)),
        (read_device,    device(S::DeviceHealthy),            Phase::Done(RECOVERED),        done(RECOVERED)),
        (read_device,    device(S::RunningRecoveryImage),     Phase::Done(RECOVERED),        done(RECOVERED)),
        (read_device,    device(S::FatalError),               Phase::Done(FATAL_ERROR),      done(FATAL_ERROR)),
        (read_device,    device(S::RecoveryMode(REASON)),     Phase::WaitForRecoveryStatus,  CONTINUE),
        (read_device,    device(S::StatusPending),            read_recovery,                 waiting(SequenceWait::Activate(S::StatusPending))),
        (read_device,    access_failed(device_command),       read_device,                   register(device_command)),
    ];
    let source = NoImages;
    for (row, (phase, observation, next, result)) in rows.into_iter().enumerate() {
        let transition = from_source(&source).decide(phase, observation);
        assert_eq!(
            transition,
            Transition { next, result },
            "row {row}, phase {phase:?}"
        );
    }
}

#[test]
fn decide_after_the_end_without_an_access_returns_the_outcome_or_sequence_ended() {
    #[rustfmt::skip]
    let rows = [
        // phase                  next phase               step result
        (Phase::Done(RECOVERED),  Phase::Done(RECOVERED),  done(RECOVERED)),
        (ENDED,                   ENDED,                   Err(SequenceError::SequenceEnded)),
    ];
    let source = NoImages;
    for (phase, next, result) in rows {
        let observation: Observation<'_, BusFault> = Observation::NoAccess;
        let transition = from_source(&source).decide(phase, observation);
        assert_eq!(transition, Transition { next, result }, "phase {phase:?}");
    }
}
