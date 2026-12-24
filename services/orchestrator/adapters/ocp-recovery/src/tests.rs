// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The boot control, the client, the reader and the checkpoint walk of 1
//! downstream device.

use core::convert::Infallible;
use core::time::Duration;

use openprot_ocp_recovery_agent_ipc_api::{
    ActivatedImages, AgentStatus, EndState, Op, StatusPayload,
};
use orchestrator_capabilities::{BootControl, BootWatch, FailureCause, WalkVerdict};
use orchestrator_checkpoint_walk::CheckpointWalk;
use orchestrator_config::{BootCheckpoint, DeviceConfig};

use crate::fake_channel::{status_payload, FakeChannel, Step, DEVICE_HEALTHY};
use crate::{
    RecoveryAgentBootControl, RecoveryAgentClient, RecoveryAgentLink, RecoveryAgentStatusReader,
};

/// The window of [`SEQUENCE_END`].
const TIMEOUT_MILLIS: u64 = 1000;

/// The only checkpoint of the downstream device. The reader ignores the probe.
const SEQUENCE_END: BootCheckpoint<()> =
    BootCheckpoint::new("sequence-end", (), Duration::from_millis(TIMEOUT_MILLIS));
static DEVICE: DeviceConfig<(), ()> = DeviceConfig::new("downstream", (), &[SEQUENCE_END]);

/// The time of the release, and of the first wake after the release.
const RELEASE_MILLIS: u64 = 0;

/// A time inside the window of [`SEQUENCE_END`] after the release.
const INSIDE_WINDOW_MILLIS: u64 = RELEASE_MILLIS + TIMEOUT_MILLIS / 2;

/// A reset line whose `release` and `hold_in_reset` always succeed.
struct WorkingResetLine;

impl BootControl for WorkingResetLine {
    type Error = Infallible;

    fn hold_in_reset(&mut self) -> Result<(), Infallible> {
        Ok(())
    }

    fn release(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
}

/// The boot control, the client and the checkpoint walk of 1 downstream
/// device on 1 link, with the test handle of the channel. A wake polls the
/// client, then the walk.
struct Pass<'link> {
    control: RecoveryAgentBootControl<'link, WorkingResetLine>,
    client: RecoveryAgentClient<'link, FakeChannel>,
    walk: CheckpointWalk<RecoveryAgentStatusReader<'link>, ()>,
    channel: FakeChannel,
}

impl<'link> Pass<'link> {
    /// A downstream device that [`Pass::release`] released once.
    fn released(link: &'link RecoveryAgentLink) -> Self {
        let channel = FakeChannel::default();
        let mut pass = Self {
            control: RecoveryAgentBootControl::new(WorkingResetLine, link),
            client: RecoveryAgentClient::new(link, channel.clone()),
            walk: CheckpointWalk::new(RecoveryAgentStatusReader::new(link), &DEVICE),
            channel,
        };
        pass.release();
        pass
    }

    /// A released downstream device whose `Start` response reported `Running`.
    fn running(link: &'link RecoveryAgentLink) -> Self {
        let mut pass = Self::released(link);
        let verdict = pass.wake_with(RELEASE_MILLIS, [Step::Reply(AgentStatus::Running)]);
        assert!(matches!(verdict, WalkVerdict::Waiting { .. }));
        pass
    }

    /// The orchestrator releases the device and restarts the walk at its first
    /// checkpoint. The walk starts the window of the first checkpoint at the
    /// next poll.
    fn release(&mut self) {
        let Ok(()) = self.control.release();
        self.walk.arm();
    }

    /// The client polls first, so the walk reads a status that arrived on the
    /// same wake.
    fn wake(&mut self, now_millis: u64) -> WalkVerdict {
        self.client
            .poll()
            .expect("the fake channel reports no error");
        self.walk.poll(now_millis)
    }

