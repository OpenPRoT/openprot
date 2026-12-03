// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoverySequence`] with the progress, outcome and error types that
//! [`RecoverySequence::step`] returns.

use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, FifoEntryCount, ImageIndex, ImageSelection, MaxResponseTime,
    ProtocolError, RecoveryCtrl, RecoveryImageActivation, RecoveryState, ReportedState,
};
use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};
use util_io::ByteSource;

use crate::register_access::write_register;
use crate::{
    read_device_status, read_prot_cap, read_recovery_status, AgentError, FifoChunkCap,
    FifoImagePush, FifoPushError, FifoPushProgress, FifoPushWait, ImageSizeAlignment,
    ImageSizeError, RegisterAccess,
};

/// How many images the Device activated in this sequence. After the
/// `RECOVERY_CTRL` write with the activation, the sequence reads
/// `DEVICE_STATUS` and adds 1 when the read reports no protocol error.
///
/// `WaitForRecoveryStatus` reads the count to tell apart a failure state that
/// the Device holds from an earlier sequence and a failure state of an image
/// that this sequence activated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationCount(u32);

impl ActivationCount {
    /// The count before the first activation.
    const NONE: Self = Self(0);

    /// The count as an integer, for a log or an assertion.
    pub const fn get(self) -> u32 {
        self.0
    }

    const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// How the sequence ended. A step after the end returns the same
/// [`SequenceProgress::Done`] and makes no access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceOutcome {
    /// `DEVICE_STATUS` read `Healthy` or `RunningRecoveryImage` before the
    /// Device requested an image, so the Recovery Agent pushed no image.
    DeviceHealthy,
    /// After an activation, `RECOVERY_STATUS` read `Successful`, or
    /// `DEVICE_STATUS` read `Healthy` or `RunningRecoveryImage`.
    Recovered,
    /// `RECOVERY_STATUS` read a failure state after an activation.
    Failed {
        /// The failure state of `RECOVERY_STATUS`.
        state: RecoveryState,
        /// The image the failure state refers to.
        image: ImageIndex,
    },
    /// `DEVICE_STATUS` read `BootFailure` or `FatalError`.
    DeviceFailed {
        /// The failure state of `DEVICE_STATUS`, with the reason code for
        /// `BootFailure`.
        state: ReportedState,
    },
}

/// What a step of [`RecoverySequence`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceProgress {
    /// The access succeeded, and the next step makes the next access.
    Continue,
    /// The step wrote a chunk to `INDIRECT_FIFO_DATA`. The field holds the
    /// length of the chunk in FIFO entries.
    ChunkWritten(FifoEntryCount),
    /// The step read a state that the sequence waits to change.
    Waiting(SequenceWait),
    /// The sequence ended with the [`SequenceOutcome`].
    Done(SequenceOutcome),
}

/// The state that a step of [`RecoverySequence`] read and waits to change.
/// Each variant names the phase that waits, or for `Activate` the reads after
/// the activation, and holds the state the step read, so the caller can stop
/// calling `step` on that state. A variant holds only the register that the
/// step read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceWait {
    /// `ReadDeviceStatus` read `StatusPending`, `DeviceError` or
    /// `RecoveryPending` in `DEVICE_STATUS`.
    ReadDeviceStatus(ReportedState),
    /// `WaitForRecoveryStatus` read a state in `RECOVERY_STATUS` other than
    /// `AwaitingImage`, and the sequence continues on that state.
    WaitForRecoveryStatus {
        /// The state in `RECOVERY_STATUS`.
        state: RecoveryState,
        /// The image the state refers to.
        image: ImageIndex,
    },
    /// `PushImage` read the FIFO state that the [`FifoPushWait`] names.
    PushImage(FifoPushWait),
    /// `WaitForRecoveryPending` read `StatusPending`, `Healthy`,
    /// `DeviceError`, `RecoveryModeReady` or `RunningRecoveryImage` in
    /// `DEVICE_STATUS`.
    WaitForRecoveryPending(ReportedState),
    /// `ActivateReadRecoveryStatus` read a state in `RECOVERY_STATUS` that
    /// continues the sequence, then `ActivateReadDeviceStatus` read
    /// `StatusPending`, `DeviceError` or `RecoveryPending` in `DEVICE_STATUS`.
    Activate(ReportedState),
}

