// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`run_sequence`] asserts each step result, and [`ScriptedDevice`]
//! asserts each register access, as the doc comment of [`run_sequence`]
//! describes. A test that calls [`run`], [`run_with`] or [`run_sequence`]
//! adds an `assert` only for a value outside the script, such as the
//! activation count.

use std::cell::Cell;

use openprot_ocp_recovery_api::regs::{
    FifoRegionType, FifoReset, ProtCap, RecoveryReason, RecoveryReasonCode, FIFO_ENTRY_BYTES,
    PROT_CAP_MAGIC,
};
use openprot_ocp_recovery_api::ResponseError;
use zerocopy::IntoBytes;

use super::*;
use crate::script::{
    device_status, device_status_no_error, fifo_size, indirect_fifo_ctrl_bytes,
    indirect_fifo_status_with, max_transfer_size, prot_cap_read, prot_cap_with_response_time,
    BusFault, ExpectedRegisterAccess, FifoFill, ScriptedDevice, VecImage, FIFO_SIZE_ENTRY_COUNT,
    TEST_MAX_RESPONSE_TIME,
};

mod further_images;
mod steps;

use steps::*;

#[test]
fn the_sequence_pushes_and_activates_the_image() {
    let mut steps = until_activation();
    steps.extend([
        (
            Some(recovery_status(
                DeviceRecoveryStatus::BootingRecoveryImage,
                0,
            )),
            CONTINUE,
        ),
        (
            Some(device_status_no_error(ReportedState::StatusPending)),
            waiting(SequenceWait::Activate(ReportedState::StatusPending)),
        ),
        (
            Some(recovery_status(DeviceRecoveryStatus::RecoverySuccessful, 0)),
            done(SequenceOutcome::Recovered),
        ),
        (None, done(SequenceOutcome::Recovered)),
    ]);
    let sequence = run(steps);
    assert_eq!(sequence.activation_count().get(), 1);
    // `decide` clears `push` on each transition to a phase other than
    // `PushImage`.
    assert!(
        sequence.push.is_none(),
        "`push` is still `Some` after `Recovered`"
    );
}

#[test]
fn a_healthy_device_without_the_push_capabilities_ends_the_sequence_with_device_healthy() {
    for state in [
        ReportedState::DeviceHealthy,
        ReportedState::RunningRecoveryImage,
    ] {
        let sequence = run([
            (
                Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
                CONTINUE,
            ),
            (
                Some(device_status_no_error(state)),
                done(SequenceOutcome::DeviceHealthy),
            ),
            (None, done(SequenceOutcome::DeviceHealthy)),
        ]);
        assert_eq!(sequence.activation_count().get(), 0);
    }
}

#[test]
fn a_failed_device_with_only_the_status_capability_ends_the_sequence_with_device_failed() {
    let boot_failure = ReportedState::BootFailure(RecoveryReasonCode::spec(
        RecoveryReason::GenericHardwareError,
    ));
    for state in [boot_failure, ReportedState::FatalError] {
        run([
            (
                Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
                CONTINUE,
            ),
            (Some(device_status_no_error(state)), device_failed(state)),
            (None, device_failed(state)),
        ]);
    }
}

#[test]
fn a_first_prot_cap_without_the_status_bit_ends_the_sequence_with_missing_capabilities() {
    // With or without push C-image support and FIFO CMS support, the
    // first check reports only the device status capability, because the
    // second check covers push C-image support and FIFO CMS support.
    for reported in [
        RecoverySequence::CAPABILITIES_FOR_PUSH,
        Capabilities::FIFO_CMS_SUPPORT,
        Capabilities::PUSH_C_IMAGE_SUPPORT,
        Capabilities::empty(),
    ] {
        run([
            (
                Some(prot_cap_read(reported)),
                Err(SequenceError::MissingCapabilities(
                    RecoverySequence::CAPABILITIES_FOR_STATUS,
                )),
            ),
            (None, ended()),
        ]);
    }
}

#[test]
fn a_second_prot_cap_without_a_push_bit_ends_the_sequence_with_missing_capabilities() {
    for missing in [
        Capabilities::PUSH_C_IMAGE_SUPPORT,
        Capabilities::FIFO_CMS_SUPPORT,
        // Push C-image support and FIFO CMS support: the error reports
        // both missing bits.
        RecoverySequence::CAPABILITIES_FOR_PUSH,
    ] {
        let mut steps = until_second_prot_cap_read();
        steps.extend([
            (
                Some(prot_cap_read(
                    RecoverySequence::CAPABILITIES_FOR_PUSH.difference(missing),
                )),
                Err(SequenceError::MissingCapabilities(missing)),
            ),
            (None, ended()),
        ]);
        run(steps);
    }
}

