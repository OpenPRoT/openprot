// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Tables of [`RecoverySequence::decide`] and [`Phase::action`] without a
//! `ScriptedDevice`. Each table that [`assert_rows`] checks lists the rows of
//! 1 phase.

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

fn ended_with(error: SequenceError<BusFault>) -> StepResult {
    Err(StepError::Ended(error))
}

fn repeating(error: SequenceError<BusFault>) -> StepResult {
    Err(StepError::Repeating(error))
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

/// The fields of a sequence other than `push` that `decide` reads or writes:
/// `decide` stores the response time from `PROT_CAP`, counts each activation
/// and compares the count with the activation limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StoredFields {
    activation_count: ActivationCount,
    max_response_time: Option<MaxResponseTime>,
}

/// The values of a new sequence.
const NEW_SEQUENCE: StoredFields = StoredFields {
    activation_count: ActivationCount::NONE,
    max_response_time: None,
};

/// The values of a sequence after a `PROT_CAP` read.
const RESPONSE_TIME_STORED: StoredFields = StoredFields {
    max_response_time: Some(RESPONSE_TIME),
    ..NEW_SEQUENCE
};

/// The values of a sequence after 1 activation.
const ONE_ACTIVATION: StoredFields = StoredFields {
    activation_count: ActivationCount::NONE.next(),
    ..NEW_SEQUENCE
};

/// A row of a `decide` table for 1 phase: the observation, the next phase and
/// the result of the step.
type Row<'a> = (Observation<'a, BusFault>, Phase, StepResult);

