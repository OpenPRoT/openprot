// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoverySequence`] with the progress, outcome and error types that
//! [`RecoverySequence::step`] returns.

use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, DeviceRecoveryStatus, FifoEntryCount, MaxResponseTime, ProtocolError,
    RecoveryCtrl, RecoveryImageActivation, RecoveryImageIndex, RecoveryImageSelection,
    ReportedState,
};
use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};
use util_io::ByteSource;

use crate::register_access::write_register;
use crate::{
    read_device_status, read_prot_cap, read_recovery_status, AgentError, FifoChunkCap,
    FifoImagePush, FifoPushError, FifoPushProgress, FifoPushWait, ImageLookup, ImageSizeAlignment,
    ImageSizeError, ImageSource, RegisterAccess,
};

/// How many images the Device activated in this sequence. After the
/// `RECOVERY_CTRL` write with the activation, the sequence reads
/// `DEVICE_STATUS` and adds 1 when the read reports no protocol error.
///
/// `WaitForRecoveryStatus` reads the count to tell apart a failure state that
/// the Device holds from an earlier sequence and a failure state of an image
/// that this sequence activated.
///
/// When the count equals the [`MaxImages`] limit, the next request for an
/// image ends the sequence with [`SequenceError::ImageLimit`], so a faulty
/// Device that keeps requesting images gets at most that many activations. In
/// a sequence from [`RecoverySequence::with_source`], a repeated request for
/// an index makes the sequence push and activate the image again, so repeated
/// requests count toward the limit.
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

/// The most activations a [`RecoverySequence`] makes. A sequence starts with
/// [`MaxImages::DEFAULT`], and [`RecoverySequence::with_image_limit`] sets
/// another limit. A request for an image after that many activations returns
/// [`SequenceError::ImageLimit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxImages(u32);

impl MaxImages {
    /// The images the Caliptra ROM and runtime request in a Caliptra
    /// streaming boot, each with an activation: the Caliptra firmware (index
    /// 0), the SoC manifest (index 1) and the MCU firmware (index 2). MCU
    /// firmware that requests further images needs a higher limit.
    const CALIPTRA_STREAMING_IMAGES: u32 = 3;

    /// The activations in [`MaxImages::DEFAULT`] for a Device that requests
    /// an index again.
    ///
    /// When the Device refuses an image and returns to
    /// `AwaitingRecoveryImage` before the sequence reads `RECOVERY_STATUS`
    /// after the activation, the read shows the same index and no failure
    /// state, so the sequence pushes and activates the image again. With a
    /// value of 0, a Caliptra streaming boot with 1 repeated request needs
    /// more activations than the limit and ends with
    /// [`SequenceError::ImageLimit`]. A higher value gives a faulty Device
    /// more pushes.
    const REPEATED_REQUESTS: u32 = 1;

    /// The limit a sequence starts with: the images of a Caliptra streaming
    /// boot plus the activations for repeated requests.
    ///
    /// Without a limit, a Device that requests an image after each activation
    /// would keep the sequence pushing images, and each step would return
    /// [`SequenceProgress::Continue`] or [`SequenceProgress::Waiting`] for as
    /// long as the caller calls [`RecoverySequence::step`]. The sequence takes
    /// the request for each image from the `RECOVERY_STATUS` value the Device
    /// reports, so a faulty or compromised Device can make those requests. A
    /// board whose Device boots from more images sets a higher limit with
    /// [`RecoverySequence::with_image_limit`].
    pub const DEFAULT: Self = Self(Self::CALIPTRA_STREAMING_IMAGES + Self::REPEATED_REQUESTS);

    /// The limit of `count` activations. With a limit of 0 the first request
    /// returns [`SequenceError::ImageLimit`].
    pub const fn new(count: u32) -> Self {
        Self(count)
    }