#[test]
fn max_response_time_holds_the_time_of_the_last_prot_cap_read() {
    // The 2 reads report different times, so the test tells the time of
    // the second read from the time of the first.
    const FIRST: MaxResponseTime = MaxResponseTime { exponent: 10 };
    const SECOND: MaxResponseTime = MaxResponseTime { exponent: 12 };
    let mut sequence = default_sequence();
    assert_eq!(
        sequence.max_response_time(),
        None,
        "before the first PROT_CAP read"
    );
    let mut device = ScriptedDevice::new([
        prot_cap_read_with_time(RecoverySequence::CAPABILITIES_FOR_STATUS, FIRST),
        device_status_no_error(ReportedState::RecoveryMode(
            RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
        )),
        prot_cap_read_with_time(RecoverySequence::CAPABILITIES_FOR_PUSH, SECOND),
    ]);
    let mut scratch = [0u8; SCRATCH_BYTES];
    // The time after each step: the `DEVICE_STATUS` read keeps the time
    // of the first `PROT_CAP` read.
    let expected = [FIRST, FIRST, SECOND];
    for (step, time) in expected.into_iter().enumerate() {
        assert_eq!(
            sequence.step(&mut device, &mut scratch),
            CONTINUE,
            "step {step}"
        );
        assert_eq!(sequence.max_response_time(), Some(time), "step {step}");
    }
    device.assert_done();
}

#[test]
fn max_response_time_keeps_the_time_after_a_prot_cap_that_does_not_parse() {
    let sequence = run([prot_cap_that_does_not_parse()]);
    assert_eq!(sequence.max_response_time(), None);
    let mut steps = until_second_prot_cap_read();
    steps.push(prot_cap_that_does_not_parse());
    let sequence = run(steps);
    assert_eq!(sequence.max_response_time(), Some(TEST_MAX_RESPONSE_TIME));
}

#[test]
fn max_response_time_holds_the_time_of_a_prot_cap_with_a_missing_bit() {
    // The sequence stores the time before the capability check, so a
    // `PROT_CAP` that ends the sequence also sets the time.
    const TIME: MaxResponseTime = MaxResponseTime { exponent: 10 };
    let sequence = run([(
        Some(prot_cap_read_with_time(Capabilities::empty(), TIME)),
        Err(SequenceError::MissingCapabilities(
            RecoverySequence::CAPABILITIES_FOR_STATUS,
        )),
    )]);
    assert_eq!(sequence.max_response_time(), Some(TIME));
}

#[test]
fn a_prot_cap_of_a_flashless_fifo_device_in_both_reads_passes_both_checks() {
    // A flashless Device that takes images through the FIFO sets more bits
    // than both checks require.
    let flashless_fifo = Capabilities::IDENTIFICATION
        .union(Capabilities::DEVICE_STATUS)
        .union(Capabilities::RECOVERY_MEMORY_ACCESS)
        .union(Capabilities::PUSH_C_IMAGE_SUPPORT)
        .union(Capabilities::HARDWARE_STATUS)
        .union(Capabilities::FLASHLESS_BOOT)
        .union(Capabilities::FIFO_CMS_SUPPORT);
    run([
        (Some(prot_cap_read(flashless_fifo)), CONTINUE),
        (
            Some(device_status_no_error(ReportedState::RecoveryMode(
                RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
            ))),
            CONTINUE,
        ),
        (Some(prot_cap_read(flashless_fifo)), CONTINUE),
    ]);
}

#[test]
fn first_prot_cap_magic_mismatch_then_the_read_repeats() {
    run([
        prot_cap_that_does_not_parse(),
        (
            Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
            CONTINUE,
        ),
    ]);
}

#[test]
fn second_prot_cap_magic_mismatch_then_the_read_repeats() {
    let mut steps = until_second_prot_cap_read();
    steps.extend([
        prot_cap_that_does_not_parse(),
        (
            Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_PUSH)),
            CONTINUE,
        ),
    ]);
    run(steps);
}

