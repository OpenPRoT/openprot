// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The push of 1 image through the FIFO of OCP Secure Firmware Recovery,
//! version 1.2, section 8.2.5.

use core::num::NonZeroU32;

use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, FifoEntries, FifoRegionAccess, FifoRegionType, FifoReset, FifoSize,
    FifoStatusBits, IndirectFifoCtrl, IndirectFifoStatus, MaxTransfer, ProtocolError,
};
use openprot_ocp_recovery_api::RecoveryCommand;
use util_io::{ByteReadError, ByteSource};

use crate::register_access::{read_register, write_register};
use crate::{read_device_status, AgentError, RegisterAccess};

/// The alignment in FIFO entries that the device requires for an image
/// size: the size is a whole multiple of the alignment.
///
/// The spec gives the device no field to report an alignment, so the caller
/// passes the alignment the device documents. [`ImageSizeAlignment::ENTRY`]
/// accepts every size of whole entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSizeAlignment(NonZeroU32);

impl ImageSizeAlignment {
    /// 1 entry, the "4B unit" of OCP Secure Firmware Recovery section 9.2.
    pub const ENTRY: Self = Self(NonZeroU32::MIN);

    /// An alignment of `entries` FIFO entries. [`FifoImagePush::new`]
    /// divides the image size by the alignment, so
    /// `ImageSizeAlignment::new` returns `None` for 0 entries.
    pub const fn new(entries: FifoEntries) -> Option<Self> {
        match NonZeroU32::new(entries.get()) {
            Some(entries) => Some(Self(entries)),
            None => None,
        }
    }

    /// Whether `size` is a whole multiple of the alignment.
    const fn divides(self, size: FifoEntries) -> bool {
        size.get().is_multiple_of(self.0.get())
    }
}

/// Whether [`FifoImagePush`] caps a chunk at
/// [`IndirectFifoStatus::usable_capacity`] or writes chunks that each fill
/// the FIFO.
///
/// Section 8.2.5 requires the device to NACK a transfer that would advance
/// the write index to the read index. In an empty FIFO a chunk of the whole
/// FIFO size advances the write index to the read index, so the device NACKs
/// that chunk. If a device reads the FIFO only once the FIFO is
/// full, a capped chunk stays in the FIFO and the push waits for the empty
/// bit until the caller stops stepping, so such a device needs
/// [`FifoChunkCap::FifoSize`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FifoChunkCap {
    /// A chunk holds at most the usable capacity of the FIFO.
    #[default]
    UsableCapacity,
    /// Every chunk fills an empty FIFO, for a device that reads the FIFO only
    /// once the FIFO is full. The caller picks [`ImageSizeAlignment`] at
    /// [`FifoImagePush::new`], while the device reports the FIFO size in
    /// `INDIRECT_FIFO_STATUS`, so [`FifoImagePush::step`] checks the rest of
    /// the image, the max transfer size and the scratch buffer against the
    /// FIFO size before a chunk write. On SMBus the caller passes a scratch
    /// buffer of at most
    /// [`SMBUS_MAX_DATA_PAYLOAD`](openprot_ocp_recovery_api::SMBUS_MAX_DATA_PAYLOAD)
    /// bytes, so `step` refuses a FIFO larger than that limit.
    FifoSize,
}

/// An image size in bytes that [`FifoImagePush::new`] refuses. The `# Errors`
/// section of `FifoImagePush::new` lists the refused sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSizeError(u64);

impl ImageSizeError {
    /// The refused image size in bytes, not entries, because a refused size
    /// can end inside a FIFO entry.
    pub const fn bytes(self) -> u64 {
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
    /// The device reported a protocol error in `DEVICE_STATUS` after the
    /// write to `command`.
    Protocol {
        /// The command the Recovery Agent wrote.
        command: RecoveryCommand,
        /// `DEVICE_STATUS` byte 1 from the response of the device.
        error: ProtocolError,
    },
    /// `INDIRECT_FIFO_CTRL` reads back a different component memory space
    /// from the space the Recovery Agent wrote.
    CmsMismatch {
        /// The component memory space the Recovery Agent wrote.
        written: ComponentMemorySpace,
        /// The component memory space in the response of the device.
        read_back: ComponentMemorySpace,
    },
    /// `INDIRECT_FIFO_CTRL` reads back the component memory space the
    /// Recovery Agent wrote and a different image size.
    ImageSizeMismatch {
        /// The image size the Recovery Agent wrote.
        written: FifoEntries,
        /// The image size in the response of the device.
        read_back: FifoEntries,
    },
    /// `INDIRECT_FIFO_STATUS` reports a region type that the Recovery Agent
    /// does not write: [`FifoRegionType::access`] returns
    /// [`FifoRegionAccess::ReadOnly`] or [`FifoRegionAccess::Unsupported`].
    RegionNotWritable(FifoRegionType),
    /// `INDIRECT_FIFO_STATUS` reports a max transfer size of 0 entries, so
    /// no `INDIRECT_FIFO_DATA` write can carry a chunk.
    ZeroMaxTransfer,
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
    MaxTransferBelowFifoSize {
        /// The max transfer size the device reports.
        max_transfer: MaxTransfer,
        /// The FIFO size the device reports.
        fifo_size: FifoSize,
    },
    /// With [`FifoChunkCap::FifoSize`], the entries of the image that the push
    /// has not written are not a whole multiple of the FIFO size, so the
    /// last chunk would not fill the FIFO.
    ImageNotFifoMultiple {
        /// The entries of the image that the push has not written.
        remaining: FifoEntries,
        /// The FIFO size the device reports.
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
            Self::ImageSizeMismatch { written, read_back } => write!(
                f,
                "image size of {} entries written, {} read back",
                written.get(),
                read_back.get()
            ),
            Self::RegionNotWritable(region) => {
                write!(f, "region type {region:?} is not writable")
            }
            Self::ZeroMaxTransfer => f.write_str("max transfer size of 0 entries"),
            Self::ZeroUsableCapacity => f.write_str("usable FIFO capacity of 0 entries"),
            Self::ZeroFifoSize => f.write_str("FIFO size of 0 entries"),
            Self::MaxTransferBelowFifoSize {
                max_transfer,
                fifo_size,
            } => write!(
                f,
                "max transfer size of {} entries below the FIFO size of {} entries",
                max_transfer.entries.get(),
                fifo_size.entries.get()
            ),
            Self::ImageNotFifoMultiple {
                remaining,
                fifo_size,
            } => write!(
                f,
                "{} image entries left, not a whole multiple of the FIFO size of {} entries",
                remaining.get(),
                fifo_size.entries.get()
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
    /// The `DEVICE_STATUS` read of the next step reports whether the device
    /// took the chunk, so the sum of the `ChunkWritten` lengths can exceed
    /// [`FifoImagePush::pushed_entries`].
    ChunkWritten(FifoEntries),
    /// The step read a state that the push waits to change. The caller
    /// decides how long to wait before the next step, which repeats the
    /// read.
    Waiting(FifoPushWait),
    /// The `DEVICE_STATUS` read after the last chunk reports no protocol
    /// error.
    ///
    /// The downstream device may still hold the last chunk in the FIFO. After
    /// the caller writes the activation to `RECOVERY_CTRL`,
    /// [`read_recovery_status`](crate::read_recovery_status) reports the
    /// recovery state, such as `Successful` or `AuthenticationError`.
    Pushed,
}

/// The state that a step of [`FifoImagePush`] read and waits to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FifoPushWait {
    /// `INDIRECT_FIFO_CTRL` reads back the reset byte still set, so the
    /// device has not reset the FIFO indices after the
    /// `INDIRECT_FIFO_CTRL` write.
    FifoResetPending,
    /// `INDIRECT_FIFO_STATUS` reads the empty bit clear, so the FIFO holds
    /// entries the device has not read yet.
    FifoNotEmpty,
}

/// A write whose protocol error the next `DEVICE_STATUS` read checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingWrite {
    /// `INDIRECT_FIFO_CTRL` with the FIFO reset and the image size.
    FifoCtrl,
    /// A chunk of `entries` FIFO entries to `INDIRECT_FIFO_DATA`.
    Chunk { entries: FifoEntries },
}

impl PendingWrite {
    const fn command(self) -> RecoveryCommand {
        match self {
            Self::FifoCtrl => RecoveryCommand::IndirectFifoCtrl,
            Self::Chunk { .. } => RecoveryCommand::IndirectFifoData,
        }
    }
}

/// The largest chunk that the `INDIRECT_FIFO_STATUS` read before a chunk
/// write allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ChunkLimit(NonZeroU32);

impl ChunkLimit {
    /// A limit of `entries`, or `None` for 0 entries.
    const fn new(entries: FifoEntries) -> Option<Self> {
        match NonZeroU32::new(entries.get()) {
            Some(entries) => Some(Self(entries)),
            None => None,
        }
    }

