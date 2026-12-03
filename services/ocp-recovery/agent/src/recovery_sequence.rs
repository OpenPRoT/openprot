// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoverySequence`] with the progress, outcome and error types that
//! [`RecoverySequence::step`] returns.

use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, DeviceState, FifoEntries, ImageIndex, ImageSelection, ProtocolError,
    RecoveryCtrl, RecoveryImageActivation, RecoveryState,
};
use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};
use util_io::ByteSource;

use crate::register_access::write_register;
use crate::{
    read_device_status, read_prot_cap, read_recovery_status, AgentError, ImageLookup,
    ImageMultiple, ImagePush, ImageSizeError, ImageSource, PushError, PushProgress, RegisterAccess,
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

/// The most activations a [`RecoverySequence`] makes, which
/// [`RecoverySequence::with_image_limit`] sets. A request for an image after
/// that many activations returns [`SequenceError::ImageLimit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxImages(u32);

impl MaxImages {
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
        /// The failure state of `DEVICE_STATUS`.
        state: DeviceState,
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
    /// The device is not in a state the sequence waits for, the FIFO holds
    /// entries the device has not read yet, or the [`ImageSource`] returned
    /// [`ImageLookup::NotReady`]. The caller decides how long to wait before
    /// the next step.
    Waiting,
    /// The sequence ended with the [`SequenceOutcome`].
    Done(SequenceOutcome),
}

/// Why a step of [`RecoverySequence`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceError<E> {
    /// A register access outside the push failed. The [`AgentError`] says
    /// why.
    Register(AgentError<E>),
    /// A step of the push failed. The [`PushError`] says why.
    /// [`RecoverySequence::step`] returns [`SequenceError::SequenceEnded`] in
    /// place of [`PushError::PushEnded`].
    Push(PushError<E>),
    /// The device reported a protocol error in `DEVICE_STATUS` after a
    /// `RECOVERY_CTRL` write. A protocol error after a write of the push
    /// arrives as [`PushError::Protocol`] in [`SequenceError::Push`].
    Protocol {
        /// The activation byte of the refused `RECOVERY_CTRL` write.
        activation: RecoveryImageActivation,
        /// `DEVICE_STATUS` byte 1 from the response of the device.
        error: ProtocolError,
    },
    /// The device clears these bits of
    /// [`RecoverySequence::REQUIRED_CAPABILITIES`] in `PROT_CAP`.
    MissingCapabilities(Capabilities),
    /// `RECOVERY_STATUS` requests the image at this index, and the sequence
    /// holds no image to push: the [`ImageSource`] returned
    /// [`ImageLookup::NotHeld`], or a sequence from [`RecoverySequence::new`]
    /// pushed the image already.
    ImageNotHeld(ImageIndex),
    /// The [`ImageSource`] returned an image for the requested index whose
    /// size [`ImagePush::new`] refuses.
    ImageSize(ImageSizeError),
    /// `RECOVERY_STATUS` requests the image at this index after as many
    /// activations as the [`MaxImages`] of the sequence allows.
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

impl<E> From<PushError<E>> for SequenceError<E> {
    fn from(error: PushError<E>) -> Self {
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
            Self::ImageSize(error) => write!(f, "image of {} bytes refused", error.get()),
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
    WriteRecoveryCtrl(RecoveryImageActivation),
    /// The `DEVICE_STATUS` read after the `RECOVERY_CTRL` write with the
    /// activation byte.
    ConfirmRecoveryCtrl(RecoveryImageActivation),
    WaitForRecoveryStatus,
    PushImage(ImagePush<'a>),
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
/// [`SequenceProgress::Waiting`].
///
/// 1. `ReadProtCap` reads `PROT_CAP`, until the device sets
///    [`RecoverySequence::REQUIRED_CAPABILITIES`].
/// 2. `ReadDeviceStatus` reads `DEVICE_STATUS`, until the device reports
///    `RecoveryModeReady`. The sequence then writes `RECOVERY_CTRL` without
///    the activation and reads `DEVICE_STATUS` for a protocol error.
/// 3. `WaitForRecoveryStatus` reads `RECOVERY_STATUS`, until the device
///    reports `AwaitingImage`. Before the first activation a failure state
///    keeps the sequence waiting, because the device can still report the
///    failure of an earlier sequence. When `DEVICE_STATUS` returns the
///    sequence to this wait after an activation, a failure state ends the
///    sequence with [`SequenceOutcome::Failed`], and `Successful` keeps the
///    sequence waiting.
/// 4. `PushImage` pushes the image through [`ImagePush`]. A sequence from
///    `new` pushes the image it holds at the first request, whatever index
///    `RECOVERY_STATUS` names. A sequence from `with_source` pushes the
///    image the source returns for the index.
/// 5. `WaitForRecoveryPending` reads `DEVICE_STATUS`, until the device
///    reports `RecoveryPending`. The sequence then writes `RECOVERY_CTRL`
///    with the activation and reads `DEVICE_STATUS` for a protocol error.
/// 6. `Activate` reads `RECOVERY_STATUS` and `DEVICE_STATUS` in turn,
///    until 1 of them reports an end state. `DEVICE_STATUS` reading
///    `RecoveryModeReady` returns the sequence to `WaitForRecoveryStatus`,
///    where the next request starts the push of the next image at step 4.
///    A sequence from `new` returns [`SequenceError::ImageNotHeld`] for that
///    request.
///
/// Both `RECOVERY_CTRL` writes carry the CMS of the push in byte 0, because
/// OCP Recovery 1.2 requires the `RECOVERY_CTRL` write to select the CMS.
/// Byte 1 holds [`ImageSelection::FromCms`], so the device takes the image
/// from that CMS. The OCP Recovery code on the caliptra-mcu-sw `main-2.1`
/// branch refuses an activation with image selection 0x0.
///
/// After an error the next step repeats the access that failed, except
/// after the errors below, which end the sequence. Every step after them
/// returns [`SequenceError::SequenceEnded`] and makes no access.
///
/// - [`SequenceError::Protocol`]: the device refused a `RECOVERY_CTRL`
///   write.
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
///   [`ImagePush`] lists those errors, and the step after the error returns
///   `SequenceEnded`.
pub struct RecoverySequence<'a> {
    cms: ComponentMemorySpace,
    images: Images<'a>,
    /// `None` means the sequence pushes an image for every request.
    limit: Option<MaxImages>,
    phase: Phase<'a>,
    activated: ActivationCount,
}

/// Where [`RecoverySequence::select_image`] takes the image for a request
/// from.
enum Images<'a> {
    /// The push that [`RecoverySequence::new`] built, until the first request
    /// takes the push.
    One(Option<ImagePush<'a>>),
    /// The source of [`RecoverySequence::with_source`], with the
    /// [`ImageMultiple`] that each image size has to be a multiple of.
    Source {
        source: &'a dyn ImageSource,
        multiple: ImageMultiple,
    },
}

impl<'a> RecoverySequence<'a> {
    /// The `PROT_CAP` bits the sequence requires: `DEVICE_STATUS` reports
    /// the state and the protocol error of each write (bit 4), and the FIFO
    /// carries the image (bit 12).
    pub const REQUIRED_CAPABILITIES: Capabilities =
        Capabilities::DEVICE_STATUS.union(Capabilities::FIFO_CMS);

    /// Prepares the sequence that pushes `image` into `cms`.
    ///
    /// # Errors
    ///
    /// `new` returns the [`ImageSizeError`] of [`ImagePush::new`].
    pub fn new(
        image: &'a dyn ByteSource,
        cms: ComponentMemorySpace,
        multiple: ImageMultiple,
    ) -> Result<Self, ImageSizeError> {
        let push = ImagePush::new(image, cms, multiple)?;
        Ok(Self {
            cms,
            images: Images::One(Some(push)),
            limit: None,
            phase: Phase::ReadProtCap,
            activated: ActivationCount::NONE,
        })
    }

    /// Prepares the sequence that pushes into `cms` the image `source`
    /// returns for each image index the device requests.
    ///
    /// `with_source` returns no `Result`, because the sequence checks the
    /// size of an image at the request for the index, and returns
    /// [`SequenceError::ImageSize`] from that step. Without
    /// [`RecoverySequence::with_image_limit`], the sequence pushes an image
    /// for every request, also for a device that requests the same index
    /// again.
    pub fn with_source(
        source: &'a dyn ImageSource,
        cms: ComponentMemorySpace,
        multiple: ImageMultiple,
    ) -> Self {
        Self {
            cms,
            images: Images::Source { source, multiple },
            limit: None,
            phase: Phase::ReadProtCap,
            activated: ActivationCount::NONE,
        }
    }

    /// Limits the sequence to `limit` activations. A request after that many
    /// activations returns [`SequenceError::ImageLimit`], and the sequence
    /// pushes no further image.
    pub fn with_image_limit(mut self, limit: MaxImages) -> Self {
        self.limit = Some(limit);
        self
    }

    /// The [`ActivationCount`] of this sequence so far.
    pub fn activated_images(&self) -> ActivationCount {
        self.activated
    }

    /// Makes the next register access of the sequence.
    ///
    /// The push uses `scratch` as [`ImagePush::step`] describes, and the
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
    ///   that [`ImagePush::step`] lists.
    /// - [`SequenceError::Protocol`]: the device reports a protocol error in
    ///   the response to the `DEVICE_STATUS` read after a `RECOVERY_CTRL`
    ///   write.
    /// - [`SequenceError::MissingCapabilities`]: the device clears a bit of
    ///   [`RecoverySequence::REQUIRED_CAPABILITIES`] in `PROT_CAP`.
    /// - [`SequenceError::ImageNotHeld`]: the device requests an image that
    ///   the [`ImageSource`] does not hold, or a sequence from
    ///   [`RecoverySequence::new`] gets a second request.
    /// - [`SequenceError::ImageSize`]: the [`ImageSource`] returns an image
    ///   whose size [`ImagePush::new`] refuses.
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
            Phase::ReadProtCap => self.check_capabilities(regs),
            Phase::ReadDeviceStatus => self.check_device_state(regs),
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

    fn check_capabilities<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        let cap = read_prot_cap(regs)?;
        let missing = Self::REQUIRED_CAPABILITIES.difference(cap.capabilities());
        if !missing.is_empty() {
            return Err(SequenceError::MissingCapabilities(missing));
        }
        Ok(self.advance(Phase::ReadDeviceStatus))
    }

    fn check_device_state<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        use DeviceState as D;
        match read_device_status(regs)?.reported().state() {
            D::Healthy | D::RunningRecoveryImage => Ok(self.finish(SequenceOutcome::DeviceHealthy)),
            D::RecoveryModeReady => Ok(self.advance(Phase::WriteRecoveryCtrl(
                RecoveryImageActivation::DoNotActivate,
            ))),
            state @ (D::BootFailure | D::FatalError) => {
                Ok(self.finish(SequenceOutcome::DeviceFailed { state }))
            }
            D::StatusPending | D::DeviceError | D::RecoveryPending => Ok(SequenceProgress::Waiting),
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
            _ => Ok(SequenceProgress::Waiting),
        }
    }

    /// Starts the push of the image for `index`, after the check of the
    /// [`MaxImages`] limit. A sequence from `new` takes the image it holds
    /// whatever `index` names. While the [`ImageSource`] returns
    /// [`ImageLookup::NotReady`] the phase stays, so the next step reads
    /// `RECOVERY_STATUS` again.
    fn select_image<E>(&mut self, index: ImageIndex) -> Result<SequenceProgress, SequenceError<E>> {
        if self
            .limit
            .is_some_and(|limit| self.activated.get() >= limit.get())
        {
            return Err(self.end(SequenceError::ImageLimit(index)));
        }
        let push = match &mut self.images {
            Images::One(ready) => ready.take().ok_or(SequenceError::ImageNotHeld(index)),
            Images::Source { source, multiple } => match source.image(index) {
                ImageLookup::Ready(image) => {
                    ImagePush::new(image, self.cms, *multiple).map_err(SequenceError::from)
                }
                ImageLookup::NotReady => return Ok(SequenceProgress::Waiting),
                ImageLookup::NotHeld => Err(SequenceError::ImageNotHeld(index)),
            },
        };
        match push {
            Ok(push) => Ok(self.advance(Phase::PushImage(push))),
            Err(error) => Err(self.end(error)),
        }
    }

    /// The step that returns [`PushProgress::Pushed`] made the last access
    /// of the push, so `Pushed` moves the sequence to
    /// `WaitForRecoveryPending` and returns [`SequenceProgress::Continue`].
    fn after_push_step<E>(
        &mut self,
        result: Result<PushProgress, PushError<E>>,
    ) -> Result<SequenceProgress, SequenceError<E>> {
        match result {
            Ok(PushProgress::Continue) => Ok(SequenceProgress::Continue),
            Ok(PushProgress::ChunkWritten(entries)) => Ok(SequenceProgress::ChunkWritten(entries)),
            Ok(PushProgress::Waiting) => Ok(SequenceProgress::Waiting),
            Ok(PushProgress::Pushed) => Ok(self.advance(Phase::WaitForRecoveryPending)),
            Err(PushError::PushEnded) => Err(self.end(SequenceError::SequenceEnded)),
            Err(error) => Err(error.into()),
        }
    }

    fn wait_for_recovery_pending<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        use DeviceState as D;
        match read_device_status(regs)?.reported().state() {
            D::RecoveryPending => {
                Ok(self.advance(Phase::WriteRecoveryCtrl(RecoveryImageActivation::Activate)))
            }
            state @ (D::BootFailure | D::FatalError) => {
                Ok(self.finish(SequenceOutcome::DeviceFailed { state }))
            }
            D::StatusPending
            | D::Healthy
            | D::DeviceError
            | D::RecoveryModeReady
            | D::RunningRecoveryImage => Ok(SequenceProgress::Waiting),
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
        use DeviceState as D;
        match read_device_status(regs)?.reported().state() {
            D::Healthy | D::RunningRecoveryImage => Ok(self.finish(SequenceOutcome::Recovered)),
            state @ (D::BootFailure | D::FatalError) => {
                Ok(self.finish(SequenceOutcome::DeviceFailed { state }))
            }
            D::RecoveryModeReady => Ok(self.advance(Phase::WaitForRecoveryStatus)),
            D::StatusPending | D::DeviceError | D::RecoveryPending => {
                self.phase = Phase::ActivateReadRecoveryStatus;
                Ok(SequenceProgress::Waiting)
            }
        }
    }

    fn advance(&mut self, next: Phase<'a>) -> SequenceProgress {
        self.phase = next;
        SequenceProgress::Continue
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

    use openprot_ocp_recovery_api::regs::{FifoRegionType, FIFO_ENTRY_BYTES};
    use zerocopy::IntoBytes;

    use super::*;
    use crate::script::{
        device_status, fifo_status_with, prot_cap, BusFault, Expect, ScriptedDevice, SliceImage,
    };

    /// The component memory space the tests push into.
    const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

    /// The max transfer size the scripted device reports, so the push of
    /// [`IMAGE`] writes 1 chunk.
    const MAX_TRANSFER_ENTRIES: u32 = 1;

    /// An image of 1 entry.
    const IMAGE: [u8; 4] = [1, 2, 3, 4];

    /// An image of 2 entries with other bytes than [`IMAGE`], so the size in
    /// the `INDIRECT_FIFO_CTRL` write and the chunk writes show which image
    /// the sequence pushed.
    const FURTHER_IMAGE: [u8; 8] = [5, 6, 7, 8, 9, 10, 11, 12];

    /// An image of 3 bytes, which [`ImagePush::new`] refuses because 3 bytes
    /// fill no whole FIFO entry.
    const PARTIAL_ENTRY_IMAGE: [u8; 3] = [1, 2, 3];

    /// Room for a chunk of the max transfer size.
    const SCRATCH_BYTES: usize = 64;

    /// 1 step of a test: the access the step makes, or `None` for a step
    /// without access, and the result the step returns.
    type Step = (
        Option<Expect>,
        Result<SequenceProgress, SequenceError<BusFault>>,
    );

    /// The result of a step that makes the next access.
    const CONTINUE: Result<SequenceProgress, SequenceError<BusFault>> =
        Ok(SequenceProgress::Continue);

    /// The result of a step that reads a state the sequence does not wait
    /// for.
    const WAITING: Result<SequenceProgress, SequenceError<BusFault>> =
        Ok(SequenceProgress::Waiting);

    /// The result of a step at or after the end of the sequence with
    /// `outcome`.
    fn done(outcome: SequenceOutcome) -> Result<SequenceProgress, SequenceError<BusFault>> {
        Ok(SequenceProgress::Done(outcome))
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

    /// A `DEVICE_STATUS` read of `state` without a protocol error.
    fn status(state: DeviceState) -> Expect {
        device_status(state, ProtocolError::NoError)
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

    /// The steps from the `PROT_CAP` read to the `DEVICE_STATUS` read of
    /// `RecoveryModeReady`, before the first `RECOVERY_CTRL` write.
    fn until_first_write() -> Vec<Step> {
        vec![
            (
                Some(prot_cap_read(RecoverySequence::REQUIRED_CAPABILITIES)),
                CONTINUE,
            ),
            (Some(status(DeviceState::RecoveryModeReady)), CONTINUE),
        ]
    }

    /// The steps from the `PROT_CAP` read to the `RECOVERY_STATUS` read that
    /// requests the image at index 0.
    fn until_request() -> Vec<Step> {
        let mut steps = until_first_write();
        steps.extend([
            (Some(recovery_ctrl_write(0x0)), CONTINUE),
            (Some(status(DeviceState::RecoveryModeReady)), CONTINUE),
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
            (Some(status(DeviceState::RecoveryModeReady)), CONTINUE),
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
                    MAX_TRANSFER_ENTRIES,
                )),
                WAITING,
            ),
        ];
        for chunk in image.chunks((u64::from(MAX_TRANSFER_ENTRIES) * FIFO_ENTRY_BYTES) as usize) {
            steps.extend([
                (
                    Some(fifo_status_with(
                        true,
                        FifoRegionType::Code,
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
                (Some(status(DeviceState::RecoveryModeReady)), CONTINUE),
            ]);
        }
        steps
    }

    /// The steps from the `PROT_CAP` read to the `DEVICE_STATUS` read that
    /// confirms the `RECOVERY_CTRL` write with the activation.
    fn until_activation() -> Vec<Step> {
        let mut steps = until_activation_write();
        steps.extend([
            (Some(recovery_ctrl_write(0xf)), CONTINUE),
            (Some(status(DeviceState::RecoveryPending)), CONTINUE),
        ]);
        steps
    }

    /// The steps from the `PROT_CAP` read to the `DEVICE_STATUS` read of
    /// `RecoveryPending`, before the `RECOVERY_CTRL` write with the
    /// activation.
    fn until_activation_write() -> Vec<Step> {
        let mut steps = until_request();
        steps.extend(push());
        steps.push((Some(status(DeviceState::RecoveryPending)), CONTINUE));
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

    /// Runs each step of `steps` on a new sequence for [`IMAGE`], as
    /// [`run_sequence`] describes.
    fn run(steps: impl IntoIterator<Item = Step>) -> RecoverySequence<'static> {
        static IMAGE_SOURCE: std::sync::LazyLock<SliceImage> =
            std::sync::LazyLock::new(|| SliceImage(IMAGE.to_vec()));
        let sequence = RecoverySequence::new(&*IMAGE_SOURCE, CMS, ImageMultiple::ENTRY).unwrap();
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
            (Some(status(DeviceState::StatusPending)), WAITING),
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
    fn a_healthy_device_ends_the_sequence_without_a_write() {
        for state in [DeviceState::Healthy, DeviceState::RunningRecoveryImage] {
            let sequence = run([
                (
                    Some(prot_cap_read(RecoverySequence::REQUIRED_CAPABILITIES)),
                    CONTINUE,
                ),
                (Some(status(state)), done(SequenceOutcome::DeviceHealthy)),
                (None, done(SequenceOutcome::DeviceHealthy)),
            ]);
            assert_eq!(sequence.activated_images().get(), 0);
        }
    }

    #[test]
    fn a_missing_capability_repeats_the_prot_cap_read() {
        // Bit 7 (push C-image) is not required: the device clears bit 7 in
        // the second response, and the sequence goes on.
        run([
            (
                Some(prot_cap_read(
                    Capabilities::PUSH_C_IMAGE.union(Capabilities::DEVICE_STATUS),
                )),
                Err(SequenceError::MissingCapabilities(Capabilities::FIFO_CMS)),
            ),
            (
                Some(prot_cap_read(
                    Capabilities::DEVICE_STATUS.union(Capabilities::FIFO_CMS),
                )),
                CONTINUE,
            ),
            (Some(status(DeviceState::StatusPending)), WAITING),
        ]);
    }

    #[test]
    fn a_failure_state_before_the_first_activation_keeps_the_sequence_waiting() {
        let mut steps = until_request();
        let request = steps.pop().unwrap();
        steps.extend([
            (Some(recovery_status(RecoveryState::Failed, 0)), WAITING),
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
            (Some(status(DeviceState::RecoveryModeReady)), CONTINUE),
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
                (Some(status(DeviceState::RecoveryModeReady)), CONTINUE),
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
            (Some(status(DeviceState::RecoveryModeReady)), CONTINUE),
            (Some(recovery_status(RecoveryState::Successful, 0)), WAITING),
        ]);
        run(steps);
    }

    #[test]
    fn successful_before_the_first_activation_keeps_the_sequence_waiting() {
        let mut steps = until_request();
        let request = steps.pop().unwrap();
        steps.extend([
            (Some(recovery_status(RecoveryState::Successful, 0)), WAITING),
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
                        DeviceState::RecoveryModeReady,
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
    fn a_push_error_that_ends_the_push_ends_the_sequence() {
        // The push up to the chunk write, which fails.
        let mut push_steps = push();
        push_steps.truncate(push_steps.len() - 2);
        let mut steps = until_request();
        steps.extend(push_steps);
        steps.extend([
            (
                Some(Expect::BusFault(RecoveryCommand::IndirectFifoData)),
                Err(SequenceError::Push(PushError::Register(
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
    fn a_device_failure_in_device_status_ends_each_device_status_wait() {
        let device_failed = |state| done(SequenceOutcome::DeviceFailed { state });
        run([
            (
                Some(prot_cap_read(RecoverySequence::REQUIRED_CAPABILITIES)),
                CONTINUE,
            ),
            (
                Some(status(DeviceState::BootFailure)),
                device_failed(DeviceState::BootFailure),
            ),
        ]);

        let mut steps = until_request();
        steps.extend(push());
        steps.push((
            Some(status(DeviceState::FatalError)),
            device_failed(DeviceState::FatalError),
        ));
        run(steps);

        let mut steps = until_activation();
        steps.extend([
            (
                Some(recovery_status(RecoveryState::BootingImage, 0)),
                CONTINUE,
            ),
            (
                Some(status(DeviceState::BootFailure)),
                device_failed(DeviceState::BootFailure),
            ),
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
                Some(status(DeviceState::Healthy)),
                done(SequenceOutcome::Recovered),
            ),
        ]);
        run(steps);
    }

    /// An [`ImageSource`] for the tests: the image for each listed index.
    /// The first `not_ready` lookups return [`ImageLookup::NotReady`].
    struct TestSource {
        images: Vec<(ImageIndex, SliceImage)>,
        not_ready: Cell<u32>,
    }

    impl TestSource {
        fn new<'i>(images: impl IntoIterator<Item = (u8, &'i [u8])>) -> Self {
            Self {
                images: images
                    .into_iter()
                    .map(|(value, image)| (index(value), SliceImage(image.to_vec())))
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
        RecoverySequence::with_source(source, CMS, ImageMultiple::ENTRY)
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
            (Some(status(DeviceState::RecoveryModeReady)), CONTINUE),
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
            (Some(status(DeviceState::RecoveryPending)), CONTINUE),
            (Some(recovery_ctrl_write(0xf)), CONTINUE),
            (Some(status(DeviceState::RecoveryPending)), CONTINUE),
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
                WAITING,
            ),
            (request, CONTINUE),
        ]);
        steps.extend(push());
        run_sequence(from_source(&source), steps);
    }

    #[test]
    fn an_image_size_the_push_refuses_ends_the_sequence_at_the_request() {
        let refused = SliceImage(PARTIAL_ENTRY_IMAGE.to_vec());
        let size_error = ImagePush::new(&refused, CMS, ImageMultiple::ENTRY)
            .err()
            .unwrap();
        let source = TestSource::new([(0, IMAGE.as_slice()), (1, PARTIAL_ENTRY_IMAGE.as_slice())]);
        let mut steps = until_activation();
        steps.extend(next_request(1, Err(SequenceError::ImageSize(size_error))));
        steps.push((None, ended()));
        run_sequence(from_source(&source), steps);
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
    fn a_limit_of_0_refuses_the_first_request_before_the_lookup() {
        let held = SliceImage(IMAGE.to_vec());
        let ready = TestSource::new([(0, IMAGE.as_slice())]);
        let not_ready = TestSource::new([(0, IMAGE.as_slice())]);
        not_ready.not_ready.set(1);
        let sequences = [
            RecoverySequence::new(&held, CMS, ImageMultiple::ENTRY).unwrap(),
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
            (Some(status(DeviceState::StatusPending)), WAITING),
            (
                Some(recovery_status(RecoveryState::AwaitingImage, 1)),
                CONTINUE,
            ),
            (Some(status(DeviceState::RecoveryPending)), WAITING),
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
        let refused = SliceImage(PARTIAL_ENTRY_IMAGE.to_vec());
        let size: SequenceError<BusFault> = ImagePush::new(&refused, CMS, ImageMultiple::ENTRY)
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
