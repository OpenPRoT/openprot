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

use crate::register_access::write_register;
use crate::{
    read_device_status, read_prot_cap, read_recovery_status, AgentError, FifoChunkCap,
    FifoImagePush, FifoPushError, FifoPushProgress, FifoPushWait, ImageLookup, ImageSizeAlignment,
    ImageSizeError, RecoveryImageSource, RegisterAccess,
};

/// How many activations the Device accepted in this sequence. Before the
/// first activation, the Device can hold `RecoverySuccessful` or a failure
/// state in `RECOVERY_STATUS` from an earlier sequence. Without the count,
/// the sequence would end before the push with `Recovered` or `Failed` for
/// the old firmware, so the sequence ends on either state only when the
/// count is above 0. [`MaxActivationCount`] caps the count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationCount(u32);

impl ActivationCount {
    /// The count before the first activation.
    const NONE: Self = Self(0);

    /// The count as an integer, for a log or an assertion.
    pub const fn get(self) -> u32 {
        self.0
    }

    /// The count after 1 more activation. A wrap to `NONE` would make
    /// `wait_for_recovery_status` wait on the `RecoverySuccessful` or failure
    /// state that follows the activation, as on a state from an earlier
    /// sequence, so `next` saturates.
    const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// The most activations a [`RecoverySequence`] makes. A request for an
/// image after that many activations returns
/// [`SequenceError::ActivationLimit`].
///
/// The sequence takes the request for each image from the `RECOVERY_STATUS`
/// value the Device reports, so without a limit a faulty or compromised Device
/// could keep the sequence pushing images for as long as the caller calls
/// [`RecoverySequence::step`]. How many images a Device boots from depends on
/// the platform, so the board sets the limit.
///
/// When the Device refuses an image and returns to `AwaitingRecoveryImage`
/// before the sequence reads `RECOVERY_STATUS` after the activation, the read
/// shows the same index and no failure state, so the sequence pushes and
/// activates the image again. The limit counts the activation of the
/// repeated push too, so a board leaves room for each repeated request it
/// allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxActivationCount(u32);

impl MaxActivationCount {
    /// The limit of `count` activations. With a limit of 0 the first request
    /// returns [`SequenceError::ActivationLimit`].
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
    /// `DEVICE_STATUS` read `DeviceHealthy` or `RunningRecoveryImage` before
    /// the Device requested an image, in the first read or in the read after
    /// the first `RECOVERY_CTRL` write, so the Recovery Agent pushed no image.
    DeviceHealthy,
    /// After an activation, `RECOVERY_STATUS` read `RecoverySuccessful`, or
    /// `DEVICE_STATUS` read `DeviceHealthy` or `RunningRecoveryImage`.
    /// The sequence returns `Recovered` on these states and does not check
    /// that the Device authenticated or booted the pushed image. A Device can
    /// report `RecoverySuccessful` without booting the pushed image.
    Recovered,
    /// `RECOVERY_STATUS` read a failure state after an activation.
    Failed {
        /// The failure state of `RECOVERY_STATUS`.
        state: DeviceRecoveryStatus,
        /// The image the failure state refers to.
        image: RecoveryImageIndex,
    },
    /// `DEVICE_STATUS` read `BootFailure` or `FatalError`. The push checks
    /// only the protocol error in each `DEVICE_STATUS` read, and a step that
    /// returns [`SequenceWait::WaitForRecoveryStatus`] or
    /// [`SequenceWait::ImageNotReady`] reads no `DEVICE_STATUS`. A Device
    /// that fails during the push or during either wait keeps the sequence
    /// waiting until the deadline that the caller sets.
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
    /// The step read a state that the sequence waits to change, or the
    /// [`RecoveryImageSource`] returned [`ImageLookup::NotReady`].
    Waiting(SequenceWait),
    /// The sequence ended with the [`SequenceOutcome`].
    Done(SequenceOutcome),
}

/// What a step of [`RecoverySequence`] waits for: a state that the step read
/// and waits to change, or an image that the [`RecoveryImageSource`] cannot
/// serve yet. Each variant names the wait and carries what the step read from
/// `DEVICE_STATUS`, `RECOVERY_STATUS`, `INDIRECT_FIFO_CTRL` or
/// `INDIRECT_FIFO_STATUS`, so the caller can stop calling `step` while the
/// value stays. The next lookup can return [`ImageLookup::Ready`] while
/// `RECOVERY_STATUS` keeps the value, so during
/// [`SequenceWait::ImageNotReady`] the caller keeps calling `step`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceWait {
    /// The `DEVICE_STATUS` read before the first `RECOVERY_CTRL` write, while
    /// the Device does not report `RecoveryMode`.
    ReadDeviceStatus(ReportedState),
    /// The `RECOVERY_STATUS` read that waits for an image request. Before the
    /// first activation, the read also waits on `RecoverySuccessful` and on a
    /// failure state, as [`ActivationCount`] describes. A Device that fails
    /// during the wait keeps the sequence waiting, as
    /// [`SequenceOutcome::DeviceFailed`] describes.
    WaitForRecoveryStatus {
        /// The state in `RECOVERY_STATUS`.
        state: DeviceRecoveryStatus,
        /// The image the state refers to.
        image: RecoveryImageIndex,
    },
    /// The push returned the FIFO state that the [`FifoPushWait`] names.
    PushImage(FifoPushWait),
    /// The `DEVICE_STATUS` read after the push, while the Device does not
    /// report `RecoveryPending`.
    WaitForRecoveryPending(ReportedState),
    /// The `DEVICE_STATUS` read after the activation, while the Device reports
    /// neither `RecoveryMode` nor a state that ends the sequence. The next
    /// step reads `RECOVERY_STATUS`. When `RECOVERY_STATUS` shows neither
    /// `RecoverySuccessful` nor a failure state, a second step reads
    /// `DEVICE_STATUS` again.
    Activate(ReportedState),
    /// The Device requested the image at the index, and the
    /// [`RecoveryImageSource`] returned [`ImageLookup::NotReady`]. A `NotReady`
    /// lookup adds no activation, so the sequence sets no limit on the wait
    /// and leaves a deadline for the image to the caller of `step`. Each
    /// step of the wait reads only `RECOVERY_STATUS`, so a failure that only
    /// `DEVICE_STATUS` shows keeps the sequence waiting, as
    /// [`SequenceOutcome::DeviceFailed`] describes.
    ImageNotReady(RecoveryImageIndex),
}

