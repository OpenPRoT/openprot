// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use openprot_ocp_recovery_agent::{
    ActivationCount, BoardParameters, ImageSource, RegisterAccess, RunnerStep, SequenceRunner,
};
use openprot_ocp_recovery_agent_ipc_api::{
    ActivatedImages, AgentStatus, Op, Request, Response, ResponseCode, StatusPayload,
};
use util_transport::{Dispatch, DispatchError};

use crate::status::{agent_status, repeats_without_access};

/// The count of repeats that [`AgentServer`] allows after a step that fails
/// without a register access. The first failed step is no repeat, so
/// `MaxRepeats` of `n` stops the sequence at failed step `n + 1`, and
/// `MaxRepeats` of 0 stops the sequence at the first failed step. The count
/// of failed steps saturates at `u32::MAX`, so `MaxRepeats` of `u32::MAX`
/// does not stop the sequence.
///
/// The board configuration of the Recovery Agent process picks the value.
/// The [server runtime](crate) waits between steps, so the board
/// configuration picks the count that gives the image source enough time to
/// recover from a failed read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxRepeats(u32);

impl MaxRepeats {
    /// Each `u32` is a valid limit, so `new` cannot fail. A limit of 0 stops
    /// the sequence at the first failed step.
    pub const fn new(repeats: u32) -> Self {
        Self(repeats)
    }

    /// The repeats that the limit allows before [`AgentServer`] stops the
    /// sequence.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// The status of the sequence before the first `Start` request and after a
/// `Stop` request.
const NO_SEQUENCE: StatusPayload = StatusPayload {
    activated: ActivatedImages::new(0),
    status: AgentStatus::NoSequence,
};

/// The request handler of the Recovery Agent process. `AgentServer` answers the
/// requests of the orchestrator through [`Dispatch`], and runs 1 step of the
/// sequence for each call to [`AgentServer::step`]. The steps read the image
/// from the [`ImageSource`] and make each register access of the sequence
/// through the [`RegisterAccess`].
///
/// The [server runtime](crate) calls `dispatch` and `step` from 1 loop, so a
/// register access that blocks the step delays each response behind the
/// step. The [`RegisterAccess`] implementor must return an error within a
/// bounded time, so that the server runtime answers the next request after
/// that time.
pub struct AgentServer<'a, R: RegisterAccess> {
    runner: SequenceRunner<'a, R>,
    max_repeats: MaxRepeats,
    /// The steps in a row that failed without a register access.
    failed_steps_without_access: u32,
    /// The status that the next response carries. `apply` updates the field
    /// on a `Start` or `Stop` request, and `step` updates the field after
    /// each step of a running sequence.
    status: StatusPayload,
    /// The status that the last `Ok` response carried.
    reported: StatusPayload,
}

impl<'a, R: RegisterAccess> AgentServer<'a, R> {
    /// The request handler that pushes the images of `source` through `regs`.
    /// `scratch` holds each chunk of the push, as in [`SequenceRunner::new`],
    /// `board` holds the values that each sequence starts with, and
    /// `max_repeats` bounds the repeats of a step that fails without a
    /// register access.
    pub fn new(
        regs: R,
        source: &'a dyn ImageSource,
        scratch: &'a mut [u8],
        board: BoardParameters,
        max_repeats: MaxRepeats,
    ) -> Self {
        Self {
            runner: SequenceRunner::new(regs, source, scratch, board),
            max_repeats,
            failed_steps_without_access: 0,
            status: NO_SEQUENCE,
            reported: NO_SEQUENCE,
        }
    }