/// Why a step of [`RecoverySequence`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceError<E> {
    /// A register access outside the push failed.
    Register(AgentError<E>),
    /// A step of the push failed. [`RecoverySequence::step`] returns
    /// [`SequenceError::SequenceEnded`] in place of
    /// [`FifoPushError::PushFailed`].
    Push(FifoPushError<E>),
    /// The Device reported a protocol error in `DEVICE_STATUS` after a
    /// `RECOVERY_CTRL` write. A protocol error after a write of the push
    /// arrives as [`FifoPushError::Protocol`] in [`SequenceError::Push`].
    Protocol {
        /// The activation byte of the refused `RECOVERY_CTRL` write.
        activation: RecoveryImageActivation,
        /// `DEVICE_STATUS` byte 1 from the response of the Device.
        error: ProtocolError,
    },
    /// The Device does not set these bits of
    /// [`RecoverySequence::CAPABILITIES_FOR_STATUS`] or
    /// [`RecoverySequence::CAPABILITIES_FOR_PUSH`] in `PROT_CAP`. The field
    /// holds only the missing bits of the set that the failed check covers.
    MissingCapabilities(Capabilities),
    /// `RECOVERY_STATUS` requests the image at this index after the push. The
    /// sequence holds 1 image and pushes the image at the first request,
    /// whatever index that request names.
    ImageNotHeld(ImageIndex),
    /// An earlier step ended the sequence. The step that returns
    /// `SequenceEnded` makes no access.
    SequenceEnded,
}

impl<E> From<AgentError<E>> for SequenceError<E> {
    fn from(error: AgentError<E>) -> Self {
        Self::Register(error)
    }
}

impl<E> From<FifoPushError<E>> for SequenceError<E> {
    fn from(error: FifoPushError<E>) -> Self {
        Self::Push(error)
    }
}

impl<E: core::fmt::Display> core::fmt::Display for SequenceError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Register(error) => core::fmt::Display::fmt(error, f),
            Self::Push(error) => core::fmt::Display::fmt(error, f),
            Self::Protocol { activation, error } => write!(
                f,
                "RecoveryCtrl write with activation {activation:?} reported protocol error {error:?}"
            ),
            Self::MissingCapabilities(missing) => {
                write!(f, "ProtCap lacks capabilities {missing:?}")
            }
            Self::ImageNotHeld(index) => write!(f, "no image held for index {}", index.get()),
            Self::SequenceEnded => f.write_str("the sequence has ended"),
        }
    }
}

impl<E: core::fmt::Debug + core::fmt::Display> core::error::Error for SequenceError<E> {}

/// The access the next [`RecoverySequence::step`] makes, or the end of the
/// sequence.
enum Phase<'a> {
    ReadProtCap,
    ReadDeviceStatus,
    /// Reads `PROT_CAP` again, because the sequence can wait in
    /// `ReadDeviceStatus` across a reset of the Device.
    ReadProtCapForPush,
    WriteRecoveryCtrl(RecoveryImageActivation),
    /// The `DEVICE_STATUS` read after the `RECOVERY_CTRL` write with the
    /// activation byte.
    ConfirmRecoveryCtrl(RecoveryImageActivation),
    /// Reads only `RECOVERY_STATUS`, so the phase keeps waiting after
    /// `DEVICE_STATUS` changes to `FatalError` or `BootFailure`.
    WaitForRecoveryStatus,
    PushImage(FifoImagePush<'a>),
    WaitForRecoveryPending,
    ActivateReadRecoveryStatus,
    ActivateReadDeviceStatus,
    Done(SequenceOutcome),
    EndedWithError,
}

/// The Recovery Agent sequence for 1 image, from the `PROT_CAP` read to the
/// end state the Device reports after the activation. The section "The
/// Recovery Agent sequence" in `docs/src/design/ocp-recovery-agent.md`
/// draws the phases of the sequence.
///
/// [`RecoverySequence::step`] makes 1 register access per call and returns
/// without waiting, so the caller decides how long to wait after
/// [`SequenceProgress::Waiting`] and when to stop calling `step`.
pub struct RecoverySequence<'a> {
    cms: ComponentMemorySpace,
    /// The image push that `new` builds. At the first image request in
    /// `RECOVERY_STATUS`, `take_held_push` moves the push into
    /// `Phase::PushImage`, so `held_push` is `None` after that request.
    held_push: Option<FifoImagePush<'a>>,
    phase: Phase<'a>,
    activation_count: ActivationCount,
    max_response_time: Option<MaxResponseTime>,
}