#[test]
fn a_failure_state_before_the_first_activation_keeps_the_sequence_waiting() {
    // `request` is the last step of `until_request`, the `RECOVERY_STATUS`
    // read that requests the image. The test puts `request` back after
    // the `RecoveryFailed` read and a bus fault on the next
    // `RECOVERY_STATUS` read, so the sequence waits on `RecoveryFailed` and
    // returns the bus fault as an error before the image request.
    let mut steps = until_request();
    let request = steps
        .pop()
        .expect("until_request ends with the image request");
    steps.extend([
        (
            Some(recovery_status(DeviceRecoveryStatus::RecoveryFailed, 0)),
            waiting(SequenceWait::WaitForRecoveryStatus {
                state: DeviceRecoveryStatus::RecoveryFailed,
                image: index(0),
            }),
        ),
        (
            Some(ExpectedRegisterAccess::BusFault(
                RecoveryCommand::RecoveryStatus,
            )),
            Err(access_failed(RecoveryCommand::RecoveryStatus)),
        ),
        request,
    ]);
    run(steps);
}

#[test]
fn a_failure_state_after_the_activation_ends_the_sequence_with_failed() {
    for state in [
        DeviceRecoveryStatus::RecoveryFailed,
        DeviceRecoveryStatus::RecoveryImageAuthenticationError,
        DeviceRecoveryStatus::ErrorEnteringRecoveryMode,
        DeviceRecoveryStatus::InvalidComponentAddressSpace,
    ] {
        let failed = SequenceOutcome::Failed {
            state,
            image: index(0),
        };
        let mut steps = until_activation();
        steps.extend([
            (Some(recovery_status(state, 0)), done(failed)),
            (None, done(failed)),
        ]);
        run(steps);
    }
}

#[test]
fn a_failure_state_after_a_return_to_recovery_mode_ends_the_sequence_with_failed() {
    let failed = SequenceOutcome::Failed {
        state: DeviceRecoveryStatus::RecoveryFailed,
        image: index(0),
    };
    let mut steps = until_activation();
    steps.extend([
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
            Some(recovery_status(DeviceRecoveryStatus::RecoveryFailed, 0)),
            done(failed),
        ),
    ]);
    run(steps);
}

#[test]
fn successful_after_a_return_to_recovery_mode_ends_the_sequence_with_recovered() {
    let mut steps = until_activation();
    steps.extend([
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
            Some(recovery_status(DeviceRecoveryStatus::RecoverySuccessful, 0)),
            done(SequenceOutcome::Recovered),
        ),
        (None, done(SequenceOutcome::Recovered)),
    ]);
    let sequence = run(steps);
    assert_eq!(sequence.activation_count().get(), 1);
}

#[test]
fn successful_before_the_first_activation_keeps_the_sequence_waiting() {
    // `request` is the last step of `until_request`, the `RECOVERY_STATUS`
    // read that requests the image. The test puts `request` back after
    // the `RecoverySuccessful` read, so the sequence waits on
    // `RecoverySuccessful` before the image request.
    let mut steps = until_request();
    let request = steps
        .pop()
        .expect("until_request ends with the image request");
    steps.extend([
        (
            Some(recovery_status(DeviceRecoveryStatus::RecoverySuccessful, 0)),
            waiting(SequenceWait::WaitForRecoveryStatus {
                state: DeviceRecoveryStatus::RecoverySuccessful,
                image: index(0),
            }),
        ),
        request,
    ]);
    run(steps);
}

#[test]
fn a_protocol_error_after_each_recovery_ctrl_write_ends_the_sequence_with_protocol() {
    for (activation, mut steps, write) in before_each_recovery_ctrl_write() {
        steps.extend([
            (Some(write), CONTINUE),
            (
                Some(device_status(
                    ReportedState::RecoveryMode(RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED),
                    ProtocolError::UnsupportedParameter,
                )),
                Err(SequenceError::Protocol {
                    activation,
                    error: ProtocolError::UnsupportedParameter,
                }),
            ),
            (None, ended()),
        ]);
        let sequence = run(steps);
        assert_eq!(sequence.activation_count().get(), 0, "{activation:?}");
    }
}

#[test]
fn device_status_bus_fault_after_the_first_recovery_ctrl_write_ends_the_sequence_with_access() {
    let mut steps = until_first_write();
    steps.extend([
        (Some(recovery_ctrl_write(DO_NOT_ACTIVATE_BYTE)), CONTINUE),
        (
            Some(ExpectedRegisterAccess::BusFault(
                RecoveryCommand::DeviceStatus,
            )),
            Err(access_failed(RecoveryCommand::DeviceStatus)),
        ),
        (None, ended()),
    ]);
    let sequence = run(steps);
    assert_eq!(sequence.activation_count().get(), 0);
}