/// Why a step of [`RecoverySequence`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceError<E> {
    /// A register access outside the push failed, other than the accesses
    /// that [`SequenceError::RegisterAtActivation`] names.
    Register(AgentError<E>),
    /// The `RECOVERY_CTRL` write with
    /// [`RecoveryImageActivation::ActivateRecoveryImage`] failed, or the
    /// `DEVICE_STATUS` read after that write failed. `RegisterAtActivation`
    /// ends the sequence. The Device may have applied the activation write and
    /// be booting the pushed image, so the caller reads `DEVICE_STATUS` before
    /// the caller starts a new sequence. A Device that did not apply the
    /// activation write keeps reporting `RecoveryPending`, and a new sequence
    /// waits on `RecoveryPending` and writes no `RECOVERY_CTRL`.
    RegisterAtActivation(AgentError<E>),
    /// A step of the push failed. [`RecoverySequence::step`] returns
    /// [`SequenceError::SequenceEnded`] in place of
    /// [`FifoPushError::PushFailed`].
    Push(FifoPushError<E>),
    /// The Device reported a protocol error in `DEVICE_STATUS` after a
    /// `RECOVERY_CTRL` write. [`RecoverySequence::step`] returns a protocol
    /// error after a write of the push as [`FifoPushError::Protocol`] in
    /// [`SequenceError::Push`].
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
    /// The Device requests the image at this index in `RECOVERY_STATUS`, and
    /// the [`RecoveryImageSource`] returns [`ImageLookup::UnknownIndex`] for
    /// the index.
    NoImageForIndex(RecoveryImageIndex),
    /// The [`RecoveryImageSource`] returned an image for the requested index
    /// whose size [`FifoImagePush::new`] refuses.
    ImageSize {
        /// The image index the Device requests in `RECOVERY_STATUS`.
        index: RecoveryImageIndex,
        /// The error of [`FifoImagePush::new`], which carries the refused size.
        error: ImageSizeError,
    },
    /// The Device requests the image at this index in `RECOVERY_STATUS` after
    /// as many activations as the [`MaxActivationCount`] limit allows.
    ActivationLimit(RecoveryImageIndex),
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
            Self::RegisterAtActivation(error) => write!(f, "activation: {error}"),
            Self::Push(error) => core::fmt::Display::fmt(error, f),
            Self::Protocol { activation, error } => write!(
                f,
                "RecoveryCtrl write with activation {activation:?} reported protocol error {error:?}"
            ),
            Self::MissingCapabilities(missing) => {
                write!(f, "ProtCap lacks capabilities {missing:?}")
            }
            Self::NoImageForIndex(index) => write!(f, "no image for index {}", index.get()),
            Self::ImageSize { index, error } => write!(f, "index {}: {error}", index.get()),
            Self::ActivationLimit(index) => {
                write!(
                    f,
                    "activation limit reached at the request for index {}",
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
///
/// Each step makes the access of the phase. Each item below opens with a
/// result of the access and names, after the colon, what follows that
/// result. A phase name means that the step returns
/// `SequenceProgress::Continue` and moves to that phase. The word "waits"
/// means that the step returns `SequenceProgress::Waiting` and keeps the
/// phase, unless the item names a phase to move to. "`Done` with" names the
/// `SequenceOutcome` and "ends with" names the `SequenceError` that ends the
/// sequence. An access fails with an `AgentError` when the transport does not
/// complete the access or when the Recovery Agent refuses the response.
/// Outside `PushImage`, a failed access returns `SequenceError::Register` and
/// keeps the phase, so the next step repeats the access, unless an item names
/// the failed access. A failure state is a `RECOVERY_STATUS` state for which
/// `is_failure` returns `true`.
///
/// `ReadProtCap` reads `PROT_CAP`:
/// - sets each bit of `CAPABILITIES_FOR_STATUS`: `ReadDeviceStatus`
/// - lacks a bit of `CAPABILITIES_FOR_STATUS`: ends with `MissingCapabilities`
///
/// `ReadDeviceStatus` reads `DEVICE_STATUS`:
/// - `DeviceHealthy` or `RunningRecoveryImage`: `Done` with `DeviceHealthy`
/// - `RecoveryMode`: `ReadProtCapForPush`
/// - `BootFailure` or `FatalError`: `Done` with `DeviceFailed`
/// - `StatusPending`, `DeviceError` or `RecoveryPending`: waits
///
/// `ReadProtCapForPush` reads `PROT_CAP`:
/// - sets each bit of `CAPABILITIES_FOR_PUSH`:
///   `WriteRecoveryCtrl(DoNotActivateRecoveryImage)`
/// - lacks a bit of `CAPABILITIES_FOR_PUSH`: ends with `MissingCapabilities`
///
/// `WriteRecoveryCtrl(DoNotActivateRecoveryImage)` writes `RECOVERY_CTRL`:
/// - completes: `ConfirmRecoveryCtrl(DoNotActivateRecoveryImage)`
///
/// `ConfirmRecoveryCtrl(DoNotActivateRecoveryImage)` reads `DEVICE_STATUS`:
/// - fails: ends with `Register`
/// - reports a protocol error: ends with `Protocol`
/// - `BootFailure` or `FatalError`: `Done` with `DeviceFailed`
/// - `DeviceHealthy` or `RunningRecoveryImage`: `Done` with `DeviceHealthy`
/// - any other state: `WaitForRecoveryStatus`
///
/// `WaitForRecoveryStatus` reads `RECOVERY_STATUS`:
/// - `AwaitingRecoveryImage` after as many activations as
///   `MaxActivationCount` allows: ends with `ActivationLimit`
/// - `AwaitingRecoveryImage` and `ImageLookup::Ready` with a size that
///   `FifoImagePush::new` takes: `PushImage`
/// - `AwaitingRecoveryImage` and `ImageLookup::Ready` with a size that
///   `FifoImagePush::new` refuses: ends with `ImageSize`
/// - `AwaitingRecoveryImage` and `ImageLookup::NotReady`: waits
/// - `AwaitingRecoveryImage` and `ImageLookup::UnknownIndex`: ends with
///   `NoImageForIndex`
/// - `RecoverySuccessful` after an activation: `Done` with `Recovered`
/// - a failure state after an activation: `Done` with `Failed`
/// - any other state: waits
///
/// `PushImage` makes the access of `FifoImagePush::step`:
/// - `FifoPushProgress::Pushed`: `WaitForRecoveryPending`
/// - any other `FifoPushProgress`: keeps the phase and returns the progress
/// - `FifoPushError::PushFailed`: ends with `SequenceEnded`
/// - any other `FifoPushError`: keeps the phase and returns `Push`
///
/// `WaitForRecoveryPending` reads `DEVICE_STATUS`:
/// - `RecoveryPending`: `WriteRecoveryCtrl(ActivateRecoveryImage)`
/// - `BootFailure` or `FatalError`: `Done` with `DeviceFailed`
/// - any other state: waits
///
/// `WriteRecoveryCtrl(ActivateRecoveryImage)` writes `RECOVERY_CTRL`:
/// - completes: `ConfirmRecoveryCtrl(ActivateRecoveryImage)`
/// - fails: ends with `RegisterAtActivation`
///
/// `ConfirmRecoveryCtrl(ActivateRecoveryImage)` reads `DEVICE_STATUS`:
/// - fails: ends with `RegisterAtActivation`
/// - reports a protocol error: ends with `Protocol`
/// - `BootFailure` or `FatalError`: `Done` with `DeviceFailed`
/// - any other state: `ActivateReadRecoveryStatus`
///
/// `ActivateReadRecoveryStatus` reads `RECOVERY_STATUS`:
/// - `RecoverySuccessful`: `Done` with `Recovered`
/// - a failure state: `Done` with `Failed`
/// - any other state: `ActivateReadDeviceStatus`
///
/// `ActivateReadDeviceStatus` reads `DEVICE_STATUS`:
/// - `DeviceHealthy` or `RunningRecoveryImage`: `Done` with `Recovered`
/// - `BootFailure` or `FatalError`: `Done` with `DeviceFailed`
/// - `RecoveryMode`: `WaitForRecoveryStatus`
/// - `StatusPending`, `DeviceError` or `RecoveryPending`: waits and moves to
///   `ActivateReadRecoveryStatus`
///
/// `Done` makes no access and returns the outcome again.
///
/// `EndedWithError` makes no access and returns `SequenceEnded`.
///
/// `ConfirmRecoveryCtrl(ActivateRecoveryImage)` raises the activation count
/// when the `DEVICE_STATUS` read reports no protocol error, before the step
/// matches the reported state against the items, so the count includes the
/// activation also where the item names `Done` with `DeviceFailed`.
enum Phase<'a> {
    ReadProtCap,
    ReadDeviceStatus,
    /// Reads `PROT_CAP` again, because the sequence can wait in
    /// `ReadDeviceStatus` across a reset of the Device.
    ReadProtCapForPush,
    WriteRecoveryCtrl(RecoveryImageActivation),
    /// The `DEVICE_STATUS` read after the `RECOVERY_CTRL` write. OCP Recovery
    /// 1.2 sections 7.4 to 7.8 leave open what a `DeviceHealthy` or
    /// `RunningRecoveryImage` after a write with `DoNotActivateRecoveryImage`
    /// means, so the sequence ends with `SequenceOutcome::DeviceHealthy`, as
    /// after the first `DEVICE_STATUS` read.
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

/// The Recovery Agent sequence, from the `PROT_CAP` read to the state the
/// Device reports after the last activation. The section "The Recovery Agent
/// sequence" in `docs/src/design/ocp-recovery-agent.md` draws the phases of
/// the sequence.
///
/// `new` borrows a `&dyn RecoveryImageSource` without a `Sync` bound, so
/// `RecoverySequence` is not `Send`, and the task that creates the sequence
/// steps the sequence.
///
/// [`RecoverySequence::step`] makes 1 register access per call and returns
/// without waiting, so the caller decides how long to wait after
/// [`SequenceProgress::Waiting`] and when to stop calling `step`.
///
/// # Examples
///
/// The caller builds the sequence with [`RecoverySequence::new`], then makes
/// steps until a step returns [`SequenceProgress::Done`]. The function `run`
/// in the example returns `Ok(Some(outcome))` when a step ends the sequence,
/// `Err` with the first error that `step` returns, or `Ok(None)` when
/// `MAX_STEP_COUNT` steps did not end the sequence. After an error that does
/// not end the sequence, the caller calls `run` again, and `step` repeats the
/// access that failed. After an error that ends the sequence, every later
/// `step` returns [`SequenceError::SequenceEnded`].
///
/// ```
/// # use openprot_ocp_recovery_agent::{
/// #     RecoverySequence, RegisterAccess, SequenceError, SequenceOutcome,
/// #     SequenceProgress,
/// # };
/// /// The scratch length in bytes, which caps the length of each chunk.
/// const SCRATCH_BYTES: usize = 64;
/// /// The most steps `run` makes before it returns `None`.
/// const MAX_STEP_COUNT: u32 = 10_000;
///
/// fn run<R: RegisterAccess>(
///     sequence: &mut RecoverySequence<'_>,
///     regs: &mut R,
/// ) -> Result<Option<SequenceOutcome>, SequenceError<R::Error>> {
///     let mut scratch = [0u8; SCRATCH_BYTES];
///     for _ in 0..MAX_STEP_COUNT {
///         match sequence.step(regs, &mut scratch)? {
///             SequenceProgress::Done(outcome) => return Ok(Some(outcome)),
///             // A real caller waits before the next read.
///             SequenceProgress::Waiting(_) => {}
///             SequenceProgress::Continue | SequenceProgress::ChunkWritten(_) => {}
///         }
///     }
///     Ok(None)
/// }
/// ```
pub struct RecoverySequence<'a> {
    cms: ComponentMemorySpace,
    source: &'a dyn RecoveryImageSource,
    alignment: ImageSizeAlignment,
    cap: FifoChunkCap,
    limit: MaxActivationCount,
    phase: Phase<'a>,
    activation_count: ActivationCount,
    max_response_time: Option<MaxResponseTime>,
}

impl<'a> RecoverySequence<'a> {
    // ========================================================================
    // Required capabilities
    // ========================================================================

    /// The `PROT_CAP` bit that the first `PROT_CAP` read requires:
    /// [`Capabilities::DEVICE_STATUS`] (bit 4), because the sequence reads the
    /// state of the Device and each protocol error from `DEVICE_STATUS`.
    pub const CAPABILITIES_FOR_STATUS: Capabilities = Capabilities::DEVICE_STATUS;

    /// The `PROT_CAP` bits that the second `PROT_CAP` read requires, after
    /// `DEVICE_STATUS` reports `RecoveryMode` and before the first
    /// `RECOVERY_CTRL` write:
    ///
    /// - [`Capabilities::PUSH_C_IMAGE_SUPPORT`] (bit 7): the Device takes a
    ///   pushed image.
    /// - [`Capabilities::FIFO_CMS_SUPPORT`] (bit 12): the Device serves the
    ///   FIFO that carries the image.
    ///
    /// The section "The Recovery Agent sequence" in
    /// `docs/src/design/ocp-recovery-agent.md` gives the reason for each bit
    /// and for the order of the checks.
    pub const CAPABILITIES_FOR_PUSH: Capabilities =
        Capabilities::FIFO_CMS_SUPPORT.union(Capabilities::PUSH_C_IMAGE_SUPPORT);

    // ========================================================================
    // Constructors
    // ========================================================================

    /// Prepares the sequence that pushes into `cms` the image `source`
    /// returns for each image index the Device requests, up to `limit`
    /// activations. The sequence passes `alignment` and `cap` to
    /// [`FifoImagePush::new`] for each image.
    ///
    /// [`RecoverySequence::step`] checks the size of each image at the
    /// request for the index and returns [`SequenceError::ImageSize`] for a
    /// size that [`FifoImagePush::new`] refuses, so `new` checks no size and
    /// returns `Self`.
    ///
    /// The sequence checks [`RecoverySequence::CAPABILITIES_FOR_PUSH`] only
    /// in the `PROT_CAP` read before the first image and pushes each further
    /// image without a new `PROT_CAP` read, also after an activation that
    /// resets the Device.
    ///
    /// While `source` returns [`ImageLookup::NotReady`], the step returns
    /// [`SequenceWait::ImageNotReady`].
    pub fn new(
        source: &'a dyn RecoveryImageSource,
        cms: ComponentMemorySpace,
        alignment: ImageSizeAlignment,
        cap: FifoChunkCap,
        limit: MaxActivationCount,
    ) -> Self {
        Self {
            cms,
            source,
            alignment,
            cap,
            limit,
            phase: Phase::ReadProtCap,
            activation_count: ActivationCount::NONE,
            max_response_time: None,
        }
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
    /// The doc comment of the private enum `Phase` in `recovery_sequence.rs`
    /// lists the access that each step makes and the phase that follows
    /// each result.
    ///
    /// The push uses `scratch` as [`FifoImagePush::step`] describes, and the
    /// other steps do not read or write `scratch`.
    ///
    /// # Errors
    ///
    /// `step` returns:
    ///
    /// - [`SequenceError::Register`]: an access outside the push fails, other
    ///   than the accesses that [`SequenceError::RegisterAtActivation`]
    ///   names. The docs of [`read_prot_cap`], [`read_device_status`] and
    ///   [`read_recovery_status`] name the responses that the Recovery Agent
    ///   refuses.
    /// - [`SequenceError::RegisterAtActivation`]: the `RECOVERY_CTRL` write
    ///   with the activation fails, or the `DEVICE_STATUS` read after that
    ///   write fails.
    /// - [`SequenceError::Push`]: a step of the push fails, with an error
    ///   that [`FifoImagePush::step`] lists.
    /// - [`SequenceError::Protocol`]: the Device reports a protocol error
    ///   after a `RECOVERY_CTRL` write.
    /// - [`SequenceError::MissingCapabilities`]: a `PROT_CAP` read lacks a
    ///   bit that the sequence requires.
    /// - [`SequenceError::NoImageForIndex`]: the [`RecoveryImageSource`]
    ///   returns [`ImageLookup::UnknownIndex`] for the requested index.
    /// - [`SequenceError::ImageSize`]: the [`RecoveryImageSource`] returns an
    ///   image whose size [`FifoImagePush::new`] refuses.
    /// - [`SequenceError::ActivationLimit`]: the Device requests an image
    ///   after as many activations as the [`MaxActivationCount`] limit allows.
    /// - [`SequenceError::SequenceEnded`]: an earlier step ended the
    ///   sequence.
    ///
    /// After an error the next step repeats the access that failed, except
    /// after [`SequenceError::MissingCapabilities`],
    /// [`SequenceError::Protocol`], [`SequenceError::NoImageForIndex`],
    /// [`SequenceError::ImageSize`], [`SequenceError::ActivationLimit`], a
    /// [`SequenceError::Push`] that ends the push,
    /// [`SequenceError::RegisterAtActivation`], and a
    /// [`SequenceError::Register`] from the `DEVICE_STATUS` read after a
    /// `RECOVERY_CTRL` write without the activation. These errors end the
    /// sequence, and every later step returns
    /// [`SequenceError::SequenceEnded`].
    ///
    /// After [`SequenceError::RegisterAtActivation`], the sequence cannot tell
    /// whether the Device applied the activation write, and
    /// [`RecoverySequence::activation_count`] keeps the count from before the
    /// write.
    ///
    /// After [`SequenceError::NoImageForIndex`], [`SequenceError::ImageSize`]
    /// or [`SequenceError::ActivationLimit`], a second step would read the
    /// same request and return the same error, because the image for the
    /// index, the image size and the activation count stay the same.
    ///
    /// The section "The Recovery Agent sequence" in
    /// `docs/src/design/ocp-recovery-agent.md` gives the reasons for the
    /// errors that the paragraphs above do not explain.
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
            S::DeviceHealthy | S::RunningRecoveryImage => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceHealthy))
            }
            S::RecoveryMode(_) => Ok(self.advance(Phase::ReadProtCapForPush)),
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
        let bytes = RecoveryCtrl::agent_write(
            self.cms,
            RecoveryImageSelection::UseRecoveryImageFromCms,
            activation,
        );
        if let Err(error) = write_register(regs, RecoveryCommand::RecoveryCtrl, &bytes) {
            return Err(match activation {
                RecoveryImageActivation::DoNotActivateRecoveryImage => error.into(),
                RecoveryImageActivation::ActivateRecoveryImage => {
                    self.end_with_error(SequenceError::RegisterAtActivation(error))
                }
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
            Err(error) => {
                return Err(self.end_with_error(match activation {
                    RecoveryImageActivation::DoNotActivateRecoveryImage => error.into(),
                    RecoveryImageActivation::ActivateRecoveryImage => {
                        SequenceError::RegisterAtActivation(error)
                    }
                }))
            }
        };
        let error = status.protocol_error();
        if error != ProtocolError::NoProtocolError {
            return Err(self.end_with_error(SequenceError::Protocol { activation, error }));
        }
        use ReportedState as S;
        let next = match activation {
            RecoveryImageActivation::DoNotActivateRecoveryImage => Phase::WaitForRecoveryStatus,
            RecoveryImageActivation::ActivateRecoveryImage => {
                self.activation_count = self.activation_count.next();
                Phase::ActivateReadRecoveryStatus
            }
        };
        match status.reported() {
            state @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceFailed { state }))
            }
            // Only the write before the first push carries
            // `DoNotActivateRecoveryImage`, so the Recovery Agent has pushed
            // no image yet.
            S::DeviceHealthy | S::RunningRecoveryImage
                if activation == RecoveryImageActivation::DoNotActivateRecoveryImage =>
            {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceHealthy))
            }
            S::StatusPending
            | S::DeviceHealthy
            | S::DeviceError
            | S::RecoveryMode(_)
            | S::RecoveryPending(_)
            | S::RunningRecoveryImage => Ok(self.advance(next)),
        }
    }

    fn wait_for_recovery_status<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<SequenceProgress, SequenceError<R::Error>> {
        match read_recovery_status(regs)? {
            (DeviceRecoveryStatus::AwaitingRecoveryImage, index) => self.select_image(index),
            // Before the first activation, the sequence waits on
            // `RecoverySuccessful` and on a failure state, as `ActivationCount`
            // describes.
            (DeviceRecoveryStatus::RecoverySuccessful, _)
                if self.activation_count != ActivationCount::NONE =>
            {
                Ok(self.end_with_outcome(SequenceOutcome::Recovered))
            }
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

    /// Starts the push of the image for `index`. `select_image` checks the
    /// [`MaxActivationCount`] limit before the lookup, so a request after the
    /// limit ends the sequence also while the [`RecoveryImageSource`] returns
    /// [`ImageLookup::NotReady`]. While the source returns `NotReady`, the
    /// phase stays, so the next step reads `RECOVERY_STATUS` again.
    fn select_image<E>(
        &mut self,
        index: RecoveryImageIndex,
    ) -> Result<SequenceProgress, SequenceError<E>> {
        if self.activation_count.get() >= self.limit.get() {
            return Err(self.end_with_error(SequenceError::ActivationLimit(index)));
        }
        let push = match self.source.image(index) {
            ImageLookup::Ready(image) => {
                FifoImagePush::new(image, self.cms, self.alignment, self.cap)
                    .map_err(|error| SequenceError::ImageSize { index, error })
            }
            ImageLookup::NotReady => {
                return Ok(SequenceProgress::Waiting(SequenceWait::ImageNotReady(
                    index,
                )))
            }
            ImageLookup::UnknownIndex => Err(SequenceError::NoImageForIndex(index)),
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
            state @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceFailed { state }))
            }
            state @ (S::StatusPending
            | S::DeviceHealthy
            | S::DeviceError
            | S::RecoveryMode(_)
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
            (DeviceRecoveryStatus::RecoverySuccessful, _) => {
                Ok(self.end_with_outcome(SequenceOutcome::Recovered))
            }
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
            S::DeviceHealthy | S::RunningRecoveryImage => {
                Ok(self.end_with_outcome(SequenceOutcome::Recovered))
            }
            state @ (S::BootFailure(_) | S::FatalError) => {
                Ok(self.end_with_outcome(SequenceOutcome::DeviceFailed { state }))
            }
            S::RecoveryMode(_) => Ok(self.advance(Phase::WaitForRecoveryStatus)),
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
mod tests;