    const fn entries(self) -> FifoEntries {
        FifoEntries::new(self.0.get())
    }

    /// Whether `entries` is a whole multiple of the limit. The divisor of
    /// the `%` is a `NonZeroU32`, so the `%` cannot divide by 0.
    fn divides(self, entries: FifoEntries) -> bool {
        entries.get() % self.0 == 0
    }
}

/// The access the next [`FifoImagePush::step`] makes, or the end of the push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    WriteFifoCtrl,
    ReadFifoCtrl,
    ReadFifoStatus,
    WriteChunk { limit: ChunkLimit },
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
/// only report of a write the device ACKs and then refuses. After
/// [`FifoPushProgress::Pushed`] every step returns `Pushed` and makes no
/// access.
///
/// A write that `DEVICE_STATUS` reports as refused, a failed `DEVICE_STATUS`
/// read after a write and a failed chunk write end the push, and every later
/// step returns [`FifoPushError::PushFailed`] without an access. The device
/// clears the protocol error when the device sends the `DEVICE_STATUS`
/// response, so a second read after a failed read can report no error for a
/// refused write. The device may have stored the chunk of a failed chunk write,
/// so a second write could store the chunk twice.
///
/// After any other error the next step repeats the failed step. After a
/// [`FifoPushError::CmsMismatch`] or a [`FifoPushError::ImageSizeMismatch`] the
/// next step reads `INDIRECT_FIFO_CTRL` again without a second write, so the
/// push stays at the readback until the device reports the values the Recovery
/// Agent wrote or the caller stops stepping.
///
/// The repeated step can succeed after a failed `INDIRECT_FIFO_CTRL` write, a
/// failed `INDIRECT_FIFO_CTRL` or `INDIRECT_FIFO_STATUS` read and a failed
/// image read. [`FifoPushError::ScratchTooShort`] and
/// [`FifoPushError::ScratchBelowFifoSize`] repeat until the caller passes a
/// longer `scratch`. The errors about a field of `INDIRECT_FIFO_CTRL` or
/// `INDIRECT_FIFO_STATUS` repeat until the device reports another value.
///
/// `step` makes the next access without a count of the steps before it, so
/// the caller bounds the steps or the time. Without the bound, a device that
/// never clears the reset byte or never empties the FIFO keeps the push at the
/// same read.
pub struct FifoImagePush<'a> {
    image: &'a dyn ByteSource,
    cms: ComponentMemorySpace,
    size: FifoEntries,
    cap: FifoChunkCap,
    phase: Phase,
    pushed: FifoEntries,
}

impl<'a> FifoImagePush<'a> {
    /// Prepares the push of `image` into `cms`, with chunks that `cap`
    /// bounds.
    ///
    /// # Errors
    ///
    /// `new` returns [`ImageSizeError`] with the image length for:
    ///
    /// - An empty image.
    /// - A length that is not a whole multiple of `alignment`.
    /// - A length past the 32-bit entry count of `INDIRECT_FIFO_CTRL`.
    pub fn new(
        image: &'a dyn ByteSource,
        cms: ComponentMemorySpace,
        alignment: ImageSizeAlignment,
        cap: FifoChunkCap,
    ) -> Result<Self, ImageSizeError> {
        let len = image.len();
        let size = FifoEntries::from_bytes_exact(len)
            .filter(|size| size.get() != 0 && alignment.divides(*size))
            .ok_or(ImageSizeError(len))?;
        Ok(Self {
            image,
            cms,
            size,
            cap,
            phase: Phase::WriteFifoCtrl,
            pushed: FifoEntries::new(0),
        })
    }

    /// The count of FIFO entries that the downstream device took so far.
    /// After each chunk write, `FifoImagePush` reads `DEVICE_STATUS` and adds
    /// the entries of the chunk only when the read reports
    /// [`ProtocolError::NoError`].
    ///
    /// After an error that ends the push, the device may hold more entries
    /// than `pushed_entries`, so the caller cannot resume the push at
    /// `pushed_entries`. A new push writes `INDIRECT_FIFO_CTRL` again, which
    /// requests the FIFO reset, and starts at the first entry of the image.
    pub fn pushed_entries(&self) -> FifoEntries {
        self.pushed
    }