#[test]
fn device_status_bus_fault_after_the_activation_write_ends_the_sequence_with_register_at_activation(
) {
    let mut steps = until_activation_write();
    steps.extend([
        (Some(recovery_ctrl_write(ACTIVATE_BYTE)), CONTINUE),
        (
            Some(ExpectedRegisterAccess::BusFault(
                RecoveryCommand::DeviceStatus,
            )),
            Err(access_failed_at_activation(RecoveryCommand::DeviceStatus)),
        ),
        (None, ended()),
    ]);
    let sequence = run(steps);
    assert_eq!(sequence.activation_count().get(), 0);
}

#[test]
fn a_healthy_device_after_the_first_recovery_ctrl_write_ends_the_sequence_with_device_healthy() {
    for state in [
        ReportedState::DeviceHealthy,
        ReportedState::RunningRecoveryImage,
    ] {
        let mut steps = until_first_write();
        steps.extend([
            (Some(recovery_ctrl_write(DO_NOT_ACTIVATE_BYTE)), CONTINUE),
            (
                Some(device_status_no_error(state)),
                done(SequenceOutcome::DeviceHealthy),
            ),
            (None, done(SequenceOutcome::DeviceHealthy)),
        ]);
        let sequence = run(steps);
        assert_eq!(sequence.activation_count().get(), 0, "{state:?}");
    }
}

#[test]
fn a_healthy_device_after_the_activation_write_ends_the_sequence_with_recovered() {
    for state in [
        ReportedState::DeviceHealthy,
        ReportedState::RunningRecoveryImage,
    ] {
        let mut steps = until_activation_write();
        steps.extend([
            (Some(recovery_ctrl_write(ACTIVATE_BYTE)), CONTINUE),
            (Some(device_status_no_error(state)), CONTINUE),
            (
                Some(recovery_status(
                    DeviceRecoveryStatus::BootingRecoveryImage,
                    0,
                )),
                CONTINUE,
            ),
            (
                Some(device_status_no_error(state)),
                done(SequenceOutcome::Recovered),
            ),
            (None, done(SequenceOutcome::Recovered)),
        ]);
        let sequence = run(steps);
        assert_eq!(sequence.activation_count().get(), 1, "{state:?}");
    }
}

#[test]
fn a_device_failure_after_each_recovery_ctrl_write_ends_the_sequence_with_device_failed() {
    let boot_failure = ReportedState::BootFailure(RecoveryReasonCode::spec(
        RecoveryReason::GenericHardwareError,
    ));
    for state in [boot_failure, ReportedState::FatalError] {
        for (activation, mut steps, write) in before_each_recovery_ctrl_write() {
            steps.extend([
                (Some(write), CONTINUE),
                (Some(device_status_no_error(state)), device_failed(state)),
                (None, device_failed(state)),
            ]);
            let sequence = run(steps);
            // The confirm read reports no protocol error, so the
            // activation write counts before the sequence ends.
            let expected_count = match activation {
                RecoveryImageActivation::DoNotActivateRecoveryImage => 0,
                RecoveryImageActivation::ActivateRecoveryImage => 1,
            };
            assert_eq!(
                sequence.activation_count().get(),
                expected_count,
                "{activation:?} with {state:?}"
            );
        }
    }
}

#[test]
fn first_recovery_ctrl_write_bus_fault_then_the_write_repeats() {
    let mut steps = until_first_write();
    steps.push((
        Some(ExpectedRegisterAccess::BusFault(
            RecoveryCommand::RecoveryCtrl,
        )),
        Err(access_failed(RecoveryCommand::RecoveryCtrl)),
    ));
    // The repeated write and the steps after the write, as in
    // `until_request`.
    steps.extend(until_request().split_off(until_first_write().len()));
    run(steps);
}

#[test]
fn activation_write_bus_fault_ends_the_sequence_with_register_at_activation() {
    let mut steps = until_activation_write();
    steps.extend([
        (
            Some(ExpectedRegisterAccess::BusFault(
                RecoveryCommand::RecoveryCtrl,
            )),
            Err(access_failed_at_activation(RecoveryCommand::RecoveryCtrl)),
        ),
        (None, ended()),
    ]);
    let sequence = run(steps);
    assert_eq!(sequence.activation_count().get(), 0);
}

#[test]
fn max_transfer_below_fifo_size_then_the_status_read_repeats() {
    run_with(FifoChunkCap::FifoSize, max_transfer_below_fifo_size_steps());
}

