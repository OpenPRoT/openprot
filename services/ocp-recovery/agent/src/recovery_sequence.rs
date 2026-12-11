// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoverySequence`] with the progress, outcome and error types that
//! [`RecoverySequence::step`] returns.

use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, FifoEntries, ImageIndex, ImageSelection, MaxResponseTime, ProtocolError,
    RecoveryCtrl, RecoveryImageActivation, RecoveryState, ReportedState,
};
use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};
use util_io::ByteSource;

use crate::register_access::write_register;
use crate::{
    read_device_status, read_prot_cap, read_recovery_status, AgentError, FifoChunkCap,
    FifoImagePush, FifoPushError, FifoPushProgress, FifoPushWait, ImageLookup, ImageSizeAlignment,
    ImageSizeError, ImageSource, RegisterAccess,
};

/// How many activations the device took without a protocol error.
/// [`RecoverySequence::activated_images`] returns the count.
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

    /// The activations in [`MaxImages::DEFAULT`] for a downstream device that
    /// requests an index again.
    ///
    /// After an activation, a failure state in `RECOVERY_STATUS` ends the
    /// sequence, so a second request for an index comes from a downstream
    /// device that returned to `AwaitingImage` before the sequence read the
    /// failure state, or that requested the index again without reporting a
    /// failure.
    const REPEATED_REQUESTS: u32 = 1;

    /// The limit a sequence starts with: the images of a Caliptra streaming
    /// boot plus the activations for repeated requests.
    ///
    /// Without a limit, a downstream device that requests an image after each
    /// activation would keep the sequence pushing images, and each step would
    /// return [`SequenceProgress::Continue`] or [`SequenceProgress::Waiting`]
    /// for as long as the caller calls [`RecoverySequence::step`]. The
    /// sequence takes the request for each image from the `RECOVERY_STATUS`
    /// value the downstream device reports, so a faulty or compromised
    /// downstream device can make those requests. A board whose
    /// downstream device boots from more images sets a higher limit with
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceOutcome {
    /// `DEVICE_STATUS` read `Healthy` or `RunningRecoveryImage` before the
    /// device requested an image, so the Recovery Agent pushed no image.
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
    ChunkWritten(FifoEntries),
    /// The step read a state that the sequence waits to change, or the
    /// [`ImageSource`] returned [`ImageLookup::NotReady`]. The caller
    /// decides how long to wait before the next step.
    Waiting(SequenceWait),
    /// The sequence ended with the [`SequenceOutcome`].
    Done(SequenceOutcome),
}

/// The state that a step of [`RecoverySequence`] read and waits to change.
/// Each variant for a wait on the device names the step of the sequence
/// that waits, as the doc of [`RecoverySequence`] lists the steps, and holds
/// the state the step read, so the caller can stop calling `step` on that
/// state. A variant holds only the register that the step read, so
/// [`SequenceWait::WaitForRecoveryStatus`] shows no change in
/// `DEVICE_STATUS`. The sequence returns [`SequenceWait::ImageNotReady`]
/// while the [`ImageSource`] fetches the requested image.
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
    /// `Activate` read a state in `RECOVERY_STATUS` that continues the
    /// sequence, then `StatusPending`, `DeviceError` or `RecoveryPending` in
    /// `DEVICE_STATUS`.
    Activate(ReportedState),
    /// The device requested the image at the index, and the
    /// [`ImageSource`] returned [`ImageLookup::NotReady`].
    ImageNotReady(ImageIndex),
}

/// Why a step of [`RecoverySequence`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceError<E> {
    /// A register access outside the push failed. The [`AgentError`] says
    /// why.
    Register(AgentError<E>),
    /// A step of the push failed. The [`FifoPushError`] says why.
    /// [`RecoverySequence::step`] returns [`SequenceError::SequenceEnded`] in
    /// place of [`FifoPushError::PushFailed`].
    Push(FifoPushError<E>),
    /// The device reported a protocol error in `DEVICE_STATUS` after a
    /// `RECOVERY_CTRL` write. A protocol error after a write of the push
    /// arrives as [`FifoPushError::Protocol`] in [`SequenceError::Push`].
    Protocol {
        /// The activation byte of the refused `RECOVERY_CTRL` write.
        activation: RecoveryImageActivation,
        /// `DEVICE_STATUS` byte 1 from the response of the device.
        error: ProtocolError,
    },
    /// The device does not set these bits in `PROT_CAP`. The sequence checks
    /// [`RecoverySequence::CAPABILITIES_FOR_STATUS`] in the first `PROT_CAP`
    /// read, and [`RecoverySequence::CAPABILITIES_FOR_PUSH`] in the read after
    /// `DEVICE_STATUS` reports `RecoveryModeReady`. The field holds only the
    /// missing bits of the set that the failed check covers.
    MissingCapabilities(Capabilities),
    /// `RECOVERY_STATUS` requests the image at this index, and the sequence
    /// holds no image to push: the [`ImageSource`] returned
    /// [`ImageLookup::NotHeld`], or a sequence from [`RecoverySequence::new`]
    /// pushed the image already.
    ImageNotHeld(ImageIndex),
    /// The [`ImageSource`] returned an image for the requested index whose
    /// size [`FifoImagePush::new`] refuses.
    ImageSize(ImageSizeError),
    /// The downstream device requests the image at this index in
    /// `RECOVERY_STATUS` after as many activations as the [`MaxImages`] of
    /// the sequence allows.
    ImageLimit(ImageIndex),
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
                "RecoveryCtrl write with activation {activation:?} reported protocol error {error:?}"
            ),
            Self::MissingCapabilities(missing) => {
                write!(f, "ProtCap lacks capabilities {missing:?}")
            }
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
    ReadProtCapForPush,
    WriteRecoveryCtrl(RecoveryImageActivation),
    /// The `DEVICE_STATUS` read after the `RECOVERY_CTRL` write with the
    /// activation byte.
    ConfirmRecoveryCtrl(RecoveryImageActivation),
    WaitForRecoveryStatus,
    PushImage(FifoImagePush<'a>),
    WaitForRecoveryPending,
    ActivateReadRecoveryStatus,
    ActivateReadDeviceStatus,
    Done(SequenceOutcome),
    Ended,
}

