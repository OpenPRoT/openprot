// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The push of 1 image through the FIFO of OCP Secure Firmware Recovery,
//! version 1.2, section 8.2.5.

use core::num::NonZeroU32;

use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, FifoEntryCount, FifoRegionAccess, FifoRegionType, FifoReset, FifoSize,
    FifoStatusBits, IndirectFifoCtrl, IndirectFifoStatus, MaxTransferSize, ProtocolError,
};
use openprot_ocp_recovery_api::RecoveryCommand;
use util_io::{ByteReadError, ByteSource};

use crate::register_access::{read_register, write_register};
use crate::{read_device_status, AgentError, RegisterAccess};

/// The alignment in FIFO entries that the Device requires for an image
/// size: the size is a whole multiple of the alignment.
///
/// The spec gives the Device no field to report an alignment, so the caller
/// passes the alignment the Device documents. [`ImageSizeAlignment::ENTRY`]
/// accepts every size of whole entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSizeAlignment(NonZeroEntryCount);

impl ImageSizeAlignment {
    /// 1 entry, the "4B unit" of OCP Secure Firmware Recovery section 9.2.
    pub const ENTRY: Self = Self(NonZeroEntryCount(NonZeroU32::MIN));

    /// An alignment of `entry_count` FIFO entries. [`FifoImagePush::new`]
    /// divides the image size by the alignment, so
    /// `ImageSizeAlignment::new` returns `None` for 0 entries.
    pub const fn new(entry_count: FifoEntryCount) -> Option<Self> {
        match NonZeroEntryCount::new(entry_count) {
            Some(entry_count) => Some(Self(entry_count)),
            None => None,
        }
    }

    /// Whether `size` is a whole multiple of the alignment.
    const fn divides(self, size: FifoEntryCount) -> bool {
        self.0.divides(size)
    }
}

/// A count of FIFO entries above 0: an image size alignment, or the largest
/// chunk that the `INDIRECT_FIFO_STATUS` read before a chunk write allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct NonZeroEntryCount(NonZeroU32);

impl NonZeroEntryCount {
    /// `entry_count` entries, or `None` for 0 entries.
    const fn new(entry_count: FifoEntryCount) -> Option<Self> {
        // `Option::map` is not const, so the match wraps the value.
        match NonZeroU32::new(entry_count.get()) {
            Some(entry_count) => Some(Self(entry_count)),
            None => None,
        }
    }

    const fn entry_count(self) -> FifoEntryCount {
        FifoEntryCount::new(self.0.get())
    }

    /// Whether `entry_count` is a whole multiple of `self`.
    const fn divides(self, entry_count: FifoEntryCount) -> bool {
        entry_count.get().is_multiple_of(self.0.get())
    }
}

/// Whether [`FifoImagePush`] caps a chunk at
/// [`IndirectFifoStatus::usable_capacity`] or writes chunks that each fill
/// the FIFO.
///
/// In an empty FIFO a chunk of the whole FIFO size advances the write index
/// to the read index, so the Device NACKs that chunk, as
/// [`RegisterAccess::write`] describes. If a Device reads the FIFO only once
/// the FIFO is full, a capped chunk stays in the FIFO and the push waits for
/// the empty bit until the caller stops stepping, so such a Device needs
/// [`FifoChunkCap::FifoSize`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FifoChunkCap {
    /// A chunk holds at most the usable capacity of the FIFO.
    #[default]
    UsableCapacity,
    /// Every chunk fills an empty FIFO, for a Device that reads the FIFO only
    /// once the FIFO is full.
    ///
    /// The FIFO size comes from `INDIRECT_FIFO_STATUS`, and
    /// [`FifoImagePush::new`] makes no register access, so `new` checks the
    /// image size only against the [`ImageSizeAlignment`] the caller passes.
    /// Before each chunk write, [`FifoImagePush::step`] checks the rest of the
    /// image, the max transfer size and the scratch buffer against the FIFO
    /// size, and the `# Errors` section of `step` lists the checks. On SMBus
    /// the scratch buffer holds at most
    /// [`SMBUS_MAX_DATA_PAYLOAD`](openprot_ocp_recovery_api::SMBUS_MAX_DATA_PAYLOAD)
    /// bytes, so `step` returns [`FifoPushError::ScratchBelowFifoSize`] for a
    /// larger FIFO.
    FifoSize,
}

/// An image size in bytes that [`FifoImagePush::new`] refuses. The `# Errors`
/// section of `FifoImagePush::new` lists the refused sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSizeError(u64);

impl ImageSizeError {
    /// The refused image size in bytes, not entries, because a refused size
    /// can end inside a FIFO entry.
    pub const fn size_in_bytes(self) -> u64 {
        self.0
    }
}

impl core::fmt::Display for ImageSizeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "image size of {} bytes refused", self.0)
    }
}

impl core::error::Error for ImageSizeError {}

/// Why a step of [`FifoImagePush`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FifoPushError<E> {
    /// A register access failed. The [`AgentError`] says why.
    Register(AgentError<E>),
    /// The Device reported a protocol error in `DEVICE_STATUS` after the
    /// write to `command`.
    Protocol {
        /// The command the Recovery Agent wrote.
        command: RecoveryCommand,
        /// `DEVICE_STATUS` byte 1 from the response of the Device.
        error: ProtocolError,
    },
    /// `INDIRECT_FIFO_CTRL` reads back a different component memory space
    /// from the space the Recovery Agent wrote.
    CmsMismatch {
        /// The component memory space the Recovery Agent wrote.
        written: ComponentMemorySpace,
        /// The component memory space in the response of the Device.
        read_back: ComponentMemorySpace,
    },
    /// `INDIRECT_FIFO_CTRL` reads back the component memory space the
    /// Recovery Agent wrote and a different image size.
    ImageSizeMismatch {
        /// The image size the Recovery Agent wrote.
        written_size: FifoEntryCount,
        /// The image size in the response of the Device.
        read_back_size: FifoEntryCount,
    },
    /// `INDIRECT_FIFO_STATUS` reports a region type that the Recovery Agent
    /// does not write: [`FifoRegionType::access`] returns
    /// [`FifoRegionAccess::ReadOnly`] or [`FifoRegionAccess::Unsupported`].
    RegionNotWritable(FifoRegionType),
    /// `INDIRECT_FIFO_STATUS` reports a max transfer size of 0 entries, so
    /// no `INDIRECT_FIFO_DATA` write can carry a chunk.
    ZeroMaxTransferSize,
    /// With [`FifoChunkCap::UsableCapacity`], `INDIRECT_FIFO_STATUS` reports a
    /// FIFO size that leaves a usable capacity of 0 entries, so no chunk
    /// fits.
    ZeroUsableCapacity,
    /// With [`FifoChunkCap::FifoSize`], `INDIRECT_FIFO_STATUS` reports a FIFO
    /// size of 0 entries, so no chunk fits.
    ZeroFifoSize,
    /// With [`FifoChunkCap::FifoSize`], `INDIRECT_FIFO_STATUS` reports a max
    /// transfer size below the FIFO size, so no `INDIRECT_FIFO_DATA` write
    /// can fill the FIFO.
    MaxTransferSizeBelowFifoSize {
        /// The max transfer size the Device reports.
        max_transfer_size: MaxTransferSize,
        /// The FIFO size the Device reports.
        fifo_size: FifoSize,
    },
    /// With [`FifoChunkCap::FifoSize`], the entries of the image that the push
    /// has not written are not a whole multiple of the FIFO size, so the
    /// last chunk would not fill the FIFO.
    ImageNotFifoMultiple {
        /// How many entries of the image the push has not written.
        remaining_entry_count: FifoEntryCount,
        /// The FIFO size the Device reports.
        fifo_size: FifoSize,
    },
    /// The scratch buffer holds less than 1 FIFO entry.
    ScratchTooShort,
    /// With [`FifoChunkCap::FifoSize`], the scratch buffer holds less than the
    /// FIFO size.
    ScratchBelowFifoSize,
    /// The image source failed a read.
    ImageRead(ByteReadError),
    /// The push ended after an earlier step failed.
    PushFailed,
}

impl<E> From<AgentError<E>> for FifoPushError<E> {
    fn from(error: AgentError<E>) -> Self {
        Self::Register(error)
    }
}

impl<E> From<ByteReadError> for FifoPushError<E> {
    fn from(error: ByteReadError) -> Self {
        Self::ImageRead(error)
    }
}