#[test]
fn chunk_write_bus_fault_ends_the_sequence_with_push_access() {
    let mut steps = until_request();
    // The push up to the chunk write, which fails.
    steps.extend(push().into_iter().take_while(|(access, _)| {
        !matches!(
            access,
            Some(ExpectedRegisterAccess::Write(
                RecoveryCommand::IndirectFifoData,
                _
            ))
        )
    }));
    steps.push((
        Some(ExpectedRegisterAccess::BusFault(
            RecoveryCommand::IndirectFifoData,
        )),
        Err(SequenceError::Push(FifoPushError::Register(
            AgentError::Access {
                command: RecoveryCommand::IndirectFifoData,
                error: BusFault,
            },
        ))),
    ));
    let sequence = run(steps);
    assert!(
        sequence.has_ended(),
        "the failed `INDIRECT_FIFO_DATA` write ended the push and the sequence"
    );
    run_sequence(sequence, [(None, ended()), (None, ended())]);
}

#[test]
fn a_device_failure_in_device_status_after_the_push_ends_the_sequence_with_device_failed() {
    // A reason code other than
    // `RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED`, so the outcome shows
    // that the sequence keeps the code from the response.
    let boot_failure = ReportedState::BootFailure(RecoveryReasonCode::spec(
        RecoveryReason::GenericHardwareError,
    ));
    let mut steps = until_request();
    steps.extend(push());
    steps.push((
        Some(device_status_no_error(ReportedState::FatalError)),
        device_failed(ReportedState::FatalError),
    ));
    run(steps);

    let mut steps = until_activation();
    steps.extend([
        (
            Some(recovery_status(
                DeviceRecoveryStatus::BootingRecoveryImage,
                0,
            )),
            CONTINUE,
        ),
        (
            Some(device_status_no_error(boot_failure)),
            device_failed(boot_failure),
        ),
    ]);
    run(steps);
}

#[test]
fn a_healthy_device_after_the_activation_ends_the_sequence_with_recovered() {
    for state in [
        ReportedState::DeviceHealthy,
        ReportedState::RunningRecoveryImage,
    ] {
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(
                    DeviceRecoveryStatus::BootingRecoveryImage,
                    0,
                )),
                CONTINUE,
            ),
            (
                Some(device_status_no_error(state)),
                done(SequenceOutcome::Recovered),
            ),
        ]);
        run(steps);
    }
}

#[test]
fn status_pending_device_error_or_recovery_pending_returns_read_device_status_and_the_read_repeats()
{
    for state in [
        ReportedState::StatusPending,
        ReportedState::DeviceError,
        ReportedState::RecoveryPending(RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED),
    ] {
        // `ready` is the last step of `until_second_prot_cap_read`, the
        // `DEVICE_STATUS` read of `RecoveryMode`. The test puts
        // `ready` back after the wait, so the read repeats and the
        // sequence makes the second `PROT_CAP` read after the wait.
        let mut steps = until_second_prot_cap_read();
        let ready = steps
            .pop()
            .expect("until_second_prot_cap_read ends with the RecoveryMode read");
        steps.extend([
            (
                Some(device_status_no_error(state)),
                waiting(SequenceWait::ReadDeviceStatus(state)),
            ),
            ready,
            (
                Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_PUSH)),
                CONTINUE,
            ),
        ]);
        run(steps);
    }
}

#[test]
fn a_state_other_than_recovery_pending_or_a_failure_after_the_push_returns_wait_for_recovery_pending(
) {
    for state in [
        ReportedState::StatusPending,
        ReportedState::DeviceHealthy,
        ReportedState::DeviceError,
        ReportedState::RecoveryMode(RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED),
        ReportedState::RunningRecoveryImage,
    ] {
        // `pending` is the last step of `until_activation_write`, the
        // `DEVICE_STATUS` read of `RecoveryPending`. The test puts
        // `pending` back after the wait, so the read repeats and the
        // sequence makes the activation write after the wait.
        let mut steps = until_activation_write();
        let pending = steps
            .pop()
            .expect("until_activation_write ends with the RecoveryPending read");
        steps.extend([
            (
                Some(device_status_no_error(state)),
                waiting(SequenceWait::WaitForRecoveryPending(state)),
            ),
            pending,
            (Some(recovery_ctrl_write(ACTIVATE_BYTE)), CONTINUE),
        ]);
        run(steps);
    }
}