/// The Recovery Agent sequence, from the `PROT_CAP` read to the end state
/// the device reports after an activation.
///
/// [`RecoverySequence::new`] holds 1 image. [`RecoverySequence::with_source`]
/// takes from an [`ImageSource`] the image for each image index the device
/// requests, for a device that boots from several images.
///
/// [`RecoverySequence::step`] makes 1 register access per call and returns
/// without waiting, so the caller decides how long to wait after
/// [`SequenceProgress::Waiting`] and when to stop calling `step`.
///
/// 1. `ReadProtCap` reads `PROT_CAP` and ends the sequence with
///    [`SequenceError::MissingCapabilities`] when the device does not set
///    every bit of [`RecoverySequence::CAPABILITIES_FOR_STATUS`].
/// 2. `ReadDeviceStatus` reads `DEVICE_STATUS`, until the device reports
///    `RecoveryModeReady`.
/// 3. `ReadProtCapForPush` reads `PROT_CAP` again and ends the sequence with
///    [`SequenceError::MissingCapabilities`] when the device does not set
///    every bit of [`RecoverySequence::CAPABILITIES_FOR_PUSH`]. The sequence
///    can wait in `ReadDeviceStatus` across a reset of the device, so
///    `ReadProtCapForPush` does not reuse the value of the first `PROT_CAP`
///    read. The sequence then writes `RECOVERY_CTRL` without the activation
///    and reads `DEVICE_STATUS` for a protocol error.
/// 4. `WaitForRecoveryStatus` reads `RECOVERY_STATUS`, until the device
///    reports `AwaitingImage`. Before the first activation a failure state
///    keeps the sequence waiting, because the device can still report the
///    failure of an earlier sequence. When `DEVICE_STATUS` returns the
///    sequence to this wait after an activation, a failure state ends the
///    sequence with [`SequenceOutcome::Failed`], and `Successful` keeps the
///    sequence waiting.
/// 5. `PushImage` pushes the image through [`FifoImagePush`]. A sequence from
///    `new` pushes the image it holds at the first request, whatever index
///    `RECOVERY_STATUS` names. A sequence from `with_source` pushes the
///    image the source returns for the index.
/// 6. `WaitForRecoveryPending` reads `DEVICE_STATUS`, until the device
///    reports `RecoveryPending`. The sequence then writes `RECOVERY_CTRL`
///    with the activation and reads `DEVICE_STATUS` for a protocol error.
/// 7. `Activate` reads `RECOVERY_STATUS` and `DEVICE_STATUS` in turn,
///    until 1 of them reports an end state. `DEVICE_STATUS` reading
///    `RecoveryModeReady` returns the sequence to `WaitForRecoveryStatus`,
///    not to `ReadProtCapForPush`. For a sequence from `with_source`, the
///    next request in `WaitForRecoveryStatus` starts the push of the next
///    image at step 5. For a sequence from `new`, the step returns
///    [`SequenceError::ImageNotHeld`] for the next request. The sequence
///    checks [`RecoverySequence::CAPABILITIES_FOR_PUSH`] only in the
///    `PROT_CAP` read of `ReadProtCapForPush` before the first image, so
///    each further push relies on that read, also after an activation that
///    resets the device.
///
/// In the cases below a step returns `Waiting`, although the device may
/// never report the state the sequence waits for. The [`SequenceWait`] in
/// `Waiting` holds the state the step read, so the caller can stop calling
/// `step` on that state, except where the step does not read the register
/// that changed:
///
/// - Before the first activation, `WaitForRecoveryStatus` keeps waiting on
///   every failure state in `RECOVERY_STATUS`. A failure state that answers
///   the `RECOVERY_CTRL` write of this sequence reads the same as the
///   failure of an earlier sequence, so `InvalidComponentAddressSpace` and
///   `EnterRecoveryError` also keep the sequence waiting.
/// - `WaitForRecoveryStatus` does not read `DEVICE_STATUS`, so the step
///   keeps waiting after `DEVICE_STATUS` changes to `FatalError` or
///   `BootFailure`. [`SequenceWait::WaitForRecoveryStatus`] holds only the
///   state in `RECOVERY_STATUS`, so the caller cannot stop on the change in
///   `DEVICE_STATUS`.
/// - After the push, `WaitForRecoveryPending` keeps waiting when
///   `DEVICE_STATUS` reads `Healthy` or `RunningRecoveryImage`.
///
/// Both `RECOVERY_CTRL` writes carry the CMS of the push in byte 0, because
/// OCP Recovery 1.2 requires the `RECOVERY_CTRL` write to select the CMS.
/// Byte 1 holds [`ImageSelection::FromCms`], so the device takes the image
/// from that CMS. The OCP Recovery code on the caliptra-mcu-sw `main-2.1`
/// branch refuses an activation with image selection 0x0.
///
/// After an error the next step repeats the access that failed, except
/// after the errors below, which end the sequence. Every later step
/// returns [`SequenceError::SequenceEnded`] and makes no access.
///
/// - [`SequenceError::MissingCapabilities`]: the bits can change across a
///   reset of the device, so `ReadProtCapForPush` reads `PROT_CAP` again
///   after the wait in `ReadDeviceStatus`. A repeat of the same read, with
///   no reset between, reports the same missing bits.
/// - [`SequenceError::Protocol`]: the device refused a `RECOVERY_CTRL`
///   write, and a second write would carry the same bytes.
/// - [`SequenceError::Register`] from the `DEVICE_STATUS` read after a
///   `RECOVERY_CTRL` write: the device clears the protocol error when the
///   device sends the response. A second read can then report no error for
///   a write the device refused.
/// - [`SequenceError::Register`] with [`AgentError::Access`] from the
///   `RECOVERY_CTRL` write with the activation: the device may have taken
///   the activation, so a second write could activate the image twice.
/// - [`SequenceError::ImageNotHeld`], [`SequenceError::ImageSize`] and
///   [`SequenceError::ImageLimit`]: the sequence pushes no image for the
///   request.
/// - [`SequenceError::Push`] with an error that ends the push. The doc of
///   [`FifoImagePush`] lists those errors, and the step after the error
///   returns `SequenceEnded`.
pub struct RecoverySequence<'a> {
    cms: ComponentMemorySpace,
    images: Images<'a>,
    limit: MaxImages,
    phase: Phase<'a>,
    activated: ActivationCount,
    max_response_time: Option<MaxResponseTime>,
}

