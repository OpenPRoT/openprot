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
    RecoverySequence, SequenceError, SequenceOutcome, SequenceProgress, SequenceWait, StepError,
};

type StepResult = Result<SequenceProgress, StepError<BusFault>>;

/// The component memory space of the sequence. No row writes a register, so
/// any value serves.
const CMS: ComponentMemorySpace = ComponentMemorySpace::new(0);
/// The activation limit of the sequence. The rows activate at most once.
const MAX_ACTIVATIONS: MaxActivationCount = MaxActivationCount::new(1);
const REASON: RecoveryReasonCode = RecoveryReasonCode::spec(RecoveryReason::NoBootFailureDetected);
const NO_ERROR: ProtocolError = ProtocolError::NoProtocolError;
const PROTOCOL_ERROR: ProtocolError = ProtocolError::UnsupportedCommand;
const CONTINUE: StepResult = Ok(SequenceProgress::Continue);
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

fn to_done(outcome: SequenceOutcome) -> (Phase, StepResult) {
    (Phase::Done(outcome), Ok(SequenceProgress::Done(outcome)))
}

fn to_ended(error: SequenceError<BusFault>) -> (Phase, StepResult) {
    (Phase::EndedWithError, Err(StepError::Ended(error)))
}

fn repeating(error: SequenceError<BusFault>) -> StepResult {
    Err(StepError::Repeating(error))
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
    let register = || repeating(SequenceError::Register(access()));
    let missing = |bits| to_ended(SequenceError::MissingCapabilities(bits));
    let stored = Some(RESPONSE_TIME);
    #[rustfmt::skip]
    let rows = [
        // phase                     observation                          next phase                                   step result   max_response_time
        (Phase::ReadProtCap,         cap(Capabilities::all()),            (Phase::ReadDeviceStatus,                    CONTINUE),    stored),
        (Phase::ReadProtCap,         cap(Capabilities::empty()),          missing(status),                                           stored),
        (Phase::ReadProtCap,         access_failed(),                     (Phase::ReadProtCap,                         register()),  None),
        (Phase::ReadProtCapForPush,  cap(push),                           (after_push_check,                           CONTINUE),    stored),
        (Phase::ReadProtCapForPush,  cap(Capabilities::FIFO_CMS_SUPPORT), missing(Capabilities::PUSH_C_IMAGE_SUPPORT),               stored),
        (Phase::ReadProtCapForPush,  access_failed(),                     (Phase::ReadProtCapForPush,                  register()),  None),
    ];
    let source = NoImages;
    for (row, (phase, observation, (next, result), max_response_time)) in
        rows.into_iter().enumerate()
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
        // observation                        next phase                   step result
        (status(S::StatusPending),            (read,                       waiting(S::StatusPending))),
        (status(S::DeviceHealthy),            to_done(SequenceOutcome::DeviceHealthy)),
        (status(S::DeviceError),              (read,                       waiting(S::DeviceError))),
        (status(S::RecoveryMode(REASON)),     (Phase::ReadProtCapForPush,  CONTINUE)),
        (status(S::RecoveryPending(REASON)),  (read,                       waiting(S::RecoveryPending(REASON)))),
        (status(S::RunningRecoveryImage),     to_done(SequenceOutcome::DeviceHealthy)),
        (status(S::BootFailure(REASON)),      to_done(SequenceOutcome::DeviceFailed { state: S::BootFailure(REASON) })),
        (status(S::FatalError),               to_done(SequenceOutcome::DeviceFailed { state: S::FatalError })),
        (with_protocol_error,                 (Phase::ReadProtCapForPush,  CONTINUE)),
        (Observation::AccessFailed(access()), (read,                       repeating(SequenceError::Register(access())))),
    ];
    let source = NoImages;
    for (row, (observation, (next, result))) in rows.into_iter().enumerate() {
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
    let healthy = SequenceOutcome::DeviceHealthy;
    let failed = |state| to_done(SequenceOutcome::DeviceFailed { state });
    let wait_status = (Phase::WaitForRecoveryStatus, CONTINUE);
    let activate = (Phase::ActivateReadRecoveryStatus, CONTINUE);
    let none = ActivationCount::NONE;
    let one = ActivationCount::NONE.next();
    #[rustfmt::skip]
    let rows = [
        // phase                    observation                          next phase                           step result      activation count
        (write(DO_NOT_ACTIVATE),    Observation::RecoveryCtrlWritten,    (confirm(DO_NOT_ACTIVATE),           CONTINUE),       none),
        (write(DO_NOT_ACTIVATE),    access_failed(),                     (write(DO_NOT_ACTIVATE),             repeating(register)),  none),
        (write(ACTIVATE),           Observation::RecoveryCtrlWritten,    (confirm(ACTIVATE),                  CONTINUE),       none),
        (write(ACTIVATE),           access_failed(),                     to_ended(at_activation),                              none),
        (confirm(DO_NOT_ACTIVATE),  access_failed(),                     to_ended(register),                                   none),
        (confirm(DO_NOT_ACTIVATE),  rejected(),                          to_ended(protocol(DO_NOT_ACTIVATE)),                  none),
        (confirm(DO_NOT_ACTIVATE),  status(S::DeviceHealthy),            to_done(healthy),                                     none),
        (confirm(DO_NOT_ACTIVATE),  status(S::RunningRecoveryImage),     to_done(healthy),                                     none),
        (confirm(DO_NOT_ACTIVATE),  status(S::RecoveryMode(REASON)),     wait_status,                                          none),
        (confirm(DO_NOT_ACTIVATE),  status(S::StatusPending),            wait_status,                                          none),
        (confirm(DO_NOT_ACTIVATE),  status(S::RecoveryPending(REASON)),  wait_status,                                          none),
        (confirm(DO_NOT_ACTIVATE),  status(S::BootFailure(REASON)),      failed(S::BootFailure(REASON)),                       none),
        (confirm(DO_NOT_ACTIVATE),  status(S::FatalError),               failed(S::FatalError),                                none),
        (confirm(ACTIVATE),         access_failed(),                     to_ended(at_activation),                              none),
        (confirm(ACTIVATE),         rejected(),                          to_ended(protocol(ACTIVATE)),                         none),
        (confirm(ACTIVATE),         status(S::DeviceHealthy),            activate,                                             one),
        (confirm(ACTIVATE),         status(S::RunningRecoveryImage),     activate,                                             one),
        (confirm(ACTIVATE),         status(S::StatusPending),            activate,                                             one),
        (confirm(ACTIVATE),         status(S::RecoveryPending(REASON)),  activate,                                             one),
        (confirm(ACTIVATE),         status(S::BootFailure(REASON)),      failed(S::BootFailure(REASON)),                       one),
        (confirm(ACTIVATE),         status(S::FatalError),               failed(S::FatalError),                                one),
    ];
    let source = NoImages;
    for (row, (phase, observation, (next, result), activation_count)) in
        rows.into_iter().enumerate()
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
    let access = || AgentError::Access {
        command: RecoveryCommand::IndirectFifoData,
        error: BusFault,
    };
    // Any chunk length serves, because `decide` returns the length unchanged.
    let chunk = FifoEntryCount::new(1);
    let fifo_not_empty = FifoPushWait::FifoNotEmpty;
    let pending = Observation::DeviceStatus {
        state: S::RecoveryPending(REASON),
        protocol_error: NO_ERROR,
    };
    #[rustfmt::skip]
    let rows = [
        // phase                          activation count   observation                                           next phase                                    step result
        (Phase::WaitForRecoveryStatus,    below_limit,       awaiting(),                                           (Phase::SelectImage(index),                   CONTINUE)),
        (Phase::WaitForRecoveryStatus,    at_limit,          awaiting(),                                           to_ended(SequenceError::ActivationLimit(index))),
        (Phase::SelectImage(index),       below_limit,       lookup(ImageLookup::Ready(&image)),                   (Phase::PushImage,                            CONTINUE)),
        (Phase::SelectImage(index),       below_limit,       lookup(ImageLookup::Ready(&partial)),                 to_ended(SequenceError::ImageSize { index, error: size_error })),
        (Phase::SelectImage(index),       below_limit,       lookup(ImageLookup::NotReady),                        (Phase::WaitForRecoveryStatus,                Ok(SequenceProgress::Waiting(SequenceWait::ImageNotReady(index))))),
        (Phase::SelectImage(index),       below_limit,       lookup(ImageLookup::UnknownIndex),                    to_ended(SequenceError::NoImageForIndex(index))),
        (Phase::PushImage,                below_limit,       push(Ok(FifoPushProgress::Continue)),                 (Phase::PushImage,                            CONTINUE)),
        (Phase::PushImage,                below_limit,       push(Ok(FifoPushProgress::ChunkWritten(chunk))),      (Phase::PushImage,                            Ok(SequenceProgress::ChunkWritten(chunk)))),
        (Phase::PushImage,                below_limit,       push(Ok(FifoPushProgress::Waiting(fifo_not_empty))),  (Phase::PushImage,                            Ok(SequenceProgress::Waiting(SequenceWait::PushImage(fifo_not_empty))))),
        (Phase::PushImage,                below_limit,       push(Ok(FifoPushProgress::Pushed)),                   (Phase::WaitForRecoveryPending,               CONTINUE)),
        (Phase::PushImage,                below_limit,       push(Err(FifoPushError::Register(access()))),         (Phase::PushImage,                            repeating(SequenceError::Push(FifoPushError::Register(access()))))),
        (Phase::PushImage,                below_limit,       failed_push(Err(FifoPushError::Register(access()))),  to_ended(SequenceError::Push(FifoPushError::Register(access())))),
        (Phase::WaitForRecoveryPending,   below_limit,       pending,                                              (Phase::WriteRecoveryCtrl(ACTIVATE),          CONTINUE)),
    ];
    let source = NoImages;
    for (row, (phase, activation_count, observation, (next, result))) in
        rows.into_iter().enumerate()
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
fn decide_with_an_observation_the_phase_does_not_accept_returns_sequence_ended() {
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
            result: Err(StepError::Ended(SequenceError::SequenceEnded)),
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
fn decide_in_wait_for_recovery_status_without_an_image_request_returns_the_transition() {
    use DeviceRecoveryStatus as R;
    let index = RecoveryImageIndex::new(0).expect("index 0 is a valid image index");
    let wait = Phase::WaitForRecoveryStatus;
    let status = |state| Observation::RecoveryStatus {
        state,
        image: index,
    };
    let waiting = |state| {
        (
            wait,
            Ok(SequenceProgress::Waiting(
                SequenceWait::WaitForRecoveryStatus {
                    state,
                    image: index,
                },
            )),
        )
    };
    let failed = |state| {
        to_done(SequenceOutcome::Failed {
            state,
            image: index,
        })
    };
    let access = || AgentError::Access {
        command: RecoveryCommand::RecoveryStatus,
        error: BusFault,
    };
    let none = ActivationCount::NONE;
    let one = ActivationCount::NONE.next();
    #[rustfmt::skip]
    let rows = [
        // activation count  observation                                  next phase   step result
        (none,               status(R::RecoverySuccessful),               waiting(R::RecoverySuccessful)),
        (one,                status(R::RecoverySuccessful),               to_done(SequenceOutcome::Recovered)),
        (none,               status(R::RecoveryFailed),                   waiting(R::RecoveryFailed)),
        (one,                status(R::RecoveryFailed),                   failed(R::RecoveryFailed)),
        (one,                status(R::RecoveryImageAuthenticationError), failed(R::RecoveryImageAuthenticationError)),
        (one,                status(R::ErrorEnteringRecoveryMode),        failed(R::ErrorEnteringRecoveryMode)),
        (one,                status(R::InvalidComponentAddressSpace),     failed(R::InvalidComponentAddressSpace)),
        (none,               status(R::NotInRecoveryMode),                waiting(R::NotInRecoveryMode)),
        (one,                status(R::BootingRecoveryImage),             waiting(R::BootingRecoveryImage)),
        (none,               Observation::AccessFailed(access()),         (wait,       repeating(SequenceError::Register(access())))),
    ];
    let source = NoImages;
    for (row, (activation_count, observation, (next, result))) in rows.into_iter().enumerate() {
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
    let device_failed = |state| to_done(SequenceOutcome::DeviceFailed { state });
    let failed = |state| {
        to_done(SequenceOutcome::Failed {
            state,
            image: index,
        })
    };
    let waiting = |wait| Ok(SequenceProgress::Waiting(wait));
    let access_failed = |command| {
        Observation::AccessFailed(AgentError::Access {
            command,
            error: BusFault,
        })
    };
    let register = |command| {
        repeating(SequenceError::Register(AgentError::Access {
            command,
            error: BusFault,
        }))
    };
    let device_command = RecoveryCommand::DeviceStatus;
    let recovery_command = RecoveryCommand::RecoveryStatus;
    #[rustfmt::skip]
    let rows = [
        // phase        observation                          next phase                 step result
        (pending,       device(S::BootFailure(REASON)),      device_failed(S::BootFailure(REASON))),
        (pending,       device(S::FatalError),               device_failed(S::FatalError)),
        (pending,       device(S::StatusPending),            (pending,                  waiting(SequenceWait::WaitForRecoveryPending(S::StatusPending)))),
        (pending,       device(S::RecoveryMode(REASON)),     (pending,                  waiting(SequenceWait::WaitForRecoveryPending(S::RecoveryMode(REASON))))),
        (pending,       access_failed(device_command),       (pending,                  register(device_command))),
        (read_recovery, recovery(R::RecoverySuccessful),     to_done(SequenceOutcome::Recovered)),
        (read_recovery, recovery(R::RecoveryFailed),         failed(R::RecoveryFailed)),
        (read_recovery, recovery(R::BootingRecoveryImage),   (read_device,              CONTINUE)),
        (read_recovery, recovery(R::AwaitingRecoveryImage),  (read_device,              CONTINUE)),
        (read_recovery, access_failed(recovery_command),     (read_recovery,            register(recovery_command))),
        (read_device,   device(S::DeviceHealthy),            to_done(SequenceOutcome::Recovered)),
        (read_device,   device(S::RunningRecoveryImage),     to_done(SequenceOutcome::Recovered)),
        (read_device,   device(S::FatalError),               device_failed(S::FatalError)),
        (read_device,   device(S::RecoveryMode(REASON)),     (Phase::WaitForRecoveryStatus, CONTINUE)),
        (read_device,   device(S::StatusPending),            (read_recovery,            waiting(SequenceWait::Activate(S::StatusPending)))),
        (read_device,   access_failed(device_command),       (read_device,              register(device_command))),
    ];
    let source = NoImages;
    for (row, (phase, observation, (next, result))) in rows.into_iter().enumerate() {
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
    let outcome = SequenceOutcome::Recovered;
    #[rustfmt::skip]
    let rows = [
        // phase                    next phase                step result
        (Phase::Done(outcome),      to_done(outcome)),
        (Phase::EndedWithError,     to_ended(SequenceError::SequenceEnded)),
    ];
    let source = NoImages;
    for (phase, (next, result)) in rows {
        let observation: Observation<'_, BusFault> = Observation::NoAccess;
        let transition = from_source(&source).decide(phase, observation);
        assert_eq!(transition, Transition { next, result }, "phase {phase:?}");
    }
}