    /// Wakes at `now_millis`. The channel answers the polls of the wake with
    /// `steps` in order, then with `Step::Pending`.
    fn wake_with(&mut self, now_millis: u64, steps: impl IntoIterator<Item = Step>) -> WalkVerdict {
        self.channel.script(steps);
        self.wake(now_millis)
    }
}

#[test]
fn a_status_after_the_user_signal_completes_the_walk_on_the_same_wake() {
    let link = RecoveryAgentLink::new();
    let mut pass = Pass::running(&link);
    pass.client.request_status();
    let verdict = pass.wake_with(INSIDE_WINDOW_MILLIS, [Step::Reply(DEVICE_HEALTHY)]);
    assert_eq!(verdict, WalkVerdict::Complete);
}

#[test]
fn a_recovered_sequence_completes_the_walk() {
    let link = RecoveryAgentLink::new();
    let mut pass = Pass::running(&link);
    pass.client.request_status();
    let recovered = Step::Reply(AgentStatus::Ended(EndState::Recovered));
    let verdict = pass.wake_with(INSIDE_WINDOW_MILLIS, [recovered]);
    assert_eq!(verdict, WalkVerdict::Complete);
}

#[test]
fn a_new_start_hides_the_end_of_the_previous_boot() {
    let link = RecoveryAgentLink::new();
    let mut pass = Pass::released(&link);
    let verdict = pass.wake_with(RELEASE_MILLIS, [Step::Reply(DEVICE_HEALTHY)]);
    assert_eq!(verdict, WalkVerdict::Complete);

    pass.release();
    let verdict = pass.wake(RELEASE_MILLIS);
    assert!(matches!(verdict, WalkVerdict::Waiting { .. }));
}

#[test]
fn a_missing_sequence_after_start_fails_the_boot() {
    let link = RecoveryAgentLink::new();
    let mut pass = Pass::released(&link);
    let verdict = pass.wake_with(RELEASE_MILLIS, [Step::Reply(AgentStatus::NoSequence)]);
    assert_eq!(
        verdict,
        WalkVerdict::Failed {
            checkpoint: SEQUENCE_END.name(),
            cause: FailureCause::DeviceRetriable,
        }
    );
}

#[test]
fn a_second_checkpoint_completes_on_the_next_poll_with_the_same_status() {
    /// A device with a checkpoint after [`SEQUENCE_END`].
    static TWO_CHECKPOINTS: DeviceConfig<(), ()> = DeviceConfig::new(
        "downstream",
        (),
        &[
            SEQUENCE_END,
            BootCheckpoint::new("second", (), Duration::from_millis(TIMEOUT_MILLIS)),
        ],
    );
    let link = RecoveryAgentLink::new();
    let mut walk = CheckpointWalk::new(RecoveryAgentStatusReader::new(&link), &TWO_CHECKPOINTS);
    // The client sends the `Start` request and stores the response.
    link.request_start();
    assert_eq!(link.take_request(), Some(Op::Start));
    link.store_response(Op::Start, status_payload(DEVICE_HEALTHY));
    walk.arm();
    // The walk passes 1 checkpoint at each poll.
    assert!(matches!(
        walk.poll(RELEASE_MILLIS),
        WalkVerdict::Waiting { .. }
    ));
    assert_eq!(walk.poll(RELEASE_MILLIS), WalkVerdict::Complete);
}

#[test]
fn the_reader_returns_the_count_of_activated_images_until_the_stop_request() {
    const REPORTED_COUNT: ActivatedImages = ActivatedImages::new(2);
    let link = RecoveryAgentLink::new();
    let reader = RecoveryAgentStatusReader::new(&link);
    let mut pass = Pass::released(&link);
    assert_eq!(reader.activated_images(), None);
    let running = StatusPayload {
        activated: REPORTED_COUNT,
        status: AgentStatus::Running,
    };
    pass.wake_with(RELEASE_MILLIS, [Step::ReplyPayload(running)]);
    assert_eq!(reader.activated_images(), Some(REPORTED_COUNT));
    let Ok(()) = pass.control.hold_in_reset();
    assert_eq!(reader.activated_images(), None);
}