    /// Makes the next register access of the push.
    ///
    /// `scratch` holds a chunk between the image read and the FIFO write. With
    /// [`FifoChunkCap::UsableCapacity`], a chunk is the shortest of
    /// `scratch.len()`, the max transfer size the device reports, the usable
    /// capacity of the FIFO and the rest of the image, rounded down to whole
    /// entries. With [`FifoChunkCap::FifoSize`], every chunk fills the FIFO.
    /// The max transfer size of the device can exceed the write limit of the
    /// transport, such as
    /// [`SMBUS_MAX_DATA_PAYLOAD`](openprot_ocp_recovery_api::SMBUS_MAX_DATA_PAYLOAD)
    /// on SMBus, so the caller passes a `scratch` no longer than the write
    /// limit.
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
    /// - [`FifoPushError::ZeroMaxTransfer`]: `INDIRECT_FIFO_STATUS` reports a
    ///   max transfer size of 0 entries.
    /// - [`FifoPushError::ZeroUsableCapacity`]:
    ///   with [`FifoChunkCap::UsableCapacity`], the FIFO size leaves no usable
    ///   entry.
    /// - [`FifoPushError::ZeroFifoSize`]: with [`FifoChunkCap::FifoSize`], the
    ///   FIFO size is 0 entries.
    /// - [`FifoPushError::MaxTransferBelowFifoSize`]:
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
            Phase::WriteFifoCtrl => self.write_fifo_ctrl(regs),
            Phase::ReadFifoCtrl => self.read_fifo_ctrl(regs),
            Phase::ReadFifoStatus => self.read_fifo_status(regs),
            Phase::WriteChunk { limit } => self.write_chunk(regs, scratch, limit),
            Phase::ReadDeviceStatus(pending) => self.check_device_status(regs, pending),
            Phase::Failed => Err(FifoPushError::PushFailed),
            Phase::Pushed => Ok(FifoPushProgress::Pushed),
        }
    }

    fn write_fifo_ctrl<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<FifoPushProgress, FifoPushError<R::Error>> {
        let bytes = IndirectFifoCtrl::agent_write(self.cms, FifoReset::Reset, self.size);
        write_register(regs, RecoveryCommand::IndirectFifoCtrl, &bytes)?;
        Ok(self.advance(Phase::ReadDeviceStatus(PendingWrite::FifoCtrl)))
    }

    fn read_fifo_ctrl<R: RegisterAccess>(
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
                written: self.size,
                read_back: ctrl.image_size(),
            });
        }
        // The spec marks the reset byte "Write 1, Device Clears", and
        // `step` reads the cleared reset byte as the report that the device
        // has reset the FIFO indices.
        if ctrl.reset_requested() {
            return Ok(FifoPushProgress::Waiting(FifoPushWait::FifoResetPending));
        }
        Ok(self.advance(Phase::ReadFifoStatus))
    }

    /// Checks the region type, the max transfer size and the FIFO size
    /// before the empty bit, so the step returns an error, not
    /// [`FifoPushProgress::Waiting`], for a region the Recovery Agent does not
    /// write, a chunk limit of 0 entries, or a FIFO that a chunk with
    /// [`FifoChunkCap::FifoSize`] would not fill.
    fn read_fifo_status<R: RegisterAccess>(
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
        let max_transfer =
            ChunkLimit::new(status.max_transfer().entries).ok_or(FifoPushError::ZeroMaxTransfer)?;
        let limit = match self.cap {
            FifoChunkCap::UsableCapacity => ChunkLimit::new(status.usable_capacity())
                .ok_or(FifoPushError::ZeroUsableCapacity)?
                .min(max_transfer),
            FifoChunkCap::FifoSize => self.fifo_size_limit(status.fifo_size(), max_transfer)?,
        };
        if !status.status().contains(FifoStatusBits::EMPTY) {
            return Ok(FifoPushProgress::Waiting(FifoPushWait::FifoNotEmpty));
        }
        Ok(self.advance(Phase::WriteChunk { limit }))
    }

    /// The chunk limit with [`FifoChunkCap::FifoSize`]: the FIFO size, after
    /// the checks that every chunk of the rest of the image fills the FIFO.
    /// `read_fifo_status` runs before every chunk, so the checks cover a device
    /// that reports a different FIFO size during the push.
    fn fifo_size_limit<E>(
        &self,
        fifo_size: FifoSize,
        max_transfer: ChunkLimit,
    ) -> Result<ChunkLimit, FifoPushError<E>> {
        let limit = ChunkLimit::new(fifo_size.entries).ok_or(FifoPushError::ZeroFifoSize)?;
        if max_transfer.entries() < limit.entries() {
            return Err(FifoPushError::MaxTransferBelowFifoSize {
                max_transfer: MaxTransfer {
                    entries: max_transfer.entries(),
                },
                fifo_size,
            });
        }
        let remaining = self.remaining();
        if !limit.divides(remaining) {
            return Err(FifoPushError::ImageNotFifoMultiple {
                remaining,
                fifo_size,
            });
        }
        Ok(limit)
    }

    fn write_chunk<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        scratch: &mut [u8],
        limit: ChunkLimit,
    ) -> Result<FifoPushProgress, FifoPushError<R::Error>> {
        let (entries, chunk) = self
            .chunk_len(limit, scratch.len())
            .and_then(|entries| {
                let len = usize::try_from(entries.bytes()).ok()?;
                Some((entries, scratch.get_mut(..len)?))
            })
            .ok_or(FifoPushError::ScratchTooShort)?;
        // `fifo_size_limit` checked that the max transfer size is at least
        // the FIFO size and that the rest of the image is a whole multiple of
        // the FIFO size, so with `FifoChunkCap::FifoSize` only `scratch` can
        // make a chunk shorter than the limit.
        if self.cap == FifoChunkCap::FifoSize && entries < limit.entries() {
            return Err(FifoPushError::ScratchBelowFifoSize);
        }
        self.image.read_at(self.pushed.bytes(), chunk)?;
        if let Err(error) = write_register(regs, RecoveryCommand::IndirectFifoData, chunk) {
            return Err(self.fail(error.into()));
        }
        self.phase = Phase::ReadDeviceStatus(PendingWrite::Chunk { entries });
        Ok(FifoPushProgress::ChunkWritten(entries))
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
        if error != ProtocolError::NoError {
            let command = pending.command();
            return Err(self.fail(FifoPushError::Protocol { command, error }));
        }
        match pending {
            PendingWrite::FifoCtrl => Ok(self.advance(Phase::ReadFifoCtrl)),
            PendingWrite::Chunk { entries } => {
                // `chunk_len` keeps a chunk within the rest of the image, so
                // the sum stays at most `size` and does not saturate.
                self.pushed = self.pushed.saturating_add(entries);
                if self.pushed < self.size {
                    Ok(self.advance(Phase::ReadFifoStatus))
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

    /// The entries of the image that the push has not written. `new` refuses a
    /// size of 0, `read_fifo_ctrl` sets `ReadFifoStatus` with `pushed` at 0,
    /// and `check_device_status` sets `ReadFifoStatus` only while `pushed`
    /// is below `size`, so in `ReadFifoStatus` and `WriteChunk` the
    /// subtraction leaves at least 1 and does not saturate.
    fn remaining(&self) -> FifoEntries {
        self.size.saturating_sub(self.pushed)
    }

    /// Entries in the next chunk, or `None` if `scratch_len` leaves no room
    /// for 1 entry. The chunk holds only whole entries, because the FIFO
    /// indices count entries and a chunk that ended inside an entry would
    /// shift every later byte.
    fn chunk_len(&self, limit: ChunkLimit, scratch_len: usize) -> Option<FifoEntries> {
        let remaining = self.remaining();
        // A scratch buffer past `u32::MAX` entries holds more than any chunk,
        // so the count clamps.
        let scratch_entries = u64::try_from(scratch_len)
            .ok()
            .and_then(FifoEntries::from_bytes_rounded_down)
            .unwrap_or(remaining);
        let entries = remaining.min(limit.entries()).min(scratch_entries);
        (entries.get() != 0).then_some(entries)
    }
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_api::regs::{ComponentMemorySpace, DeviceStatus, FIFO_ENTRY_BYTES};
    use openprot_ocp_recovery_api::ResponseError;
    use util_io::ByteReadError;
    use zerocopy::IntoBytes;

    use super::*;
    use crate::script::{BrokenImage, BusFault, Expect, ScriptedDevice, VecImage};

    /// The component memory space the tests push into.
    const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

    /// The max transfer size the scripted device reports.
    const MAX_TRANSFER_ENTRIES: u32 = 2;

    /// The FIFO size the scripted device reports.
    const FIFO_SIZE_ENTRIES: u32 = 16;

    const ENTRY_BYTES: usize = FIFO_ENTRY_BYTES as usize;

    /// An image of 1 chunk of the max transfer size, then 1 entry.
    const IMAGE: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];

    const IMAGE_ENTRIES: u32 = (IMAGE.len() / ENTRY_BYTES) as u32;

    const _: () = assert!(IMAGE.len().is_multiple_of(ENTRY_BYTES));
    const _: () = assert!(IMAGE_ENTRIES == MAX_TRANSFER_ENTRIES + 1);

    /// The bytes of the first chunk of [`IMAGE`], a chunk of the max transfer
    /// size.
    const FIRST_CHUNK_BYTES: usize = MAX_TRANSFER_ENTRIES as usize * ENTRY_BYTES;

    /// Room for a chunk of the max transfer size.
    const SCRATCH_BYTES: usize = 64;

    /// Upper bound on the steps of a test, far above what a push of
    /// [`IMAGE`] needs.
    const STEP_LIMIT: usize = 100;

    fn push_of(image: &dyn ByteSource) -> FifoImagePush<'_> {
        FifoImagePush::new(
            image,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::UsableCapacity,
        )
        .unwrap()
    }

    /// `DEVICE_STATUS` with `error` in the protocol error field.
    /// `FifoImagePush` reads only the protocol error, so the other fields
    /// keep the values of [`DeviceStatus::pending`].
    fn device_status(error: ProtocolError) -> Expect {
        let mut status = DeviceStatus::pending();
        status.set_protocol_error(error);
        Expect::Read(RecoveryCommand::DeviceStatus, status.as_bytes().to_vec())
    }

    /// `INDIRECT_FIFO_CTRL` bytes: the CMS in byte 0, the reset byte, then
    /// the image size in entries, little endian.
    fn fifo_ctrl_bytes(cms: ComponentMemorySpace, reset: FifoReset, entries: u32) -> Vec<u8> {
        let mut bytes = vec![cms.get(), reset as u8];
        bytes.extend_from_slice(&entries.to_le_bytes());
        bytes
    }

    /// The `INDIRECT_FIFO_CTRL` readback of [`CMS`] and [`IMAGE_ENTRIES`]
    /// with the reset byte as given.
    fn fifo_ctrl_readback(reset: FifoReset) -> Expect {
        Expect::Read(
            RecoveryCommand::IndirectFifoCtrl,
            fifo_ctrl_bytes(CMS, reset, IMAGE_ENTRIES),
        )
    }

    /// `INDIRECT_FIFO_STATUS` with the empty bit (bit 0), the region type,
    /// the FIFO size and the max transfer size as given, and both indices
    /// at 0.
    fn fifo_status_with(
        empty: bool,
        region: FifoRegionType,
        fifo_size_entries: u32,
        max_transfer_entries: u32,
    ) -> Expect {
        let mut bytes = vec![u8::from(empty), region as u8, 0, 0];
        for field in [0, 0, fifo_size_entries, max_transfer_entries] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        Expect::Read(RecoveryCommand::IndirectFifoStatus, bytes)
    }

    fn fifo_status(empty: bool) -> Expect {
        fifo_status_with(
            empty,
            FifoRegionType::Code,
            FIFO_SIZE_ENTRIES,
            MAX_TRANSFER_ENTRIES,
        )
    }

    fn fifo_ctrl_write() -> Expect {
        Expect::Write(
            RecoveryCommand::IndirectFifoCtrl,
            fifo_ctrl_bytes(CMS, FifoReset::Reset, IMAGE_ENTRIES),
        )
    }

    fn first_chunk_write() -> Expect {
        Expect::Write(
            RecoveryCommand::IndirectFifoData,
            IMAGE[..FIRST_CHUNK_BYTES].to_vec(),
        )
    }

    /// The accesses before the first `INDIRECT_FIFO_STATUS` read: the
    /// `INDIRECT_FIFO_CTRL` write, the `DEVICE_STATUS` read without a
    /// protocol error, and the readback after the device cleared the reset
    /// byte.
    fn fifo_ctrl_accesses() -> [Expect; 3] {
        [
            fifo_ctrl_write(),
            device_status(ProtocolError::NoError),
            fifo_ctrl_readback(FifoReset::Idle),
        ]
    }

    /// For the `INDIRECT_FIFO_CTRL` write and the first chunk write, the
    /// command of the write and the accesses up to and including the write.
    /// The chunk write follows [`fifo_ctrl_accesses`] and an empty FIFO.
    fn accesses_up_to_each_write() -> [(RecoveryCommand, Vec<Expect>); 2] {
        let mut up_to_chunk = Vec::from(fifo_ctrl_accesses());
        up_to_chunk.extend([fifo_status(true), first_chunk_write()]);
        [
            (RecoveryCommand::IndirectFifoCtrl, vec![fifo_ctrl_write()]),
            (RecoveryCommand::IndirectFifoData, up_to_chunk),
        ]
    }

    /// Steps `push` until it reports [`FifoPushProgress::Pushed`] or returns an
    /// error, and returns the last result.
    fn run(
        push: &mut FifoImagePush<'_>,
        device: &mut ScriptedDevice,
    ) -> Result<FifoPushProgress, FifoPushError<BusFault>> {
        let mut scratch = [0u8; SCRATCH_BYTES];
        for _ in 0..STEP_LIMIT {
            let result = push.step(device, &mut scratch);
            if matches!(result, Ok(FifoPushProgress::Pushed) | Err(_)) {
                return result;
            }
        }
        panic!("the push did not end within {STEP_LIMIT} steps");
    }

    /// Steps `push` while the step returns [`FifoPushProgress::Continue`], and
    /// returns the first other result.
    fn step_past_continue(
        push: &mut FifoImagePush<'_>,
        device: &mut ScriptedDevice,
        scratch: &mut [u8],
    ) -> Result<FifoPushProgress, FifoPushError<BusFault>> {
        for _ in 0..STEP_LIMIT {
            let result = push.step(device, scratch);
            if result != Ok(FifoPushProgress::Continue) {
                return result;
            }
        }
        panic!("the push returned Continue for {STEP_LIMIT} steps");
    }

    #[test]
    fn the_chunk_limit_bounds_a_scratch_too_large_to_count_in_entries() {
        let image = VecImage(IMAGE.to_vec());
        let push = push_of(&image);
        let limit = ChunkLimit::new(FifoEntries::new(MAX_TRANSFER_ENTRIES)).unwrap();
        assert_eq!(
            push.chunk_len(limit, usize::MAX),
            Some(FifoEntries::new(MAX_TRANSFER_ENTRIES))
        );
    }

    #[test]
    fn the_push_waits_for_an_empty_fifo_and_reads_device_status_after_each_chunk() {
        use FifoPushProgress::{ChunkWritten, Continue, Pushed, Waiting};
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new(fifo_ctrl_accesses().into_iter().chain([
            fifo_status(false),
            fifo_status(true),
            first_chunk_write(),
            device_status(ProtocolError::NoError),
            fifo_status(true),
            Expect::Write(
                RecoveryCommand::IndirectFifoData,
                IMAGE[FIRST_CHUNK_BYTES..].to_vec(),
            ),
            device_status(ProtocolError::NoError),
        ]));
        let last_chunk = IMAGE_ENTRIES - MAX_TRANSFER_ENTRIES;
        // 1 step per access in the script above, then 1 step after the push
        // that makes no access. `pushed_entries` counts a chunk once the
        // `DEVICE_STATUS` read after the chunk reports no protocol error.
        let expected = [
            (Continue, 0),
            (Continue, 0),
            (Continue, 0),
            (Waiting(FifoPushWait::FifoNotEmpty), 0),
            (Continue, 0),
            (ChunkWritten(FifoEntries::new(MAX_TRANSFER_ENTRIES)), 0),
            (Continue, MAX_TRANSFER_ENTRIES),
            (Continue, MAX_TRANSFER_ENTRIES),
            (
                ChunkWritten(FifoEntries::new(last_chunk)),
                MAX_TRANSFER_ENTRIES,
            ),
            (Pushed, IMAGE_ENTRIES),
            (Pushed, IMAGE_ENTRIES),
        ];
        let mut scratch = [0u8; SCRATCH_BYTES];
        for (step, (progress, pushed)) in expected.into_iter().enumerate() {
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Ok(progress),
                "step {step}"
            );
            assert_eq!(push.pushed_entries().get(), pushed, "step {step}");
        }
        device.assert_done();
    }

    /// An image size alignment of 256 bytes.
    const ALIGNMENT_ENTRIES: u32 = 64;

    const ALIGNMENT_BYTES: usize = ALIGNMENT_ENTRIES as usize * ENTRY_BYTES;

    #[test]
    fn new_refuses_an_empty_image_a_partial_entry_and_an_unaligned_size() {
        let alignment = ImageSizeAlignment::new(FifoEntries::new(ALIGNMENT_ENTRIES)).unwrap();
        // Rounded up, `ALIGNMENT_BYTES - 1` fills the alignment, so a size
        // check that rounds a partial entry up would accept this length.
        for len in [0, ALIGNMENT_BYTES - 1, ALIGNMENT_BYTES - ENTRY_BYTES] {
            let image = VecImage(vec![0; len]);
            let refused =
                FifoImagePush::new(&image, CMS, alignment, FifoChunkCap::UsableCapacity).err();
            assert_eq!(
                refused.map(ImageSizeError::bytes),
                Some(u64::try_from(len).unwrap()),
                "{len} bytes"
            );
        }
    }

    #[test]
    fn new_accepts_an_image_of_exactly_the_alignment() {
        let alignment = ImageSizeAlignment::new(FifoEntries::new(ALIGNMENT_ENTRIES)).unwrap();
        let image = VecImage(vec![0; ALIGNMENT_BYTES]);
        assert!(FifoImagePush::new(&image, CMS, alignment, FifoChunkCap::UsableCapacity).is_ok());
    }

    #[test]
    fn new_refuses_a_size_past_the_entry_count_of_indirect_fifo_ctrl() {
        let past_u32 = (u64::from(u32::MAX) + 1) * FIFO_ENTRY_BYTES;
        let image = BrokenImage(past_u32);
        let refused = FifoImagePush::new(
            &image,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::UsableCapacity,
        )
        .err();
        assert_eq!(refused.map(ImageSizeError::bytes), Some(past_u32));
    }

    #[test]
    fn image_size_alignment_new_refuses_an_alignment_of_no_entries() {
        assert_eq!(ImageSizeAlignment::new(FifoEntries::new(0)), None);
    }

    #[test]
    fn a_refused_write_ends_the_push_without_a_further_access() {
        for (command, accesses) in accesses_up_to_each_write() {
            let image = VecImage(IMAGE.to_vec());
            let mut push = push_of(&image);
            let mut device = ScriptedDevice::new(
                accesses
                    .into_iter()
                    .chain([device_status(ProtocolError::LengthWriteError)]),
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
            assert_eq!(push.pushed_entries().get(), 0);
        }
    }

    #[test]
    fn a_failed_chunk_write_ends_the_push() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new(fifo_ctrl_accesses().into_iter().chain([
            fifo_status(true),
            Expect::BusFault(RecoveryCommand::IndirectFifoData),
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
    fn a_failed_fifo_ctrl_write_then_the_write_repeats() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new([
            Expect::BusFault(RecoveryCommand::IndirectFifoCtrl),
            fifo_ctrl_write(),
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
    fn a_failed_or_short_device_status_read_after_a_write_ends_the_push() {
        let Expect::Read(status_command, mut short) = device_status(ProtocolError::NoError) else {
            unreachable!("device_status() returns a read");
        };
        short.pop();
        let short_response = ResponseError::LengthMismatch {
            command: status_command,
            got: short.len(),
        };
        for (command, accesses) in accesses_up_to_each_write() {
            let cases = [
                (
                    Expect::BusFault(status_command),
                    AgentError::Access {
                        command: status_command,
                        error: BusFault,
                    },
                ),
                (
                    Expect::Read(status_command, short.clone()),
                    AgentError::Response(short_response),
                ),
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
    fn a_readback_mismatch_then_the_readback_repeats() {
        let other_cms = ComponentMemorySpace::new(3);
        let other_size = IMAGE_ENTRIES - 1;
        let cases = [
            (
                fifo_ctrl_bytes(other_cms, FifoReset::Idle, IMAGE_ENTRIES),
                FifoPushError::CmsMismatch {
                    written: CMS,
                    read_back: other_cms,
                },
            ),
            (
                fifo_ctrl_bytes(CMS, FifoReset::Idle, other_size),
                FifoPushError::ImageSizeMismatch {
                    written: FifoEntries::new(IMAGE_ENTRIES),
                    read_back: FifoEntries::new(other_size),
                },
            ),
        ];
        for (readback, error) in cases {
            let image = VecImage(IMAGE.to_vec());
            let mut push = push_of(&image);
            let mut device = ScriptedDevice::new([
                fifo_ctrl_write(),
                device_status(ProtocolError::NoError),
                Expect::Read(RecoveryCommand::IndirectFifoCtrl, readback),
                fifo_ctrl_readback(FifoReset::Idle),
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
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new([
            fifo_ctrl_write(),
            device_status(ProtocolError::NoError),
            fifo_ctrl_readback(FifoReset::Reset),
            fifo_ctrl_readback(FifoReset::Idle),
            fifo_status(true),
        ]);
        let mut scratch = [0u8; SCRATCH_BYTES];
        let expected = [
            FifoPushProgress::Continue,
            FifoPushProgress::Continue,
            FifoPushProgress::Waiting(FifoPushWait::FifoResetPending),
            FifoPushProgress::Continue,
            FifoPushProgress::Continue,
        ];
        for (step, progress) in expected.into_iter().enumerate() {
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Ok(progress),
                "step {step}"
            );
        }
        device.assert_done();
    }

    #[test]
    fn a_short_readback_then_the_readback_repeats() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let Expect::Read(command, mut short) = fifo_ctrl_readback(FifoReset::Idle) else {
            unreachable!("fifo_ctrl_readback() returns a read");
        };
        short.pop();
        let mut device = ScriptedDevice::new([
            fifo_ctrl_write(),
            device_status(ProtocolError::NoError),
            Expect::Read(command, short.clone()),
            fifo_ctrl_readback(FifoReset::Idle),
        ]);
        let short_response = ResponseError::LengthMismatch {
            command,
            got: short.len(),
        };
        assert_eq!(
            run(&mut push, &mut device),
            Err(FifoPushError::Register(AgentError::Response(
                short_response
            )))
        );
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(FifoPushProgress::Continue)
        );
        device.assert_done();
    }

    #[test]
    fn a_short_fifo_status_then_the_status_read_repeats() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let Expect::Read(command, mut short) = fifo_status(true) else {
            unreachable!("fifo_status() returns a read");
        };
        short.pop();
        let mut device = ScriptedDevice::new(
            fifo_ctrl_accesses()
                .into_iter()
                .chain([Expect::Read(command, short.clone()), fifo_status(true)]),
        );
        let short_response = ResponseError::LengthMismatch {
            command,
            got: short.len(),
        };
        assert_eq!(
            run(&mut push, &mut device),
            Err(FifoPushError::Register(AgentError::Response(
                short_response
            )))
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
        let cases = [
            (FifoRegionType::Code, true),
            (FifoRegionType::Log, false),
            (FifoRegionType::VendorWriteOnly, true),
            (FifoRegionType::VendorReadOnly, false),
            (FifoRegionType::Unsupported, false),
        ];
        for (region, writable) in cases {
            let image = VecImage(IMAGE.to_vec());
            let mut push = push_of(&image);
            let status = fifo_status_with(true, region, FIFO_SIZE_ENTRIES, MAX_TRANSFER_ENTRIES);
            let mut script: Vec<Expect> =
                fifo_ctrl_accesses().into_iter().chain([status]).collect();
            if writable {
                script.push(first_chunk_write());
            }
            let mut device = ScriptedDevice::new(script);
            let mut scratch = [0u8; SCRATCH_BYTES];
            for _ in fifo_ctrl_accesses() {
                assert_eq!(
                    push.step(&mut device, &mut scratch),
                    Ok(FifoPushProgress::Continue)
                );
            }
            if writable {
                assert_eq!(
                    push.step(&mut device, &mut scratch),
                    Ok(FifoPushProgress::Continue),
                    "{region:?}"
                );
                assert_eq!(
                    push.step(&mut device, &mut scratch),
                    Ok(FifoPushProgress::ChunkWritten(FifoEntries::new(
                        MAX_TRANSFER_ENTRIES
                    ))),
                    "{region:?}"
                );
            } else {
                assert_eq!(
                    push.step(&mut device, &mut scratch),
                    Err(FifoPushError::RegionNotWritable(region)),
                    "{region:?}"
                );
            }
            device.assert_done();
        }
    }

    #[test]
    fn an_unusable_fifo_then_the_status_read_repeats() {
        let reserved = IndirectFifoStatus::RESERVED_ENTRIES;
        let cases = [
            (
                FifoChunkCap::UsableCapacity,
                FifoRegionType::Log,
                FIFO_SIZE_ENTRIES,
                MAX_TRANSFER_ENTRIES,
                FifoPushError::RegionNotWritable(FifoRegionType::Log),
            ),
            (
                FifoChunkCap::UsableCapacity,
                FifoRegionType::Code,
                FIFO_SIZE_ENTRIES,
                0,
                FifoPushError::ZeroMaxTransfer,
            ),
            (
                FifoChunkCap::UsableCapacity,
                FifoRegionType::Code,
                reserved,
                MAX_TRANSFER_ENTRIES,
                FifoPushError::ZeroUsableCapacity,
            ),
            (
                FifoChunkCap::FifoSize,
                FifoRegionType::Code,
                0,
                MAX_TRANSFER_ENTRIES,
                FifoPushError::ZeroFifoSize,
            ),
            (
                FifoChunkCap::FifoSize,
                FifoRegionType::Code,
                MAX_TRANSFER_ENTRIES + 1,
                MAX_TRANSFER_ENTRIES,
                FifoPushError::MaxTransferBelowFifoSize {
                    max_transfer: MaxTransfer {
                        entries: FifoEntries::new(MAX_TRANSFER_ENTRIES),
                    },
                    fifo_size: FifoSize {
                        entries: FifoEntries::new(MAX_TRANSFER_ENTRIES + 1),
                    },
                },
            ),
            (
                FifoChunkCap::FifoSize,
                FifoRegionType::Code,
                MAX_TRANSFER_ENTRIES,
                MAX_TRANSFER_ENTRIES,
                FifoPushError::ImageNotFifoMultiple {
                    remaining: FifoEntries::new(IMAGE_ENTRIES),
                    fifo_size: FifoSize {
                        entries: FifoEntries::new(MAX_TRANSFER_ENTRIES),
                    },
                },
            ),
        ];
        // The `ImageNotFifoMultiple` row needs an image size that is not a
        // whole multiple of the max transfer size, which the row reports as
        // the FIFO size.
        const _: () = assert!(!IMAGE_ENTRIES.is_multiple_of(MAX_TRANSFER_ENTRIES));
        for (cap, region, fifo_size, max_transfer, error) in cases {
            let image = VecImage(IMAGE.to_vec());
            let mut push = FifoImagePush::new(&image, CMS, ImageSizeAlignment::ENTRY, cap).unwrap();
            // The second status lets the push write a chunk. With
            // `FifoChunkCap::UsableCapacity` the max transfer size of
            // `fifo_status` caps the chunk. With `FifoChunkCap::FifoSize` the
            // FIFO and the max transfer size hold the whole image, so the
            // chunk holds the whole image.
            let usable = match cap {
                FifoChunkCap::UsableCapacity => fifo_status(true),
                FifoChunkCap::FifoSize => {
                    fifo_status_with(true, FifoRegionType::Code, IMAGE_ENTRIES, IMAGE_ENTRIES)
                }
            };
            let chunk_entries = match cap {
                FifoChunkCap::UsableCapacity => MAX_TRANSFER_ENTRIES,
                FifoChunkCap::FifoSize => IMAGE_ENTRIES,
            };
            let chunk_bytes = usize::try_from(FifoEntries::new(chunk_entries).bytes()).unwrap();
            // The FIFO of the first status is not empty, so a check of the
            // empty bit first would return `FifoPushWait::FifoNotEmpty`. The
            // script holds no chunk write before the second status, so a
            // chunk write after the first status fails the script.
            let mut device = ScriptedDevice::new(fifo_ctrl_accesses().into_iter().chain([
                fifo_status_with(false, region, fifo_size, max_transfer),
                usable,
                Expect::Write(
                    RecoveryCommand::IndirectFifoData,
                    IMAGE[..chunk_bytes].to_vec(),
                ),
            ]));
            assert_eq!(run(&mut push, &mut device), Err(error));
            let mut scratch = [0u8; SCRATCH_BYTES];
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Ok(FifoPushProgress::Continue)
            );
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Ok(FifoPushProgress::ChunkWritten(FifoEntries::new(
                    chunk_entries
                )))
            );
            device.assert_done();
        }
    }

    #[test]
    fn the_chunk_cap_decides_whether_a_chunk_can_fill_the_reserved_entries() {
        // With `FifoChunkCap::UsableCapacity` the chunk is the shorter of the
        // max transfer size and the FIFO size less the reserved entries. In
        // the second row the max transfer size exceeds the FIFO size, so a
        // chunk of the max transfer size would not fit into the FIFO.
        // With `FifoChunkCap::FifoSize` the chunk is the FIFO size, so those
        // rows give a max transfer size of at least the FIFO size and a
        // FIFO size that divides the image. The last `UsableCapacity` row
        // and the `FifoSize` row after it differ only in the cap.
        let reserved = IndirectFifoStatus::RESERVED_ENTRIES;
        // The `FifoSize` row with a FIFO of the reserved entries needs an
        // image size that is a whole multiple of the reserved entries.
        const _: () = assert!(IMAGE_ENTRIES.is_multiple_of(IndirectFifoStatus::RESERVED_ENTRIES));
        let cases = [
            (
                FifoChunkCap::UsableCapacity,
                MAX_TRANSFER_ENTRIES,
                MAX_TRANSFER_ENTRIES,
                MAX_TRANSFER_ENTRIES - reserved,
            ),
            (
                FifoChunkCap::UsableCapacity,
                MAX_TRANSFER_ENTRIES,
                MAX_TRANSFER_ENTRIES + reserved,
                MAX_TRANSFER_ENTRIES - reserved,
            ),
            (
                FifoChunkCap::UsableCapacity,
                MAX_TRANSFER_ENTRIES + reserved,
                MAX_TRANSFER_ENTRIES,
                MAX_TRANSFER_ENTRIES,
            ),
            (
                FifoChunkCap::FifoSize,
                reserved,
                MAX_TRANSFER_ENTRIES,
                reserved,
            ),
            (
                FifoChunkCap::UsableCapacity,
                IMAGE_ENTRIES,
                IMAGE_ENTRIES,
                IMAGE_ENTRIES - reserved,
            ),
            (
                FifoChunkCap::FifoSize,
                IMAGE_ENTRIES,
                IMAGE_ENTRIES,
                IMAGE_ENTRIES,
            ),
        ];
        for (cap, fifo_size, max_transfer, entries) in cases {
            let image = VecImage(IMAGE.to_vec());
            let mut push = FifoImagePush::new(&image, CMS, ImageSizeAlignment::ENTRY, cap).unwrap();
            let chunk_bytes = usize::try_from(FifoEntries::new(entries).bytes()).unwrap();
            let mut device = ScriptedDevice::new(fifo_ctrl_accesses().into_iter().chain([
                fifo_status_with(true, FifoRegionType::Code, fifo_size, max_transfer),
                Expect::Write(
                    RecoveryCommand::IndirectFifoData,
                    IMAGE[..chunk_bytes].to_vec(),
                ),
            ]));
            let mut scratch = [0u8; SCRATCH_BYTES];
            assert_eq!(
                step_past_continue(&mut push, &mut device, &mut scratch),
                Ok(FifoPushProgress::ChunkWritten(FifoEntries::new(entries))),
                "{cap:?}, FIFO size {fifo_size}, max transfer size {max_transfer}"
            );
            device.assert_done();
        }
    }

    #[test]
    fn a_chunk_ends_at_the_last_whole_entry_the_scratch_buffer_holds() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new(fifo_ctrl_accesses().into_iter().chain([
            fifo_status(true),
            Expect::Write(
                RecoveryCommand::IndirectFifoData,
                IMAGE[..ENTRY_BYTES].to_vec(),
            ),
        ]));
        // Room for 1 entry and half of the next entry.
        let mut scratch = vec![0u8; ENTRY_BYTES + ENTRY_BYTES / 2];
        assert_eq!(
            step_past_continue(&mut push, &mut device, &mut scratch),
            Ok(FifoPushProgress::ChunkWritten(FifoEntries::new(1)))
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
        .unwrap();
        let mut device = ScriptedDevice::new(fifo_ctrl_accesses().into_iter().chain([
            fifo_status_with(true, FifoRegionType::Code, IMAGE_ENTRIES, IMAGE_ENTRIES),
            Expect::Write(RecoveryCommand::IndirectFifoData, IMAGE.to_vec()),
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
            Ok(FifoPushProgress::ChunkWritten(FifoEntries::new(
                IMAGE_ENTRIES
            )))
        );
        device.assert_done();
    }

    #[test]
    fn image_not_fifo_multiple_after_the_fifo_size_changes() {
        // The first status reports a FIFO of 1 entry, so the first chunk
        // holds 1 entry. The second status reports a FIFO of the whole
        // image, which the rest of the image cannot fill.
        const FIRST_FIFO_ENTRIES: u32 = 1;
        const REST_ENTRIES: u32 = IMAGE_ENTRIES - FIRST_FIFO_ENTRIES;
        const _: () = assert!(!REST_ENTRIES.is_multiple_of(IMAGE_ENTRIES));
        let first_chunk_bytes =
            usize::try_from(FifoEntries::new(FIRST_FIFO_ENTRIES).bytes()).unwrap();
        let image = VecImage(IMAGE.to_vec());
        let mut push = FifoImagePush::new(
            &image,
            CMS,
            ImageSizeAlignment::ENTRY,
            FifoChunkCap::FifoSize,
        )
        .unwrap();
        let mut device = ScriptedDevice::new(fifo_ctrl_accesses().into_iter().chain([
            fifo_status_with(
                true,
                FifoRegionType::Code,
                FIRST_FIFO_ENTRIES,
                MAX_TRANSFER_ENTRIES,
            ),
            Expect::Write(
                RecoveryCommand::IndirectFifoData,
                IMAGE[..first_chunk_bytes].to_vec(),
            ),
            device_status(ProtocolError::NoError),
            fifo_status_with(true, FifoRegionType::Code, IMAGE_ENTRIES, IMAGE_ENTRIES),
        ]));
        assert_eq!(
            run(&mut push, &mut device),
            Err(FifoPushError::ImageNotFifoMultiple {
                remaining: FifoEntries::new(REST_ENTRIES),
                fifo_size: FifoSize {
                    entries: FifoEntries::new(IMAGE_ENTRIES),
                },
            })
        );
        assert_eq!(push.pushed_entries(), FifoEntries::new(FIRST_FIFO_ENTRIES));
        device.assert_done();
    }

    #[test]
    fn scratch_too_short_then_a_longer_scratch_writes_the_chunk() {
        let image = VecImage(IMAGE.to_vec());
        let mut push = push_of(&image);
        let mut device = ScriptedDevice::new(
            fifo_ctrl_accesses()
                .into_iter()
                .chain([fifo_status(true), first_chunk_write()]),
        );
        let mut short = vec![0u8; ENTRY_BYTES - 1];
        assert_eq!(
            step_past_continue(&mut push, &mut device, &mut short),
            Err(FifoPushError::ScratchTooShort)
        );
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(FifoPushProgress::ChunkWritten(FifoEntries::new(
                MAX_TRANSFER_ENTRIES
            )))
        );
        device.assert_done();
    }

    #[test]
    fn an_image_read_fault_writes_no_chunk_and_the_image_read_repeats() {
        let image = BrokenImage(u64::try_from(IMAGE.len()).unwrap());
        let mut push = push_of(&image);
        let mut device =
            ScriptedDevice::new(fifo_ctrl_accesses().into_iter().chain([fifo_status(true)]));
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
                    written: FifoEntries::new(3),
                    read_back: FifoEntries::new(2),
                },
                "image size of 3 entries written, 2 read back".to_string(),
            ),
            (
                FifoPushError::RegionNotWritable(FifoRegionType::Log),
                "region type Log is not writable".to_string(),
            ),
            (
                FifoPushError::ZeroMaxTransfer,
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
                FifoPushError::MaxTransferBelowFifoSize {
                    max_transfer: MaxTransfer {
                        entries: FifoEntries::new(2),
                    },
                    fifo_size: FifoSize {
                        entries: FifoEntries::new(3),
                    },
                },
                "max transfer size of 2 entries below the FIFO size of 3 entries".to_string(),
            ),
            (
                FifoPushError::ImageNotFifoMultiple {
                    remaining: FifoEntries::new(3),
                    fifo_size: FifoSize {
                        entries: FifoEntries::new(2),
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
