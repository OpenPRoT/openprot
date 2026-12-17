// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Tests of [`RecoveryAgent`] on the access scripts in `crate::script`.

use openprot_ocp_recovery_api::regs::{DeviceRecoveryStatus, ReportedState};
use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};

use super::*;
use crate::script::{
    access_failed, device_status_no_error, done, ended_with, prot_cap_read, push_and_activate,
    push_of, recovery_status, until_request, BusFault, ExpectedRegisterAccess, ScriptedDevice,
    ScriptedStep, StepResult, TestSource, CONTINUE, FURTHER_IMAGE, SCRATCH_BYTES, TEST_BOARD,
};
use crate::{AgentError, FifoPushError};

/// The [`AgentStep`] that [`RecoveryAgent::step`] returns for a step of
/// the sequence that returns `result`.
fn agent_step(result: &StepResult) -> AgentStep {
    match result {
        Ok(progress) => AgentStep::Stepped(*progress),
        Err(_) => AgentStep::Error,
    }
}

/// The steps of a sequence from the first `PROT_CAP` read up to the write of
/// the first chunk of [`FURTHER_IMAGE`], whose push writes more than 1
/// chunk. A test that starts or stops the sequence after these steps stops
/// the push before the last chunk.
fn until_first_chunk() -> Vec<ScriptedStep> {
    let push = push_of(&FURTHER_IMAGE);
    let first_chunk_write = push
        .iter()
        .position(|(access, _)| {
            matches!(
                access,
                Some(ExpectedRegisterAccess::Write(
                    RecoveryCommand::IndirectFifoData,
                    _
                ))
            )
        })
        .expect("push_of writes a chunk of FURTHER_IMAGE");
    let mut steps = until_request();
    steps.extend(push.into_iter().take(first_chunk_write + 1));
    steps
}

/// The steps of a sequence for a healthy Device.
fn healthy_device_steps() -> [ScriptedStep; 2] {
    [
        (
            Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
            CONTINUE,
        ),
        (
            Some(device_status_no_error(ReportedState::DeviceHealthy)),
            done(SequenceOutcome::DeviceHealthy),
        ),
    ]
}

/// The `RecoveryAgent` of the tests, with `MAX_CHUNK_BYTES` set to
/// [`SCRATCH_BYTES`].
type TestAgent<'a> = RecoveryAgent<'a, ScriptedDevice, SCRATCH_BYTES>;

/// The image source of a test, which a [`RecoveryAgent`] borrows.
/// `Fixture::default` stores [`FURTHER_IMAGE`] at image index 0, the index
/// that [`until_request`] requests.
struct Fixture {
    source: TestSource,
}

impl Default for Fixture {
    fn default() -> Self {
        Self {
            source: TestSource::new([(0, FURTHER_IMAGE.as_slice())]),
        }
    }
}

impl Fixture {
    /// A `RecoveryAgent` with [`TEST_BOARD`], so each sequence makes the
    /// accesses that the access scripts expect.
    fn agent(&self, device: ScriptedDevice) -> TestAgent<'_> {
        RecoveryAgent::new(device, &self.source, TEST_BOARD)
    }
}

/// A scripted device that expects the accesses of each step list in order.
fn scripted_device<'s>(steps: impl IntoIterator<Item = &'s [ScriptedStep]>) -> ScriptedDevice {
    ScriptedDevice::new(
        steps
            .into_iter()
            .flatten()
            .filter_map(|(access, _)| access.clone()),
    )
}

/// Runs 1 step of `agent` per entry of `steps`, and checks that each step
/// returns the [`AgentStep`] for the result that the entry lists.
fn step_and_check(agent: &mut TestAgent<'_>, steps: &[ScriptedStep]) {
    for (access, result) in steps {
        assert_eq!(agent.step(), agent_step(result), "step with {access:?}");
    }
}

#[test]
fn a_step_before_the_first_start_makes_no_register_access() {
    let fixture = Fixture::default();
    let mut agent = fixture.agent(scripted_device([]));

    assert_eq!(agent.step(), AgentStep::Idle);
    agent.regs.assert_done();
}

#[test]
fn a_stop_during_a_push_makes_no_register_access() {
    let fixture = Fixture::default();
    let steps = until_first_chunk();
    let mut agent = fixture.agent(scripted_device([steps.as_slice()]));

    agent.start();
    step_and_check(&mut agent, &steps);
    agent.stop();

    assert_eq!(agent.step(), AgentStep::Idle);
    assert_eq!(agent.sequence_status(), None);
    agent.regs.assert_done();
}