impl<'a> RecoverySequence<'a> {
    // ========================================================================
    // Required capabilities
    // ========================================================================

    /// The `PROT_CAP` bit that the first `PROT_CAP` read requires:
    /// [`Capabilities::DEVICE_STATUS`] (bit 4). `DEVICE_STATUS` reports the
    /// state of the Device and the protocol error after each `RECOVERY_CTRL`
    /// write, so the sequence checks bit 4 before the first `DEVICE_STATUS`
    /// read.
    pub const CAPABILITIES_FOR_STATUS: Capabilities = Capabilities::DEVICE_STATUS;

    /// The `PROT_CAP` bits that the read in `ReadProtCapForPush` requires,
    /// before the first `RECOVERY_CTRL` write:
    ///
    /// - [`Capabilities::PUSH_C_IMAGE`] (bit 7): the sequence pushes an
    ///   image. [`FifoRegionType`] names log and vendor regions next to the
    ///   code region, so a Device can set bit 12 for a FIFO region that holds
    ///   no code, and bit 12 alone does not report that the Device takes a
    ///   pushed image. OCP Recovery 1.2 does not tell the Recovery Agent to
    ///   check bit 7, so the bit 7 requirement is a choice of this sequence.
    /// - [`Capabilities::FIFO_CMS`] (bit 12): the FIFO carries the image, and
    ///   OCP Recovery 1.2 section 8.2.5 lets the Recovery Agent access
    ///   `INDIRECT_FIFO_CTRL`, `INDIRECT_FIFO_STATUS` and
    ///   `INDIRECT_FIFO_DATA` only when the Device sets bit 12.
    ///
    /// The sequence pushes no image to a Device that reports `Healthy`,
    /// `RunningRecoveryImage`, `BootFailure` or `FatalError` in
    /// `DEVICE_STATUS`, so the sequence does not require bits 7 and 12 from
    /// that Device and checks them only after `DEVICE_STATUS` reports
    /// `RecoveryModeReady`. A Device without bit 7 or bit 12 may not report
    /// `AwaitingImage`, and `WaitForRecoveryStatus` then waits until the
    /// caller stops calling `step`, so the sequence checks bits 7 and 12
    /// before `WaitForRecoveryStatus`. The second `PROT_CAP` read does not
    /// check bit 4 again, because the Device answered the `DEVICE_STATUS`
    /// read that reported `RecoveryModeReady`.
    ///
    /// [`FifoRegionType`]: openprot_ocp_recovery_api::regs::FifoRegionType
    pub const CAPABILITIES_FOR_PUSH: Capabilities =
        Capabilities::FIFO_CMS.union(Capabilities::PUSH_C_IMAGE);

    // ========================================================================
    // Constructors
    // ========================================================================

    /// Prepares the sequence that pushes `image` into `cms`. `new` passes
    /// `alignment` and `cap` to [`FifoImagePush::new`] unchanged.
    ///
    /// # Errors
    ///
    /// `new` returns the [`ImageSizeError`] of [`FifoImagePush::new`].
    pub fn new(
        image: &'a dyn ByteSource,
        cms: ComponentMemorySpace,
        alignment: ImageSizeAlignment,
        cap: FifoChunkCap,
    ) -> Result<Self, ImageSizeError> {
        let push = FifoImagePush::new(image, cms, alignment, cap)?;
        Ok(Self {
            cms,
            held_push: Some(push),
            phase: Phase::ReadProtCap,
            activation_count: ActivationCount::NONE,
            max_response_time: None,
        })
    }

    // ========================================================================
    // Accessors
    // ========================================================================

    /// The [`ActivationCount`] of this sequence so far.
    pub fn activation_count(&self) -> ActivationCount {
        self.activation_count
    }