impl<E: core::fmt::Display> core::fmt::Display for FifoPushError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Register(error) => core::fmt::Display::fmt(error, f),
            Self::Protocol { command, error } => {
                write!(
                    f,
                    "DEVICE_STATUS reported protocol error {error:?} after the {command:?} write"
                )
            }
            Self::CmsMismatch { written, read_back } => write!(
                f,
                "component memory space {} written, {} read back",
                written.get(),
                read_back.get()
            ),
            Self::ImageSizeMismatch {
                written_size,
                read_back_size,
            } => write!(
                f,
                "image size of {} entries written, {} read back",
                written_size.get(),
                read_back_size.get()
            ),
            Self::RegionNotWritable(region) => {
                write!(f, "region type {region:?} is not writable")
            }
            Self::ZeroMaxTransferSize => f.write_str("max transfer size of 0 entries"),
            Self::ZeroUsableCapacity => f.write_str("usable FIFO capacity of 0 entries"),
            Self::ZeroFifoSize => f.write_str("FIFO size of 0 entries"),
            Self::MaxTransferSizeBelowFifoSize {
                max_transfer_size,
                fifo_size,
            } => write!(
                f,
                "max transfer size of {} entries below the FIFO size of {} entries",
                max_transfer_size.entry_count.get(),
                fifo_size.entry_count.get()
            ),
            Self::ImageNotFifoMultiple {
                remaining_entry_count,
                fifo_size,
            } => write!(
                f,
                "{} image entries left, not a whole multiple of the FIFO size of {} entries",
                remaining_entry_count.get(),
                fifo_size.entry_count.get()
            ),
            Self::ScratchTooShort => f.write_str("scratch buffer shorter than 1 FIFO entry"),
            Self::ScratchBelowFifoSize => f.write_str("scratch buffer shorter than the FIFO size"),
            Self::ImageRead(error) => write!(f, "image read failed: {error}"),
            Self::PushFailed => f.write_str("the push ended after an earlier step failed"),
        }
    }
}

impl<E: core::fmt::Debug + core::fmt::Display> core::error::Error for FifoPushError<E> {}

/// What a step of [`FifoImagePush`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FifoPushProgress {
    /// The access succeeded, and the next step makes the next access.
    Continue,
    /// The step wrote a chunk to `INDIRECT_FIFO_DATA`. The field holds the
    /// length of the chunk in FIFO entries.
    ///
    /// The `DEVICE_STATUS` read of the next step reports whether the Device
    /// took the chunk, so the sum of the `ChunkWritten` lengths can exceed
    /// [`FifoImagePush::pushed_entry_count`].
    ChunkWritten(FifoEntryCount),
    /// The step read a state that the push waits to change. The caller
    /// decides how long to wait before the next step, which repeats the
    /// read.
    Waiting(FifoPushWait),
    /// The `DEVICE_STATUS` read after the last chunk reports no protocol
    /// error.
    ///
    /// The Device may still hold the last chunk in the FIFO. After the caller
    /// writes the activation to `RECOVERY_CTRL`,
    /// [`read_recovery_status`](crate::read_recovery_status) reports the
    /// recovery state, such as `RecoverySuccessful` or
    /// `RecoveryImageAuthenticationError`.
    Pushed,
}

/// The state that a step of [`FifoImagePush`] read and waits to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FifoPushWait {
    /// `INDIRECT_FIFO_CTRL` reads back the reset byte still set, so the
    /// Device has not reset the FIFO indices after the
    /// `INDIRECT_FIFO_CTRL` write.
    FifoResetPending,
    /// `INDIRECT_FIFO_STATUS` reads the empty bit clear, so the FIFO holds
    /// entries the Device has not read yet.
    FifoNotEmpty,
}

/// A write whose protocol error the next `DEVICE_STATUS` read checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingWrite {
    /// `INDIRECT_FIFO_CTRL` with the FIFO reset and the image size.
    IndirectFifoCtrl,
    /// A chunk of `entry_count` FIFO entries to `INDIRECT_FIFO_DATA`.
    Chunk { entry_count: FifoEntryCount },
}

impl PendingWrite {
    const fn command(self) -> RecoveryCommand {
        match self {
            Self::IndirectFifoCtrl => RecoveryCommand::IndirectFifoCtrl,
            Self::Chunk { .. } => RecoveryCommand::IndirectFifoData,
        }
    }
}

/// The access the next [`FifoImagePush::step`] makes, or the end of the push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    WriteIndirectFifoCtrl,
    ReadIndirectFifoCtrl,
    ReadIndirectFifoStatus,
    WriteChunk { chunk_limit: NonZeroEntryCount },
    ReadDeviceStatus(PendingWrite),
    Failed,
    Pushed,
}

/// The push of 1 image into a component memory space, from the
/// `INDIRECT_FIFO_CTRL` write to the `DEVICE_STATUS` read after the last
/// chunk.
///
/// [`FifoImagePush::step`] makes 1 register access per call and returns
/// without waiting. After each write the next step reads `DEVICE_STATUS`,
/// because a write gets no response and the protocol error in byte 1 is the
/// only report of a write the Device ACKs and then refuses. After
/// [`FifoPushProgress::Pushed`] every step returns `Pushed` and makes no
/// access.
///
/// A write that `DEVICE_STATUS` reports as refused, a failed `DEVICE_STATUS`
/// read after a write and a failed chunk write end the push, and every later
/// step returns [`FifoPushError::PushFailed`] without an access. The Device
/// clears the protocol error when the Device sends the `DEVICE_STATUS`
/// response, so a second read after a failed read can report no error for a
/// refused write. The Device may have stored the chunk of a failed chunk write,
/// so a second write could store the chunk twice.
///
/// The first `DEVICE_STATUS` read follows the `INDIRECT_FIFO_CTRL` write. A
/// protocol error that the Device set before the push ends the push at that
/// read, with [`FifoPushError::Protocol`] for `INDIRECT_FIFO_CTRL`. The caller
/// reads `DEVICE_STATUS` before the first step to clear the protocol error.
///
/// After any other error the next step repeats the failed step. After a
/// [`FifoPushError::CmsMismatch`] or a [`FifoPushError::ImageSizeMismatch`] the
/// next step reads `INDIRECT_FIFO_CTRL` again without a second write, so the
/// push stays at the readback until the Device reports the values the Recovery
/// Agent wrote or the caller stops stepping.
///
/// The repeated step can succeed after a failed `INDIRECT_FIFO_CTRL` write, a
/// failed `INDIRECT_FIFO_CTRL` or `INDIRECT_FIFO_STATUS` read and a failed
/// image read. [`FifoPushError::ScratchTooShort`] and
/// [`FifoPushError::ScratchBelowFifoSize`] repeat until the caller passes a
/// longer `scratch`. The errors about a field of `INDIRECT_FIFO_CTRL` or
/// `INDIRECT_FIFO_STATUS` repeat until the Device reports another value.
///
/// `step` makes the next access without a count of the steps before it, so
/// the caller bounds the steps or the time. Without the bound, a Device that
/// never clears the reset byte or never empties the FIFO keeps the push at the
/// same read.
///
/// # Examples
///
/// [`FifoImagePush::new`] checks the image size before any register access.
/// The caller then makes steps until a step returns
/// [`FifoPushProgress::Pushed`] or an error, and bounds the step count.
///
/// ```
/// use openprot_ocp_recovery_agent::{
///     FifoChunkCap, FifoImagePush, FifoPushError, FifoPushProgress,
///     ImageSizeAlignment, ImageSizeError, RegisterAccess, read_device_status,
/// };
/// use openprot_ocp_recovery_api::regs::ComponentMemorySpace;
/// use util_io::ByteSource;
///
/// /// The longest chunk the caller writes in 1 access, in bytes.
/// const SCRATCH_BYTES: usize = 64;
/// /// The most steps the caller makes before it stops the push.
/// const MAX_STEP_COUNT: u32 = 10_000;
///
/// /// How `run_push` ended.
/// enum PushEnd {
///     /// A step returned `Pushed`.
///     Pushed,
///     /// `MAX_STEP_COUNT` steps did not end the push.
///     OutOfSteps,
/// }
///
/// /// Prepares the push of `image` into component memory space 0.
/// fn prepare_push(
///     image: &dyn ByteSource,
/// ) -> Result<FifoImagePush<'_>, ImageSizeError> {
///     FifoImagePush::new(
///         image,
///         ComponentMemorySpace::new(0),
///         ImageSizeAlignment::ENTRY,
///         FifoChunkCap::UsableCapacity,
///     )
/// }
///
/// /// Makes steps of `push` until the push ends or the steps run out.
/// fn run_push<R: RegisterAccess>(
///     push: &mut FifoImagePush<'_>,
///     regs: &mut R,
/// ) -> Result<PushEnd, FifoPushError<R::Error>> {
///     // The read clears a protocol error that the Device set before the
///     // push, which the first step would report as a refused write.
///     read_device_status(regs)?;
///     let mut scratch = [0u8; SCRATCH_BYTES];
///     for _ in 0..MAX_STEP_COUNT {
///         match push.step(regs, &mut scratch)? {
///             FifoPushProgress::Pushed => return Ok(PushEnd::Pushed),
///             // The next step repeats the read. A real caller waits first,
///             // for example on a timer.
///             FifoPushProgress::Waiting(_) => {}
///             FifoPushProgress::Continue
///             | FifoPushProgress::ChunkWritten(_) => {}
///         }
///     }
///     Ok(PushEnd::OutOfSteps)
/// }
/// ```
pub struct FifoImagePush<'a> {
    image: &'a dyn ByteSource,
    cms: ComponentMemorySpace,
    size: FifoEntryCount,
    cap: FifoChunkCap,
    phase: Phase,
    pushed_entry_count: FifoEntryCount,
}