#[test]
fn a_push_step_without_a_stored_push_returns_inconsistent_then_sequence_ended() {
    // `decide` stores the push on the transition to `PushImage`, so a
    // sequence is in `PushImage` without a stored push only after a bug.
    let mut sequence = default_sequence();
    sequence.phase = Phase::PushImage;
    let mut device = ScriptedDevice::new([]);
    let mut scratch = [0u8; SCRATCH_BYTES];
    assert_eq!(
        sequence.step(&mut device, &mut scratch),
        Err(SequenceError::Inconsistent),
        "the push step without a stored push"
    );
    assert!(sequence.has_ended(), "`Inconsistent` ended the sequence");
    assert_eq!(
        sequence.step(&mut device, &mut scratch),
        ended(),
        "the step after Inconsistent"
    );
    device.assert_done();
}

#[test]
fn display_names_the_cause() {
    let protocol: SequenceError<BusFault> = SequenceError::Protocol {
        activation: RecoveryImageActivation::ActivateRecoveryImage,
        error: ProtocolError::GeneralProtocolError,
    };
    assert_eq!(
        protocol.to_string(),
        "RecoveryCtrl write with activation ActivateRecoveryImage reported protocol error GeneralProtocolError"
    );
    let missing: SequenceError<BusFault> =
        SequenceError::MissingCapabilities(Capabilities::FIFO_CMS_SUPPORT);
    assert_eq!(
        missing.to_string(),
        "ProtCap lacks capabilities Capabilities(FIFO_CMS_SUPPORT)"
    );
    let no_image: SequenceError<BusFault> = SequenceError::NoImageForIndex(index(1));
    assert_eq!(no_image.to_string(), "no image for index 1");
    let refused = VecImage(PARTIAL_ENTRY_IMAGE.to_vec());
    let error = FifoImagePush::new(
        &refused,
        CMS,
        ImageSizeAlignment::ENTRY,
        FifoChunkCap::UsableCapacity,
    )
    .err()
    .expect("FifoImagePush::new refuses an image of a partial entry");
    let size: SequenceError<BusFault> = SequenceError::ImageSize {
        index: index(0),
        error,
    };
    assert_eq!(size.to_string(), "index 0: image size of 3 bytes refused");
    let limit: SequenceError<BusFault> = SequenceError::ActivationLimit(index(2));
    assert_eq!(
        limit.to_string(),
        "activation limit reached at the request for index 2"
    );
    assert_eq!(
        SequenceError::<BusFault>::Inconsistent.to_string(),
        "a bug in RecoverySequence: a step got a result that the phase does not accept"
    );
    assert_eq!(
        SequenceError::<BusFault>::SequenceEnded.to_string(),
        "the sequence has ended"
    );
    // The `Register` and `Push` arms print the inner error unchanged.
    let register_error = AgentError::Access {
        command: RecoveryCommand::DeviceStatus,
        error: BusFault,
    };
    let register_text = register_error.to_string();
    assert_eq!(
        SequenceError::Register(register_error).to_string(),
        register_text
    );
    let push_error = FifoPushError::Register(AgentError::Access {
        command: RecoveryCommand::IndirectFifoData,
        error: BusFault,
    });
    let push_text = push_error.to_string();
    assert_eq!(SequenceError::Push(push_error).to_string(), push_text);
}

#[test]
fn has_ended_returns_false_before_the_first_step() {
    assert!(!default_sequence().has_ended(), "no step has run");
}

#[test]
fn has_ended_returns_false_after_a_prot_cap_magic_mismatch() {
    let sequence = run([prot_cap_that_does_not_parse()]);
    assert!(
        !sequence.has_ended(),
        "the next step repeats the `PROT_CAP` read"
    );
}

#[test]
fn has_ended_returns_true_after_done() {
    let sequence = run([
        (
            Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
            CONTINUE,
        ),
        (
            Some(device_status_no_error(ReportedState::DeviceHealthy)),
            done(SequenceOutcome::DeviceHealthy),
        ),
    ]);
    assert!(sequence.has_ended(), "`Done` ended the sequence");
}

#[test]
fn has_ended_returns_true_after_missing_capabilities() {
    let sequence = run([(
        Some(prot_cap_read(Capabilities::empty())),
        Err(SequenceError::MissingCapabilities(
            RecoverySequence::CAPABILITIES_FOR_STATUS,
        )),
    )]);
    assert!(
        sequence.has_ended(),
        "`MissingCapabilities` ended the sequence"
    );
}