    /// The Maximum Response Time from the last `PROT_CAP` read that parsed.
    /// `None` means the sequence has not yet read a `PROT_CAP` that parsed.
    ///
    /// OCP Recovery 1.2 defines the time as "the maximum amount of time an
    /// operation can take". A state that [`SequenceWait`] names can last
    /// across a reset of the Device, so the time sets no deadline for a wait,
    /// and the caller sets the deadline of each wait.
    pub fn max_response_time(&self) -> Option<MaxResponseTime> {
        self.max_response_time
    }

    // ========================================================================
    // Step
    // ========================================================================

    /// Makes the next register access of the sequence.
    ///
    /// The push uses `scratch` as [`FifoImagePush::step`] describes, and the
    /// other steps do not read or write `scratch`.
    ///
    /// # Errors
    ///
    /// `step` returns:
    ///
    /// - [`SequenceError::Register`]: an access outside the push fails. The
    ///   docs of [`read_prot_cap`], [`read_device_status`] and
    ///   [`read_recovery_status`] name the responses that the Recovery Agent
    ///   refuses.
    /// - [`SequenceError::Push`]: a step of the push fails, with an error
    ///   that [`FifoImagePush::step`] lists.
    /// - [`SequenceError::Protocol`]: the Device reports a protocol error
    ///   after a `RECOVERY_CTRL` write.
    /// - [`SequenceError::MissingCapabilities`]: a `PROT_CAP` read lacks a
    ///   bit that the sequence requires.
    /// - [`SequenceError::ImageNotHeld`]: the Device requests an image after
    ///   the push.
    /// - [`SequenceError::SequenceEnded`]: an earlier step ended the
    ///   sequence.
    ///
    /// After an error the next step repeats the access that failed, except
    /// after the errors below, which end the sequence. Every later step
    /// returns [`SequenceError::SequenceEnded`].
    ///
    /// - [`SequenceError::MissingCapabilities`]: a repeat of the same read,
    ///   with no reset of the Device between, reports the same missing bits.
    /// - [`SequenceError::Protocol`]: the Device refused a `RECOVERY_CTRL`
    ///   write, and a second write would carry the same bytes.
    /// - [`SequenceError::Register`] from the `DEVICE_STATUS` read after a
    ///   `RECOVERY_CTRL` write: the Device clears the protocol error on each
    ///   read (section 9.1), so a second read can report no error for a write
    ///   the Device refused.
    /// - [`SequenceError::Register`] with [`AgentError::Access`] from the
    ///   `RECOVERY_CTRL` write with the activation: the Device may have taken
    ///   the activation, so a second write could activate the image twice.
    /// - [`SequenceError::ImageNotHeld`]: a second read of the same request
    ///   returns the same error.
    /// - [`SequenceError::Push`] with an error that ends the push. The doc of
    ///   [`FifoImagePush`] lists those errors.
    pub fn step<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        scratch: &mut [u8],
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        // The match borrows `self.phase`, so the arms copy the
        // `RecoveryImageActivation` out before a call that takes `&mut self`.
        match &mut self.phase {
            Phase::ReadProtCap => {
                self.check_prot_cap(regs, Self::CAPABILITIES_FOR_STATUS, Phase::ReadDeviceStatus)
            }
            Phase::ReadDeviceStatus => self.check_device_state(regs),
            Phase::ReadProtCapForPush => self.check_prot_cap(
                regs,
                Self::CAPABILITIES_FOR_PUSH,
                Phase::WriteRecoveryCtrl(RecoveryImageActivation::DoNotActivate),
            ),
            Phase::WriteRecoveryCtrl(activation) => {
                let activation = *activation;
                self.write_recovery_ctrl(regs, activation)
            }
            Phase::ConfirmRecoveryCtrl(activation) => {
                let activation = *activation;
                self.confirm_recovery_ctrl(regs, activation)
            }
            Phase::WaitForRecoveryStatus => self.wait_for_recovery_status(regs),
            Phase::PushImage(push) => {
                let result = push.step(regs, scratch);
                self.apply_push_step(result)
            }
            Phase::WaitForRecoveryPending => self.wait_for_recovery_pending(regs),
            Phase::ActivateReadRecoveryStatus => self.activate_read_recovery_status(regs),
            Phase::ActivateReadDeviceStatus => self.activate_read_device_status(regs),
            Phase::Done(outcome) => Ok(SequenceProgress::Done(*outcome)),
            Phase::EndedWithError => Err(SequenceError::SequenceEnded),
        }
    }
}