impl<'a> FifoImagePush<'a> {
    /// Prepares the push of `image` into `cms`, with chunks that `cap`
    /// bounds.
    ///
    /// # Errors
    ///
    /// `new` returns [`ImageSizeError`] with the image length for:
    ///
    /// - [`ByteSource::len`]: a length of 0 bytes.
    /// - [`FifoEntryCount`]: a length that ends inside a FIFO entry, or an
    ///   entry count past the 32-bit image size of `INDIRECT_FIFO_CTRL`.
    /// - [`ImageSizeAlignment`]: an entry count that is not a whole multiple
    ///   of `alignment`.
    pub fn new(
        image: &'a dyn ByteSource,
        cms: ComponentMemorySpace,
        alignment: ImageSizeAlignment,
        cap: FifoChunkCap,
    ) -> Result<Self, ImageSizeError> {
        let len = image.len();
        let Some(size) = FifoEntryCount::from_bytes_exact(len) else {
            return Err(ImageSizeError(len));
        };
        if size.get() == 0 || !alignment.divides(size) {
            return Err(ImageSizeError(len));
        }
        Ok(Self {
            image,
            cms,
            size,
            cap,
            phase: Phase::WriteIndirectFifoCtrl,
            pushed_entry_count: FifoEntryCount::new(0),
        })
    }

    /// The count of FIFO entries that the Device took so far.
    /// After each chunk write, `FifoImagePush` reads `DEVICE_STATUS` and adds
    /// the entries of the chunk only when the read reports
    /// [`ProtocolError::NoProtocolError`].
    ///
    /// After an error that ends the push, the Device may hold more entries
    /// than `pushed_entry_count`, so the caller cannot resume the push at
    /// `pushed_entry_count`. A new push writes `INDIRECT_FIFO_CTRL` again,
    /// which requests the FIFO reset, and starts at the first entry of the
    /// image.
    pub fn pushed_entry_count(&self) -> FifoEntryCount {
        self.pushed_entry_count
    }

    /// `true` after a step returned an error that ended the push. Every later
    /// step then makes no register access and returns
    /// [`FifoPushError::PushFailed`].
    pub(crate) fn has_failed(&self) -> bool {
        matches!(self.phase, Phase::Failed)
    }