    /// Runs 1 step of the sequence, and updates the status that the next
    /// response carries.
    ///
    /// When a step fails without a register access after [`MaxRepeats`]
    /// repeats, `step` stops the sequence and sets
    /// [`AgentStatus::RepeatLimit`]. The [server runtime](crate) waits before
    /// the next `step` after [`RunnerStep::Failed`] and after
    /// [`SequenceProgress::Waiting`](openprot_ocp_recovery_agent::SequenceProgress::Waiting),
    /// and waits for the next request after [`RunnerStep::Idle`].
    pub fn step(&mut self) -> RunnerStep {
        let step = self.runner.step();
        let Some(next) = self.runner.sequence_status().and_then(agent_status) else {
            return step;
        };
        let without_access = match next {
            AgentStatus::Repeating(cause) if repeats_without_access(cause) => Some(cause),
            AgentStatus::NoSequence
            | AgentStatus::Running
            | AgentStatus::Repeating(_)
            | AgentStatus::RepeatLimit(_)
            | AgentStatus::Ended(_) => None,
        };
        self.failed_steps_without_access = match without_access {
            Some(_) => self.failed_steps_without_access.saturating_add(1),
            None => 0,
        };
        self.status = StatusPayload {
            activated: ActivatedImages::new(
                self.runner
                    .activated_images()
                    .map_or(0, ActivationCount::get),
            ),
            status: next,
        };
        if let Some(cause) =
            without_access.filter(|_| self.failed_steps_without_access > self.max_repeats.get())
        {
            self.runner.stop();
            self.status.status = AgentStatus::RepeatLimit(cause);
        }
        step
    }

    /// Whether the status differs from the status that the last `Ok`
    /// response carried. The [server runtime](crate) raises the user signal of
    /// the channel while `user_signal_pending` returns `true`, so the
    /// orchestrator sends a `QueryStatus` request, and the `Ok` response
    /// carries the status and clears the difference.
    pub fn user_signal_pending(&self) -> bool {
        self.status != self.reported
    }

    fn apply(&mut self, op: Op) {
        match op {
            Op::Start => {
                self.runner.start();
                self.failed_steps_without_access = 0;
                self.status = StatusPayload {
                    activated: ActivatedImages::new(0),
                    status: AgentStatus::Running,
                };
            }
            Op::Stop => {
                self.runner.stop();
                self.failed_steps_without_access = 0;
                self.status = NO_SEQUENCE;
            }
            Op::QueryStatus => {}
        }
    }
}