#[test]
fn a_step_after_the_sequence_ended_keeps_the_outcome() {
    let fixture = Fixture::default();
    let steps = healthy_device_steps();
    let mut agent = fixture.agent(scripted_device([steps.as_slice()]));

    agent.start();
    step_and_check(&mut agent, &steps);

    assert_eq!(agent.step(), AgentStep::Idle);
    assert_eq!(
        agent.sequence_status(),
        Some(&SequenceStatus::Ended(Ok(SequenceOutcome::DeviceHealthy)))
    );
    agent.regs.assert_done();
}

#[test]
fn a_start_after_the_sequence_ended_sets_the_status_to_running_and_reads_prot_cap() {
    let fixture = Fixture::default();
    let steps = healthy_device_steps();
    let first_read = &steps[..1];
    let mut agent = fixture.agent(scripted_device([steps.as_slice(), first_read]));

    agent.start();
    step_and_check(&mut agent, &steps);
    agent.start();

    assert_eq!(agent.sequence_status(), Some(&SequenceStatus::Running));
    step_and_check(&mut agent, first_read);
    agent.regs.assert_done();
}

#[test]
fn a_step_after_an_error_that_ends_the_sequence_keeps_missing_capabilities() {
    let fixture = Fixture::default();
    let missing = SequenceError::MissingCapabilities(Capabilities::DEVICE_STATUS);
    let steps = [(
        Some(prot_cap_read(Capabilities::empty())),
        ended_with(missing),
    )];
    let mut agent = fixture.agent(scripted_device([steps.as_slice()]));

    agent.start();
    step_and_check(&mut agent, &steps);

    assert_eq!(agent.step(), AgentStep::Idle);
    assert_eq!(
        agent.sequence_status(),
        Some(&SequenceStatus::Ended(Err(missing)))
    );
    agent.regs.assert_done();
}

#[test]
fn a_step_after_a_chunk_write_bus_fault_keeps_push_access() {
    let fixture = Fixture::default();
    let fault = SequenceError::Push(FifoPushError::Register(AgentError::Access {
        command: RecoveryCommand::IndirectFifoData,
        error: BusFault,
    }));
    let mut steps = until_first_chunk();
    let chunk_write = steps
        .last_mut()
        .expect("until_first_chunk ends with the chunk write");
    *chunk_write = (
        Some(ExpectedRegisterAccess::BusFault(
            RecoveryCommand::IndirectFifoData,
        )),
        ended_with(fault),
    );
    let mut agent = fixture.agent(scripted_device([steps.as_slice()]));

    agent.start();
    step_and_check(&mut agent, &steps);

    // The bus fault ends the push, so the failed step stores `Ended` and the
    // next step returns `Idle`.
    assert_eq!(agent.step(), AgentStep::Idle);
    assert_eq!(
        agent.sequence_status(),
        Some(&SequenceStatus::Ended(Err(fault)))
    );
    agent.regs.assert_done();
}

#[test]
fn a_failed_access_that_the_next_step_repeats_sets_the_status_to_repeating() {
    let fixture = Fixture::default();
    let mut agent = fixture.agent(ScriptedDevice::new([
        ExpectedRegisterAccess::BusFault(RecoveryCommand::ProtCap),
        prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS),
    ]));

    agent.start();
    assert_eq!(agent.step(), AgentStep::Error);
    assert_eq!(
        agent.sequence_status(),
        Some(&SequenceStatus::Repeating(access_failed(
            RecoveryCommand::ProtCap
        )))
    );
    // The repeated `PROT_CAP` read succeeds, and the status is `Running`
    // again.
    assert_eq!(agent.step(), agent_step(&CONTINUE));
    assert_eq!(agent.sequence_status(), Some(&SequenceStatus::Running));
    agent.regs.assert_done();
}

#[test]
fn activation_count_counts_the_activation_until_the_next_start() {
    let fixture = Fixture::default();
    let mut steps = until_request();
    steps.extend(push_and_activate(&FURTHER_IMAGE));
    let mut agent = fixture.agent(scripted_device([steps.as_slice()]));

    agent.start();
    step_and_check(&mut agent, &steps);
    assert_eq!(agent.activation_count().map(ActivationCount::get), Some(1));
    agent.start();
    assert_eq!(agent.activation_count().map(ActivationCount::get), Some(0));
    agent.regs.assert_done();
}