// The first impl block of `RecoverySequence` holds only the public functions.
impl<'a> RecoverySequence<'a> {
    // ========================================================================
    // Phase steps
    // ========================================================================

    fn check_prot_cap<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        required: Capabilities,
        next: Phase<'a>,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        let cap = read_prot_cap(regs)?;
        self.max_response_time = Some(cap.max_response_time());
        let missing = required.difference(cap.capabilities());
        if !missing.is_empty() {
            return Err(self.end_with_error(SequenceError::MissingCapabilities(missing)));
        }
        Ok(self.advance(next))
    }

    fn check_device_state<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        use ReportedState as S;
        match read_device_status(regs)?.reported() {
            S::Healthy | S::RunningRecoveryImage => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceHealthy))
            }
            S::RecoveryModeReady(_) => Ok(self.advance(Phase::ReadProtCapForPush)),
            state @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceFailed { state }))
            }
            state @ (S::StatusPending | S::DeviceError | S::RecoveryPending(_)) => Ok(
                SequenceProgress::Waiting(SequenceWait::ReadDeviceStatus(state)),
            ),
        }
    }

    fn write_recovery_ctrl<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        activation: RecoveryImageActivation,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        let bytes = RecoveryCtrl::agent_write(self.cms, ImageSelection::FromCms, activation);
        if let Err(error) = write_register(regs, RecoveryCommand::RecoveryCtrl, &bytes) {
            return Err(match activation {
                RecoveryImageActivation::DoNotActivate => error.into(),
                RecoveryImageActivation::Activate => self.end_with_error(error.into()),
            });
        }
        Ok(self.advance(Phase::ConfirmRecoveryCtrl(activation)))
    }

    fn confirm_recovery_ctrl<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        activation: RecoveryImageActivation,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        let status = match read_device_status(regs) {
            Ok(status) => status,
            Err(error) => return Err(self.end_with_error(error.into())),
        };
        let error = status.protocol_error();
        if error != ProtocolError::NoError {
            return Err(self.end_with_error(SequenceError::Protocol { activation, error }));
        }
        match activation {
            RecoveryImageActivation::DoNotActivate => {
                Ok(self.advance(Phase::WaitForRecoveryStatus))
            }
            RecoveryImageActivation::Activate => {
                self.activation_count = self.activation_count.next();
                Ok(self.advance(Phase::ActivateReadRecoveryStatus))
            }
        }
    }

    fn wait_for_recovery_status<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        match read_recovery_status(regs)? {
            (RecoveryState::AwaitingImage, index) => self.take_held_push(index),
            // Before the first activation, a failure state comes from an
            // earlier sequence, so the sequence waits until `RECOVERY_STATUS`
            // requests an image.
            (state, image)
                if is_failure(state) && self.activation_count != ActivationCount::NONE =>
            {
                Ok(self.end_with_outcome(SequenceOutcome::Failed { state, image }))
            }
            (state, image) => Ok(SequenceProgress::Waiting(
                SequenceWait::WaitForRecoveryStatus { state, image },
            )),
        }
    }

    /// Starts the push of the image the sequence holds, whatever `index`
    /// names.
    fn take_held_push<E>(
        &mut self,
        index: ImageIndex,
    ) -> Result<SequenceProgress, SequenceError<E>> {
        match self.held_push.take() {
            Some(push) => Ok(self.advance(Phase::PushImage(push))),
            None => Err(self.end_with_error(SequenceError::ImageNotHeld(index))),
        }
    }

    /// The step that returns [`FifoPushProgress::Pushed`] made the last access
    /// of the push, so `Pushed` moves the sequence to
    /// `WaitForRecoveryPending` and returns [`SequenceProgress::Continue`].
    fn apply_push_step<E>(
        &mut self,
        result: Result<FifoPushProgress, FifoPushError<E>>,
    ) -> Result<SequenceProgress, SequenceError<E>> {
        match result {
            Ok(FifoPushProgress::Continue) => Ok(SequenceProgress::Continue),
            Ok(FifoPushProgress::ChunkWritten(entry_count)) => {
                Ok(SequenceProgress::ChunkWritten(entry_count))
            }
            Ok(FifoPushProgress::Waiting(wait)) => {
                Ok(SequenceProgress::Waiting(SequenceWait::PushImage(wait)))
            }
            Ok(FifoPushProgress::Pushed) => Ok(self.advance(Phase::WaitForRecoveryPending)),
            // An earlier step returned the error that ended the push, so the
            // sequence ends and returns `SequenceEnded` from now on.
            Err(FifoPushError::PushFailed) => {
                Err(self.end_with_error(SequenceError::SequenceEnded))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn wait_for_recovery_pending<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        use ReportedState as S;
        match read_device_status(regs)?.reported() {
            S::RecoveryPending(_) => {
                Ok(self.advance(Phase::WriteRecoveryCtrl(RecoveryImageActivation::Activate)))
            }
            state @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceFailed { state }))
            }
            state @ (S::StatusPending
            | S::Healthy
            | S::DeviceError
            | S::RecoveryModeReady(_)
            | S::RunningRecoveryImage) => Ok(SequenceProgress::Waiting(
                SequenceWait::WaitForRecoveryPending(state),
            )),
        }
    }

    fn activate_read_recovery_status<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        match read_recovery_status(regs)? {
            (RecoveryState::Successful, _) => Ok(self.end_with_outcome(SequenceOutcome::Recovered)),
            (state, image) if is_failure(state) => {
                Ok(self.end_with_outcome(SequenceOutcome::Failed { state, image }))
            }
            _ => Ok(self.advance(Phase::ActivateReadDeviceStatus)),
        }
    }

    fn activate_read_device_status<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        use ReportedState as S;
        match read_device_status(regs)?.reported() {
            S::Healthy | S::RunningRecoveryImage => {
                Ok(self.end_with_outcome(SequenceOutcome::Recovered))
            }
            state @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceFailed { state }))
            }
            S::RecoveryModeReady(_) => Ok(self.advance(Phase::WaitForRecoveryStatus)),
            state @ (S::StatusPending | S::DeviceError | S::RecoveryPending(_)) => {
                let wait = SequenceWait::Activate(state);
                Ok(self.advance_and_wait(Phase::ActivateReadRecoveryStatus, wait))
            }
        }
    }

    // ========================================================================
    // Phase transitions
    // ========================================================================

    fn advance(&mut self, next: Phase<'a>) -> SequenceProgress {
        self.phase = next;
        SequenceProgress::Continue
    }

    /// Sets the phase to `next` and returns [`SequenceProgress::Waiting`] with
    /// `wait`, so the step after the wait makes the access of `next`. The
    /// other waits keep the phase and repeat the read that returned the wait.
    fn advance_and_wait(&mut self, next: Phase<'a>, wait: SequenceWait) -> SequenceProgress {
        self.phase = next;
        SequenceProgress::Waiting(wait)
    }

    /// Ends the sequence with `outcome`. The current
    /// [`RecoverySequence::step`] and every later step return
    /// [`SequenceProgress::Done`] with `outcome`.
    fn end_with_outcome(&mut self, outcome: SequenceOutcome) -> SequenceProgress {
        self.phase = Phase::Done(outcome);
        SequenceProgress::Done(outcome)
    }

    /// Ends the sequence with `error`. The current [`RecoverySequence::step`]
    /// returns `error`, and every later step returns
    /// [`SequenceError::SequenceEnded`].
    fn end_with_error<E>(&mut self, error: SequenceError<E>) -> SequenceError<E> {
        self.phase = Phase::EndedWithError;
        error
    }
}

/// Whether `state` reports that an image failed.
const fn is_failure(state: RecoveryState) -> bool {
    match state {
        RecoveryState::Failed
        | RecoveryState::AuthenticationError
        | RecoveryState::EnterRecoveryError
        | RecoveryState::InvalidComponentAddressSpace => true,
        RecoveryState::NotInRecovery
        | RecoveryState::AwaitingImage
        | RecoveryState::BootingImage
        | RecoveryState::Successful => false,
    }
}