    /// The limit as an integer, for a log or an assertion.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// How the sequence ended. A step after the end returns the same
/// [`SequenceProgress::Done`] and makes no access.
///
/// A successful outcome names the register value that ended the sequence.
/// [`RecoverySequence::activation_count`] tells whether the sequence pushed
/// and activated an image before the Device reported the register value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceOutcome {
    /// `DEVICE_STATUS` read `DeviceHealthy` (0x1) after an activation, or
    /// before the Device requested an image.
    DeviceHealthy,
    /// `RECOVERY_STATUS` read `RecoverySuccessful` (0x3) after an activation.
    RecoverySuccessful,
    /// `DEVICE_STATUS` read `RunningRecoveryImage` (0x5) after an activation,
    /// or before the Device requested an image.
    RunningRecoveryImage,
    /// `RECOVERY_STATUS` read a failure state after an activation.
    Failed {
        /// The failure state of `RECOVERY_STATUS`.
        device_recovery_status: DeviceRecoveryStatus,
        /// The image the failure state refers to.
        recovery_image_index: RecoveryImageIndex,
    },
    /// `DEVICE_STATUS` read `BootFailure` or `FatalError`.
    DeviceFailed {
        /// The failure state of `DEVICE_STATUS`, with the reason code for
        /// `BootFailure`.
        reported: ReportedState,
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
    /// The step read a state that the sequence waits to change, or the
    /// [`ImageSource`] returned [`ImageLookup::NotReady`].
    Waiting(SequenceWait),
    /// The sequence ended with the [`SequenceOutcome`].
    Done(SequenceOutcome),
}

/// What a step of [`RecoverySequence`] waits for: a state that the step read
/// and waits to change, or an image that the [`ImageSource`] cannot serve
/// yet. Each variant except [`SequenceWait::ImageNotReady`] names the phase
/// that waits on the Device (for `Activate`, the reads after the activation)
/// and holds the state the step read, so the caller can stop calling `step`
/// on that state. `ImageNotReady` holds the requested index instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceWait {
    /// `ReadDeviceStatus` read `StatusPending`, `DeviceError` or
    /// `RecoveryPending` in `DEVICE_STATUS`.
    ReadDeviceStatus(ReportedState),
    /// `WaitForRecoveryStatus` read a state in `RECOVERY_STATUS` other than
    /// `AwaitingRecoveryImage`, and the sequence continues on that state.
    WaitForRecoveryStatus {
        /// The state in `RECOVERY_STATUS`.
        device_recovery_status: DeviceRecoveryStatus,
        /// The image the state refers to.
        recovery_image_index: RecoveryImageIndex,
    },
    /// `PushImage` read the FIFO state that the [`FifoPushWait`] names.
    PushImage(FifoPushWait),
    /// `WaitForRecoveryPending` read `StatusPending`, `DeviceHealthy`,
    /// `DeviceError`, `RecoveryMode` or `RunningRecoveryImage` in
    /// `DEVICE_STATUS`.
    WaitForRecoveryPending(ReportedState),
    /// `ActivateReadRecoveryStatus` read a state in `RECOVERY_STATUS` that
    /// continues the sequence, then `ActivateReadDeviceStatus` read
    /// `StatusPending`, `DeviceError` or `RecoveryPending` in `DEVICE_STATUS`.
    Activate(ReportedState),
    /// The Device requested the image at the index, and the
    /// [`ImageSource`] returned [`ImageLookup::NotReady`].
    ImageNotReady(RecoveryImageIndex),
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
    /// `RECOVERY_STATUS` requests the image at this index, and the sequence
    /// holds no image to push: the [`ImageSource`] returned
    /// [`ImageLookup::NotHeld`], or a sequence from [`RecoverySequence::new`]
    /// pushed the image already.
    ImageNotHeld(RecoveryImageIndex),
    /// The [`ImageSource`] returned an image for the requested index whose
    /// size [`FifoImagePush::new`] refuses.
    ImageSize(ImageSizeError),
    /// The Device requests the image at this index in `RECOVERY_STATUS` when
    /// the activation count equals the [`MaxImages`] limit.
    ImageLimit(RecoveryImageIndex),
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

impl<E> From<ImageSizeError> for SequenceError<E> {
    fn from(error: ImageSizeError) -> Self {
        Self::ImageSize(error)
    }
}

impl<E: core::fmt::Display> core::fmt::Display for SequenceError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Register(error) => core::fmt::Display::fmt(error, f),
            Self::Push(error) => core::fmt::Display::fmt(error, f),
            Self::Protocol { activation, error } => write!(
                f,
                "{:?} write with activation {activation:?} reported {error:?}",
                RecoveryCommand::RecoveryCtrl
            ),
            Self::MissingCapabilities(missing) => write!(
                f,
                "{:?} lacks capabilities {missing:?}",
                RecoveryCommand::ProtCap
            ),
            Self::ImageNotHeld(index) => write!(f, "no image held for index {}", index.get()),
            Self::ImageSize(error) => write!(f, "image of {} bytes refused", error.bytes()),
            Self::ImageLimit(index) => {
                write!(
                    f,
                    "image limit reached at the request for index {}",
                    index.get()
                )
            }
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

/// The Recovery Agent sequence, from the `PROT_CAP` read to the end state the
/// Device reports after an activation. The section "The Recovery Agent
/// sequence" in `docs/src/design/ocp-recovery-agent.md` draws the phases of
/// the sequence.
///
/// [`RecoverySequence::new`] holds 1 image. [`RecoverySequence::with_source`]
/// takes from an [`ImageSource`] the image for each image index the Device
/// requests, for a Device that boots from several images.
///
/// [`RecoverySequence::step`] makes 1 register access per call and returns
/// without waiting, so the caller decides how long to wait after
/// [`SequenceProgress::Waiting`] and when to stop calling `step`.
pub struct RecoverySequence<'a> {
    cms: ComponentMemorySpace,
    images: Images<'a>,
    limit: MaxImages,
    phase: Phase<'a>,
    activation_count: ActivationCount,
    max_response_time: Option<MaxResponseTime>,
}

