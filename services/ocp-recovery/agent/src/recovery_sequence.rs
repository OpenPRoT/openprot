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

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_api::regs::{
        FifoRegionType, FifoReset, ProtCap, ReasonCode, RecoveryReason, FIFO_ENTRY_BYTES,
        PROT_CAP_MAGIC,
    };
    use openprot_ocp_recovery_api::ResponseError;
    use zerocopy::IntoBytes;

    use super::*;
    use crate::script::{
        device_status, fifo_ctrl_bytes, fifo_size, fifo_status_with, max_transfer_size,
        prot_cap_with_response_time, prot_cap_with_test_defaults, BusFault, ExpectedRegisterAccess,
        FifoFill, ScriptedDevice, VecImage, FIFO_SIZE_ENTRY_COUNT, TEST_MAX_RESPONSE_TIME,
    };

    /// The component memory space the tests push into.
    const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

    /// The max transfer size the scripted device reports, so the push of
    /// [`IMAGE`] writes 1 chunk.
    const MAX_TRANSFER_ENTRY_COUNT: u32 = 1;

    /// An image of 1 entry.
    const IMAGE: [u8; FIFO_ENTRY_BYTES as usize] = [1, 2, 3, 4];

    const IMAGE_ENTRY_COUNT: u32 = (IMAGE.len() as u64 / FIFO_ENTRY_BYTES) as u32;

    /// Room for the whole of [`IMAGE`], so the scratch buffer caps no chunk.
    const SCRATCH_BYTES: usize = IMAGE.len();

    /// `RECOVERY_CTRL` byte 2 for "do not activate". The tests write the spec
    /// value as a literal, so a wrong discriminant in
    /// [`RecoveryImageActivation`] fails a test.
    const DO_NOT_ACTIVATE_BYTE: u8 = 0x0;

    /// `RECOVERY_CTRL` byte 2 for "activate recovery image", as a literal for
    /// the reason [`DO_NOT_ACTIVATE_BYTE`] gives.
    const ACTIVATE_BYTE: u8 = 0xf;

    // The tests build each `PROT_CAP` read from a required set, so a
    // script follows a change to a set and still passes. The asserts name
    // each required bit, so a bit added to or removed from a set fails the
    // test build until the asserts change too.
    const _: () = assert!(
        RecoverySequence::CAPABILITIES_FOR_STATUS.bits() == Capabilities::DEVICE_STATUS.bits()
    );
    const _: () = assert!(
        RecoverySequence::CAPABILITIES_FOR_PUSH.bits()
            == Capabilities::FIFO_CMS
                .union(Capabilities::PUSH_C_IMAGE)
                .bits()
    );

    /// The result of a step that makes the next access.
    const CONTINUE: Result<SequenceProgress, SequenceError<BusFault>> =
        Ok(SequenceProgress::Continue);

    // ========================================================================
    // Step results
    // ========================================================================

    /// The result of a step that reads a state the sequence waits to
    /// change.
    fn waiting(wait: SequenceWait) -> Result<SequenceProgress, SequenceError<BusFault>> {
        Ok(SequenceProgress::Waiting(wait))
    }

    /// The result of a step at or after the end of the sequence with
    /// `outcome`.
    fn done(outcome: SequenceOutcome) -> Result<SequenceProgress, SequenceError<BusFault>> {
        Ok(SequenceProgress::Done(outcome))
    }

    /// The result of a step that reads `state` from a Device that failed.
    fn device_failed(state: ReportedState) -> Result<SequenceProgress, SequenceError<BusFault>> {
        done(SequenceOutcome::DeviceFailed { state })
    }

    /// The result of a step after an error that ended the sequence.
    fn ended() -> Result<SequenceProgress, SequenceError<BusFault>> {
        Err(SequenceError::SequenceEnded)
    }

    /// The error of a step whose access to `command` fails with
    /// [`BusFault`].
    fn access_failed(command: RecoveryCommand) -> SequenceError<BusFault> {
        SequenceError::Register(AgentError::Access {
            command,
            error: BusFault,
        })
    }

    // ========================================================================
    // Expected register accesses
    // ========================================================================

    /// The image index `value`, which the tests keep at or below
    /// [`ImageIndex::MAX`].
    fn index(value: u8) -> ImageIndex {
        ImageIndex::new(value).unwrap()
    }

    /// A `PROT_CAP` read of `capabilities`.
    fn prot_cap_read(capabilities: Capabilities) -> ExpectedRegisterAccess {
        ExpectedRegisterAccess::Read(
            RecoveryCommand::ProtCap,
            prot_cap_with_test_defaults(capabilities)
                .as_bytes()
                .to_vec(),
        )
    }

    /// A `PROT_CAP` read of `capabilities` and `max_response_time`.
    fn prot_cap_read_with_time(
        capabilities: Capabilities,
        max_response_time: MaxResponseTime,
    ) -> ExpectedRegisterAccess {
        ExpectedRegisterAccess::Read(
            RecoveryCommand::ProtCap,
            prot_cap_with_response_time(capabilities, max_response_time)
                .as_bytes()
                .to_vec(),
        )
    }

    /// [`device_status`] of `reported` without a protocol error.
    fn device_status_no_error(reported: ReportedState) -> ExpectedRegisterAccess {
        device_status(reported, ProtocolError::NoError)
    }

    /// A `RECOVERY_STATUS` read of `state` for the image at `index`.
    fn recovery_status(state: RecoveryState, index: u8) -> ExpectedRegisterAccess {
        ExpectedRegisterAccess::Read(
            RecoveryCommand::RecoveryStatus,
            // Byte 0 holds the image index in bits 4 to 7 and the state in
            // bits 0 to 3. Byte 1 is the vendor status.
            vec![(index << 4) | state as u8, 0],
        )
    }

    /// The `RECOVERY_CTRL` write: the CMS in byte 0, the recovery image
    /// selection 0x1 (the image in the CMS of byte 0) in byte 1, and
    /// `activation` in byte 2.
    fn recovery_ctrl_write(activation: u8) -> ExpectedRegisterAccess {
        ExpectedRegisterAccess::Write(
            RecoveryCommand::RecoveryCtrl,
            vec![CMS.get(), 0x1, activation],
        )
    }

    // ========================================================================
    // Access scripts
    // ========================================================================

    /// 1 step of a test: the access the step makes, or `None` for a step
    /// without access, and the result the step returns.
    type ScriptedStep = (
        Option<ExpectedRegisterAccess>,
        Result<SequenceProgress, SequenceError<BusFault>>,
    );

    /// The steps from the first `PROT_CAP` read to the `DEVICE_STATUS` read
    /// of `RecoveryModeReady`, before the read in `ReadProtCapForPush`. The
    /// first read reports only the status bit, so the script fails if the
    /// first read checks a push bit.
    fn until_second_prot_cap_read() -> Vec<ScriptedStep> {
        vec![
            (
                Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
                CONTINUE,
            ),
            (
                Some(device_status_no_error(ReportedState::RecoveryModeReady(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
        ]
    }

    /// The steps from the first `PROT_CAP` read to the second `PROT_CAP`
    /// read, before the first `RECOVERY_CTRL` write. The second read reports
    /// only the push bits, so the script fails if the second read checks bit
    /// 4 again.
    fn until_first_write() -> Vec<ScriptedStep> {
        let mut steps = until_second_prot_cap_read();
        steps.push((
            Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_PUSH)),
            CONTINUE,
        ));
        steps
    }

    /// The steps from the first `PROT_CAP` read to the `RECOVERY_STATUS` read
    /// that requests the image at index 0.
    fn until_request() -> Vec<ScriptedStep> {
        let mut steps = until_first_write();
        steps.extend([
            (Some(recovery_ctrl_write(DO_NOT_ACTIVATE_BYTE)), CONTINUE),
            (
                Some(device_status_no_error(ReportedState::RecoveryModeReady(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
            (
                Some(recovery_status(RecoveryState::AwaitingImage, 0)),
                CONTINUE,
            ),
        ]);
        steps
    }

    /// The steps of the push of [`IMAGE`]: the `INDIRECT_FIFO_CTRL` write,
    /// the `DEVICE_STATUS` read, the readback, an `INDIRECT_FIFO_STATUS`
    /// read of a FIFO that is not empty and 1 of an empty FIFO, the chunk
    /// write and the `DEVICE_STATUS` read that confirms the chunk.
    fn push() -> Vec<ScriptedStep> {
        vec![
            (
                Some(ExpectedRegisterAccess::Write(
                    RecoveryCommand::IndirectFifoCtrl,
                    fifo_ctrl_bytes(CMS, FifoReset::Reset, IMAGE_ENTRY_COUNT),
                )),
                CONTINUE,
            ),
            (
                Some(device_status_no_error(ReportedState::RecoveryModeReady(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
            (
                Some(ExpectedRegisterAccess::Read(
                    RecoveryCommand::IndirectFifoCtrl,
                    fifo_ctrl_bytes(CMS, FifoReset::Idle, IMAGE_ENTRY_COUNT),
                )),
                CONTINUE,
            ),
            (
                Some(fifo_status_with(
                    FifoFill::NotEmpty,
                    FifoRegionType::Code,
                    fifo_size(FIFO_SIZE_ENTRY_COUNT),
                    max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                )),
                waiting(SequenceWait::PushImage(FifoPushWait::FifoNotEmpty)),
            ),
            (
                Some(fifo_status_with(
                    FifoFill::Empty,
                    FifoRegionType::Code,
                    fifo_size(FIFO_SIZE_ENTRY_COUNT),
                    max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                )),
                CONTINUE,
            ),
            (
                Some(ExpectedRegisterAccess::Write(
                    RecoveryCommand::IndirectFifoData,
                    IMAGE.to_vec(),
                )),
                Ok(SequenceProgress::ChunkWritten(FifoEntryCount::new(
                    IMAGE_ENTRY_COUNT,
                ))),
            ),
            (
                Some(device_status_no_error(ReportedState::RecoveryModeReady(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
        ]
    }

    /// The steps from the `PROT_CAP` read to the `DEVICE_STATUS` read that
    /// confirms the `RECOVERY_CTRL` write with the activation.
    fn until_activation() -> Vec<ScriptedStep> {
        let mut steps = until_activation_write();
        steps.extend([
            (Some(recovery_ctrl_write(ACTIVATE_BYTE)), CONTINUE),
            (
                Some(device_status_no_error(ReportedState::RecoveryPending(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
        ]);
        steps
    }

    /// The steps from the `PROT_CAP` read to the `DEVICE_STATUS` read of
    /// `RecoveryPending`, before the `RECOVERY_CTRL` write with the
    /// activation.
    fn until_activation_write() -> Vec<ScriptedStep> {
        let mut steps = until_request();
        steps.extend(push());
        steps.push((
            Some(device_status_no_error(ReportedState::RecoveryPending(
                ReasonCode::NO_FAILURE,
            ))),
            CONTINUE,
        ));
        steps
    }

    /// 1 tuple per `RECOVERY_CTRL` write: the `RecoveryImageActivation` that
    /// the write carries, the steps before the write, and the write.
    fn before_each_recovery_ctrl_write() -> [(
        RecoveryImageActivation,
        Vec<ScriptedStep>,
        ExpectedRegisterAccess,
    ); 2] {
        [
            (
                RecoveryImageActivation::DoNotActivate,
                until_first_write(),
                recovery_ctrl_write(DO_NOT_ACTIVATE_BYTE),
            ),
            (
                RecoveryImageActivation::Activate,
                until_activation_write(),
                recovery_ctrl_write(ACTIVATE_BYTE),
            ),
        ]
    }

    // ========================================================================
    // Runners
    // ========================================================================

    /// [`run_with`] with [`FifoChunkCap::UsableCapacity`], the default cap. A
    /// test calls [`run_with`] directly only to set another cap.
    fn run(steps: impl IntoIterator<Item = ScriptedStep>) -> RecoverySequence<'static> {
        run_with(FifoChunkCap::UsableCapacity, steps)
    }

    /// Runs each step of `steps` on a new sequence for [`IMAGE`] with `cap`,
    /// checks the result of each step, fails the test on an access `steps`
    /// does not list, and returns the sequence.
    fn run_with(
        cap: FifoChunkCap,
        steps: impl IntoIterator<Item = ScriptedStep>,
    ) -> RecoverySequence<'static> {
        static IMAGE_SOURCE: std::sync::LazyLock<VecImage> =
            std::sync::LazyLock::new(|| VecImage(IMAGE.to_vec()));
        let mut sequence =
            RecoverySequence::new(&*IMAGE_SOURCE, CMS, ImageSizeAlignment::ENTRY, cap).unwrap();
        let (accesses, results): (Vec<_>, Vec<_>) = steps.into_iter().unzip();
        let mut device = ScriptedDevice::new(accesses.into_iter().flatten());
        let mut scratch = [0u8; SCRATCH_BYTES];
        for (step, expected) in results.into_iter().enumerate() {
            assert_eq!(
                sequence.step(&mut device, &mut scratch),
                expected,
                "step {step}"
            );
        }
        device.assert_done();
        sequence
    }

    // ========================================================================
    // Tests
    // ========================================================================

    #[test]
    fn the_sequence_pushes_and_activates_the_image() {
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::BootingImage, 0)),
                CONTINUE,
            ),
            (
                Some(device_status_no_error(ReportedState::StatusPending)),
                waiting(SequenceWait::Activate(ReportedState::StatusPending)),
            ),
            (
                Some(recovery_status(RecoveryState::Successful, 0)),
                done(SequenceOutcome::Recovered),
            ),
            (None, done(SequenceOutcome::Recovered)),
        ]);
        let sequence = run(steps);
        assert_eq!(sequence.activation_count().get(), 1);
    }

    #[test]
    fn a_healthy_device_without_the_push_capabilities_ends_the_sequence_with_device_healthy() {
        for state in [ReportedState::Healthy, ReportedState::RunningRecoveryImage] {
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
        let boot_failure =
            ReportedState::BootFailure(ReasonCode::spec(RecoveryReason::GenericHardwareError));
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
        // With or without bits 7 and 12, the first check reports only the
        // status bit, because the second check covers bits 7 and 12.
        for reported in [
            RecoverySequence::CAPABILITIES_FOR_PUSH,
            Capabilities::FIFO_CMS,
            Capabilities::PUSH_C_IMAGE,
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
            Capabilities::PUSH_C_IMAGE,
            Capabilities::FIFO_CMS,
            // Bits 7 and 12: the error reports both missing bits.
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
        let image = VecImage(IMAGE.to_vec());
        let mut sequence = RecoverySequence::new(
            &image,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::UsableCapacity,
        )
        .unwrap();
        assert_eq!(
            sequence.max_response_time(),
            None,
            "before the first PROT_CAP read"
        );
        let mut device = ScriptedDevice::new([
            prot_cap_read_with_time(RecoverySequence::CAPABILITIES_FOR_STATUS, FIRST),
            device_status_no_error(ReportedState::RecoveryModeReady(ReasonCode::NO_FAILURE)),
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
    fn a_prot_cap_with_the_caliptra_bits_in_both_reads_passes_both_checks() {
        // The bits that Caliptra firmware writes to `PROT_CAP` in
        // `request_image` in caliptra-sw drivers/src/dma.rs.
        let caliptra = Capabilities::IDENTIFICATION
            .union(Capabilities::DEVICE_STATUS)
            .union(Capabilities::MEMORY_ACCESS)
            .union(Capabilities::PUSH_C_IMAGE)
            .union(Capabilities::HARDWARE_STATUS)
            .union(Capabilities::FLASHLESS_BOOT)
            .union(Capabilities::FIFO_CMS);
        run([
            (Some(prot_cap_read(caliptra)), CONTINUE),
            (
                Some(device_status_no_error(ReportedState::RecoveryModeReady(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
            (Some(prot_cap_read(caliptra)), CONTINUE),
        ]);
    }

    /// Returns the step for a `PROT_CAP` read of zeros. The zeros do not open
    /// with `PROT_CAP_MAGIC`, so `read_prot_cap` returns
    /// `ProtCapMagicMismatch`.
    fn prot_cap_that_does_not_parse() -> ScriptedStep {
        let zeros = [0; ProtCap::SIZE];
        (
            Some(ExpectedRegisterAccess::Read(
                RecoveryCommand::ProtCap,
                zeros.to_vec(),
            )),
            Err(SequenceError::Register(AgentError::Response(
                ResponseError::ProtCapMagicMismatch([0; PROT_CAP_MAGIC.len()]),
            ))),
        )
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
        // the `Failed` read and a bus fault on the next `RECOVERY_STATUS`
        // read, so the sequence waits on `Failed` and returns the bus fault
        // as an error before the image request.
        let mut steps = until_request();
        let request = steps.pop().unwrap();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::Failed, 0)),
                waiting(SequenceWait::WaitForRecoveryStatus {
                    state: RecoveryState::Failed,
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
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::AuthenticationError, 0)),
                done(SequenceOutcome::Failed {
                    state: RecoveryState::AuthenticationError,
                    image: index(0),
                }),
            ),
            (
                None,
                done(SequenceOutcome::Failed {
                    state: RecoveryState::AuthenticationError,
                    image: index(0),
                }),
            ),
        ]);
        run(steps);
    }

    #[test]
    fn a_failure_state_after_a_return_to_recovery_mode_ends_the_sequence_with_failed() {
        let failed = SequenceOutcome::Failed {
            state: RecoveryState::Failed,
            image: index(0),
        };
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::BootingImage, 0)),
                CONTINUE,
            ),
            (
                Some(device_status_no_error(ReportedState::RecoveryModeReady(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
            (
                Some(recovery_status(RecoveryState::Failed, 0)),
                done(failed),
            ),
        ]);
        run(steps);
    }

    #[test]
    fn a_request_after_the_activation_ends_the_sequence_with_image_not_held() {
        // Index 0 is the index of the pushed image, index 1 a further image.
        for requested in [0, 1] {
            let mut steps = until_activation();
            steps.extend([
                (
                    Some(recovery_status(RecoveryState::BootingImage, 0)),
                    CONTINUE,
                ),
                (
                    Some(device_status_no_error(ReportedState::RecoveryModeReady(
                        ReasonCode::NO_FAILURE,
                    ))),
                    CONTINUE,
                ),
                (
                    Some(recovery_status(RecoveryState::AwaitingImage, requested)),
                    Err(SequenceError::ImageNotHeld(index(requested))),
                ),
                (None, ended()),
            ]);
            let sequence = run(steps);
            assert_eq!(sequence.activation_count().get(), 1);
        }
    }

    #[test]
    fn successful_after_a_return_to_recovery_mode_keeps_the_sequence_waiting() {
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::BootingImage, 0)),
                CONTINUE,
            ),
            (
                Some(device_status_no_error(ReportedState::RecoveryModeReady(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
            (
                Some(recovery_status(RecoveryState::Successful, 0)),
                waiting(SequenceWait::WaitForRecoveryStatus {
                    state: RecoveryState::Successful,
                    image: index(0),
                }),
            ),
        ]);
        run(steps);
    }

    #[test]
    fn successful_before_the_first_activation_keeps_the_sequence_waiting() {
        // `request` is the last step of `until_request`, the `RECOVERY_STATUS`
        // read that requests the image. The test puts `request` back after
        // the `Successful` read, so the sequence waits on `Successful` before
        // the image request.
        let mut steps = until_request();
        let request = steps.pop().unwrap();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::Successful, 0)),
                waiting(SequenceWait::WaitForRecoveryStatus {
                    state: RecoveryState::Successful,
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
                        ReportedState::RecoveryModeReady(ReasonCode::NO_FAILURE),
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
    fn device_status_bus_fault_after_each_recovery_ctrl_write_ends_the_sequence_with_access() {
        for (activation, mut steps, write) in before_each_recovery_ctrl_write() {
            steps.extend([
                (Some(write), CONTINUE),
                (
                    Some(ExpectedRegisterAccess::BusFault(
                        RecoveryCommand::DeviceStatus,
                    )),
                    Err(access_failed(RecoveryCommand::DeviceStatus)),
                ),
                (None, ended()),
            ]);
            let sequence = run(steps);
            assert_eq!(sequence.activation_count().get(), 0, "{activation:?}");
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
    fn activation_write_bus_fault_ends_the_sequence_with_access() {
        let mut steps = until_activation_write();
        steps.extend([
            (
                Some(ExpectedRegisterAccess::BusFault(
                    RecoveryCommand::RecoveryCtrl,
                )),
                Err(access_failed(RecoveryCommand::RecoveryCtrl)),
            ),
            (None, ended()),
        ]);
        let sequence = run(steps);
        assert_eq!(sequence.activation_count().get(), 0);
    }

    #[test]
    fn new_refuses_an_image_size_that_is_not_a_multiple_of_the_alignment() {
        // 1 entry more than `IMAGE` holds, so the alignment does not divide
        // the image size.
        const ALIGNMENT_ENTRY_COUNT: u32 = IMAGE_ENTRY_COUNT + 1;
        let alignment =
            ImageSizeAlignment::new(FifoEntryCount::new(ALIGNMENT_ENTRY_COUNT)).unwrap();
        let image = VecImage(IMAGE.to_vec());
        let refused =
            RecoverySequence::new(&image, CMS, alignment, FifoChunkCap::UsableCapacity).err();
        assert_eq!(
            refused.map(ImageSizeError::bytes),
            Some(u64::try_from(IMAGE.len()).unwrap())
        );
    }

    #[test]
    fn max_transfer_below_fifo_size_then_the_status_read_repeats() {
        // The test needs a max transfer size below the FIFO size, so the push
        // returns `MaxTransferSizeBelowFifoSize`.
        const _: () = assert!(MAX_TRANSFER_ENTRY_COUNT < FIFO_SIZE_ENTRY_COUNT);
        // With `FifoChunkCap::UsableCapacity`, the step that reads this empty
        // FIFO returns `SequenceProgress::Continue`, as in `push`. The error
        // below comes only from `FifoChunkCap::FifoSize`.
        let fifo_status_step = || {
            (
                Some(fifo_status_with(
                    FifoFill::Empty,
                    FifoRegionType::Code,
                    fifo_size(FIFO_SIZE_ENTRY_COUNT),
                    max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                )),
                Err(SequenceError::Push(
                    FifoPushError::MaxTransferSizeBelowFifoSize {
                        max_transfer_size: max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                        fifo_size: fifo_size(FIFO_SIZE_ENTRY_COUNT),
                    },
                )),
            )
        };
        let mut steps = until_request();
        steps.extend(push().into_iter().take_while(|(access, _)| {
            !matches!(
                access,
                Some(ExpectedRegisterAccess::Read(
                    RecoveryCommand::IndirectFifoStatus,
                    _
                ))
            )
        }));
        // The second read shows that the error does not end the sequence:
        // the push stays in the phase that reads `INDIRECT_FIFO_STATUS`.
        steps.extend([fifo_status_step(), fifo_status_step()]);
        run_with(FifoChunkCap::FifoSize, steps);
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
        steps.extend([
            (
                Some(ExpectedRegisterAccess::BusFault(
                    RecoveryCommand::IndirectFifoData,
                )),
                Err(SequenceError::Push(FifoPushError::Register(
                    AgentError::Access {
                        command: RecoveryCommand::IndirectFifoData,
                        error: BusFault,
                    },
                ))),
            ),
            (None, ended()),
            (None, ended()),
        ]);
        run(steps);
    }

    #[test]
    fn a_device_failure_in_device_status_after_the_push_ends_the_sequence_with_device_failed() {
        // A reason code other than `ReasonCode::NO_FAILURE`, so the outcome
        // shows that the sequence keeps the code from the response.
        let boot_failure =
            ReportedState::BootFailure(ReasonCode::spec(RecoveryReason::GenericHardwareError));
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
                Some(recovery_status(RecoveryState::BootingImage, 0)),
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
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::BootingImage, 0)),
                CONTINUE,
            ),
            (
                Some(device_status_no_error(ReportedState::Healthy)),
                done(SequenceOutcome::Recovered),
            ),
        ]);
        run(steps);
    }

    #[test]
    fn display_names_the_cause() {
        let protocol: SequenceError<BusFault> = SequenceError::Protocol {
            activation: RecoveryImageActivation::Activate,
            error: ProtocolError::General,
        };
        assert_eq!(
            protocol.to_string(),
            "RecoveryCtrl write with activation Activate reported protocol error General"
        );
        let missing: SequenceError<BusFault> =
            SequenceError::MissingCapabilities(Capabilities::FIFO_CMS);
        assert_eq!(
            missing.to_string(),
            "ProtCap lacks capabilities Capabilities(FIFO_CMS)"
        );
        let not_held: SequenceError<BusFault> = SequenceError::ImageNotHeld(index(1));
        assert_eq!(not_held.to_string(), "no image held for index 1");
        assert_eq!(
            SequenceError::<BusFault>::SequenceEnded.to_string(),
            "the sequence has ended"
        );
    }
}