/// Calls `decide` in `phase` for each row, on a new sequence that stores
/// `before`, and asserts the transition of the row and that the sequence
/// stores `after`.
#[track_caller]
fn assert_rows<const N: usize>(
    phase: Phase,
    before: StoredFields,
    after: StoredFields,
    rows: [Row<'_>; N],
) {
    let source = NoImages;
    for (row, (observation, next, result)) in rows.into_iter().enumerate() {
        let mut sequence = from_source(&source);
        sequence.activation_count = before.activation_count;
        sequence.max_response_time = before.max_response_time;
        let transition = sequence.decide(phase, observation);
        assert_eq!(
            transition,
            Transition { next, result },
            "transition, row {row}, phase {phase:?}"
        );
        let stored = StoredFields {
            activation_count: sequence.activation_count(),
            max_response_time: sequence.max_response_time(),
        };
        assert_eq!(stored, after, "stored values, row {row}, phase {phase:?}");
    }
}

/// [`assert_rows`] on a new sequence: asserts that the sequence still stores
/// [`NEW_SEQUENCE`] after each row.
#[track_caller]
fn assert_transitions<const N: usize>(phase: Phase, rows: [Row<'_>; N]) {
    assert_rows(phase, NEW_SEQUENCE, NEW_SEQUENCE, rows);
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
fn decide_in_both_prot_cap_reads_returns_the_transition_and_stores_max_response_time() {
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
    let missing = |bits| ended_with(SequenceError::MissingCapabilities(bits));
    // `decide` stores the response time of each `PROT_CAP` that the read
    // returns, also when a capability is missing.
    #[rustfmt::skip]
    let read_prot_cap = [
        // observation                next phase                step result
        (cap(Capabilities::all()),    Phase::ReadDeviceStatus,  CONTINUE),
        (cap(Capabilities::empty()),  ENDED,                    missing(status)),
    ];
    assert_rows(
        Phase::ReadProtCap,
        NEW_SEQUENCE,
        RESPONSE_TIME_STORED,
        read_prot_cap,
    );
    #[rustfmt::skip]
    let read_prot_cap_failed = [
        // observation     next phase           step result
        (access_failed(),  Phase::ReadProtCap,  register()),
    ];
    assert_transitions(Phase::ReadProtCap, read_prot_cap_failed);
    #[rustfmt::skip]
    let read_prot_cap_for_push = [
        // observation                         next phase         step result
        (cap(push),                            after_push_check,  CONTINUE),
        (cap(Capabilities::FIFO_CMS_SUPPORT),  ENDED,             missing(Capabilities::PUSH_C_IMAGE_SUPPORT)),
    ];
    assert_rows(
        Phase::ReadProtCapForPush,
        NEW_SEQUENCE,
        RESPONSE_TIME_STORED,
        read_prot_cap_for_push,
    );
    #[rustfmt::skip]
    let read_prot_cap_for_push_failed = [
        // observation     next phase                  step result
        (access_failed(),  Phase::ReadProtCapForPush,  register()),
    ];
    assert_transitions(Phase::ReadProtCapForPush, read_prot_cap_for_push_failed);
}

#[test]
fn decide_in_read_device_status_returns_the_transition_for_each_state() {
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
    let read_device_status = [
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
        (Observation::AccessFailed(access()),  read,                       repeating(SequenceError::Register(access()))),
    ];
    assert_transitions(read, read_device_status);
}

#[test]
fn decide_in_write_and_confirm_recovery_ctrl_returns_the_transition_and_counts_the_activation() {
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
    #[rustfmt::skip]
    let write_do_not_activate = [
        // observation                      next phase                 step result
        (Observation::RecoveryCtrlWritten,  confirm(DO_NOT_ACTIVATE),  CONTINUE),
        (access_failed(),                   write(DO_NOT_ACTIVATE),    repeating(register)),
    ];
    assert_transitions(write(DO_NOT_ACTIVATE), write_do_not_activate);
    #[rustfmt::skip]
    let write_activate = [
        // observation                      next phase          step result
        (Observation::RecoveryCtrlWritten,  confirm(ACTIVATE),  CONTINUE),
        (access_failed(),                   ENDED,              ended_with(at_activation)),
    ];
    assert_transitions(write(ACTIVATE), write_activate);
    #[rustfmt::skip]
    let confirm_do_not_activate = [
        // observation                        next phase                  step result
        (access_failed(),                     ENDED,                      ended_with(register)),
        (rejected(),                          ENDED,                      ended_with(protocol(DO_NOT_ACTIVATE))),
        (status(S::DeviceHealthy),            Phase::Done(HEALTHY),       done(HEALTHY)),
        (status(S::RunningRecoveryImage),     Phase::Done(HEALTHY),       done(HEALTHY)),
        (status(S::RecoveryMode(REASON)),     wait_status,                CONTINUE),
        (status(S::DeviceError),              wait_status,                CONTINUE),
        (status(S::StatusPending),            wait_status,                CONTINUE),
        (status(S::RecoveryPending(REASON)),  wait_status,                CONTINUE),
        (status(S::BootFailure(REASON)),      Phase::Done(BOOT_FAILURE),  done(BOOT_FAILURE)),
        (status(S::FatalError),               Phase::Done(FATAL_ERROR),   done(FATAL_ERROR)),
    ];
    assert_transitions(confirm(DO_NOT_ACTIVATE), confirm_do_not_activate);
    // A failed read or a protocol error ends the sequence before `decide`
    // counts the activation.
    #[rustfmt::skip]
    let confirm_activate_error = [
        // observation     next phase  step result
        (access_failed(),  ENDED,      ended_with(at_activation)),
        (rejected(),       ENDED,      ended_with(protocol(ACTIVATE))),
    ];
    assert_transitions(confirm(ACTIVATE), confirm_activate_error);
    // `decide` counts the activation when `DEVICE_STATUS` reports no protocol
    // error.
    #[rustfmt::skip]
    let confirm_activate = [
        // observation                        next phase                  step result
        (status(S::DeviceHealthy),            read_recovery,              CONTINUE),
        (status(S::RunningRecoveryImage),     read_recovery,              CONTINUE),
        (status(S::RecoveryMode(REASON)),     read_recovery,              CONTINUE),
        (status(S::DeviceError),              read_recovery,              CONTINUE),
        (status(S::StatusPending),            read_recovery,              CONTINUE),
        (status(S::RecoveryPending(REASON)),  read_recovery,              CONTINUE),
        (status(S::BootFailure(REASON)),      Phase::Done(BOOT_FAILURE),  done(BOOT_FAILURE)),
        (status(S::FatalError),               Phase::Done(FATAL_ERROR),   done(FATAL_ERROR)),
    ];
    assert_rows(
        confirm(ACTIVATE),
        NEW_SEQUENCE,
        ONE_ACTIVATION,
        confirm_activate,
    );
}

#[test]
fn decide_in_select_image_and_push_image_returns_the_transition() {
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
    let lookup = Observation::Image;
    let push = |result| Observation::Push {
        result,
        failed: false,
    };
    let failed_push = |result| Observation::Push {
        result,
        failed: true,
    };
    // Any chunk length serves, because `decide` returns the length unchanged.
    let chunk = FifoEntryCount::new(1);
    let fifo_not_empty = FifoPushWait::FifoNotEmpty;
    #[rustfmt::skip]
    let select_image = [
        // observation                          next phase                     step result
        (lookup(ImageLookup::Ready(&image)),    Phase::PushImage,              CONTINUE),
        (lookup(ImageLookup::Ready(&partial)),  ENDED,                         ended_with(SequenceError::ImageSize { index, error: size_error })),
        (lookup(ImageLookup::NotReady),         Phase::WaitForRecoveryStatus,  Ok(SequenceProgress::Waiting(SequenceWait::ImageNotReady(index)))),
        (lookup(ImageLookup::UnknownIndex),     ENDED,                         ended_with(SequenceError::NoImageForIndex(index))),
    ];
    assert_transitions(Phase::SelectImage(index), select_image);
    #[rustfmt::skip]
    let push_image = [
        // observation                                         next phase                      step result
        (push(Ok(FifoPushProgress::Continue)),                 Phase::PushImage,               CONTINUE),
        (push(Ok(FifoPushProgress::ChunkWritten(chunk))),      Phase::PushImage,               Ok(SequenceProgress::ChunkWritten(chunk))),
        (push(Ok(FifoPushProgress::Waiting(fifo_not_empty))),  Phase::PushImage,               Ok(SequenceProgress::Waiting(SequenceWait::PushImage(fifo_not_empty)))),
        (push(Ok(FifoPushProgress::Pushed)),                   Phase::WaitForRecoveryPending,  CONTINUE),
        (push(Err(status_fault())),                            Phase::PushImage,               repeating(SequenceError::Push(status_fault()))),
        (failed_push(Err(chunk_fault())),                      ENDED,                          ended_with(SequenceError::Push(chunk_fault()))),
        (failed_push(Err(FifoPushError::PushFailed)),          ENDED,                          ended_with(SequenceError::Inconsistent)),
        (push(Err(FifoPushError::PushFailed)),                 ENDED,                          ended_with(SequenceError::Inconsistent)),
    ];
    assert_transitions(Phase::PushImage, push_image);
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
            result: ended_with(SequenceError::Inconsistent),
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
fn decide_in_wait_for_recovery_status_returns_the_transition() {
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
    let ends_failed = |state| {
        (
            status(state),
            Phase::Done(failed(state)),
            done(failed(state)),
        )
    };
    let access = || AgentError::Access {
        command: RecoveryCommand::RecoveryStatus,
        error: BusFault,
    };
    #[rustfmt::skip]
    let wait_for_recovery_status = [
        // observation                                 next phase                  step result
        (status(R::AwaitingRecoveryImage),             Phase::SelectImage(index),  CONTINUE),
        (status(R::RecoverySuccessful),                wait,                       waiting(R::RecoverySuccessful)),
        (status(R::RecoveryFailed),                    wait,                       waiting(R::RecoveryFailed)),
        (status(R::RecoveryImageAuthenticationError),  wait,                       waiting(R::RecoveryImageAuthenticationError)),
        (status(R::ErrorEnteringRecoveryMode),         wait,                       waiting(R::ErrorEnteringRecoveryMode)),
        (status(R::InvalidComponentAddressSpace),      wait,                       waiting(R::InvalidComponentAddressSpace)),
        (status(R::BootingRecoveryImage),              wait,                       waiting(R::BootingRecoveryImage)),
        (status(R::NotInRecoveryMode),                 wait,                       waiting(R::NotInRecoveryMode)),
        (Observation::AccessFailed(access()),          wait,                       repeating(SequenceError::Register(access()))),
    ];
    assert_transitions(wait, wait_for_recovery_status);
    // The rows below run on a sequence at the activation limit, so
    // `AwaitingRecoveryImage` ends with `ActivationLimit`.
    const _: () = assert!(ONE_ACTIVATION.activation_count.get() == MAX_ACTIVATIONS.get());
    #[rustfmt::skip]
    let wait_after_activation = [
        // observation                      next phase               step result
        (status(R::AwaitingRecoveryImage),  ENDED,                   ended_with(SequenceError::ActivationLimit(index))),
        (status(R::RecoverySuccessful),     Phase::Done(RECOVERED),  done(RECOVERED)),
        ends_failed(R::RecoveryFailed),
        ends_failed(R::RecoveryImageAuthenticationError),
        ends_failed(R::ErrorEnteringRecoveryMode),
        ends_failed(R::InvalidComponentAddressSpace),
        (status(R::BootingRecoveryImage),   wait,                    waiting(R::BootingRecoveryImage)),
        (status(R::NotInRecoveryMode),      wait,                    waiting(R::NotInRecoveryMode)),
    ];
    assert_rows(wait, ONE_ACTIVATION, ONE_ACTIVATION, wait_after_activation);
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
    let failed = |state| SequenceOutcome::Failed {
        state,
        image: index,
    };
    let ends_failed = |state| {
        (
            recovery(state),
            Phase::Done(failed(state)),
            done(failed(state)),
        )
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
    let wait_for_recovery_pending = [
        // observation                        next phase                           step result
        (device(S::RecoveryPending(REASON)),  Phase::WriteRecoveryCtrl(ACTIVATE),  CONTINUE),
        (device(S::BootFailure(REASON)),      Phase::Done(BOOT_FAILURE),           done(BOOT_FAILURE)),
        (device(S::FatalError),               Phase::Done(FATAL_ERROR),            done(FATAL_ERROR)),
        (device(S::StatusPending),            pending,                             waiting(SequenceWait::WaitForRecoveryPending(S::StatusPending))),
        (device(S::RecoveryMode(REASON)),     pending,                             waiting(SequenceWait::WaitForRecoveryPending(S::RecoveryMode(REASON)))),
        (device(S::DeviceHealthy),            pending,                             waiting(SequenceWait::WaitForRecoveryPending(S::DeviceHealthy))),
        (device(S::DeviceError),              pending,                             waiting(SequenceWait::WaitForRecoveryPending(S::DeviceError))),
        (device(S::RunningRecoveryImage),     pending,                             waiting(SequenceWait::WaitForRecoveryPending(S::RunningRecoveryImage))),
        (access_failed(device_command),       pending,                             register(device_command)),
    ];
    assert_transitions(pending, wait_for_recovery_pending);
    #[rustfmt::skip]
    let activate_read_recovery_status = [
        // observation                        next phase               step result
        (recovery(R::RecoverySuccessful),     Phase::Done(RECOVERED),  done(RECOVERED)),
        ends_failed(R::RecoveryFailed),
        ends_failed(R::RecoveryImageAuthenticationError),
        ends_failed(R::ErrorEnteringRecoveryMode),
        ends_failed(R::InvalidComponentAddressSpace),
        (recovery(R::BootingRecoveryImage),   read_device,             CONTINUE),
        (recovery(R::AwaitingRecoveryImage),  read_device,             CONTINUE),
        (recovery(R::NotInRecoveryMode),      read_device,             CONTINUE),
        (access_failed(recovery_command),     read_recovery,           register(recovery_command)),
    ];
    assert_transitions(read_recovery, activate_read_recovery_status);
    #[rustfmt::skip]
    let activate_read_device_status = [
        // observation                        next phase                     step result
        (device(S::DeviceHealthy),            Phase::Done(RECOVERED),        done(RECOVERED)),
        (device(S::RunningRecoveryImage),     Phase::Done(RECOVERED),        done(RECOVERED)),
        (device(S::BootFailure(REASON)),      Phase::Done(BOOT_FAILURE),     done(BOOT_FAILURE)),
        (device(S::FatalError),               Phase::Done(FATAL_ERROR),      done(FATAL_ERROR)),
        (device(S::RecoveryMode(REASON)),     Phase::WaitForRecoveryStatus,  CONTINUE),
        (device(S::StatusPending),            read_recovery,                 waiting(SequenceWait::Activate(S::StatusPending))),
        (device(S::DeviceError),              read_recovery,                 waiting(SequenceWait::Activate(S::DeviceError))),
        (device(S::RecoveryPending(REASON)),  read_recovery,                 waiting(SequenceWait::Activate(S::RecoveryPending(REASON)))),
        (access_failed(device_command),       read_device,                   register(device_command)),
    ];
    assert_transitions(read_device, activate_read_device_status);
}