#[test]
fn a_start_or_a_stop_and_start_after_each_count_of_steps_runs_the_full_sequence_to_recovered() {
    // The full sequence pushes and activates `FURTHER_IMAGE`, and the
    // Device then reports success for image index 0. Each case runs the first
    // `restart_step` steps, restarts the sequence, and expects the accesses
    // and the outcome of a sequence that a fresh agent runs.
    let mut full = until_request();
    full.extend(push_and_activate(&FURTHER_IMAGE));
    full.push((
        Some(recovery_status(DeviceRecoveryStatus::RecoverySuccessful, 0)),
        done(SequenceOutcome::Recovered),
    ));

    for stop_before_start in [false, true] {
        for restart_step in 0..=full.len() {
            let case =
                format!("restart after step {restart_step}, stop first: {stop_before_start}");
            // `step_and_check` and `assert_done` name no case, so a failure
            // in them shows the case from this line in the test output.
            eprintln!("{case}");
            let before_restart = full
                .get(..restart_step)
                .expect("the first `restart_step` steps of the full sequence");
            let fixture = Fixture::default();
            let mut agent = fixture.agent(scripted_device([before_restart, full.as_slice()]));

            agent.start();
            step_and_check(&mut agent, before_restart);
            if stop_before_start {
                agent.stop();
            }
            agent.start();
            assert_eq!(
                agent.sequence_status(),
                Some(&SequenceStatus::Running),
                "{case}"
            );
            step_and_check(&mut agent, &full);

            assert_eq!(
                agent.sequence_status(),
                Some(&SequenceStatus::Ended(Ok(SequenceOutcome::Recovered))),
                "{case}"
            );
            assert_eq!(
                agent.activation_count().map(ActivationCount::get),
                Some(1),
                "{case}"
            );
            agent.regs.assert_done();
        }
    }
}

#[test]
fn sequence_status_and_activation_count_return_none_without_a_started_sequence() {
    let fixture = Fixture::default();
    let mut agent = fixture.agent(scripted_device([]));

    assert_eq!(agent.sequence_status(), None);
    assert_eq!(agent.activation_count(), None);
    agent.start();
    assert_eq!(agent.sequence_status(), Some(&SequenceStatus::Running));
    agent.stop();
    assert_eq!(agent.sequence_status(), None);
    assert_eq!(agent.activation_count(), None);
    agent.regs.assert_done();
}

#[test]
fn a_stop_before_the_first_start_makes_no_register_access_and_the_next_step_returns_idle() {
    let fixture = Fixture::default();
    let mut agent = fixture.agent(scripted_device([]));

    agent.stop();

    assert_eq!(agent.step(), AgentStep::Idle);
    assert_eq!(agent.sequence_status(), None);
    agent.regs.assert_done();
}

#[test]
fn a_start_after_missing_capabilities_sets_the_status_to_running_and_reads_prot_cap() {
    let fixture = Fixture::default();
    let missing = SequenceError::MissingCapabilities(Capabilities::DEVICE_STATUS);
    let steps = [(
        Some(prot_cap_read(Capabilities::empty())),
        ended_with(missing),
    )];
    let first_read = healthy_device_steps();
    let first_read = &first_read[..1];
    let mut agent = fixture.agent(scripted_device([steps.as_slice(), first_read]));

    agent.start();
    step_and_check(&mut agent, &steps);
    agent.start();

    assert_eq!(agent.sequence_status(), Some(&SequenceStatus::Running));
    step_and_check(&mut agent, first_read);
    agent.regs.assert_done();
}

#[test]
fn a_stop_after_the_sequence_ended_drops_the_outcome() {
    let fixture = Fixture::default();
    let steps = healthy_device_steps();
    let mut agent = fixture.agent(scripted_device([steps.as_slice()]));

    agent.start();
    step_and_check(&mut agent, &steps);
    assert_eq!(
        agent.sequence_status(),
        Some(&SequenceStatus::Ended(Ok(SequenceOutcome::DeviceHealthy)))
    );
    agent.stop();

    assert_eq!(agent.sequence_status(), None);
    assert_eq!(agent.step(), AgentStep::Idle);
    agent.regs.assert_done();
}

#[test]
fn a_stop_while_repeating_drops_the_error_and_makes_no_register_access() {
    let fixture = Fixture::default();
    let mut agent = fixture.agent(ScriptedDevice::new([ExpectedRegisterAccess::BusFault(
        RecoveryCommand::ProtCap,
    )]));

    agent.start();
    assert_eq!(agent.step(), AgentStep::Error);
    assert_eq!(
        agent.sequence_status(),
        Some(&SequenceStatus::Repeating(access_failed(
            RecoveryCommand::ProtCap
        )))
    );
    agent.stop();

    assert_eq!(agent.sequence_status(), None);
    assert_eq!(agent.step(), AgentStep::Idle);
    agent.regs.assert_done();
}