/// Where [`RecoverySequence::select_image`] takes the image for a request
/// from.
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
    /// The `PROT_CAP` bit that the first `PROT_CAP` read requires:
    /// [`Capabilities::DEVICE_STATUS`] (bit 4). `DEVICE_STATUS` reports the
    /// state of the device and the protocol error after each `RECOVERY_CTRL`
    /// write, so the sequence checks bit 4 before the first `DEVICE_STATUS`
    /// read.
    pub const CAPABILITIES_FOR_STATUS: Capabilities = Capabilities::DEVICE_STATUS;

    /// The `PROT_CAP` bits that the read in `ReadProtCapForPush` requires,
    /// before the first `RECOVERY_CTRL` write:
    ///
    /// - [`Capabilities::PUSH_C_IMAGE`] (bit 7): the sequence pushes an
    ///   image. [`FifoRegionType`] names log and vendor regions next to the
    ///   code region, so a device can set bit 12 for a FIFO region that holds
    ///   no code, and bit 12 alone does not report that the device takes a
    ///   pushed image. OCP Recovery 1.2 does not tell the Recovery Agent to
    ///   check bit 7, so the bit 7 requirement is a choice of this sequence.
    /// - [`Capabilities::FIFO_CMS`] (bit 12): the FIFO carries the image, and
    ///   OCP Recovery 1.2 section 8.2.5 lets the Recovery Agent access
    ///   `INDIRECT_FIFO_CTRL`, `INDIRECT_FIFO_STATUS` and
    ///   `INDIRECT_FIFO_DATA` only when the device sets bit 12.
    ///
    /// The sequence pushes no image to a device that reports `Healthy`,
    /// `RunningRecoveryImage`, `BootFailure` or `FatalError` in
    /// `DEVICE_STATUS`, so the sequence does not require bits 7 and 12 from
    /// that device and checks them only after `DEVICE_STATUS` reports
    /// `RecoveryModeReady`. A device without bit 7 or bit 12 may not report
    /// `AwaitingImage`, and `WaitForRecoveryStatus` then waits until the
    /// caller stops calling `step`, so the sequence checks bits 7 and 12
    /// before `WaitForRecoveryStatus`. The second `PROT_CAP` read does not
    /// check bit 4 again, because the device answered the `DEVICE_STATUS`
    /// read that reported `RecoveryModeReady`.
    ///
    /// [`FifoRegionType`]: openprot_ocp_recovery_api::regs::FifoRegionType
    pub const CAPABILITIES_FOR_PUSH: Capabilities =
        Capabilities::FIFO_CMS.union(Capabilities::PUSH_C_IMAGE);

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
            activated: ActivationCount::NONE,
            max_response_time: None,
        })
    }

    /// Prepares the sequence that pushes into `cms` the image `source`
    /// returns for each image index the device requests. The sequence passes
    /// `alignment` and `cap` to [`FifoImagePush::new`] for each image.
    ///
    /// `with_source` returns no `Result`, because the sequence checks the
    /// size of an image at the request for the index, and returns
    /// [`SequenceError::ImageSize`] from that step. The sequence pushes an
    /// image for each request, also for a downstream device that requests the
    /// same index again, up to the [`MaxImages`] limit.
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
            activated: ActivationCount::NONE,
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

    /// The [`ActivationCount`] of this sequence so far.
    pub fn activated_images(&self) -> ActivationCount {
        self.activated
    }

    /// The Maximum Response Time from the last `PROT_CAP` read that parsed.
    /// `None` means the sequence has not yet read a `PROT_CAP` that parsed.
    ///
    /// OCP Recovery 1.2 defines the time as "the maximum amount of time an
    /// operation can take". A state that [`SequenceWait`] names can last
    /// across a reset of the device, so the time sets no deadline for a wait,
    /// and the caller sets the deadline of each wait.
    pub fn max_response_time(&self) -> Option<MaxResponseTime> {
        self.max_response_time
    }

    /// Makes the next register access of the sequence.
    ///
    /// The push uses `scratch` as [`FifoImagePush::step`] describes, and the
    /// other steps do not read or write `scratch`.
    ///
    /// # Errors
    ///
    /// `step` returns:
    ///
    /// - [`SequenceError::Register`]: the transport fails an access outside
    ///   the push, which [`AgentError::Access`] reports, or the Recovery
    ///   Agent refuses a response, which [`AgentError::Response`] reports.
    ///   The docs of [`read_prot_cap`], [`read_device_status`] and
    ///   [`read_recovery_status`] name the refused responses.
    /// - [`SequenceError::Push`]: a step of the push fails, with an error
    ///   that [`FifoImagePush::step`] lists.
    /// - [`SequenceError::Protocol`]: the device reports a protocol error in
    ///   the response to the `DEVICE_STATUS` read after a `RECOVERY_CTRL`
    ///   write.
    /// - [`SequenceError::MissingCapabilities`]: the device does not set
    ///   every bit of [`RecoverySequence::CAPABILITIES_FOR_STATUS`] in the
    ///   first `PROT_CAP` read, or every bit of
    ///   [`RecoverySequence::CAPABILITIES_FOR_PUSH`] in the `PROT_CAP` read
    ///   of `ReadProtCapForPush`, before the push of the first image.
    /// - [`SequenceError::ImageNotHeld`]: the device requests an image that
    ///   the [`ImageSource`] does not hold, or a sequence from
    ///   [`RecoverySequence::new`] gets a second request.
    /// - [`SequenceError::ImageSize`]: the [`ImageSource`] returns an image
    ///   whose size [`FifoImagePush::new`] refuses.
    /// - [`SequenceError::ImageLimit`]: the device requests an image after as
    ///   many activations as the [`MaxImages`] of the sequence allows.
    /// - [`SequenceError::SequenceEnded`]: an earlier step ended the
    ///   sequence.
    ///
    /// The doc of [`RecoverySequence`] lists the errors that end the
    /// sequence.
    pub fn step<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        scratch: &mut [u8],
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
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
                self.after_push_step(result)
            }
            Phase::WaitForRecoveryPending => self.wait_for_recovery_pending(regs),
            Phase::ActivateReadRecoveryStatus => self.activate_read_recovery_status(regs),
            Phase::ActivateReadDeviceStatus => self.activate_read_device_status(regs),
            Phase::Done(outcome) => Ok(SequenceProgress::Done(*outcome)),
            Phase::Ended => Err(SequenceError::SequenceEnded),
        }
    }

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
            return Err(self.end(SequenceError::MissingCapabilities(missing)));
        }
        Ok(self.advance(next))
    }

    fn check_device_state<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        use ReportedState as S;
        match read_device_status(regs)?.reported() {
            S::Healthy | S::RunningRecoveryImage => Ok(self.finish(SequenceOutcome::DeviceHealthy)),
            S::RecoveryModeReady(_) => Ok(self.advance(Phase::ReadProtCapForPush)),
            state @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.finish(SequenceOutcome::DeviceFailed { state }))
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
                RecoveryImageActivation::Activate => self.end(error.into()),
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
            Err(error) => return Err(self.end(error.into())),
        };
        let error = status.protocol_error();
        if error != ProtocolError::NoError {
            return Err(self.end(SequenceError::Protocol { activation, error }));
        }
        match activation {
            RecoveryImageActivation::DoNotActivate => {
                Ok(self.advance(Phase::WaitForRecoveryStatus))
            }
            RecoveryImageActivation::Activate => {
                self.activated = self.activated.next();
                Ok(self.advance(Phase::ActivateReadRecoveryStatus))
            }
        }
    }

    fn wait_for_recovery_status<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        match read_recovery_status(regs)? {
            (RecoveryState::AwaitingImage, index) => self.select_image(index),
            (state, image) if is_failure(state) && self.activated != ActivationCount::NONE => {
                Ok(self.finish(SequenceOutcome::Failed { state, image }))
            }
            (state, image) => Ok(SequenceProgress::Waiting(
                SequenceWait::WaitForRecoveryStatus { state, image },
            )),
        }
    }

    /// Starts the push of the image for `index`, after the check of the
    /// [`MaxImages`] limit. A sequence from `new` takes the image it holds
    /// whatever `index` names. While the [`ImageSource`] returns
    /// [`ImageLookup::NotReady`] the phase stays, so the next step reads
    /// `RECOVERY_STATUS` again.
    fn select_image<E>(&mut self, index: ImageIndex) -> Result<SequenceProgress, SequenceError<E>> {
        if self.activated.get() >= self.limit.get() {
            return Err(self.end(SequenceError::ImageLimit(index)));
        }
        let push = match &mut self.images {
            Images::One(ready) => ready.take().ok_or(SequenceError::ImageNotHeld(index)),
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
            Err(error) => Err(self.end(error)),
        }
    }

    /// The step that returns [`FifoPushProgress::Pushed`] made the last access
    /// of the push, so `Pushed` moves the sequence to
    /// `WaitForRecoveryPending` and returns [`SequenceProgress::Continue`].
    fn after_push_step<E>(
        &mut self,
        result: Result<FifoPushProgress, FifoPushError<E>>,
    ) -> Result<SequenceProgress, SequenceError<E>> {
        match result {
            Ok(FifoPushProgress::Continue) => Ok(SequenceProgress::Continue),
            Ok(FifoPushProgress::ChunkWritten(entries)) => {
                Ok(SequenceProgress::ChunkWritten(entries))
            }
            Ok(FifoPushProgress::Waiting(wait)) => {
                Ok(SequenceProgress::Waiting(SequenceWait::PushImage(wait)))
            }
            Ok(FifoPushProgress::Pushed) => Ok(self.advance(Phase::WaitForRecoveryPending)),
            Err(FifoPushError::PushFailed) => Err(self.end(SequenceError::SequenceEnded)),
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
                Ok(self.finish(SequenceOutcome::DeviceFailed { state }))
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
            (RecoveryState::Successful, _) => Ok(self.finish(SequenceOutcome::Recovered)),
            (state, image) if is_failure(state) => {
                Ok(self.finish(SequenceOutcome::Failed { state, image }))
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
            S::Healthy | S::RunningRecoveryImage => Ok(self.finish(SequenceOutcome::Recovered)),
            state @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.finish(SequenceOutcome::DeviceFailed { state }))
            }
            S::RecoveryModeReady(_) => Ok(self.advance(Phase::WaitForRecoveryStatus)),
            state @ (S::StatusPending | S::DeviceError | S::RecoveryPending(_)) => {
                let wait = SequenceWait::Activate(state);
                Ok(self.wait_before(Phase::ActivateReadRecoveryStatus, wait))
            }
        }
    }

    fn advance(&mut self, next: Phase<'a>) -> SequenceProgress {
        self.phase = next;
        SequenceProgress::Continue
    }

    /// Sets the phase to `next` and returns [`SequenceProgress::Waiting`] with
    /// `wait`, so the step after the wait makes the access of `next`. The
    /// other waits keep the phase and repeat the read that returned the wait.
    fn wait_before(&mut self, next: Phase<'a>, wait: SequenceWait) -> SequenceProgress {
        self.phase = next;
        SequenceProgress::Waiting(wait)
    }

    /// Ends the sequence with `outcome`, which the step and every later step
    /// return.
    fn finish(&mut self, outcome: SequenceOutcome) -> SequenceProgress {
        self.phase = Phase::Done(outcome);
        SequenceProgress::Done(outcome)
    }

    /// Ends the sequence on `error`, which the step returns.
    fn end<E>(&mut self, error: SequenceError<E>) -> SequenceError<E> {
        self.phase = Phase::Ended;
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
    use std::cell::Cell;

    use openprot_ocp_recovery_api::regs::{
        FifoRegionType, FifoSize, MaxTransfer, ProtCap, ReasonCode, RecoveryReason,
        FIFO_ENTRY_BYTES, PROT_CAP_MAGIC,
    };
    use openprot_ocp_recovery_api::ResponseError;
    use zerocopy::IntoBytes;

    use super::*;
    use crate::script::{
        device_status, fifo_status_with, prot_cap, prot_cap_with, BusFault, Expect, ScriptedDevice,
        VecImage, FIFO_SIZE_ENTRIES, TEST_MAX_RESPONSE_TIME,
    };

    /// The component memory space the tests push into.
    const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

    /// The max transfer size the scripted device reports, so the push of
    /// [`IMAGE`] writes 1 chunk.
    const MAX_TRANSFER_ENTRIES: u32 = 1;

    /// An image of 1 entry.
    const IMAGE: [u8; FIFO_ENTRY_BYTES as usize] = [1, 2, 3, 4];

    /// An image of 2 entries with other bytes than [`IMAGE`], so the size in
    /// the `INDIRECT_FIFO_CTRL` write and the chunk writes show which image
    /// the sequence pushed.
    const FURTHER_IMAGE: [u8; 2 * FIFO_ENTRY_BYTES as usize] = [5, 6, 7, 8, 9, 10, 11, 12];

    /// An image of 3 bytes, which [`FifoImagePush::new`] refuses because 3
    /// bytes fill no whole FIFO entry.
    const PARTIAL_ENTRY_IMAGE: [u8; 3] = [1, 2, 3];

    /// Room for a chunk of the max transfer size.
    const SCRATCH_BYTES: usize = 64;

    // The tests script each `PROT_CAP` read from a required set, so the
    // tests still pass when a set changes. The asserts name each required
    // bit, so a bit added to or removed from a set fails the test build.
    const _: () = assert!(
        RecoverySequence::CAPABILITIES_FOR_STATUS.bits() == Capabilities::DEVICE_STATUS.bits()
    );
    const _: () = assert!(
        RecoverySequence::CAPABILITIES_FOR_PUSH.bits()
            == Capabilities::FIFO_CMS
                .union(Capabilities::PUSH_C_IMAGE)
                .bits()
    );

    /// 1 step of a test: the access the step makes, or `None` for a step
    /// without access, and the result the step returns.
    type Step = (
        Option<Expect>,
        Result<SequenceProgress, SequenceError<BusFault>>,
    );

    /// The result of a step that makes the next access.
    const CONTINUE: Result<SequenceProgress, SequenceError<BusFault>> =
        Ok(SequenceProgress::Continue);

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

    /// The result of a step that reads `state` from a device that failed.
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

    /// The image index `value`, which the tests keep at or below
    /// [`ImageIndex::MAX`].
    fn index(value: u8) -> ImageIndex {
        ImageIndex::new(value).unwrap()
    }

    /// A `PROT_CAP` read of `capabilities`.
    fn prot_cap_read(capabilities: Capabilities) -> Expect {
        Expect::Read(
            RecoveryCommand::ProtCap,
            prot_cap(capabilities).as_bytes().to_vec(),
        )
    }

    /// A `PROT_CAP` read of `capabilities` and `max_response_time`.
    fn prot_cap_read_with(
        capabilities: Capabilities,
        max_response_time: MaxResponseTime,
    ) -> Expect {
        Expect::Read(
            RecoveryCommand::ProtCap,
            prot_cap_with(capabilities, max_response_time)
                .as_bytes()
                .to_vec(),
        )
    }

    /// [`device_status`] of `reported` without a protocol error.
    fn status(reported: ReportedState) -> Expect {
        device_status(reported, ProtocolError::NoError)
    }

    /// A `RECOVERY_STATUS` read of `state` for the image at `index`.
    fn recovery_status(state: RecoveryState, index: u8) -> Expect {
        Expect::Read(
            RecoveryCommand::RecoveryStatus,
            vec![(index << 4) | state as u8, 0],
        )
    }

    /// The `RECOVERY_CTRL` write: the CMS in byte 0, image selection 0x1
    /// (from the CMS) in byte 1, and `activation` in byte 2.
    fn recovery_ctrl_write(activation: u8) -> Expect {
        Expect::Write(
            RecoveryCommand::RecoveryCtrl,
            vec![CMS.get(), 0x1, activation],
        )
    }

    /// The steps from the first `PROT_CAP` read to the `DEVICE_STATUS` read
    /// of `RecoveryModeReady`, before the read in `ReadProtCapForPush`. The
    /// first read reports only the status bit, so the script fails if the
    /// first read checks a push bit.
    fn until_second_prot_cap_read() -> Vec<Step> {
        vec![
            (
                Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
                CONTINUE,
            ),
            (
                Some(status(ReportedState::RecoveryModeReady(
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
    fn until_first_write() -> Vec<Step> {
        let mut steps = until_second_prot_cap_read();
        steps.push((
            Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_PUSH)),
            CONTINUE,
        ));
        steps
    }

    /// The steps from the first `PROT_CAP` read to the `RECOVERY_STATUS` read
    /// that requests the image at index 0.
    fn until_request() -> Vec<Step> {
        let mut steps = until_first_write();
        steps.extend([
            (Some(recovery_ctrl_write(0x0)), CONTINUE),
            (
                Some(status(ReportedState::RecoveryModeReady(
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

    /// The steps of the push of [`IMAGE`].
    fn push() -> Vec<Step> {
        push_of(&IMAGE)
    }

    /// The steps of the push of `image`: the `INDIRECT_FIFO_CTRL` write, the
    /// `DEVICE_STATUS` read, the readback, an `INDIRECT_FIFO_STATUS` read of
    /// a FIFO that is not empty, and then for each chunk of
    /// [`MAX_TRANSFER_ENTRIES`] entries 1 read of an empty FIFO, the chunk
    /// write and the `DEVICE_STATUS` read that confirms the chunk. `image`
    /// holds a multiple of [`MAX_TRANSFER_ENTRIES`] entries, so each chunk
    /// fills the max transfer size.
    fn push_of(image: &[u8]) -> Vec<Step> {
        let size = FifoEntries::from_bytes_rounded_up(image.len() as u64)
            .unwrap()
            .get()
            .to_le_bytes();
        let mut steps = vec![
            (
                Some(Expect::Write(
                    RecoveryCommand::IndirectFifoCtrl,
                    [[CMS.get(), 0x1].as_slice(), &size].concat(),
                )),
                CONTINUE,
            ),
            (
                Some(status(ReportedState::RecoveryModeReady(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
            (
                Some(Expect::Read(
                    RecoveryCommand::IndirectFifoCtrl,
                    [[CMS.get(), 0x0].as_slice(), &size].concat(),
                )),
                CONTINUE,
            ),
            (
                Some(fifo_status_with(
                    false,
                    FifoRegionType::Code,
                    FIFO_SIZE_ENTRIES,
                    MAX_TRANSFER_ENTRIES,
                )),
                waiting(SequenceWait::PushImage(FifoPushWait::FifoNotEmpty)),
            ),
        ];
        for chunk in image.chunks((u64::from(MAX_TRANSFER_ENTRIES) * FIFO_ENTRY_BYTES) as usize) {
            steps.extend([
                (
                    Some(fifo_status_with(
                        true,
                        FifoRegionType::Code,
                        FIFO_SIZE_ENTRIES,
                        MAX_TRANSFER_ENTRIES,
                    )),
                    CONTINUE,
                ),
                (
                    Some(Expect::Write(
                        RecoveryCommand::IndirectFifoData,
                        chunk.to_vec(),
                    )),
                    Ok(SequenceProgress::ChunkWritten(FifoEntries::new(
                        MAX_TRANSFER_ENTRIES,
                    ))),
                ),
                (
                    Some(status(ReportedState::RecoveryModeReady(
                        ReasonCode::NO_FAILURE,
                    ))),
                    CONTINUE,
                ),
            ]);
        }
        steps
    }

    /// The steps of a sequence that pushes [`IMAGE`] with
    /// [`FifoChunkCap::FifoSize`], ending with the `INDIRECT_FIFO_STATUS` reads
    /// that report a max transfer size below the FIFO size. The step of each
    /// of those reads returns [`SequenceError::Push`] with
    /// [`FifoPushError::MaxTransferBelowFifoSize`].
    fn max_transfer_below_fifo_size_steps() -> Vec<Step> {
        // The steps need a max transfer size below the FIFO size, so the push
        // returns `MaxTransferBelowFifoSize`.
        const _: () = assert!(MAX_TRANSFER_ENTRIES < FIFO_SIZE_ENTRIES);
        // With `FifoChunkCap::UsableCapacity` the step with the same read of an
        // empty FIFO returns `SequenceProgress::Continue`, as in `push`, so
        // the error below comes from `FifoChunkCap::FifoSize`.
        let fifo_status_step = || {
            (
                Some(fifo_status_with(
                    true,
                    FifoRegionType::Code,
                    FIFO_SIZE_ENTRIES,
                    MAX_TRANSFER_ENTRIES,
                )),
                Err(SequenceError::Push(
                    FifoPushError::MaxTransferBelowFifoSize {
                        max_transfer: MaxTransfer {
                            entries: FifoEntries::new(MAX_TRANSFER_ENTRIES),
                        },
                        fifo_size: FifoSize {
                            entries: FifoEntries::new(FIFO_SIZE_ENTRIES),
                        },
                    },
                )),
            )
        };
        let mut steps = until_request();
        steps.extend(push().into_iter().take_while(|(access, _)| {
            !matches!(
                access,
                Some(Expect::Read(RecoveryCommand::IndirectFifoStatus, _))
            )
        }));
        // The second read shows that the error does not end the sequence:
        // the push stays in the phase that reads `INDIRECT_FIFO_STATUS`.
        steps.extend([fifo_status_step(), fifo_status_step()]);
        steps
    }

    /// The steps from the `PROT_CAP` read to the `DEVICE_STATUS` read that
    /// confirms the `RECOVERY_CTRL` write with the activation.
    fn until_activation() -> Vec<Step> {
        let mut steps = until_activation_write();
        steps.extend([
            (Some(recovery_ctrl_write(0xf)), CONTINUE),
            (
                Some(status(ReportedState::RecoveryPending(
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
    fn until_activation_write() -> Vec<Step> {
        let mut steps = until_request();
        steps.extend(push());
        steps.push((
            Some(status(ReportedState::RecoveryPending(
                ReasonCode::NO_FAILURE,
            ))),
            CONTINUE,
        ));
        steps
    }

    /// The steps before each `RECOVERY_CTRL` write, with the activation byte
    /// of the write and the write.
    fn before_each_recovery_ctrl_write() -> [(RecoveryImageActivation, Vec<Step>, Expect); 2] {
        [
            (
                RecoveryImageActivation::DoNotActivate,
                until_first_write(),
                recovery_ctrl_write(0x0),
            ),
            (
                RecoveryImageActivation::Activate,
                until_activation_write(),
                recovery_ctrl_write(0xf),
            ),
        ]
    }

    /// [`run_with`] with [`FifoChunkCap::UsableCapacity`].
    fn run(steps: impl IntoIterator<Item = Step>) -> RecoverySequence<'static> {
        run_with(FifoChunkCap::UsableCapacity, steps)
    }

    /// Runs each step of `steps` on a new sequence for [`IMAGE`] with `cap`,
    /// as [`run_sequence`] describes.
    fn run_with(
        cap: FifoChunkCap,
        steps: impl IntoIterator<Item = Step>,
    ) -> RecoverySequence<'static> {
        static IMAGE_SOURCE: std::sync::LazyLock<VecImage> =
            std::sync::LazyLock::new(|| VecImage(IMAGE.to_vec()));
        let sequence =
            RecoverySequence::new(&*IMAGE_SOURCE, CMS, ImageSizeAlignment::ENTRY, cap).unwrap();
        run_sequence(sequence, steps)
    }

    /// Runs each step of `steps` on `sequence`, checks the result of each
    /// step, fails the test on an access `steps` does not list, and returns
    /// the sequence.
    fn run_sequence<'a>(
        mut sequence: RecoverySequence<'a>,
        steps: impl IntoIterator<Item = Step>,
    ) -> RecoverySequence<'a> {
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

    #[test]
    fn the_sequence_pushes_and_activates_the_image() {
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::BootingImage, 0)),
                CONTINUE,
            ),
            (
                Some(status(ReportedState::StatusPending)),
                waiting(SequenceWait::Activate(ReportedState::StatusPending)),
            ),
            (
                Some(recovery_status(RecoveryState::Successful, 0)),
                done(SequenceOutcome::Recovered),
            ),
            (None, done(SequenceOutcome::Recovered)),
        ]);
        let sequence = run(steps);
        assert_eq!(sequence.activated_images().get(), 1);
    }

    #[test]
    fn a_healthy_device_without_the_push_capabilities_ends_the_sequence_without_a_write() {
        for state in [ReportedState::Healthy, ReportedState::RunningRecoveryImage] {
            let sequence = run([
                (
                    Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
                    CONTINUE,
                ),
                (Some(status(state)), done(SequenceOutcome::DeviceHealthy)),
                (None, done(SequenceOutcome::DeviceHealthy)),
            ]);
            assert_eq!(sequence.activated_images().get(), 0);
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
                (Some(status(state)), device_failed(state)),
                (None, device_failed(state)),
            ]);
        }
    }

    #[test]
    fn a_first_prot_cap_without_the_status_bit_ends_the_sequence_before_a_device_status_read() {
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
    fn a_second_prot_cap_without_a_push_bit_ends_the_sequence_before_a_recovery_ctrl_write() {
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
            prot_cap_read_with(RecoverySequence::CAPABILITIES_FOR_STATUS, FIRST),
            status(ReportedState::RecoveryModeReady(ReasonCode::NO_FAILURE)),
            prot_cap_read_with(RecoverySequence::CAPABILITIES_FOR_PUSH, SECOND),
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
            Some(prot_cap_read_with(Capabilities::empty(), TIME)),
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
                Some(status(ReportedState::RecoveryModeReady(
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
    fn prot_cap_that_does_not_parse() -> Step {
        let zeros = [0; ProtCap::SIZE];
        (
            Some(Expect::Read(RecoveryCommand::ProtCap, zeros.to_vec())),
            Err(SequenceError::Register(AgentError::Response(
                ResponseError::ProtCapMagicMismatch([0; PROT_CAP_MAGIC.len()]),
            ))),
        )
    }

    #[test]
    fn a_first_prot_cap_that_does_not_parse_repeats_the_read() {
        run([
            prot_cap_that_does_not_parse(),
            (
                Some(prot_cap_read(RecoverySequence::CAPABILITIES_FOR_STATUS)),
                CONTINUE,
            ),
        ]);
    }

    #[test]
    fn a_second_prot_cap_that_does_not_parse_repeats_the_read_before_a_recovery_ctrl_write() {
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
                Some(Expect::BusFault(RecoveryCommand::RecoveryStatus)),
                Err(access_failed(RecoveryCommand::RecoveryStatus)),
            ),
            request,
        ]);
        run(steps);
    }

    #[test]
    fn a_failure_state_after_the_activation_ends_the_sequence() {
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
    fn a_failure_state_after_a_return_to_recovery_mode_ends_the_sequence() {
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
                Some(status(ReportedState::RecoveryModeReady(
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
    fn a_request_after_the_activation_ends_the_sequence() {
        // Index 0 is the index of the pushed image, index 1 a further image.
        for requested in [0, 1] {
            let mut steps = until_activation();
            steps.extend([
                (
                    Some(recovery_status(RecoveryState::BootingImage, 0)),
                    CONTINUE,
                ),
                (
                    Some(status(ReportedState::RecoveryModeReady(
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
            assert_eq!(sequence.activated_images().get(), 1);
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
                Some(status(ReportedState::RecoveryModeReady(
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
    fn a_protocol_error_after_each_recovery_ctrl_write_ends_the_sequence() {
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
            assert_eq!(sequence.activated_images().get(), 0, "{activation:?}");
        }
    }

    #[test]
    fn a_failed_status_read_after_each_recovery_ctrl_write_ends_the_sequence() {
        for (activation, mut steps, write) in before_each_recovery_ctrl_write() {
            steps.extend([
                (Some(write), CONTINUE),
                (
                    Some(Expect::BusFault(RecoveryCommand::DeviceStatus)),
                    Err(access_failed(RecoveryCommand::DeviceStatus)),
                ),
                (None, ended()),
            ]);
            let sequence = run(steps);
            assert_eq!(sequence.activated_images().get(), 0, "{activation:?}");
        }
    }

    #[test]
    fn a_failed_first_recovery_ctrl_write_repeats_the_write() {
        let mut steps = until_first_write();
        steps.push((
            Some(Expect::BusFault(RecoveryCommand::RecoveryCtrl)),
            Err(access_failed(RecoveryCommand::RecoveryCtrl)),
        ));
        steps.extend(until_request().split_off(until_first_write().len()));
        run(steps);
    }

    #[test]
    fn a_failed_activation_write_ends_the_sequence() {
        let mut steps = until_activation_write();
        steps.extend([
            (
                Some(Expect::BusFault(RecoveryCommand::RecoveryCtrl)),
                Err(access_failed(RecoveryCommand::RecoveryCtrl)),
            ),
            (None, ended()),
        ]);
        let sequence = run(steps);
        assert_eq!(sequence.activated_images().get(), 0);
    }

    #[test]
    fn new_refuses_an_image_size_that_is_not_a_multiple_of_the_alignment() {
        // 1 entry more than `IMAGE` holds, so the alignment does not divide
        // the image size.
        const ALIGNMENT_ENTRIES: u32 = (IMAGE.len() as u64 / FIFO_ENTRY_BYTES) as u32 + 1;
        let alignment = ImageSizeAlignment::new(FifoEntries::new(ALIGNMENT_ENTRIES)).unwrap();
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
        run_with(FifoChunkCap::FifoSize, max_transfer_below_fifo_size_steps());
    }

    #[test]
    fn a_push_error_that_ends_the_push_ends_the_sequence() {
        // The push up to the chunk write, which fails.
        let mut push_steps = push();
        push_steps.truncate(push_steps.len() - 2);
        let mut steps = until_request();
        steps.extend(push_steps);
        steps.extend([
            (
                Some(Expect::BusFault(RecoveryCommand::IndirectFifoData)),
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
        // The test
        // `a_failed_device_with_only_the_status_capability_ends_the_sequence_with_device_failed`
        // covers the failure in `ReadDeviceStatus`, before the push.
        //
        // A reason code other than `ReasonCode::NO_FAILURE`, so the outcome
        // shows that the sequence keeps the code from the response.
        let boot_failure =
            ReportedState::BootFailure(ReasonCode::spec(RecoveryReason::GenericHardwareError));
        let mut steps = until_request();
        steps.extend(push());
        steps.push((
            Some(status(ReportedState::FatalError)),
            device_failed(ReportedState::FatalError),
        ));
        run(steps);

        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::BootingImage, 0)),
                CONTINUE,
            ),
            (Some(status(boot_failure)), device_failed(boot_failure)),
        ]);
        run(steps);
    }

    #[test]
    fn a_healthy_device_after_the_activation_ends_the_sequence_recovered() {
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::BootingImage, 0)),
                CONTINUE,
            ),
            (
                Some(status(ReportedState::Healthy)),
                done(SequenceOutcome::Recovered),
            ),
        ]);
        run(steps);
    }

    /// An [`ImageSource`] for the tests: the image for each listed index.
    /// The first `not_ready` lookups return [`ImageLookup::NotReady`].
    struct TestSource {
        images: Vec<(ImageIndex, VecImage)>,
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
        fn image(&self, requested: ImageIndex) -> ImageLookup<'_> {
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
    ) -> Vec<Step> {
        vec![
            (
                Some(recovery_status(RecoveryState::BootingImage, 0)),
                CONTINUE,
            ),
            (
                Some(status(ReportedState::RecoveryModeReady(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
            (
                Some(recovery_status(RecoveryState::AwaitingImage, requested)),
                result,
            ),
        ]
    }

    /// The steps of the push of `image`, the `RECOVERY_CTRL` write with the
    /// activation and the `DEVICE_STATUS` read that confirms the write.
    fn push_and_activate(image: &[u8]) -> Vec<Step> {
        let mut steps = push_of(image);
        steps.extend([
            (
                Some(status(ReportedState::RecoveryPending(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
            (Some(recovery_ctrl_write(0xf)), CONTINUE),
            (
                Some(status(ReportedState::RecoveryPending(
                    ReasonCode::NO_FAILURE,
                ))),
                CONTINUE,
            ),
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
                Some(recovery_status(RecoveryState::Successful, 1)),
                done(SequenceOutcome::Recovered),
            ),
            (None, done(SequenceOutcome::Recovered)),
        ]);
        let sequence = run_sequence(from_source(&source), steps);
        assert_eq!(sequence.activated_images().get(), 2);
    }

    #[test]
    fn with_source_pushes_the_image_of_the_index_of_the_first_request() {
        // `new` pushes the image it holds whatever the index, and
        // `with_source` pushes the image for index 1.
        let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
        let mut steps = until_request();
        steps.pop();
        steps.push((
            Some(recovery_status(RecoveryState::AwaitingImage, 1)),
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
        assert_eq!(sequence.activated_images().get(), 2);
    }

    #[test]
    fn an_index_the_source_does_not_hold_ends_the_sequence_before_the_announcement() {
        let source = TestSource::new([(0, IMAGE.as_slice())]);
        let mut steps = until_activation();
        steps.extend(next_request(1, Err(SequenceError::ImageNotHeld(index(1)))));
        steps.push((None, ended()));
        let sequence = run_sequence(from_source(&source), steps);
        assert_eq!(sequence.activated_images().get(), 1);
    }

    #[test]
    fn a_source_that_is_not_ready_keeps_the_sequence_waiting_until_the_image_is_ready() {
        let source = TestSource::new([(0, IMAGE.as_slice())]);
        source.not_ready.set(1);
        let mut steps = until_request();
        let (request, _) = steps.pop().unwrap();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::AwaitingImage, 0)),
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
        const ALIGNMENT_ENTRIES: u32 = (IMAGE.len() as u64 / FIFO_ENTRY_BYTES) as u32 + 1;
        let alignment = ImageSizeAlignment::new(FifoEntries::new(ALIGNMENT_ENTRIES)).unwrap();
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
        run_sequence(sequence, max_transfer_below_fifo_size_steps());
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
        assert_eq!(sequence.activated_images().get(), 1);
    }

    #[test]
    fn a_request_after_the_default_max_images_activations_ends_the_sequence() {
        // The downstream device requests index 0 after each activation, so
        // only the default limit ends the sequence.
        let source = TestSource::new([(0, IMAGE.as_slice())]);
        let mut steps = until_activation();
        for _ in 1..MaxImages::DEFAULT.get() {
            steps.extend(next_request(0, CONTINUE));
            steps.extend(push_and_activate(&IMAGE));
        }
        steps.extend(next_request(0, Err(SequenceError::ImageLimit(index(0)))));
        steps.push((None, ended()));
        let sequence = run_sequence(from_source(&source), steps);
        assert_eq!(sequence.activated_images().get(), MaxImages::DEFAULT.get());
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
    fn awaiting_image_without_recovery_mode_after_the_activation_starts_no_push() {
        let source = TestSource::new([(0, IMAGE.as_slice()), (1, FURTHER_IMAGE.as_slice())]);
        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::AwaitingImage, 1)),
                CONTINUE,
            ),
            (
                Some(status(ReportedState::StatusPending)),
                waiting(SequenceWait::Activate(ReportedState::StatusPending)),
            ),
            (
                Some(recovery_status(RecoveryState::AwaitingImage, 1)),
                CONTINUE,
            ),
            (
                Some(status(ReportedState::RecoveryPending(
                    ReasonCode::NO_FAILURE,
                ))),
                waiting(SequenceWait::Activate(ReportedState::RecoveryPending(
                    ReasonCode::NO_FAILURE,
                ))),
            ),
        ]);
        let sequence = run_sequence(from_source(&source), steps);
        assert_eq!(sequence.activated_images().get(), 1);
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