/// Where [`RecoverySequence::load_recovery_image`] takes the image for a
/// request from.
enum Images<'a> {
    /// The push that [`RecoverySequence::new`] built. The first request in
    /// `RECOVERY_STATUS` takes the push, so a later request finds `None` and
    /// ends the sequence with [`SequenceError::ImageNotHeld`].
    One(Option<FifoImagePush<'a>>),
    /// The source of [`RecoverySequence::with_source`], with the alignment
    /// and the cap that [`FifoImagePush::new`] takes for each image.
    Source {
        source: &'a dyn ImageSource,
        alignment: ImageSizeAlignment,
        cap: FifoChunkCap,
    },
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
    /// - [`Capabilities::PUSH_C_IMAGE_SUPPORT`] (bit 7): the sequence pushes an
    ///   image. [`FifoRegionType`] names log and vendor regions next to the
    ///   code region, so a Device can set bit 12 for a FIFO region that holds
    ///   no code, and bit 12 alone does not report that the Device takes a
    ///   pushed image. OCP Recovery 1.2 does not tell the Recovery Agent to
    ///   check bit 7, so the bit 7 requirement is a choice of this sequence.
    /// - [`Capabilities::FIFO_CMS_SUPPORT`] (bit 12): the FIFO carries the
    ///   image, and OCP Recovery 1.2 section 8.2.5 lets the Recovery Agent
    ///   access `INDIRECT_FIFO_CTRL`, `INDIRECT_FIFO_STATUS` and
    ///   `INDIRECT_FIFO_DATA` only when the Device sets bit 12.
    ///
    /// The sequence pushes no image to a Device that reports `DeviceHealthy`,
    /// `RunningRecoveryImage`, `BootFailure` or `FatalError` in
    /// `DEVICE_STATUS`, so the sequence does not require bits 7 and 12 from
    /// that Device and checks them only after `DEVICE_STATUS` reports
    /// `RecoveryMode`. A Device without bit 7 or bit 12 may not report
    /// `AwaitingRecoveryImage`, and `WaitForRecoveryStatus` then waits until
    /// the caller stops calling `step`, so the sequence checks bits 7 and 12
    /// before `WaitForRecoveryStatus`. The second `PROT_CAP` read does not
    /// check bit 4 again, because the Device answered the `DEVICE_STATUS` read
    /// that reported `RecoveryMode`.
    ///
    /// [`FifoRegionType`]: openprot_ocp_recovery_api::regs::FifoRegionType
    pub const CAPABILITIES_FOR_PUSH: Capabilities =
        Capabilities::FIFO_CMS_SUPPORT.union(Capabilities::PUSH_C_IMAGE_SUPPORT);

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
            images: Images::One(Some(push)),
            limit: MaxImages::DEFAULT,
            phase: Phase::ReadProtCap,
            activation_count: ActivationCount::NONE,
            max_response_time: None,
        })
    }

    /// Prepares the sequence that pushes into `cms` the image `source`
    /// returns for each image index the Device requests. The sequence passes
    /// `alignment` and `cap` to [`FifoImagePush::new`] for each image.
    ///
    /// `with_source` returns no `Result`, because the sequence checks the
    /// size of an image at the request for the index, and returns
    /// [`SequenceError::ImageSize`] from that step. The sequence pushes an
    /// image for each request, also for a Device that requests the same index
    /// again, up to the [`MaxImages`] limit.
    ///
    /// The sequence checks [`RecoverySequence::CAPABILITIES_FOR_PUSH`] only
    /// in the `PROT_CAP` read before the first image, so each further push
    /// relies on that read, also after an activation that resets the Device.
    pub fn with_source(
        source: &'a dyn ImageSource,
        cms: ComponentMemorySpace,
        alignment: ImageSizeAlignment,
        cap: FifoChunkCap,
    ) -> Self {
        Self {
            cms,
            images: Images::Source {
                source,
                alignment,
                cap,
            },
            limit: MaxImages::DEFAULT,
            phase: Phase::ReadProtCap,
            activation_count: ActivationCount::NONE,
            max_response_time: None,
        }
    }

    /// Limits the sequence to `limit` activations in place of
    /// [`MaxImages::DEFAULT`]. The [`MaxImages`] doc says what a request
    /// after the limit returns.
    pub fn with_image_limit(mut self, limit: MaxImages) -> Self {
        self.limit = limit;
        self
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

    /// Whether the sequence has ended, with a [`SequenceOutcome`] or with an
    /// error from the end list in the [`RecoverySequence`] doc. After the end,
    /// [`RecoverySequence::step`] makes no access.
    ///
    /// `has_ended` returns `true` right after the step that ends the
    /// sequence, also after a [`SequenceError::Push`] whose error ends the
    /// push, so a caller reads `has_ended` after a failed step and need not
    /// wait for [`SequenceError::SequenceEnded`] from the next step.
    pub fn has_ended(&self) -> bool {
        match &self.phase {
            Phase::Done(_) | Phase::EndedWithError => true,
            Phase::PushImage(push) => push.has_failed(),
            Phase::ReadProtCap
            | Phase::ReadDeviceStatus
            | Phase::ReadProtCapForPush
            | Phase::WriteRecoveryCtrl(_)
            | Phase::ConfirmRecoveryCtrl(_)
            | Phase::WaitForRecoveryStatus
            | Phase::WaitForRecoveryPending
            | Phase::ActivateReadRecoveryStatus
            | Phase::ActivateReadDeviceStatus => false,
        }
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
    /// - [`SequenceError::ImageNotHeld`]: the Device requests an image that
    ///   the [`ImageSource`] does not hold, or a sequence from
    ///   [`RecoverySequence::new`] gets a second request.
    /// - [`SequenceError::ImageSize`]: the [`ImageSource`] returns an image
    ///   whose size [`FifoImagePush::new`] refuses.
    /// - [`SequenceError::ImageLimit`]: the Device requests an image when the
    ///   activation count equals the [`MaxImages`] limit.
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
    /// - [`SequenceError::ImageNotHeld`], [`SequenceError::ImageSize`] and
    ///   [`SequenceError::ImageLimit`]: a second step, with no change of
    ///   `RECOVERY_STATUS` between, would read the same request and return the
    ///   same error, because the image held for the index, the image size and
    ///   the activation count stay the same.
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
                Phase::WriteRecoveryCtrl(RecoveryImageActivation::DoNotActivateRecoveryImage),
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
            S::DeviceHealthy => Ok(self.end_with_outcome(SequenceOutcome::DeviceHealthy)),
            S::RunningRecoveryImage => {
                Ok(self.end_with_outcome(SequenceOutcome::RunningRecoveryImage))
            }
            S::RecoveryMode(_) => Ok(self.advance(Phase::ReadProtCapForPush)),
            reported @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceFailed { reported }))
            }
            reported @ (S::StatusPending | S::DeviceError | S::RecoveryPending(_)) => Ok(
                SequenceProgress::Waiting(SequenceWait::ReadDeviceStatus(reported)),
            ),
        }
    }

    fn write_recovery_ctrl<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        activation: RecoveryImageActivation,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        let bytes = RecoveryCtrl::agent_write(
            self.cms,
            RecoveryImageSelection::UseRecoveryImageFromCms,
            activation,
        );
        if let Err(error) = write_register(regs, RecoveryCommand::RecoveryCtrl, &bytes) {
            return Err(match activation {
                RecoveryImageActivation::DoNotActivateRecoveryImage => error.into(),
                RecoveryImageActivation::ActivateRecoveryImage => self.end_with_error(error.into()),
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
        if error != ProtocolError::NoProtocolError {
            return Err(self.end_with_error(SequenceError::Protocol { activation, error }));
        }
        match activation {
            RecoveryImageActivation::DoNotActivateRecoveryImage => {
                Ok(self.advance(Phase::WaitForRecoveryStatus))
            }
            RecoveryImageActivation::ActivateRecoveryImage => {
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
            (DeviceRecoveryStatus::AwaitingRecoveryImage, index) => self.load_recovery_image(index),
            // Before the first activation, a failure state comes from an
            // earlier sequence, so the sequence waits until `RECOVERY_STATUS`
            // requests an image.
            (device_recovery_status, recovery_image_index)
                if is_failure(device_recovery_status)
                    && self.activation_count != ActivationCount::NONE =>
            {
                Ok(self.end_with_outcome(SequenceOutcome::Failed {
                    device_recovery_status,
                    recovery_image_index,
                }))
            }
            (device_recovery_status, recovery_image_index) => Ok(SequenceProgress::Waiting(
                SequenceWait::WaitForRecoveryStatus {
                    device_recovery_status,
                    recovery_image_index,
                },
            )),
        }
    }

    /// Starts the push of the image for `index`, after the check of the
    /// [`MaxImages`] limit. A sequence from `new` takes the image it holds
    /// whatever `index` names. While the [`ImageSource`] returns
    /// [`ImageLookup::NotReady`] the phase stays, so the next step reads
    /// `RECOVERY_STATUS` again.
    fn load_recovery_image<E>(
        &mut self,
        index: RecoveryImageIndex,
    ) -> Result<SequenceProgress, SequenceError<E>> {
        if self.activation_count.get() >= self.limit.get() {
            return Err(self.end_with_error(SequenceError::ImageLimit(index)));
        }
        let push = match &mut self.images {
            Images::One(held_push) => held_push.take().ok_or(SequenceError::ImageNotHeld(index)),
            Images::Source {
                source,
                alignment,
                cap,
            } => match source.image(index) {
                ImageLookup::Ready(image) => FifoImagePush::new(image, self.cms, *alignment, *cap)
                    .map_err(SequenceError::from),
                ImageLookup::NotReady => {
                    return Ok(SequenceProgress::Waiting(SequenceWait::ImageNotReady(
                        index,
                    )))
                }
                ImageLookup::NotHeld => Err(SequenceError::ImageNotHeld(index)),
            },
        };
        match push {
            Ok(push) => Ok(self.advance(Phase::PushImage(push))),
            Err(error) => Err(self.end_with_error(error)),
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
            S::RecoveryPending(_) => Ok(self.advance(Phase::WriteRecoveryCtrl(
                RecoveryImageActivation::ActivateRecoveryImage,
            ))),
            reported @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceFailed { reported }))
            }
            reported @ (S::StatusPending
            | S::DeviceHealthy
            | S::DeviceError
            | S::RecoveryMode(_)
            | S::RunningRecoveryImage) => Ok(SequenceProgress::Waiting(
                SequenceWait::WaitForRecoveryPending(reported),
            )),
        }
    }

    fn activate_read_recovery_status<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        match read_recovery_status(regs)? {
            (DeviceRecoveryStatus::RecoverySuccessful, _) => {
                Ok(self.end_with_outcome(SequenceOutcome::RecoverySuccessful))
            }
            (device_recovery_status, recovery_image_index)
                if is_failure(device_recovery_status) =>
            {
                Ok(self.end_with_outcome(SequenceOutcome::Failed {
                    device_recovery_status,
                    recovery_image_index,
                }))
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
            S::DeviceHealthy => Ok(self.end_with_outcome(SequenceOutcome::DeviceHealthy)),
            S::RunningRecoveryImage => {
                Ok(self.end_with_outcome(SequenceOutcome::RunningRecoveryImage))
            }
            reported @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceFailed { reported }))
            }
            S::RecoveryMode(_) => Ok(self.advance(Phase::WaitForRecoveryStatus)),
            reported @ (S::StatusPending | S::DeviceError | S::RecoveryPending(_)) => {
                let wait = SequenceWait::Activate(reported);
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
const fn is_failure(state: DeviceRecoveryStatus) -> bool {
    match state {
        DeviceRecoveryStatus::RecoveryFailed
        | DeviceRecoveryStatus::RecoveryImageAuthenticationError
        | DeviceRecoveryStatus::ErrorEnteringRecoveryMode
        | DeviceRecoveryStatus::InvalidComponentAddressSpace => true,
        DeviceRecoveryStatus::NotInRecoveryMode
        | DeviceRecoveryStatus::AwaitingRecoveryImage
        | DeviceRecoveryStatus::BootingRecoveryImage
        | DeviceRecoveryStatus::RecoverySuccessful => false,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use openprot_ocp_recovery_api::regs::{
        FifoRegionType, FifoReset, ProtCap, RecoveryReason, RecoveryReasonCode, FIFO_ENTRY_BYTES,
        PROT_CAP_MAGIC,
    };
    use openprot_ocp_recovery_api::ResponseError;
    use zerocopy::IntoBytes;

    use super::*;
    use crate::script::{
        device_status, fifo_size, indirect_fifo_ctrl_bytes, indirect_fifo_status_with,
        max_transfer_size, prot_cap_with_response_time, prot_cap_with_test_defaults, recovery_mode,
        recovery_pending, BusFault, ExpectedRegisterAccess, FifoFill, ScriptedDevice, VecImage,
        FIFO_SIZE_ENTRY_COUNT, TEST_MAX_RESPONSE_TIME,
    };

    /// The component memory space the tests push into.
    const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

    /// The max transfer size the scripted Device reports, so the push of
    /// [`IMAGE`] writes 1 chunk.
    const MAX_TRANSFER_ENTRY_COUNT: u32 = 1;

    /// An image of 1 entry.
    const IMAGE: [u8; FIFO_ENTRY_BYTES as usize] = [1, 2, 3, 4];

    const IMAGE_ENTRY_COUNT: u32 = (IMAGE.len() as u64 / FIFO_ENTRY_BYTES) as u32;

    /// An image of 2 entries with other bytes than [`IMAGE`], so the size in
    /// the `INDIRECT_FIFO_CTRL` write and the chunk writes show which image
    /// the sequence pushed.
    const FURTHER_IMAGE: [u8; 2 * FIFO_ENTRY_BYTES as usize] = [5, 6, 7, 8, 9, 10, 11, 12];

    /// An image of 3 bytes, which [`FifoImagePush::new`] refuses because 3
    /// bytes fill no whole FIFO entry.
    const PARTIAL_ENTRY_IMAGE: [u8; 3] = [1, 2, 3];

    /// A chunk passes through the scratch buffer between the image read and
    /// the FIFO write. The max transfer size limits each chunk, so a buffer of
    /// the max transfer size holds every chunk of [`IMAGE`] and
    /// [`FURTHER_IMAGE`].
    const SCRATCH_BYTES: usize = (MAX_TRANSFER_ENTRY_COUNT as u64 * FIFO_ENTRY_BYTES) as usize;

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
            == Capabilities::FIFO_CMS_SUPPORT
                .union(Capabilities::PUSH_C_IMAGE_SUPPORT)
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

    /// The result of a step that reads `reported` from a Device that failed.
    fn device_failed(reported: ReportedState) -> Result<SequenceProgress, SequenceError<BusFault>> {
        done(SequenceOutcome::DeviceFailed { reported })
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
    /// [`RecoveryImageIndex::MAX`].
    fn index(value: u8) -> RecoveryImageIndex {
        RecoveryImageIndex::new(value).unwrap()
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
        device_status(reported, ProtocolError::NoProtocolError)
    }

    /// A `RECOVERY_STATUS` read of `state` for the image at `index`.
    fn recovery_status(state: DeviceRecoveryStatus, index: u8) -> ExpectedRegisterAccess {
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
    /// of `RecoveryMode`, before the read in `ReadProtCapForPush`. The
    /// first read reports only the status bit, so the script fails if the
    /// first read checks a push bit.
    fn until_second_prot_cap_read() -> Vec<ScriptedStep> {
        vec![
            (
                Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
                CONTINUE,
            ),
            (Some(recovery_mode()), CONTINUE),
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
            (Some(recovery_mode()), CONTINUE),
            (
                Some(recovery_status(
                    DeviceRecoveryStatus::AwaitingRecoveryImage,
                    0,
                )),
                CONTINUE,
            ),
        ]);
        steps
    }

    /// The steps of the push of [`IMAGE`].
    fn push() -> Vec<ScriptedStep> {
        push_of(&IMAGE)
    }

    /// The steps of the push of `image`: the `INDIRECT_FIFO_CTRL` write, the
    /// `DEVICE_STATUS` read, the readback, an `INDIRECT_FIFO_STATUS` read of
    /// a FIFO that is not empty, and then for each chunk of
    /// [`MAX_TRANSFER_ENTRY_COUNT`] entries 1 read of an empty FIFO, the chunk
    /// write and the `DEVICE_STATUS` read that confirms the chunk. `image`
    /// holds a multiple of [`MAX_TRANSFER_ENTRY_COUNT`] entries, so each chunk
    /// fills the max transfer size.
    fn push_of(image: &[u8]) -> Vec<ScriptedStep> {
        let image_entry_count = FifoEntryCount::from_bytes_rounded_up(image.len() as u64)
            .unwrap()
            .get();
        let mut steps = vec![
            (
                Some(ExpectedRegisterAccess::Write(
                    RecoveryCommand::IndirectFifoCtrl,
                    indirect_fifo_ctrl_bytes(CMS, FifoReset::Reset, image_entry_count),
                )),
                CONTINUE,
            ),
            (Some(recovery_mode()), CONTINUE),
            (
                Some(ExpectedRegisterAccess::Read(
                    RecoveryCommand::IndirectFifoCtrl,
                    indirect_fifo_ctrl_bytes(CMS, FifoReset::Idle, image_entry_count),
                )),
                CONTINUE,
            ),
            (
                Some(indirect_fifo_status_with(
                    FifoFill::NotEmpty,
                    FifoRegionType::Code,
                    fifo_size(FIFO_SIZE_ENTRY_COUNT),
                    max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                )),
                waiting(SequenceWait::PushImage(FifoPushWait::FifoNotEmpty)),
            ),
        ];
        for chunk in image.chunks((u64::from(MAX_TRANSFER_ENTRY_COUNT) * FIFO_ENTRY_BYTES) as usize)
        {
            steps.extend([
                (
                    Some(indirect_fifo_status_with(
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
                        chunk.to_vec(),
                    )),
                    Ok(SequenceProgress::ChunkWritten(FifoEntryCount::new(
                        MAX_TRANSFER_ENTRY_COUNT,
                    ))),
                ),
                (Some(recovery_mode()), CONTINUE),
            ]);
        }
        steps
    }

    /// The steps of a sequence that pushes [`IMAGE`] with
    /// [`FifoChunkCap::FifoSize`], ending with the `INDIRECT_FIFO_STATUS` reads
    /// that report a max transfer size below the FIFO size. The step of each
    /// of those reads returns [`SequenceError::Push`] with
    /// [`FifoPushError::MaxTransferSizeBelowFifoSize`].
    fn max_transfer_size_below_fifo_size_steps() -> Vec<ScriptedStep> {
        // The steps need a max transfer size below the FIFO size, so the push
        // returns `MaxTransferSizeBelowFifoSize`.
        const _: () = assert!(MAX_TRANSFER_ENTRY_COUNT < FIFO_SIZE_ENTRY_COUNT);
        // With `FifoChunkCap::UsableCapacity`, the step that reads this empty
        // FIFO returns `SequenceProgress::Continue`, as in `push`. The error
        // below comes only from `FifoChunkCap::FifoSize`.
        let indirect_fifo_status_step = || {
            (
                Some(indirect_fifo_status_with(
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
        steps.extend([indirect_fifo_status_step(), indirect_fifo_status_step()]);
        steps
    }

    /// The steps from the `PROT_CAP` read to the `DEVICE_STATUS` read that
    /// confirms the `RECOVERY_CTRL` write with the activation.
    fn until_activation() -> Vec<ScriptedStep> {
        let mut steps = until_activation_write();
        steps.extend([
            (Some(recovery_ctrl_write(ACTIVATE_BYTE)), CONTINUE),
            (Some(recovery_pending()), CONTINUE),
        ]);
        steps
    }

    /// The steps from the `PROT_CAP` read to the `DEVICE_STATUS` read of
    /// `RecoveryPending`, before the `RECOVERY_CTRL` write with the
    /// activation.
    fn until_activation_write() -> Vec<ScriptedStep> {
        let mut steps = until_request();
        steps.extend(push());
        steps.push((Some(recovery_pending()), CONTINUE));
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
                RecoveryImageActivation::DoNotActivateRecoveryImage,
                until_first_write(),
                recovery_ctrl_write(DO_NOT_ACTIVATE_BYTE),
            ),
            (
                RecoveryImageActivation::ActivateRecoveryImage,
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
    /// as [`run_sequence`] describes.
    fn run_with(
        cap: FifoChunkCap,
        steps: impl IntoIterator<Item = ScriptedStep>,
    ) -> RecoverySequence<'static> {
        static IMAGE_SOURCE: std::sync::LazyLock<VecImage> =
            std::sync::LazyLock::new(|| VecImage(IMAGE.to_vec()));
        let sequence =
            RecoverySequence::new(&*IMAGE_SOURCE, CMS, ImageSizeAlignment::ENTRY, cap).unwrap();
        run_sequence(sequence, steps)
    }

    /// Runs each step of `steps` on `sequence`, checks the result of each
    /// step and [`RecoverySequence::has_ended`] after the step, fails the
    /// test on an access `steps` does not list, and returns the sequence.
    ///
    /// After a step that returns an error, `run_sequence` expects `has_ended`
    /// to return `true` if the next listed step returns `SequenceEnded`, and
    /// `false` otherwise. The check skips an error in the last listed step,
    /// because no later step says whether the error ended the sequence.
    fn run_sequence<'a>(
        mut sequence: RecoverySequence<'a>,
        steps: impl IntoIterator<Item = ScriptedStep>,
    ) -> RecoverySequence<'a> {
        let (accesses, results): (Vec<_>, Vec<_>) = steps.into_iter().unzip();
        let mut device = ScriptedDevice::new(accesses.into_iter().flatten());
        let mut scratch = [0u8; SCRATCH_BYTES];
        for (step, expected) in results.iter().enumerate() {
            assert_eq!(
                sequence.step(&mut device, &mut scratch),
                *expected,
                "step {step}"
            );
            let ended = match expected {
                Ok(SequenceProgress::Done(_)) | Err(SequenceError::SequenceEnded) => Some(true),
                Ok(_) => Some(false),
                Err(_) => results.get(step + 1).map(|next| *next == ended()),
            };
            if let Some(ended) = ended {
                assert_eq!(sequence.has_ended(), ended, "has_ended after step {step}");
            }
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
                done(SequenceOutcome::RecoverySuccessful),
            ),
            (None, done(SequenceOutcome::RecoverySuccessful)),
        ]);
        let sequence = run(steps);
        assert_eq!(sequence.activation_count().get(), 1);
    }

    #[test]
    fn a_healthy_device_without_the_push_capabilities_ends_the_sequence_with_device_healthy() {
        for (state, outcome) in [
            (ReportedState::DeviceHealthy, SequenceOutcome::DeviceHealthy),
            (
                ReportedState::RunningRecoveryImage,
                SequenceOutcome::RunningRecoveryImage,
            ),
        ] {
            let sequence = run([
                (
                    Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
                    CONTINUE,
                ),
                (Some(device_status_no_error(state)), done(outcome)),
                (None, done(outcome)),
            ]);
            assert_eq!(sequence.activation_count().get(), 0, "{state:?}");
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
        // With or without bits 7 and 12, the first check reports only the
        // status bit, because the second check covers bits 7 and 12.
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
            recovery_mode(),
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
            .union(Capabilities::RECOVERY_MEMORY_ACCESS)
            .union(Capabilities::PUSH_C_IMAGE_SUPPORT)
            .union(Capabilities::HARDWARE_STATUS)
            .union(Capabilities::FLASHLESS_BOOT)
            .union(Capabilities::FIFO_CMS_SUPPORT);
        run([
            (Some(prot_cap_read(caliptra)), CONTINUE),
            (Some(recovery_mode()), CONTINUE),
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
                Some(recovery_status(DeviceRecoveryStatus::RecoveryFailed, 0)),
                waiting(SequenceWait::WaitForRecoveryStatus {
                    device_recovery_status: DeviceRecoveryStatus::RecoveryFailed,
                    recovery_image_index: index(0),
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
                Some(recovery_status(
                    DeviceRecoveryStatus::RecoveryImageAuthenticationError,
                    0,
                )),
                done(SequenceOutcome::Failed {
                    device_recovery_status: DeviceRecoveryStatus::RecoveryImageAuthenticationError,
                    recovery_image_index: index(0),
                }),
            ),
            (
                None,
                done(SequenceOutcome::Failed {
                    device_recovery_status: DeviceRecoveryStatus::RecoveryImageAuthenticationError,
                    recovery_image_index: index(0),
                }),
            ),
        ]);
        run(steps);
    }

    #[test]
    fn a_failure_state_after_a_return_to_recovery_mode_ends_the_sequence_with_failed() {
        let failed = SequenceOutcome::Failed {
            device_recovery_status: DeviceRecoveryStatus::RecoveryFailed,
            recovery_image_index: index(0),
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
            (Some(recovery_mode()), CONTINUE),
            (
                Some(recovery_status(DeviceRecoveryStatus::RecoveryFailed, 0)),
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
                    Some(recovery_status(
                        DeviceRecoveryStatus::BootingRecoveryImage,
                        0,
                    )),
                    CONTINUE,
                ),
                (Some(recovery_mode()), CONTINUE),
                (
                    Some(recovery_status(
                        DeviceRecoveryStatus::AwaitingRecoveryImage,
                        requested,
                    )),
                    Err(SequenceError::ImageNotHeld(index(requested))),
                ),
                (None, ended()),
            ]);
            let sequence = run(steps);
            assert_eq!(sequence.activation_count().get(), 1);
        }
    }

    #[test]
    fn recovery_successful_after_a_return_to_recovery_mode_keeps_the_sequence_waiting() {
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(
                    DeviceRecoveryStatus::BootingRecoveryImage,
                    0,
                )),
                CONTINUE,
            ),
            (Some(recovery_mode()), CONTINUE),
            (
                Some(recovery_status(DeviceRecoveryStatus::RecoverySuccessful, 0)),
                waiting(SequenceWait::WaitForRecoveryStatus {
                    device_recovery_status: DeviceRecoveryStatus::RecoverySuccessful,
                    recovery_image_index: index(0),
                }),
            ),
        ]);
        run(steps);
    }

    #[test]
    fn recovery_successful_before_the_first_activation_keeps_the_sequence_waiting() {
        // `request` is the last step of `until_request`, the `RECOVERY_STATUS`
        // read that requests the image. The test puts `request` back after
        // the `RecoverySuccessful` read, so the sequence waits on
        // `RecoverySuccessful` before the image request.
        let mut steps = until_request();
        let request = steps.pop().unwrap();
        steps.extend([
            (
                Some(recovery_status(DeviceRecoveryStatus::RecoverySuccessful, 0)),
                waiting(SequenceWait::WaitForRecoveryStatus {
                    device_recovery_status: DeviceRecoveryStatus::RecoverySuccessful,
                    recovery_image_index: index(0),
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
        run_with(
            FifoChunkCap::FifoSize,
            max_transfer_size_below_fifo_size_steps(),
        );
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
    fn device_healthy_or_running_recovery_image_after_the_activation_ends_with_that_state() {
        for (state, outcome) in [
            (ReportedState::DeviceHealthy, SequenceOutcome::DeviceHealthy),
            (
                ReportedState::RunningRecoveryImage,
                SequenceOutcome::RunningRecoveryImage,
            ),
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
                (Some(device_status_no_error(state)), done(outcome)),
            ]);
            let sequence = run(steps);
            assert_eq!(sequence.activation_count().get(), 1, "{state:?}");
        }
    }

    /// An [`ImageSource`] for the tests: the image for each listed index.
    /// The first `not_ready` lookups return [`ImageLookup::NotReady`].
    struct TestSource {
        images: Vec<(RecoveryImageIndex, VecImage)>,
        not_ready: Cell<u32>,
    }

    impl TestSource {
        fn new<'i>(images: impl IntoIterator<Item = (u8, &'i [u8])>) -> Self {
            Self {
                images: images
                    .into_iter()
                    .map(|(value, image)| (index(value), VecImage(image.to_vec())))
                    .collect(),
                not_ready: Cell::new(0),
            }
        }
    }

    impl ImageSource for TestSource {
        fn image(&self, requested: RecoveryImageIndex) -> ImageLookup<'_> {
            if let Some(left) = self.not_ready.get().checked_sub(1) {
                self.not_ready.set(left);
                return ImageLookup::NotReady;
            }
            self.images
                .iter()
                .find(|(held, _)| *held == requested)
                .map_or(ImageLookup::NotHeld, |(_, image)| ImageLookup::Ready(image))
        }
    }

    /// A sequence that takes the images from `source`.
    fn from_source(source: &TestSource) -> RecoverySequence<'_> {
        RecoverySequence::with_source(
            source,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::UsableCapacity,
        )
    }

    /// The steps after an activation up to the `RECOVERY_STATUS` read that
    /// requests the image at `requested`, which returns `result`.
    fn next_request(
        requested: u8,
        result: Result<SequenceProgress, SequenceError<BusFault>>,
    ) -> Vec<ScriptedStep> {
        vec![
            (
                Some(recovery_status(
                    DeviceRecoveryStatus::BootingRecoveryImage,
                    0,
                )),
                CONTINUE,
            ),
            (Some(recovery_mode()), CONTINUE),
            (
                Some(recovery_status(
                    DeviceRecoveryStatus::AwaitingRecoveryImage,
                    requested,
                )),
                result,
            ),
        ]
    }

    /// The steps of the push of `image`, the `RECOVERY_CTRL` write with the
    /// activation and the `DEVICE_STATUS` read that confirms the write.
    fn push_and_activate(image: &[u8]) -> Vec<ScriptedStep> {
        let mut steps = push_of(image);
        steps.extend([
            (Some(recovery_pending()), CONTINUE),
            (Some(recovery_ctrl_write(ACTIVATE_BYTE)), CONTINUE),
            (Some(recovery_pending()), CONTINUE),
        ]);
        steps
    }

    #[test]
    fn with_source_pushes_the_image_of_each_index_the_device_requests() {
        let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
        let mut steps = until_activation();
        steps.extend(next_request(1, CONTINUE));
        steps.extend(push_and_activate(&FURTHER_IMAGE));
        steps.extend([
            (
                Some(recovery_status(DeviceRecoveryStatus::RecoverySuccessful, 1)),
                done(SequenceOutcome::RecoverySuccessful),
            ),
            (None, done(SequenceOutcome::RecoverySuccessful)),
        ]);
        let sequence = run_sequence(from_source(&source), steps);
        assert_eq!(sequence.activation_count().get(), 2);
    }

    #[test]
    fn with_source_pushes_the_image_of_the_index_of_the_first_request() {
        // `new` pushes the image it holds whatever the index, and
        // `with_source` pushes the image for index 1.
        let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
        let mut steps = until_request();
        steps.pop();
        steps.push((
            Some(recovery_status(
                DeviceRecoveryStatus::AwaitingRecoveryImage,
                1,
            )),
            CONTINUE,
        ));
        steps.extend(push_of(&FURTHER_IMAGE));
        run_sequence(from_source(&source), steps);
    }

    #[test]
    fn a_request_for_the_same_index_again_gets_the_same_image_again() {
        let source = TestSource::new([(0, IMAGE.as_slice())]);
        let mut steps = until_activation();
        steps.extend(next_request(0, CONTINUE));
        steps.extend(push_and_activate(&IMAGE));
        let sequence = run_sequence(from_source(&source), steps);
        assert_eq!(sequence.activation_count().get(), 2);
    }

    #[test]
    fn an_index_the_source_does_not_hold_ends_the_sequence_before_the_announcement() {
        let source = TestSource::new([(0, IMAGE.as_slice())]);
        let mut steps = until_activation();
        steps.extend(next_request(1, Err(SequenceError::ImageNotHeld(index(1)))));
        steps.push((None, ended()));
        let sequence = run_sequence(from_source(&source), steps);
        assert_eq!(sequence.activation_count().get(), 1);
    }

    #[test]
    fn a_source_that_is_not_ready_keeps_the_sequence_waiting_until_the_image_is_ready() {
        let source = TestSource::new([(0, IMAGE.as_slice())]);
        source.not_ready.set(1);
        let mut steps = until_request();
        let (request, _) = steps.pop().unwrap();
        steps.extend([
            (
                Some(recovery_status(
                    DeviceRecoveryStatus::AwaitingRecoveryImage,
                    0,
                )),
                waiting(SequenceWait::ImageNotReady(index(0))),
            ),
            (request, CONTINUE),
        ]);
        steps.extend(push());
        run_sequence(from_source(&source), steps);
    }

    #[test]
    fn an_image_size_the_push_refuses_ends_the_sequence_at_the_request() {
        let refused = VecImage(PARTIAL_ENTRY_IMAGE.to_vec());
        let size_error = FifoImagePush::new(
            &refused,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::UsableCapacity,
        )
        .err()
        .unwrap();
        let source = TestSource::new([(0, IMAGE.as_slice()), (1, PARTIAL_ENTRY_IMAGE.as_slice())]);
        let mut steps = until_activation();
        steps.extend(next_request(1, Err(SequenceError::ImageSize(size_error))));
        steps.push((None, ended()));
        run_sequence(from_source(&source), steps);
    }

    #[test]
    fn with_source_passes_the_alignment_to_the_push() {
        // 1 entry more than `IMAGE` holds, so the alignment does not divide
        // the image size.
        const ALIGNMENT_ENTRY_COUNT: u32 = IMAGE_ENTRY_COUNT + 1;
        let alignment =
            ImageSizeAlignment::new(FifoEntryCount::new(ALIGNMENT_ENTRY_COUNT)).unwrap();
        let refused = VecImage(IMAGE.to_vec());
        let size_error = FifoImagePush::new(&refused, CMS, alignment, FifoChunkCap::UsableCapacity)
            .err()
            .unwrap();
        let source = TestSource::new([(0, IMAGE.as_slice())]);
        let mut steps = until_request();
        let (request, _) = steps.pop().unwrap();
        steps.extend([
            (request, Err(SequenceError::ImageSize(size_error))),
            (None, ended()),
        ]);
        let sequence =
            RecoverySequence::with_source(&source, CMS, alignment, FifoChunkCap::UsableCapacity);
        run_sequence(sequence, steps);
    }

    #[test]
    fn with_source_passes_the_chunk_cap_to_the_push() {
        let source = TestSource::new([(0, IMAGE.as_slice())]);
        let sequence = RecoverySequence::with_source(
            &source,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::FifoSize,
        );
        run_sequence(sequence, max_transfer_size_below_fifo_size_steps());
    }

    #[test]
    fn a_request_after_max_images_activations_ends_the_sequence() {
        let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
        let mut steps = until_activation();
        steps.extend(next_request(1, Err(SequenceError::ImageLimit(index(1)))));
        steps.push((None, ended()));
        let sequence = run_sequence(
            from_source(&source).with_image_limit(MaxImages::new(1)),
            steps,
        );
        assert_eq!(sequence.activation_count().get(), 1);
    }

    #[test]
    fn a_request_after_the_default_max_images_activations_ends_the_sequence() {
        // The Device requests index 0 after each activation, so only the
        // default limit ends the sequence.
        let source = TestSource::new([(0, IMAGE.as_slice())]);
        let mut steps = until_activation();
        for _ in 1..MaxImages::DEFAULT.get() {
            steps.extend(next_request(0, CONTINUE));
            steps.extend(push_and_activate(&IMAGE));
        }
        steps.extend(next_request(0, Err(SequenceError::ImageLimit(index(0)))));
        steps.push((None, ended()));
        let sequence = run_sequence(from_source(&source), steps);
        assert_eq!(sequence.activation_count().get(), MaxImages::DEFAULT.get());
    }

    // Pins the default: 3 images of a Caliptra streaming boot and 1
    // repeated request.
    const _: () = assert!(MaxImages::DEFAULT.get() == 4);

    #[test]
    fn a_limit_of_0_refuses_the_first_request_before_the_lookup() {
        let held = VecImage(IMAGE.to_vec());
        let ready = TestSource::new([(0, IMAGE.as_slice())]);
        let not_ready = TestSource::new([(0, IMAGE.as_slice())]);
        not_ready.not_ready.set(1);
        let sequences = [
            RecoverySequence::new(
                &held,
                CMS,
                ImageSizeAlignment::ENTRY,
                FifoChunkCap::UsableCapacity,
            )
            .unwrap(),
            from_source(&ready),
            from_source(&not_ready),
        ];
        for sequence in sequences {
            let mut steps = until_request();
            let (request, _) = steps.pop().unwrap();
            steps.extend([
                (request, Err(SequenceError::ImageLimit(index(0)))),
                (None, ended()),
            ]);
            run_sequence(sequence.with_image_limit(MaxImages::new(0)), steps);
        }
    }

    #[test]
    fn awaiting_recovery_image_without_recovery_mode_after_the_activation_starts_no_push() {
        let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(
                    DeviceRecoveryStatus::AwaitingRecoveryImage,
                    1,
                )),
                CONTINUE,
            ),
            (
                Some(device_status_no_error(ReportedState::StatusPending)),
                waiting(SequenceWait::Activate(ReportedState::StatusPending)),
            ),
            (
                Some(recovery_status(
                    DeviceRecoveryStatus::AwaitingRecoveryImage,
                    1,
                )),
                CONTINUE,
            ),
            (
                Some(recovery_pending()),
                waiting(SequenceWait::Activate(ReportedState::RecoveryPending(
                    RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
                ))),
            ),
        ]);
        let sequence = run_sequence(from_source(&source), steps);
        assert_eq!(sequence.activation_count().get(), 1);
    }

    #[test]
    fn sequence_error_display_prints_the_variant_fields_and_passes_register_and_push_errors_on() {
        let refused = ResponseError::UndefinedValue(RecoveryCommand::ProtCap);
        let register: SequenceError<BusFault> =
            SequenceError::Register(AgentError::Response(refused));
        assert_eq!(register.to_string(), refused.to_string());
        let mismatch = FifoPushError::<BusFault>::CmsMismatch {
            written: CMS,
            read_back: ComponentMemorySpace::new(3),
        };
        assert_eq!(
            SequenceError::Push(mismatch).to_string(),
            mismatch.to_string()
        );
        let protocol: SequenceError<BusFault> = SequenceError::Protocol {
            activation: RecoveryImageActivation::ActivateRecoveryImage,
            error: ProtocolError::GeneralProtocolError,
        };
        assert_eq!(
            protocol.to_string(),
            "RecoveryCtrl write with activation ActivateRecoveryImage reported GeneralProtocolError"
        );
        let missing: SequenceError<BusFault> =
            SequenceError::MissingCapabilities(Capabilities::FIFO_CMS_SUPPORT);
        assert_eq!(
            missing.to_string(),
            "ProtCap lacks capabilities Capabilities(FIFO_CMS_SUPPORT)"
        );
        let not_held: SequenceError<BusFault> = SequenceError::ImageNotHeld(index(1));
        assert_eq!(not_held.to_string(), "no image held for index 1");
        let refused = VecImage(PARTIAL_ENTRY_IMAGE.to_vec());
        let size: SequenceError<BusFault> = FifoImagePush::new(
            &refused,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::UsableCapacity,
        )
        .err()
        .unwrap()
        .into();
        assert_eq!(size.to_string(), "image of 3 bytes refused");
        let limit: SequenceError<BusFault> = SequenceError::ImageLimit(index(2));
        assert_eq!(
            limit.to_string(),
            "image limit reached at the request for index 2"
        );
        assert_eq!(
            SequenceError::<BusFault>::SequenceEnded.to_string(),
            "the sequence has ended"
        );
    }
}