impl<R: RegisterAccess> Dispatch for AgentServer<'_, R> {
    /// Applies the request, and writes a [`Response`] with the status after
    /// the request. `dispatch` makes no register access: a `Start` request
    /// starts the sequence, and the next [`AgentServer::step`] makes the
    /// first access. A request frame that does not decode gets a response
    /// with [`ResponseCode::Malformed`] and changes nothing, so
    /// [`AgentServer::user_signal_pending`] returns what `user_signal_pending`
    /// returned before the request.
    ///
    /// # Errors
    ///
    /// `dispatch` returns [`DispatchError::ResponseTooSmall`] when `response`
    /// holds fewer than [`Response::WIRE_LEN`] bytes, and applies no
    /// request.
    fn dispatch(&mut self, request: &[u8], response: &mut [u8]) -> Result<usize, DispatchError> {
        let frame = response
            .get_mut(..Response::WIRE_LEN)
            .ok_or(DispatchError::ResponseTooSmall)?;
        let code = match Request::decode(request) {
            Ok(Request { op }) => {
                self.apply(op);
                self.reported = self.status;
                ResponseCode::Ok
            }
            Err(_) => ResponseCode::Malformed,
        };
        frame.copy_from_slice(
            &Response {
                code,
                payload: self.status,
            }
            .encode(),
        );
        Ok(Response::WIRE_LEN)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    use openprot_ocp_recovery_agent::{
        FifoChunkCap, ImageLookup, ImageSizeAlignment, MaxImages, RecoverySequence,
        SequenceProgress,
    };
    use openprot_ocp_recovery_agent_ipc_api::{EndState, ErrorCause, MAX_FRAME};
    use openprot_ocp_recovery_api::regs::{
        ComponentMemorySpace, DeviceRecoveryStatus, DeviceStatus, FifoEntryCount, FifoRegionType,
        FifoStatusBits, HeartbeatPeriod, MaxResponseTime, ProtCap, RecoveryImageIndex,
        RecoveryReasonCode, ReportedState, FIFO_ENTRY_BYTES,
    };
    use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};
    use util_io::{ByteReadError, ByteSource};
    use zerocopy::IntoBytes;

    use super::*;

    /// The transport lost the downstream device during the access.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct BusFault;

    /// An access the test lists.
    #[derive(Debug)]
    enum Access {
        /// A read of the command, and the response bytes, or `None` for a
        /// read that fails with [`BusFault`].
        Read(RecoveryCommand, Option<Vec<u8>>),
        /// A write to the command. The fake Device takes any bytes, because
        /// the tests of the agent crate check the bytes of each write.
        Write(RecoveryCommand),
    }

    /// The accesses a test lists, shared between the test and the
    /// [`FakeDevice`] that the handler owns, so the test checks after the run
    /// that the handler made each access.
    type Accesses = Rc<RefCell<VecDeque<Access>>>;

    /// Serves the accesses a test lists, in order. An access the test did not
    /// list next fails the test.
    struct FakeDevice(Accesses);

    impl FakeDevice {
        fn next(&mut self) -> Access {
            self.0
                .borrow_mut()
                .pop_front()
                .expect("the test lists no further access")
        }
    }

    impl RegisterAccess for FakeDevice {
        type Error = BusFault;

        fn write(&mut self, command: RecoveryCommand, _: &[u8]) -> Result<(), BusFault> {
            match self.next() {
                Access::Write(listed) => assert_eq!(command, listed),
                Access::Read(listed, _) => panic!("the test lists a read of {listed:?}"),
            }
            Ok(())
        }

        fn read<V>(
            &mut self,
            command: RecoveryCommand,
            parse: impl FnOnce(&[u8]) -> V,
        ) -> Result<V, BusFault> {
            match self.next() {
                Access::Read(listed, response) => {
                    assert_eq!(command, listed);
                    response.map(|bytes| parse(&bytes)).ok_or(BusFault)
                }
                Access::Write(listed) => panic!("the test lists a write to {listed:?}"),
            }
        }
    }

    /// The value of each byte of the test images. The fake Device takes any
    /// bytes in a write, so any value works.
    const IMAGE_BYTE: u8 = 0xa5;

    /// The bytes of the test image: 1 FIFO entry, so 1 chunk holds the image
    /// with the FIFO size and the max transfer size of
    /// [`indirect_fifo_status`].
    const IMAGE: [u8; FIFO_ENTRY_BYTES as usize] = [IMAGE_BYTE; FIFO_ENTRY_BYTES as usize];

    /// [`IMAGE`] twice, so the push writes 2 chunks.
    const TWO_CHUNK_IMAGE: [u8; 2 * IMAGE.len()] = [IMAGE_BYTE; 2 * IMAGE.len()];

    /// The image at index 0, whose next `failures` reads fail with
    /// [`ByteReadError::Storage`].
    struct FlakyImage {
        bytes: &'static [u8],
        failures: Cell<u32>,
    }

    impl ByteSource for FlakyImage {
        fn len(&self) -> u64 {
            self.bytes.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ByteReadError> {
            if self.failures.get() > 0 {
                self.failures.set(self.failures.get() - 1);
                return Err(ByteReadError::Storage);
            }
            let start = usize::try_from(offset).map_err(|_| ByteReadError::OutOfRange)?;
            let bytes = self
                .bytes
                .get(start..start + buf.len())
                .ok_or(ByteReadError::OutOfRange)?;
            buf.copy_from_slice(bytes);
            Ok(())
        }
    }

    impl ImageSource for FlakyImage {
        fn image(&self, index: RecoveryImageIndex) -> ImageLookup<'_> {
            if index.get() == 0 {
                ImageLookup::Ready(self)
            } else {
                ImageLookup::NotHeld
            }
        }
    }

    /// [`IMAGE`], with no failed read.
    fn image() -> FlakyImage {
        image_of(&IMAGE)
    }

    /// `bytes`, with no failed read.
    fn image_of(bytes: &'static [u8]) -> FlakyImage {
        flaky(bytes, 0)
    }

    fn flaky(bytes: &'static [u8], failures: u32) -> FlakyImage {
        FlakyImage {
            bytes,
            failures: Cell::new(failures),
        }
    }

    /// The CMS count of the test `PROT_CAP`. No test reads a CMS, so any
    /// count works.
    const TEST_CMS_COUNT: u8 = 1;

    /// The exponent of the maximum response time in the test `PROT_CAP`. No
    /// test reads the response time, so any exponent works.
    const TEST_MAX_RESPONSE_TIME_EXPONENT: u8 = 0;

    /// The component memory space of the test handler. The fake Device takes
    /// any bytes in a write, so any space works.
    const TEST_CMS: ComponentMemorySpace = ComponentMemorySpace::new(0);

    /// The FIFO size and the max transfer size that the test Device reports,
    /// so 1 chunk holds [`IMAGE`].
    const TEST_FIFO_ENTRIES: u32 = 1;

    /// The repeat limit of the test handler, above 1 so that a test tells a
    /// count of repeats from a count of failed steps.
    const TEST_MAX_REPEATS: u32 = 3;

    /// The repeat limit that stops the sequence at the first step that fails
    /// without a register access.
    const NO_REPEAT: u32 = 0;

    /// The repeat limit that allows 1 repeat, the smallest limit with a
    /// `Repeating` status before `RepeatLimit`.
    const ONE_REPEAT: u32 = 1;

    const BOARD: BoardParameters = BoardParameters {
        cms: TEST_CMS,
        alignment: ImageSizeAlignment::ENTRY,
        chunk_cap: FifoChunkCap::FifoSize,
        max_images: MaxImages::DEFAULT,
    };

    fn prot_cap(capabilities: Capabilities) -> Access {
        let response = ProtCap::new(
            capabilities,
            TEST_CMS_COUNT,
            MaxResponseTime {
                exponent: TEST_MAX_RESPONSE_TIME_EXPONENT,
            },
            HeartbeatPeriod::NOT_SUPPORTED,
        );
        Access::Read(RecoveryCommand::ProtCap, Some(response.as_bytes().to_vec()))
    }

    fn device_status(reported: ReportedState) -> Access {
        let mut status = DeviceStatus::status_pending();
        status.set_device_status(reported);
        Access::Read(
            RecoveryCommand::DeviceStatus,
            Some(status.as_bytes().to_vec()),
        )
    }

    fn recovery_mode() -> Access {
        device_status(ReportedState::RecoveryMode(
            RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
        ))
    }

    fn recovery_pending() -> Access {
        device_status(ReportedState::RecoveryPending(
            RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
        ))
    }

    fn recovery_status(state: DeviceRecoveryStatus) -> Access {
        Access::Read(RecoveryCommand::RecoveryStatus, Some(vec![state as u8, 0]))
    }

    /// An empty code region with [`TEST_FIFO_ENTRIES`] as the FIFO size and
    /// the max transfer size: the status byte, the region type, 2 reserved
    /// bytes, then the write index, the read index, the FIFO size and the
    /// max transfer size as little-endian `u32`.
    fn indirect_fifo_status() -> Access {
        let mut bytes = vec![
            FifoStatusBits::EMPTY.bits(),
            FifoRegionType::Code as u8,
            0,
            0,
        ];
        for field in [0, 0, TEST_FIFO_ENTRIES, TEST_FIFO_ENTRIES] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        Access::Read(RecoveryCommand::IndirectFifoStatus, Some(bytes))
    }

    /// The accesses from the first `PROT_CAP` read to the
    /// `INDIRECT_FIFO_STATUS` read before the first chunk of [`IMAGE`], as
    /// `until_first_chunk` in the tests of the agent crate lists them. Each
    /// access is 1 step.
    fn until_first_chunk() -> Vec<Access> {
        until_first_chunk_of(&IMAGE)
    }

    /// The accesses from the first `PROT_CAP` read to the `RECOVERY_STATUS`
    /// read that requests image 0.
    fn until_image_request() -> Vec<Access> {
        vec![
            prot_cap(RecoverySequence::CAPABILITIES_FOR_STATUS),
            recovery_mode(),
            prot_cap(RecoverySequence::CAPABILITIES_FOR_PUSH),
            Access::Write(RecoveryCommand::RecoveryCtrl),
            recovery_mode(),
            recovery_status(DeviceRecoveryStatus::AwaitingRecoveryImage),
        ]
    }

    /// [`until_first_chunk`] for `image`, whose length the
    /// `INDIRECT_FIFO_CTRL` readback carries in FIFO entries.
    fn until_first_chunk_of(image: &[u8]) -> Vec<Access> {
        let entries = u32::try_from(image.len() / FIFO_ENTRY_BYTES as usize).unwrap();
        let size = entries.to_le_bytes();
        let mut accesses = until_image_request();
        accesses.extend([
            Access::Write(RecoveryCommand::IndirectFifoCtrl),
            recovery_mode(),
            // The readback: the CMS, reset 0x0 and the image size in entries.
            Access::Read(
                RecoveryCommand::IndirectFifoCtrl,
                Some([[TEST_CMS.get(), 0x0].as_slice(), &size].concat()),
            ),
            indirect_fifo_status(),
        ]);
        accesses
    }

    /// The accesses of a sequence for a downstream Device that reports
    /// `DeviceHealthy` in `DEVICE_STATUS`.
    fn device_healthy() -> [Access; 2] {
        [
            prot_cap(RecoverySequence::CAPABILITIES_FOR_STATUS),
            device_status(ReportedState::DeviceHealthy),
        ]
    }

    /// The accesses of a sequence that pushes [`IMAGE`], activates the image
    /// and reads `RecoveryPending` from `DEVICE_STATUS` after the activation.
    fn until_activation() -> Vec<Access> {
        let mut accesses = until_first_chunk();
        accesses.extend([
            Access::Write(RecoveryCommand::IndirectFifoData),
            recovery_mode(),
            recovery_pending(),
            Access::Write(RecoveryCommand::RecoveryCtrl),
            recovery_pending(),
        ]);
        accesses
    }

    /// The accesses of [`until_activation`] and a `RECOVERY_STATUS` read of
    /// `RecoverySuccessful`, so the sequence ends
    /// [`EndState::RecoverySuccessful`] with 1 activated image.
    fn until_recovery_successful() -> Vec<Access> {
        let mut accesses = until_activation();
        accesses.push(recovery_status(DeviceRecoveryStatus::RecoverySuccessful));
        accesses
    }

    /// The test handler, and the accesses the handler has not made yet.
    struct Harness<'a> {
        server: AgentServer<'a, FakeDevice>,
        accesses: Accesses,
    }

    impl<'a> Harness<'a> {
        fn new(source: &'a FlakyImage, scratch: &'a mut [u8]) -> Self {
            Self::with_limit(source, scratch, TEST_MAX_REPEATS)
        }

        fn with_limit(source: &'a FlakyImage, scratch: &'a mut [u8], max_repeats: u32) -> Self {
            let accesses = Accesses::default();
            let server = AgentServer::new(
                FakeDevice(accesses.clone()),
                source,
                scratch,
                BOARD,
                MaxRepeats::new(max_repeats),
            );
            Self { server, accesses }
        }

        /// Lists `accesses` after the accesses listed earlier.
        fn list(&self, accesses: impl IntoIterator<Item = Access>) {
            self.accesses.borrow_mut().extend(accesses);
        }

        /// Sends a request with `op`, and returns the decoded response.
        fn request(&mut self, op: Op) -> Response {
            self.send(&Request { op }.encode())
        }

        /// Sends the bytes of `request`, and returns the decoded response.
        fn send(&mut self, request: &[u8]) -> Response {
            let mut frame = [0; MAX_FRAME];
            let len = self.server.dispatch(request, &mut frame).unwrap();
            Response::decode(&frame[..len]).unwrap()
        }

        /// Runs 1 step for each access the test has listed and the handler
        /// has not made, then checks that the handler made each access.
        fn step_through(&mut self) {
            let steps = self.accesses.borrow().len();
            for _ in 0..steps {
                self.server.step();
            }
            self.assert_done();
        }

        fn assert_done(&self) {
            let left = self.accesses.borrow();
            assert!(left.is_empty(), "accesses left: {left:?}");
        }
    }

    fn ok(activated: u32, status: AgentStatus) -> Response {
        Response {
            code: ResponseCode::Ok,
            payload: StatusPayload {
                activated: ActivatedImages::new(activated),
                status,
            },
        }
    }

    #[test]
    fn the_start_response_carries_running_and_a_healthy_device_ends_device_healthy() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        harness.list(device_healthy());

        assert_eq!(harness.request(Op::Start), ok(0, AgentStatus::Running));
        harness.step_through();

        assert_eq!(
            harness.request(Op::QueryStatus),
            ok(0, AgentStatus::Ended(EndState::DeviceHealthy))
        );
        assert_eq!(harness.server.step(), RunnerStep::Idle);
    }

    #[test]
    fn a_query_before_the_first_start_responds_no_sequence_without_an_access() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);

        assert_eq!(harness.server.step(), RunnerStep::Idle);
        assert_eq!(
            harness.request(Op::QueryStatus),
            ok(0, AgentStatus::NoSequence)
        );
        harness.assert_done();
    }

    #[test]
    fn a_stop_before_the_first_start_responds_no_sequence_without_an_access() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);

        assert_eq!(harness.request(Op::Stop), ok(0, AgentStatus::NoSequence));
        assert_eq!(harness.server.step(), RunnerStep::Idle);
        harness.assert_done();
    }

    #[test]
    fn a_stop_drops_the_sequence_and_the_next_step_makes_no_access() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        harness.list([prot_cap(RecoverySequence::CAPABILITIES_FOR_STATUS)]);

        harness.request(Op::Start);
        harness.step_through();

        assert_eq!(harness.request(Op::Stop), ok(0, AgentStatus::NoSequence));
        assert_eq!(harness.server.step(), RunnerStep::Idle);
        harness.assert_done();
    }

    #[test]
    fn a_start_after_ended_clears_the_activated_count() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        harness.list(until_recovery_successful());

        harness.request(Op::Start);
        harness.step_through();

        assert_eq!(
            harness.request(Op::QueryStatus),
            ok(1, AgentStatus::Ended(EndState::RecoverySuccessful))
        );
        assert_eq!(harness.request(Op::Start), ok(0, AgentStatus::Running));
    }

    #[test]
    fn device_healthy_or_running_recovery_image_after_the_activation_carries_the_activated_count() {
        for (state, end) in [
            (ReportedState::DeviceHealthy, EndState::DeviceHealthy),
            (
                ReportedState::RunningRecoveryImage,
                EndState::RunningRecoveryImage,
            ),
        ] {
            let source = image();
            let mut scratch = IMAGE;
            let mut harness = Harness::new(&source, &mut scratch);
            harness.list(until_activation());
            harness.list([
                recovery_status(DeviceRecoveryStatus::BootingRecoveryImage),
                device_status(state),
            ]);

            harness.request(Op::Start);
            harness.step_through();

            assert_eq!(
                harness.request(Op::QueryStatus),
                ok(1, AgentStatus::Ended(end)),
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_start_during_a_sequence_restarts_with_a_prot_cap_read() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        harness.list([
            prot_cap(RecoverySequence::CAPABILITIES_FOR_STATUS),
            recovery_mode(),
        ]);
        harness.request(Op::Start);
        harness.step_through();

        harness.list([prot_cap(RecoverySequence::CAPABILITIES_FOR_STATUS)]);
        assert_eq!(harness.request(Op::Start), ok(0, AgentStatus::Running));
        harness.step_through();
    }

    #[test]
    fn a_second_sequence_with_the_same_end_state_raises_the_user_signal() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        harness.list(device_healthy());
        harness.request(Op::Start);
        harness.step_through();
        harness.request(Op::QueryStatus);

        harness.list(device_healthy());
        harness.request(Op::Start);
        harness.step_through();

        assert!(harness.server.user_signal_pending());
        assert_eq!(
            harness.request(Op::QueryStatus),
            ok(0, AgentStatus::Ended(EndState::DeviceHealthy))
        );
    }

    #[test]
    fn the_handler_answers_a_short_long_or_undefined_request_with_malformed_and_changes_nothing() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        let start = Request { op: Op::Start }.encode();
        let long = [start.as_slice(), &[0]].concat();
        let mut undefined = start;
        undefined[0] = Op::QueryStatus as u8 + 1;

        for request in [&start[1..], &long, &undefined] {
            assert_eq!(
                harness.send(request),
                Response {
                    code: ResponseCode::Malformed,
                    payload: NO_SEQUENCE,
                }
            );
        }
        assert_eq!(harness.server.step(), RunnerStep::Idle);
        harness.assert_done();
    }

    #[test]
    fn a_response_buffer_below_the_response_length_gets_no_response() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        let mut frame = [0; Response::WIRE_LEN - 1];

        assert_eq!(
            harness
                .server
                .dispatch(&Request { op: Op::Start }.encode(), &mut frame),
            Err(DispatchError::ResponseTooSmall)
        );
        assert_eq!(harness.server.step(), RunnerStep::Idle);
        harness.assert_done();
    }

    #[test]
    fn a_status_change_raises_the_user_signal_until_the_next_response() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        harness.list(device_healthy());

        harness.request(Op::Start);
        assert!(!harness.server.user_signal_pending());
        harness.server.step();
        assert!(
            !harness.server.user_signal_pending(),
            "Running stays Running"
        );
        harness.server.step();
        assert!(harness.server.user_signal_pending());

        harness.request(Op::QueryStatus);
        assert!(!harness.server.user_signal_pending());
        harness.assert_done();
    }

    #[test]
    fn the_failed_step_after_the_allowed_repeats_stops_the_sequence() {
        for limit in [NO_REPEAT, ONE_REPEAT, TEST_MAX_REPEATS] {
            let source = image();
            // 1 byte below 1 FIFO entry, so no chunk fits the scratch buffer.
            let mut scratch = [0; FIFO_ENTRY_BYTES as usize - 1];
            let mut harness = Harness::with_limit(&source, &mut scratch, limit);
            harness.list(until_first_chunk());
            harness.request(Op::Start);
            harness.step_through();

            for _ in 0..limit {
                assert_eq!(harness.server.step(), RunnerStep::Failed);
                assert_eq!(
                    harness.request(Op::QueryStatus),
                    ok(0, AgentStatus::Repeating(ErrorCause::ScratchTooShort)),
                    "limit {limit}"
                );
            }
            assert_eq!(harness.server.step(), RunnerStep::Failed);
            assert_eq!(
                harness.request(Op::QueryStatus),
                ok(0, AgentStatus::RepeatLimit(ErrorCause::ScratchTooShort)),
                "limit {limit}"
            );
            assert_eq!(harness.server.step(), RunnerStep::Idle);
            assert_eq!(harness.request(Op::Start), ok(0, AgentStatus::Running));
            harness.assert_done();
        }
    }

    #[test]
    fn a_stop_after_the_repeat_limit_or_an_end_responds_no_sequence() {
        let source = image();
        let mut scratch = [0; FIFO_ENTRY_BYTES as usize - 1];
        let mut harness = Harness::with_limit(&source, &mut scratch, NO_REPEAT);
        harness.list(until_first_chunk());
        harness.request(Op::Start);
        harness.step_through();
        assert_eq!(harness.server.step(), RunnerStep::Failed);
        assert_eq!(
            harness.request(Op::QueryStatus),
            ok(0, AgentStatus::RepeatLimit(ErrorCause::ScratchTooShort))
        );
        assert_eq!(harness.request(Op::Stop), ok(0, AgentStatus::NoSequence));

        harness.list(device_healthy());
        harness.request(Op::Start);
        harness.step_through();
        assert_eq!(
            harness.request(Op::QueryStatus),
            ok(0, AgentStatus::Ended(EndState::DeviceHealthy))
        );
        assert_eq!(harness.request(Op::Stop), ok(0, AgentStatus::NoSequence));
        assert_eq!(harness.server.step(), RunnerStep::Idle);
    }

    #[test]
    fn a_malformed_request_keeps_the_user_signal() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        harness.list(device_healthy());
        harness.request(Op::Start);
        harness.step_through();
        assert!(harness.server.user_signal_pending());

        let response = harness.send(&[]);
        assert_eq!(response.code, ResponseCode::Malformed);
        assert_eq!(
            response.payload.status,
            AgentStatus::Ended(EndState::DeviceHealthy)
        );
        assert!(harness.server.user_signal_pending());
    }

    #[test]
    fn an_image_read_that_succeeds_at_the_last_allowed_repeat_continues_the_push() {
        let source = flaky(&IMAGE, TEST_MAX_REPEATS);
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        harness.list(until_first_chunk());

        harness.request(Op::Start);
        harness.step_through();
        for _ in 0..TEST_MAX_REPEATS {
            assert_eq!(harness.server.step(), RunnerStep::Failed);
        }
        assert_eq!(
            harness.request(Op::QueryStatus),
            ok(0, AgentStatus::Repeating(ErrorCause::ImageRead))
        );

        harness.list([Access::Write(RecoveryCommand::IndirectFifoData)]);
        assert_eq!(
            harness.server.step(),
            RunnerStep::Stepped(SequenceProgress::ChunkWritten(FifoEntryCount::new(
                TEST_FIFO_ENTRIES
            )))
        );
        assert_eq!(
            harness.request(Op::QueryStatus),
            ok(0, AgentStatus::Running)
        );
        harness.assert_done();
    }

    #[test]
    fn a_chunk_write_between_failed_image_reads_starts_the_count_again() {
        let source = flaky(&TWO_CHUNK_IMAGE, TEST_MAX_REPEATS);
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        harness.list(until_first_chunk_of(&TWO_CHUNK_IMAGE));
        harness.request(Op::Start);
        harness.step_through();

        for chunk in 0..2 {
            if chunk > 0 {
                source.failures.set(TEST_MAX_REPEATS);
            }
            for _ in 0..TEST_MAX_REPEATS {
                assert_eq!(harness.server.step(), RunnerStep::Failed);
            }
            assert_eq!(
                harness.request(Op::QueryStatus),
                ok(0, AgentStatus::Repeating(ErrorCause::ImageRead)),
                "chunk {chunk}"
            );
            harness.list([Access::Write(RecoveryCommand::IndirectFifoData)]);
            harness.server.step();
            assert_eq!(
                harness.request(Op::QueryStatus),
                ok(0, AgentStatus::Running)
            );
            if chunk == 0 {
                harness.list([recovery_mode(), indirect_fifo_status()]);
                harness.step_through();
            }
        }
        harness.assert_done();
    }

    #[test]
    fn failed_register_reads_repeat_past_the_repeat_limit() {
        let source = image();
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        // The failed step at which failed image reads stop the sequence.
        let reads = TEST_MAX_REPEATS + 1;
        harness.list((0..reads).map(|_| Access::Read(RecoveryCommand::ProtCap, None)));

        harness.request(Op::Start);
        assert_eq!(harness.server.step(), RunnerStep::Failed);
        assert!(harness.server.user_signal_pending());
        harness.request(Op::QueryStatus);
        for _ in 1..reads {
            assert_eq!(harness.server.step(), RunnerStep::Failed);
            assert!(
                !harness.server.user_signal_pending(),
                "each repeat keeps the cause"
            );
        }

        assert_eq!(
            harness.request(Op::QueryStatus),
            ok(0, AgentStatus::Repeating(ErrorCause::RegisterAccess))
        );
        harness.assert_done();
    }

    #[test]
    fn an_image_length_the_alignment_refuses_ends_the_sequence_with_image_size() {
        // 1 byte below 1 FIFO entry, so the image request refuses the length.
        const PARTIAL_ENTRY: [u8; IMAGE.len() - 1] = [IMAGE_BYTE; IMAGE.len() - 1];
        let source = image_of(&PARTIAL_ENTRY);
        let mut scratch = IMAGE;
        let mut harness = Harness::new(&source, &mut scratch);
        harness.list(until_image_request());

        harness.request(Op::Start);
        harness.step_through();

        assert_eq!(
            harness.request(Op::QueryStatus),
            ok(
                0,
                AgentStatus::Ended(EndState::Error(ErrorCause::ImageSize))
            )
        );
        assert_eq!(harness.server.step(), RunnerStep::Idle);
    }
}