    /// Makes the next register access of the push.
    ///
    /// `scratch` holds a chunk between the image read and the FIFO write. With
    /// [`FifoChunkCap::UsableCapacity`], a chunk is the shortest of
    /// `scratch.len()`, the max transfer size the Device reports, the usable
    /// capacity of the FIFO and the rest of the image, rounded down to whole
    /// entries. With [`FifoChunkCap::FifoSize`], every chunk fills the FIFO.
    /// The max transfer size of the Device can exceed the write limit of the
    /// transport, such as
    /// [`SMBUS_MAX_DATA_PAYLOAD`](openprot_ocp_recovery_api::SMBUS_MAX_DATA_PAYLOAD)
    /// on SMBus, so the caller passes a `scratch` no longer than
    /// [`RegisterAccess::MAX_WRITE_PAYLOAD_BYTES`].
    ///
    /// # Errors
    ///
    /// `step` returns:
    ///
    /// - [`FifoPushError::Register`]: an access fails, or the Recovery Agent
    ///   refuses the response. The [`AgentError`] says which.
    /// - [`FifoPushError::Protocol`]: the `DEVICE_STATUS` read after a write
    ///   reports a protocol error.
    /// - [`FifoPushError::CmsMismatch`]: `INDIRECT_FIFO_CTRL` reads back a
    ///   component memory space the Recovery Agent did not write.
    /// - [`FifoPushError::ImageSizeMismatch`]: `INDIRECT_FIFO_CTRL` reads back
    ///   an image size the Recovery Agent did not write.
    /// - [`FifoPushError::RegionNotWritable`]: `INDIRECT_FIFO_STATUS` reports a
    ///   region type that the Recovery Agent does not write.
    /// - [`FifoPushError::ZeroMaxTransferSize`]:
    ///   `INDIRECT_FIFO_STATUS` reports a max transfer size of 0 entries.
    /// - [`FifoPushError::ZeroUsableCapacity`]:
    ///   with [`FifoChunkCap::UsableCapacity`], the FIFO size leaves no usable
    ///   entry.
    /// - [`FifoPushError::ZeroFifoSize`]: with [`FifoChunkCap::FifoSize`], the
    ///   FIFO size is 0 entries.
    /// - [`FifoPushError::MaxTransferSizeBelowFifoSize`]:
    ///   with [`FifoChunkCap::FifoSize`], the max transfer size is below the
    ///   FIFO size.
    /// - [`FifoPushError::ImageNotFifoMultiple`]:
    ///   with [`FifoChunkCap::FifoSize`], the rest of the image is not a whole
    ///   multiple of the FIFO size.
    /// - [`FifoPushError::ScratchTooShort`]: `scratch` holds less than 1 FIFO
    ///   entry.
    /// - [`FifoPushError::ScratchBelowFifoSize`]:
    ///   with [`FifoChunkCap::FifoSize`], `scratch` holds less than the FIFO
    ///   size.
    /// - [`FifoPushError::ImageRead`]: the image source fails the read of the
    ///   next chunk.
    /// - [`FifoPushError::PushFailed`]: the push ended after an earlier step
    ///   failed.
    ///
    /// The doc of [`FifoImagePush`] names the errors that end the push.
    pub fn step<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        scratch: &mut [u8],
    ) -> Result<FifoPushProgress, FifoPushError<R::Error>> {
        match self.phase {
            Phase::WriteIndirectFifoCtrl => self.write_indirect_fifo_ctrl(regs),
            Phase::ReadIndirectFifoCtrl => self.read_indirect_fifo_ctrl(regs),
            Phase::ReadIndirectFifoStatus => self.read_indirect_fifo_status(regs),
            Phase::WriteChunk { chunk_limit } => self.write_chunk(regs, scratch, chunk_limit),
            Phase::ReadDeviceStatus(pending) => self.check_device_status(regs, pending),
            Phase::Failed => Err(FifoPushError::PushFailed),
            Phase::Pushed => Ok(FifoPushProgress::Pushed),
        }
    }

    fn write_indirect_fifo_ctrl<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<FifoPushProgress, FifoPushError<R::Error>> {
        let bytes = IndirectFifoCtrl::agent_write(self.cms, FifoReset::Reset, self.size);
        write_register(regs, RecoveryCommand::IndirectFifoCtrl, &bytes)?;
        Ok(self.advance(Phase::ReadDeviceStatus(PendingWrite::IndirectFifoCtrl)))
    }

    fn read_indirect_fifo_ctrl<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<FifoPushProgress, FifoPushError<R::Error>> {
        let ctrl = read_register::<IndirectFifoCtrl, _>(regs)?;
        if ctrl.cms() != self.cms {
            return Err(FifoPushError::CmsMismatch {
                written: self.cms,
                read_back: ctrl.cms(),
            });
        }
        if ctrl.image_size() != self.size {
            return Err(FifoPushError::ImageSizeMismatch {
                written_size: self.size,
                read_back_size: ctrl.image_size(),
            });
        }
        // The spec marks the reset byte "Write 1, Device Clears", and
        // `step` reads the cleared reset byte as the report that the Device
        // has reset the FIFO indices.
        if ctrl.reset_requested() {
            return Ok(FifoPushProgress::Waiting(FifoPushWait::FifoResetPending));
        }
        Ok(self.advance(Phase::ReadIndirectFifoStatus))
    }

    /// Checks the region type, the max transfer size and the FIFO size
    /// before the empty bit, so the step returns an error, not
    /// [`FifoPushProgress::Waiting`], for a region the Recovery Agent does not
    /// write, a chunk limit of 0 entries, or a FIFO that a chunk with
    /// [`FifoChunkCap::FifoSize`] would not fill.
    fn read_indirect_fifo_status<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<FifoPushProgress, FifoPushError<R::Error>> {
        let status = read_register::<IndirectFifoStatus, _>(regs)?;
        let region = status.region_type();
        match region.access() {
            FifoRegionAccess::WriteOnly => {}
            FifoRegionAccess::ReadOnly | FifoRegionAccess::Unsupported => {
                return Err(FifoPushError::RegionNotWritable(region));
            }
        }
        let max_transfer_limit = NonZeroEntryCount::new(status.max_transfer_size().entry_count)
            .ok_or(FifoPushError::ZeroMaxTransferSize)?;
        let chunk_limit = match self.cap {
            FifoChunkCap::UsableCapacity => NonZeroEntryCount::new(status.usable_capacity())
                .ok_or(FifoPushError::ZeroUsableCapacity)?
                .min(max_transfer_limit),
            FifoChunkCap::FifoSize => self.fifo_size_limit(&status, max_transfer_limit)?,
        };
        if !status.status().contains(FifoStatusBits::EMPTY) {
            return Ok(FifoPushProgress::Waiting(FifoPushWait::FifoNotEmpty));
        }
        Ok(self.advance(Phase::WriteChunk { chunk_limit }))
    }

    /// The chunk limit with [`FifoChunkCap::FifoSize`]: the FIFO size, after
    /// the checks that every chunk of the rest of the image fills the FIFO.
    /// `read_indirect_fifo_status` runs before every chunk, so the checks cover
    /// a Device that reports a different FIFO size during the push.
    fn fifo_size_limit<E>(
        &self,
        status: &IndirectFifoStatus,
        max_transfer_limit: NonZeroEntryCount,
    ) -> Result<NonZeroEntryCount, FifoPushError<E>> {
        let fifo_size = status.fifo_size();
        let chunk_limit =
            NonZeroEntryCount::new(fifo_size.entry_count).ok_or(FifoPushError::ZeroFifoSize)?;
        if max_transfer_limit < chunk_limit {
            return Err(FifoPushError::MaxTransferSizeBelowFifoSize {
                max_transfer_size: status.max_transfer_size(),
                fifo_size,
            });
        }
        let remaining_entry_count = self.remaining_entry_count();
        if !chunk_limit.divides(remaining_entry_count) {
            return Err(FifoPushError::ImageNotFifoMultiple {
                remaining_entry_count,
                fifo_size,
            });
        }
        Ok(chunk_limit)
    }

    fn write_chunk<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        scratch: &mut [u8],
        chunk_limit: NonZeroEntryCount,
    ) -> Result<FifoPushProgress, FifoPushError<R::Error>> {
        let entry_count = self
            .chunk_entry_count(chunk_limit, scratch.len())
            .ok_or(FifoPushError::ScratchTooShort)?;
        // `chunk_entry_count` keeps the chunk within `scratch`, so the
        // conversion and the slice succeed. The errors keep `step` free of a
        // panic.
        let len = usize::try_from(entry_count.size_in_bytes())
            .map_err(|_| FifoPushError::ScratchTooShort)?;
        let chunk = scratch
            .get_mut(..len)
            .ok_or(FifoPushError::ScratchTooShort)?;
        // `fifo_size_limit` checked that the max transfer size is at least
        // the FIFO size and that the rest of the image is a whole multiple of
        // the FIFO size, so with `FifoChunkCap::FifoSize` only `scratch` can
        // make a chunk shorter than the limit.
        if self.cap == FifoChunkCap::FifoSize && entry_count < chunk_limit.entry_count() {
            return Err(FifoPushError::ScratchBelowFifoSize);
        }
        self.image
            .read_at(self.pushed_entry_count.size_in_bytes(), chunk)?;
        if let Err(error) = write_register(regs, RecoveryCommand::IndirectFifoData, chunk) {
            return Err(self.fail(error.into()));
        }
        self.phase = Phase::ReadDeviceStatus(PendingWrite::Chunk { entry_count });
        Ok(FifoPushProgress::ChunkWritten(entry_count))
    }

    fn check_device_status<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        pending: PendingWrite,
    ) -> Result<FifoPushProgress, FifoPushError<R::Error>> {
        let status = match read_device_status(regs) {
            Ok(status) => status,
            Err(error) => return Err(self.fail(error.into())),
        };
        let error = status.protocol_error();
        if error != ProtocolError::NoProtocolError {
            let command = pending.command();
            return Err(self.fail(FifoPushError::Protocol { command, error }));
        }
        match pending {
            PendingWrite::IndirectFifoCtrl => Ok(self.advance(Phase::ReadIndirectFifoCtrl)),
            PendingWrite::Chunk { entry_count } => {
                // `chunk_entry_count` keeps a chunk within the rest of the
                // image, so the sum stays at most `size` and does not
                // saturate.
                self.pushed_entry_count = self.pushed_entry_count.saturating_add(entry_count);
                if self.pushed_entry_count < self.size {
                    Ok(self.advance(Phase::ReadIndirectFifoStatus))
                } else {
                    self.phase = Phase::Pushed;
                    Ok(FifoPushProgress::Pushed)
                }
            }
        }
    }

    fn advance(&mut self, next: Phase) -> FifoPushProgress {
        self.phase = next;
        FifoPushProgress::Continue
    }

    fn fail<E>(&mut self, error: FifoPushError<E>) -> FifoPushError<E> {
        self.phase = Phase::Failed;
        error
    }

    /// How many entries of the image the push has not written. In
    /// `ReadIndirectFifoStatus` and `WriteChunk`, `pushed_entry_count` is below
    /// `size`, so the subtraction leaves at least 1 and does not saturate:
    /// `new` refuses a size of 0, `read_indirect_fifo_ctrl` sets
    /// `ReadIndirectFifoStatus` with `pushed_entry_count` at 0, and
    /// `check_device_status` sets `ReadIndirectFifoStatus` only while
    /// `pushed_entry_count` is below `size`.
    fn remaining_entry_count(&self) -> FifoEntryCount {
        self.size.saturating_sub(self.pushed_entry_count)
    }

    /// Entries in the next chunk, or `None` if `scratch_len` leaves no room
    /// for 1 entry. The chunk holds only whole entries, because the FIFO
    /// indices count entries and a chunk that ended inside an entry would
    /// shift every later byte.
    fn chunk_entry_count(
        &self,
        chunk_limit: NonZeroEntryCount,
        scratch_len: usize,
    ) -> Option<FifoEntryCount> {
        let entry_count = self.remaining_entry_count().min(chunk_limit.entry_count());
        // `None` means the scratch buffer holds more entries than a
        // `FifoEntryCount` can count, so more than any chunk.
        let scratch_entry_count = match u64::try_from(scratch_len) {
            Ok(scratch_bytes) => FifoEntryCount::from_bytes_rounded_down(scratch_bytes),
            Err(_) => None,
        };
        let entry_count = match scratch_entry_count {
            Some(scratch_entry_count) => entry_count.min(scratch_entry_count),
            None => entry_count,
        };
        (entry_count.get() != 0).then_some(entry_count)
    }
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_api::regs::{ComponentMemorySpace, ReportedState, FIFO_ENTRY_BYTES};
    use openprot_ocp_recovery_api::ResponseError;
    use util_io::ByteReadError;

    use super::*;
    use crate::script::{
        self, fifo_size, indirect_fifo_ctrl_bytes, indirect_fifo_status_with, max_transfer_size,
        BrokenImage, BusFault, ExpectedRegisterAccess, FifoFill, ScriptedDevice, VecImage,
        FIFO_SIZE_ENTRY_COUNT,
    };

    /// The component memory space the tests push into.
    const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

    /// The max transfer size the scripted device reports.
    const MAX_TRANSFER_ENTRY_COUNT: u32 = 2;

    const ENTRY_BYTES: usize = FIFO_ENTRY_BYTES as usize;

    /// The bytes of `entry_count` FIFO entries.
    const fn entry_count_bytes(entry_count: u32) -> usize {
        entry_count as usize * ENTRY_BYTES
    }

    /// An image of 1 chunk of the max transfer size, then 1 entry.
    const IMAGE: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];

    const IMAGE_ENTRY_COUNT: u32 = (IMAGE.len() / ENTRY_BYTES) as u32;

    const _: () = assert!(IMAGE.len().is_multiple_of(ENTRY_BYTES));
    const _: () = assert!(IMAGE_ENTRY_COUNT == MAX_TRANSFER_ENTRY_COUNT + 1);

    /// The bytes of the first chunk of [`IMAGE`], a chunk of the max transfer
    /// size.
    const FIRST_CHUNK_BYTES: usize = entry_count_bytes(MAX_TRANSFER_ENTRY_COUNT);

    /// Room for the whole of [`IMAGE`], the largest chunk a test writes, so
    /// the scratch buffer caps no chunk unless a test passes a shorter one.
    const SCRATCH_BYTES: usize = IMAGE.len();

    /// Upper bound on the steps of a test, far above what a push of
    /// [`IMAGE`] needs.
    const MAX_STEP_COUNT: usize = 100;

    fn push_of(image: &dyn ByteSource) -> FifoImagePush<'_> {
        FifoImagePush::new(
            image,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::UsableCapacity,
        )
        .expect("the test image holds whole entries")
    }

    /// `FifoImagePush` reads only the protocol error and no state, so
    /// `device_status_read` passes `StatusPending`, the state that
    /// `DeviceStatus::status_pending` holds, and `error` to
    /// [`script::device_status`].
    fn device_status_read(error: ProtocolError) -> ExpectedRegisterAccess {
        script::device_status(ReportedState::StatusPending, error)
    }

    /// The `INDIRECT_FIFO_CTRL` readback of [`CMS`] and [`IMAGE_ENTRY_COUNT`]
    /// with the reset byte as given.
    fn indirect_fifo_ctrl_readback(reset: FifoReset) -> ExpectedRegisterAccess {
        ExpectedRegisterAccess::Read(
            RecoveryCommand::IndirectFifoCtrl,
            indirect_fifo_ctrl_bytes(CMS, reset, IMAGE_ENTRY_COUNT),
        )
    }

    fn indirect_fifo_status(fill: FifoFill) -> ExpectedRegisterAccess {
        indirect_fifo_status_with(
            fill,
            FifoRegionType::Code,
            fifo_size(FIFO_SIZE_ENTRY_COUNT),
            max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
        )
    }

    fn indirect_fifo_ctrl_write() -> ExpectedRegisterAccess {
        ExpectedRegisterAccess::Write(
            RecoveryCommand::IndirectFifoCtrl,
            indirect_fifo_ctrl_bytes(CMS, FifoReset::Reset, IMAGE_ENTRY_COUNT),
        )
    }

    fn first_chunk_write() -> ExpectedRegisterAccess {
        ExpectedRegisterAccess::Write(
            RecoveryCommand::IndirectFifoData,
            IMAGE[..FIRST_CHUNK_BYTES].to_vec(),
        )
    }

    /// The accesses before the first `INDIRECT_FIFO_STATUS` read: the
    /// `INDIRECT_FIFO_CTRL` write, the `DEVICE_STATUS` read without a
    /// protocol error, and the readback after the Device cleared the reset
    /// byte.
    fn indirect_fifo_ctrl_accesses() -> [ExpectedRegisterAccess; 3] {
        [
            indirect_fifo_ctrl_write(),
            device_status_read(ProtocolError::NoProtocolError),
            indirect_fifo_ctrl_readback(FifoReset::Idle),
        ]
    }

    /// 1 step of a push test.
    struct PushStep {
        /// The access the step makes, or `None` for a step without access.
        access: Option<ExpectedRegisterAccess>,
        /// The progress the step returns.
        progress: FifoPushProgress,
        /// The pushed entry count after the step.
        pushed_entry_count: u32,
    }

    /// A step that makes `access`.
    fn push_step(
        access: ExpectedRegisterAccess,
        progress: FifoPushProgress,
        pushed_entry_count: u32,
    ) -> PushStep {
        PushStep {
            access: Some(access),
            progress,
            pushed_entry_count,
        }
    }

    /// The steps of [`indirect_fifo_ctrl_accesses`]. Each step returns
    /// `Continue`, and the push has written no entry yet.
    fn indirect_fifo_ctrl_steps() -> impl Iterator<Item = PushStep> {
        indirect_fifo_ctrl_accesses()
            .into_iter()
            .map(|access| push_step(access, FifoPushProgress::Continue, 0))
    }

    /// Runs each step of `steps` on `push` and checks the progress and the
    /// pushed entry count after each step. `run_steps` fails the test when
    /// the push makes an access that `steps` does not list, or when the steps
    /// end before the push makes each access that `steps` lists.
    fn run_steps(push: &mut FifoImagePush<'_>, steps: &[PushStep]) {
        let mut device = ScriptedDevice::new(steps.iter().filter_map(|step| step.access.clone()));
        let mut scratch = [0u8; SCRATCH_BYTES];
        for (index, step) in steps.iter().enumerate() {
            let access = &step.access;
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Ok(step.progress),
                "step {index}: {access:?}"
            );
            assert_eq!(
                push.pushed_entry_count().get(),
                step.pushed_entry_count,
                "step {index}: {access:?}"
            );
        }
        device.assert_done();
    }

    /// The command and the accesses up to and including the write, for the
    /// `INDIRECT_FIFO_CTRL` write and for the first `INDIRECT_FIFO_DATA`
    /// write. The `INDIRECT_FIFO_DATA` write follows
    /// [`indirect_fifo_ctrl_accesses`] and a read of an empty FIFO.
    fn accesses_up_to_each_write() -> [(RecoveryCommand, Vec<ExpectedRegisterAccess>); 2] {
        let mut up_to_chunk = Vec::from(indirect_fifo_ctrl_accesses());
        up_to_chunk.extend([indirect_fifo_status(FifoFill::Empty), first_chunk_write()]);
        [
            (
                RecoveryCommand::IndirectFifoCtrl,
                vec![indirect_fifo_ctrl_write()],
            ),
            (RecoveryCommand::IndirectFifoData, up_to_chunk),
        ]
    }

    /// `read` with the last response byte cut off, and the error the push
    /// returns for the short response.
    fn short_read(read: ExpectedRegisterAccess) -> (ExpectedRegisterAccess, AgentError<BusFault>) {
        let ExpectedRegisterAccess::Read(command, mut response) = read else {
            unreachable!("short_read takes a read");
        };
        response.pop();
        let error = ResponseError::LengthMismatch {
            command,
            got: response.len(),
        };
        (
            ExpectedRegisterAccess::Read(command, response),
            AgentError::Response(error),
        )
    }

    /// Steps `push` until it reports [`FifoPushProgress::Pushed`] or returns an
    /// error, and returns the last result.
    fn run(
        push: &mut FifoImagePush<'_>,
        device: &mut ScriptedDevice,
    ) -> Result<FifoPushProgress, FifoPushError<BusFault>> {
        let mut scratch = [0u8; SCRATCH_BYTES];
        for _ in 0..MAX_STEP_COUNT {
            let result = push.step(device, &mut scratch);
            if matches!(result, Ok(FifoPushProgress::Pushed) | Err(_)) {
                return result;
            }
        }
        panic!("the push did not end within {MAX_STEP_COUNT} steps");
    }

    /// Steps `push` while the step returns [`FifoPushProgress::Continue`], and
    /// returns the first other result.
    fn step_past_continue(
        push: &mut FifoImagePush<'_>,
        device: &mut ScriptedDevice,
        scratch: &mut [u8],
    ) -> Result<FifoPushProgress, FifoPushError<BusFault>> {
        for _ in 0..MAX_STEP_COUNT {
            let result = push.step(device, scratch);
            if result != Ok(FifoPushProgress::Continue) {
                return result;
            }
        }
        panic!("the push returned Continue for {MAX_STEP_COUNT} steps");
    }

    #[test]
    fn the_chunk_limit_bounds_a_scratch_too_large_to_count_in_entries() {
        let image = VecImage(IMAGE.to_vec());
        let push = push_of(&image);
        let chunk_limit = NonZeroEntryCount::new(FifoEntryCount::new(MAX_TRANSFER_ENTRY_COUNT))
            .expect("MAX_TRANSFER_ENTRY_COUNT is above 0");
        assert_eq!(
            push.chunk_entry_count(chunk_limit, usize::MAX),
            Some(FifoEntryCount::new(MAX_TRANSFER_ENTRY_COUNT))
        );
    }

    #[test]
    fn the_push_waits_for_an_empty_fifo_and_reads_device_status_after_each_chunk() {
        use FifoPushProgress::{ChunkWritten, Continue, Pushed, Waiting};
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let first_chunk_entry_count = FifoEntryCount::new(MAX_TRANSFER_ENTRY_COUNT);
        let last_chunk_entry_count =
            FifoEntryCount::new(IMAGE_ENTRY_COUNT - MAX_TRANSFER_ENTRY_COUNT);
        // `pushed_entry_count` counts a chunk once the `DEVICE_STATUS` read
        // after the chunk reports no protocol error.
        let mut steps: Vec<PushStep> = indirect_fifo_ctrl_steps().collect();
        steps.extend([
            push_step(
                indirect_fifo_status(FifoFill::NotEmpty),
                Waiting(FifoPushWait::FifoNotEmpty),
                0,
            ),
            push_step(indirect_fifo_status(FifoFill::Empty), Continue, 0),
            push_step(
                first_chunk_write(),
                ChunkWritten(first_chunk_entry_count),
                0,
            ),
            push_step(
                device_status_read(ProtocolError::NoProtocolError),
                Continue,
                MAX_TRANSFER_ENTRY_COUNT,
            ),
            push_step(
                indirect_fifo_status(FifoFill::Empty),
                Continue,
                MAX_TRANSFER_ENTRY_COUNT,
            ),
            push_step(
                ExpectedRegisterAccess::Write(
                    RecoveryCommand::IndirectFifoData,
                    IMAGE[FIRST_CHUNK_BYTES..].to_vec(),
                ),
                ChunkWritten(last_chunk_entry_count),
                MAX_TRANSFER_ENTRY_COUNT,
            ),
            push_step(
                device_status_read(ProtocolError::NoProtocolError),
                Pushed,
                IMAGE_ENTRY_COUNT,
            ),
            // A step after the push makes no access.
            PushStep {
                access: None,
                progress: Pushed,
                pushed_entry_count: IMAGE_ENTRY_COUNT,
            },
        ]);
        run_steps(&mut push, &steps);
    }

    /// An alignment of more than 1 entry, so a length of whole entries can
    /// miss the alignment.
    const ALIGNMENT_ENTRY_COUNT: u32 = 64;

    const ALIGNMENT_BYTES: usize = entry_count_bytes(ALIGNMENT_ENTRY_COUNT);

    #[test]
    fn new_refuses_an_empty_image_a_partial_entry_and_an_unaligned_size() {
        let alignment = ImageSizeAlignment::new(FifoEntryCount::new(ALIGNMENT_ENTRY_COUNT))
            .expect("ALIGNMENT_ENTRY_COUNT is above 0");
        // A size check that rounds a partial entry up would accept
        // `ALIGNMENT_BYTES - 1`, because the rounded length fills the
        // alignment.
        for len in [0, ALIGNMENT_BYTES - 1, ALIGNMENT_BYTES - ENTRY_BYTES] {
            let image = VecImage(vec![0; len]);
            let refused =
                FifoImagePush::new(&image, CMS, alignment, FifoChunkCap::UsableCapacity).err();
            assert_eq!(
                refused.map(ImageSizeError::size_in_bytes),
                Some(u64::try_from(len).expect("the image length fits a u64")),
                "{len} bytes"
            );
        }
    }

    #[test]
    fn new_accepts_an_image_of_exactly_the_alignment() {
        let alignment = ImageSizeAlignment::new(FifoEntryCount::new(ALIGNMENT_ENTRY_COUNT))
            .expect("ALIGNMENT_ENTRY_COUNT is above 0");
        let image = VecImage(vec![0; ALIGNMENT_BYTES]);
        assert!(FifoImagePush::new(&image, CMS, alignment, FifoChunkCap::UsableCapacity).is_ok());
    }

    #[test]
    fn new_refuses_a_size_past_the_entry_count_of_indirect_fifo_ctrl() {
        let past_u32 = (u64::from(u32::MAX) + 1) * FIFO_ENTRY_BYTES;
        let image = BrokenImage {
            len_bytes: past_u32,
        };
        let refused = FifoImagePush::new(
            &image,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::UsableCapacity,
        )
        .err();
        assert_eq!(refused.map(ImageSizeError::size_in_bytes), Some(past_u32));
    }

    #[test]
    fn image_size_alignment_new_refuses_an_alignment_of_no_entries() {
        assert_eq!(ImageSizeAlignment::new(FifoEntryCount::new(0)), None);
    }

    #[test]
    fn a_protocol_error_after_a_write_ends_the_push() {
        for (command, accesses) in accesses_up_to_each_write() {
            let image = VecImage(IMAGE.to_vec());
            let mut push = push_of(&image);
            let mut device = ScriptedDevice::new(
                accesses
                    .into_iter()
                    .chain([device_status_read(ProtocolError::LengthWriteError)]),
            );
            let refused = FifoPushError::Protocol {
                command,
                error: ProtocolError::LengthWriteError,
            };
            assert_eq!(run(&mut push, &mut device), Err(refused), "{command:?}");
            let mut scratch = [0u8; SCRATCH_BYTES];
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Err(FifoPushError::PushFailed)
            );
            device.assert_done();
            assert_eq!(push.pushed_entry_count().get(), 0);
        }
    }

    #[test]
    fn chunk_write_bus_fault_ends_the_push() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new(indirect_fifo_ctrl_accesses().into_iter().chain([
            indirect_fifo_status(FifoFill::Empty),
            ExpectedRegisterAccess::BusFault(RecoveryCommand::IndirectFifoData),
        ]));
        let lost = FifoPushError::Register(AgentError::Access {
            command: RecoveryCommand::IndirectFifoData,
            error: BusFault,
        });
        assert_eq!(run(&mut push, &mut device), Err(lost));
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Err(FifoPushError::PushFailed)
        );
        device.assert_done();
    }

    #[test]
    fn indirect_fifo_ctrl_write_bus_fault_then_the_write_repeats() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new([
            ExpectedRegisterAccess::BusFault(RecoveryCommand::IndirectFifoCtrl),
            indirect_fifo_ctrl_write(),
        ]);
        let lost = FifoPushError::Register(AgentError::Access {
            command: RecoveryCommand::IndirectFifoCtrl,
            error: BusFault,
        });
        assert_eq!(run(&mut push, &mut device), Err(lost));
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(FifoPushProgress::Continue)
        );
        device.assert_done();
    }

    #[test]
    fn device_status_bus_fault_or_length_mismatch_ends_the_push() {
        let status_command = RecoveryCommand::DeviceStatus;
        for (command, accesses) in accesses_up_to_each_write() {
            let cases = [
                (
                    ExpectedRegisterAccess::BusFault(status_command),
                    AgentError::Access {
                        command: status_command,
                        error: BusFault,
                    },
                ),
                short_read(device_status_read(ProtocolError::NoProtocolError)),
            ];
            for (status_read, error) in cases {
                let image = VecImage(IMAGE.to_vec());
                let mut push = push_of(&image);
                let mut device = ScriptedDevice::new(accesses.iter().cloned().chain([status_read]));
                assert_eq!(
                    run(&mut push, &mut device),
                    Err(FifoPushError::Register(error)),
                    "{command:?}"
                );
                let mut scratch = [0u8; SCRATCH_BYTES];
                assert_eq!(
                    push.step(&mut device, &mut scratch),
                    Err(FifoPushError::PushFailed)
                );
                device.assert_done();
            }
        }
    }

    #[test]
    fn cms_or_image_size_mismatch_then_the_readback_repeats() {
        let other_cms = ComponentMemorySpace::new(3);
        let other_size = IMAGE_ENTRY_COUNT - 1;
        let cases = [
            (
                indirect_fifo_ctrl_bytes(other_cms, FifoReset::Idle, IMAGE_ENTRY_COUNT),
                FifoPushError::CmsMismatch {
                    written: CMS,
                    read_back: other_cms,
                },
            ),
            (
                indirect_fifo_ctrl_bytes(CMS, FifoReset::Idle, other_size),
                FifoPushError::ImageSizeMismatch {
                    written_size: FifoEntryCount::new(IMAGE_ENTRY_COUNT),
                    read_back_size: FifoEntryCount::new(other_size),
                },
            ),
        ];
        for (readback, error) in cases {
            let image = VecImage(IMAGE.to_vec());
            let mut push = push_of(&image);
            let mut device = ScriptedDevice::new([
                indirect_fifo_ctrl_write(),
                device_status_read(ProtocolError::NoProtocolError),
                ExpectedRegisterAccess::Read(RecoveryCommand::IndirectFifoCtrl, readback),
                indirect_fifo_ctrl_readback(FifoReset::Idle),
            ]);
            assert_eq!(run(&mut push, &mut device), Err(error));
            let mut scratch = [0u8; SCRATCH_BYTES];
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Ok(FifoPushProgress::Continue)
            );
            device.assert_done();
        }
    }

    #[test]
    fn the_push_waits_while_the_readback_holds_the_reset_request() {
        use FifoPushProgress::{Continue, Waiting};
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        run_steps(
            &mut push,
            &[
                push_step(indirect_fifo_ctrl_write(), Continue, 0),
                push_step(
                    device_status_read(ProtocolError::NoProtocolError),
                    Continue,
                    0,
                ),
                push_step(
                    indirect_fifo_ctrl_readback(FifoReset::Reset),
                    Waiting(FifoPushWait::FifoResetPending),
                    0,
                ),
                push_step(indirect_fifo_ctrl_readback(FifoReset::Idle), Continue, 0),
                push_step(indirect_fifo_status(FifoFill::Empty), Continue, 0),
            ],
        );
    }

    #[test]
    fn readback_length_mismatch_then_the_readback_repeats() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let (short, error) = short_read(indirect_fifo_ctrl_readback(FifoReset::Idle));
        let mut device = ScriptedDevice::new([
            indirect_fifo_ctrl_write(),
            device_status_read(ProtocolError::NoProtocolError),
            short,
            indirect_fifo_ctrl_readback(FifoReset::Idle),
        ]);
        assert_eq!(
            run(&mut push, &mut device),
            Err(FifoPushError::Register(error))
        );
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(FifoPushProgress::Continue)
        );
        device.assert_done();
    }

    #[test]
    fn indirect_fifo_status_length_mismatch_then_the_read_repeats() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let (short, error) = short_read(indirect_fifo_status(FifoFill::Empty));
        let mut device = ScriptedDevice::new(
            indirect_fifo_ctrl_accesses()
                .into_iter()
                .chain([short, indirect_fifo_status(FifoFill::Empty)]),
        );
        assert_eq!(
            run(&mut push, &mut device),
            Err(FifoPushError::Register(error))
        );
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(FifoPushProgress::Continue)
        );
        device.assert_done();
    }

    #[test]
    fn the_push_writes_only_a_region_type_the_spec_marks_write_only() {
        /// What the push does after the `INDIRECT_FIFO_STATUS` read reports
        /// the region type.
        enum Outcome {
            /// The push writes the first chunk.
            WritesChunk,
            /// The push returns `RegionNotWritable`.
            RefusesRegion,
        }
        use Outcome::{RefusesRegion, WritesChunk};
        let cases = [
            (FifoRegionType::Code, WritesChunk),
            (FifoRegionType::Log, RefusesRegion),
            (FifoRegionType::VendorDefinedRegionWriteOnly, WritesChunk),
            (FifoRegionType::VendorDefinedRegionReadOnly, RefusesRegion),
            (FifoRegionType::UnsupportedRegion, RefusesRegion),
        ];
        for (region, outcome) in cases {
            let image = VecImage(IMAGE.to_vec());
            let mut push = push_of(&image);
            let status = indirect_fifo_status_with(
                FifoFill::Empty,
                region,
                fifo_size(FIFO_SIZE_ENTRY_COUNT),
                max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
            );
            let mut script: Vec<ExpectedRegisterAccess> = indirect_fifo_ctrl_accesses()
                .into_iter()
                .chain([status])
                .collect();
            if let WritesChunk = outcome {
                script.push(first_chunk_write());
            }
            let mut device = ScriptedDevice::new(script);
            let expected = match outcome {
                WritesChunk => Ok(FifoPushProgress::ChunkWritten(FifoEntryCount::new(
                    MAX_TRANSFER_ENTRY_COUNT,
                ))),
                RefusesRegion => Err(FifoPushError::RegionNotWritable(region)),
            };
            let mut scratch = [0u8; SCRATCH_BYTES];
            assert_eq!(
                step_past_continue(&mut push, &mut device, &mut scratch),
                expected,
                "{region:?}"
            );
            device.assert_done();
        }
    }

    #[test]
    fn an_unusable_fifo_then_the_status_read_repeats() {
        /// The FIFO status the push refuses, and the error of the refusal.
        struct Case {
            cap: FifoChunkCap,
            region: FifoRegionType,
            fifo_size: FifoSize,
            max_transfer_size: MaxTransferSize,
            error: FifoPushError<BusFault>,
        }
        let reserved_entry_count = IndirectFifoStatus::RESERVED_ENTRY_COUNT;
        let cases = [
            Case {
                cap: FifoChunkCap::UsableCapacity,
                region: FifoRegionType::Log,
                fifo_size: fifo_size(FIFO_SIZE_ENTRY_COUNT),
                max_transfer_size: max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                error: FifoPushError::RegionNotWritable(FifoRegionType::Log),
            },
            Case {
                cap: FifoChunkCap::UsableCapacity,
                region: FifoRegionType::Code,
                fifo_size: fifo_size(FIFO_SIZE_ENTRY_COUNT),
                max_transfer_size: max_transfer_size(0),
                error: FifoPushError::ZeroMaxTransferSize,
            },
            Case {
                cap: FifoChunkCap::UsableCapacity,
                region: FifoRegionType::Code,
                fifo_size: fifo_size(reserved_entry_count),
                max_transfer_size: max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                error: FifoPushError::ZeroUsableCapacity,
            },
            Case {
                cap: FifoChunkCap::FifoSize,
                region: FifoRegionType::Code,
                fifo_size: fifo_size(0),
                max_transfer_size: max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                error: FifoPushError::ZeroFifoSize,
            },
            Case {
                cap: FifoChunkCap::FifoSize,
                region: FifoRegionType::Code,
                fifo_size: fifo_size(MAX_TRANSFER_ENTRY_COUNT + 1),
                max_transfer_size: max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                error: FifoPushError::MaxTransferSizeBelowFifoSize {
                    max_transfer_size: max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                    fifo_size: fifo_size(MAX_TRANSFER_ENTRY_COUNT + 1),
                },
            },
            Case {
                cap: FifoChunkCap::FifoSize,
                region: FifoRegionType::Code,
                fifo_size: fifo_size(MAX_TRANSFER_ENTRY_COUNT),
                max_transfer_size: max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
                error: FifoPushError::ImageNotFifoMultiple {
                    remaining_entry_count: FifoEntryCount::new(IMAGE_ENTRY_COUNT),
                    fifo_size: fifo_size(MAX_TRANSFER_ENTRY_COUNT),
                },
            },
        ];
        // The `ImageNotFifoMultiple` row sets the FIFO size to the max
        // transfer size, so the row needs an image size that is not a whole
        // multiple of the max transfer size.
        const _: () = assert!(!IMAGE_ENTRY_COUNT.is_multiple_of(MAX_TRANSFER_ENTRY_COUNT));
        for case in cases {
            let image = VecImage(IMAGE.to_vec());
            let mut push = FifoImagePush::new(&image, CMS, ImageSizeAlignment::ENTRY, case.cap)
                .expect("the test image holds whole entries");
            // The second status lets the push write a chunk. With
            // `FifoChunkCap::UsableCapacity` the max transfer size of
            // `indirect_fifo_status` caps the chunk. With
            // `FifoChunkCap::FifoSize` the FIFO and the max transfer size hold
            // the whole image, so the chunk holds the whole image.
            let usable = match case.cap {
                FifoChunkCap::UsableCapacity => indirect_fifo_status(FifoFill::Empty),
                FifoChunkCap::FifoSize => indirect_fifo_status_with(
                    FifoFill::Empty,
                    FifoRegionType::Code,
                    fifo_size(IMAGE_ENTRY_COUNT),
                    max_transfer_size(IMAGE_ENTRY_COUNT),
                ),
            };
            let chunk_entry_count = match case.cap {
                FifoChunkCap::UsableCapacity => MAX_TRANSFER_ENTRY_COUNT,
                FifoChunkCap::FifoSize => IMAGE_ENTRY_COUNT,
            };
            let chunk_bytes = entry_count_bytes(chunk_entry_count);
            // The FIFO of the first status is not empty, so a check of the
            // empty bit first would return `FifoPushWait::FifoNotEmpty`. The
            // script holds no chunk write before the second status, so a
            // chunk write after the first status fails the script.
            let mut device =
                ScriptedDevice::new(indirect_fifo_ctrl_accesses().into_iter().chain([
                    indirect_fifo_status_with(
                        FifoFill::NotEmpty,
                        case.region,
                        case.fifo_size,
                        case.max_transfer_size,
                    ),
                    usable,
                    ExpectedRegisterAccess::Write(
                        RecoveryCommand::IndirectFifoData,
                        IMAGE[..chunk_bytes].to_vec(),
                    ),
                ]));
            assert_eq!(run(&mut push, &mut device), Err(case.error));
            let mut scratch = [0u8; SCRATCH_BYTES];
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Ok(FifoPushProgress::Continue)
            );
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Ok(FifoPushProgress::ChunkWritten(FifoEntryCount::new(
                    chunk_entry_count
                )))
            );
            device.assert_done();
        }
    }

    #[test]
    fn the_chunk_cap_decides_whether_a_chunk_can_fill_the_reserved_entries() {
        // With `FifoChunkCap::UsableCapacity` the chunk is the shorter of the
        // max transfer size and the FIFO size less the reserved entries.
        // With `FifoChunkCap::FifoSize` the chunk is the FIFO size, so the
        // `FifoSize` rows give a max transfer size of at least the FIFO size
        // and a FIFO size that divides the image.
        let reserved_entry_count = IndirectFifoStatus::RESERVED_ENTRY_COUNT;
        // The `FifoSize` row with a FIFO of the reserved entries needs an
        // image size that is a whole multiple of the reserved entries.
        const _: () =
            assert!(IMAGE_ENTRY_COUNT.is_multiple_of(IndirectFifoStatus::RESERVED_ENTRY_COUNT));
        /// The FIFO status of a usable FIFO, and the entry count of the chunk
        /// the push writes.
        struct Case {
            cap: FifoChunkCap,
            fifo_size_entry_count: u32,
            max_transfer_entry_count: u32,
            chunk_entry_count: u32,
        }
        let cases = [
            // Equal sizes: the reserved entries limit the chunk.
            Case {
                cap: FifoChunkCap::UsableCapacity,
                fifo_size_entry_count: MAX_TRANSFER_ENTRY_COUNT,
                max_transfer_entry_count: MAX_TRANSFER_ENTRY_COUNT,
                chunk_entry_count: MAX_TRANSFER_ENTRY_COUNT - reserved_entry_count,
            },
            // A max transfer size above the FIFO size: a chunk of the max
            // transfer size would not fit into the FIFO.
            Case {
                cap: FifoChunkCap::UsableCapacity,
                fifo_size_entry_count: MAX_TRANSFER_ENTRY_COUNT,
                max_transfer_entry_count: MAX_TRANSFER_ENTRY_COUNT + reserved_entry_count,
                chunk_entry_count: MAX_TRANSFER_ENTRY_COUNT - reserved_entry_count,
            },
            // A FIFO larger than the max transfer size by the reserved
            // entries: the max transfer size limits the chunk.
            Case {
                cap: FifoChunkCap::UsableCapacity,
                fifo_size_entry_count: MAX_TRANSFER_ENTRY_COUNT + reserved_entry_count,
                max_transfer_entry_count: MAX_TRANSFER_ENTRY_COUNT,
                chunk_entry_count: MAX_TRANSFER_ENTRY_COUNT,
            },
            // `FifoChunkCap::FifoSize` with a FIFO of only the reserved
            // entries: the chunk fills the FIFO.
            Case {
                cap: FifoChunkCap::FifoSize,
                fifo_size_entry_count: reserved_entry_count,
                max_transfer_entry_count: MAX_TRANSFER_ENTRY_COUNT,
                chunk_entry_count: reserved_entry_count,
            },
            // `FifoChunkCap::UsableCapacity` with a FIFO of the whole image:
            // the chunk is the FIFO size less the reserved entries.
            Case {
                cap: FifoChunkCap::UsableCapacity,
                fifo_size_entry_count: IMAGE_ENTRY_COUNT,
                max_transfer_entry_count: IMAGE_ENTRY_COUNT,
                chunk_entry_count: IMAGE_ENTRY_COUNT - reserved_entry_count,
            },
            // `FifoChunkCap::FifoSize` with a FIFO of the whole image: the
            // chunk fills the FIFO.
            Case {
                cap: FifoChunkCap::FifoSize,
                fifo_size_entry_count: IMAGE_ENTRY_COUNT,
                max_transfer_entry_count: IMAGE_ENTRY_COUNT,
                chunk_entry_count: IMAGE_ENTRY_COUNT,
            },
        ];
        for case in cases {
            let image = VecImage(IMAGE.to_vec());
            let mut push = FifoImagePush::new(&image, CMS, ImageSizeAlignment::ENTRY, case.cap)
                .expect("the test image holds whole entries");
            let chunk_bytes = entry_count_bytes(case.chunk_entry_count);
            let mut device =
                ScriptedDevice::new(indirect_fifo_ctrl_accesses().into_iter().chain([
                    indirect_fifo_status_with(
                        FifoFill::Empty,
                        FifoRegionType::Code,
                        fifo_size(case.fifo_size_entry_count),
                        max_transfer_size(case.max_transfer_entry_count),
                    ),
                    ExpectedRegisterAccess::Write(
                        RecoveryCommand::IndirectFifoData,
                        IMAGE[..chunk_bytes].to_vec(),
                    ),
                ]));
            let mut scratch = [0u8; SCRATCH_BYTES];
            assert_eq!(
                step_past_continue(&mut push, &mut device, &mut scratch),
                Ok(FifoPushProgress::ChunkWritten(FifoEntryCount::new(
                    case.chunk_entry_count
                ))),
                "{:?}, FIFO size {}, max transfer size {}",
                case.cap,
                case.fifo_size_entry_count,
                case.max_transfer_entry_count
            );
            device.assert_done();
        }
    }

    #[test]
    fn a_chunk_ends_at_the_last_whole_entry_the_scratch_buffer_holds() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new(indirect_fifo_ctrl_accesses().into_iter().chain([
            indirect_fifo_status(FifoFill::Empty),
            ExpectedRegisterAccess::Write(
                RecoveryCommand::IndirectFifoData,
                IMAGE[..ENTRY_BYTES].to_vec(),
            ),
        ]));
        // Room for 1 entry and half of the next entry.
        let mut scratch = vec![0u8; ENTRY_BYTES + ENTRY_BYTES / 2];
        assert_eq!(
            step_past_continue(&mut push, &mut device, &mut scratch),
            Ok(FifoPushProgress::ChunkWritten(FifoEntryCount::new(1)))
        );
        device.assert_done();
    }

    #[test]
    fn scratch_below_fifo_size_then_a_full_scratch_writes_the_chunk() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = FifoImagePush::new(
            &image,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::FifoSize,
        )
        .expect("the test image holds whole entries");
        let mut device = ScriptedDevice::new(indirect_fifo_ctrl_accesses().into_iter().chain([
            indirect_fifo_status_with(
                FifoFill::Empty,
                FifoRegionType::Code,
                fifo_size(IMAGE_ENTRY_COUNT),
                max_transfer_size(IMAGE_ENTRY_COUNT),
            ),
            ExpectedRegisterAccess::Write(RecoveryCommand::IndirectFifoData, IMAGE.to_vec()),
        ]));
        // Room for every entry of the FIFO but the last.
        let mut short = vec![0u8; IMAGE.len() - ENTRY_BYTES];
        assert_eq!(
            step_past_continue(&mut push, &mut device, &mut short),
            Err(FifoPushError::ScratchBelowFifoSize)
        );
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(FifoPushProgress::ChunkWritten(FifoEntryCount::new(
                IMAGE_ENTRY_COUNT
            )))
        );
        device.assert_done();
    }

    #[test]
    fn image_not_fifo_multiple_after_the_fifo_size_changes() {
        // The first status reports a FIFO of 1 entry, so the first chunk
        // holds 1 entry. The second status reports a FIFO of the whole
        // image, which the rest of the image cannot fill.
        const FIRST_FIFO_ENTRY_COUNT: u32 = 1;
        const REST_ENTRY_COUNT: u32 = IMAGE_ENTRY_COUNT - FIRST_FIFO_ENTRY_COUNT;
        const _: () = assert!(!REST_ENTRY_COUNT.is_multiple_of(IMAGE_ENTRY_COUNT));
        let first_chunk_bytes = entry_count_bytes(FIRST_FIFO_ENTRY_COUNT);
        let image = VecImage(IMAGE.to_vec());
        let mut push = FifoImagePush::new(
            &image,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::FifoSize,
        )
        .expect("the test image holds whole entries");
        let mut device = ScriptedDevice::new(indirect_fifo_ctrl_accesses().into_iter().chain([
            indirect_fifo_status_with(
                FifoFill::Empty,
                FifoRegionType::Code,
                fifo_size(FIRST_FIFO_ENTRY_COUNT),
                max_transfer_size(MAX_TRANSFER_ENTRY_COUNT),
            ),
            ExpectedRegisterAccess::Write(
                RecoveryCommand::IndirectFifoData,
                IMAGE[..first_chunk_bytes].to_vec(),
            ),
            device_status_read(ProtocolError::NoProtocolError),
            indirect_fifo_status_with(
                FifoFill::Empty,
                FifoRegionType::Code,
                fifo_size(IMAGE_ENTRY_COUNT),
                max_transfer_size(IMAGE_ENTRY_COUNT),
            ),
        ]));
        assert_eq!(
            run(&mut push, &mut device),
            Err(FifoPushError::ImageNotFifoMultiple {
                remaining_entry_count: FifoEntryCount::new(REST_ENTRY_COUNT),
                fifo_size: fifo_size(IMAGE_ENTRY_COUNT),
            })
        );
        assert_eq!(
            push.pushed_entry_count(),
            FifoEntryCount::new(FIRST_FIFO_ENTRY_COUNT)
        );
        device.assert_done();
    }

    #[test]
    fn scratch_too_short_then_a_longer_scratch_writes_the_chunk() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new(
            indirect_fifo_ctrl_accesses()
                .into_iter()
                .chain([indirect_fifo_status(FifoFill::Empty), first_chunk_write()]),
        );
        let mut short = vec![0u8; ENTRY_BYTES - 1];
        assert_eq!(
            step_past_continue(&mut push, &mut device, &mut short),
            Err(FifoPushError::ScratchTooShort)
        );
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(FifoPushProgress::ChunkWritten(FifoEntryCount::new(
                MAX_TRANSFER_ENTRY_COUNT
            )))
        );
        device.assert_done();
    }

    #[test]
    fn an_image_read_fault_writes_no_chunk_and_the_image_read_repeats() {
        let image = BrokenImage {
            len_bytes: u64::try_from(IMAGE.len()).expect("the image length fits a u64"),
        };
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new(
            indirect_fifo_ctrl_accesses()
                .into_iter()
                .chain([indirect_fifo_status(FifoFill::Empty)]),
        );
        let fault = FifoPushError::ImageRead(ByteReadError::Storage);
        assert_eq!(run(&mut push, &mut device), Err(fault));
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(push.step(&mut device, &mut scratch), Err(fault));
        device.assert_done();
    }

    #[test]
    fn push_error_display_prints_entry_counts_and_passes_register_errors_on() {
        let refused = ResponseError::UndefinedValue(RecoveryCommand::ProtCap);
        let cases = [
            (
                FifoPushError::<BusFault>::Register(AgentError::Response(refused)),
                refused.to_string(),
            ),
            (
                FifoPushError::Protocol {
                    command: RecoveryCommand::IndirectFifoData,
                    error: ProtocolError::LengthWriteError,
                },
                "DEVICE_STATUS reported protocol error LengthWriteError after the \
                 IndirectFifoData write"
                    .to_string(),
            ),
            (
                FifoPushError::CmsMismatch {
                    written: CMS,
                    read_back: ComponentMemorySpace::new(3),
                },
                "component memory space 2 written, 3 read back".to_string(),
            ),
            (
                FifoPushError::ImageSizeMismatch {
                    written_size: FifoEntryCount::new(3),
                    read_back_size: FifoEntryCount::new(2),
                },
                "image size of 3 entries written, 2 read back".to_string(),
            ),
            (
                FifoPushError::RegionNotWritable(FifoRegionType::Log),
                "region type Log is not writable".to_string(),
            ),
            (
                FifoPushError::ZeroMaxTransferSize,
                "max transfer size of 0 entries".to_string(),
            ),
            (
                FifoPushError::ZeroUsableCapacity,
                "usable FIFO capacity of 0 entries".to_string(),
            ),
            (
                FifoPushError::ZeroFifoSize,
                "FIFO size of 0 entries".to_string(),
            ),
            (
                FifoPushError::MaxTransferSizeBelowFifoSize {
                    max_transfer_size: MaxTransferSize {
                        entry_count: FifoEntryCount::new(2),
                    },
                    fifo_size: FifoSize {
                        entry_count: FifoEntryCount::new(3),
                    },
                },
                "max transfer size of 2 entries below the FIFO size of 3 entries".to_string(),
            ),
            (
                FifoPushError::ImageNotFifoMultiple {
                    remaining_entry_count: FifoEntryCount::new(3),
                    fifo_size: FifoSize {
                        entry_count: FifoEntryCount::new(2),
                    },
                },
                "3 image entries left, not a whole multiple of the FIFO size of 2 entries"
                    .to_string(),
            ),
            (
                FifoPushError::ScratchTooShort,
                "scratch buffer shorter than 1 FIFO entry".to_string(),
            ),
            (
                FifoPushError::ScratchBelowFifoSize,
                "scratch buffer shorter than the FIFO size".to_string(),
            ),
            (
                FifoPushError::ImageRead(ByteReadError::Storage),
                format!("image read failed: {}", ByteReadError::Storage),
            ),
            (
                FifoPushError::PushFailed,
                "the push ended after an earlier step failed".to_string(),
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn image_size_error_display_prints_the_size_in_bytes() {
        assert_eq!(
            ImageSizeError(13).to_string(),
            "image size of 13 bytes refused"
        );
    }
}
