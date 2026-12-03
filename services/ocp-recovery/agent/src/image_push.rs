// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The push of 1 image through the FIFO of section 8.2.5.

use core::num::NonZeroU32;

use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, FifoEntries, FifoRegionType, FifoReset, FifoStatusBits, IndirectFifoCtrl,
    IndirectFifoStatus, MaxTransfer, ProtocolError, FIFO_ENTRY_BYTES,
};
use openprot_ocp_recovery_api::RecoveryCommand;
use util_io::{ByteReadError, ByteSource};

use crate::register_access::{read_register, write_register};
use crate::{read_device_status, AgentError, RegisterAccess};

/// The multiple of FIFO entries the device requires for an image size.
///
/// The spec gives the device no field to report such a multiple, so the
/// caller passes the multiple the device documents. [`ImageMultiple::ENTRY`]
/// accepts every size of whole entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageMultiple(NonZeroU32);

impl ImageMultiple {
    /// 1 entry, the "4B unit" of section 9.2.
    pub const ENTRY: Self = Self(NonZeroU32::MIN);

    /// A multiple of `entries` FIFO entries, or `None` for 0 entries, which
    /// divide no image size.
    pub const fn new(entries: u32) -> Option<Self> {
        match NonZeroU32::new(entries) {
            Some(entries) => Some(Self(entries)),
            None => None,
        }
    }
}

/// An image size in bytes that [`ImagePush::new`] refuses: 0, a size that
/// is not a multiple of the [`ImageMultiple`], or a size past the 32-bit
/// entry count of `INDIRECT_FIFO_CTRL`. Only `ImagePush::new` builds an
/// `ImageSizeError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSizeError(u64);

impl ImageSizeError {
    /// The image size in bytes.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Why a step of [`ImagePush`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushError<E> {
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
    /// from the space the Recovery Agent wrote. The step compares the
    /// component memory space before the image size.
    CmsMismatch {
        /// The component memory space the Recovery Agent wrote.
        announced: ComponentMemorySpace,
        /// The component memory space in the response of the device.
        read_back: ComponentMemorySpace,
    },
    /// `INDIRECT_FIFO_CTRL` reads back the component memory space the
    /// Recovery Agent wrote and a different image size.
    ImageSizeMismatch {
        /// The image size the Recovery Agent wrote.
        announced: FifoEntries,
        /// The image size in the response of the device.
        read_back: FifoEntries,
    },
    /// `INDIRECT_FIFO_STATUS` reports a region type that the Recovery Agent
    /// does not write: a log, a vendor-defined read-only region or an
    /// unsupported region.
    RegionNotWritable(FifoRegionType),
    /// `INDIRECT_FIFO_STATUS` reports a max transfer size of 0 entries, so
    /// no `INDIRECT_FIFO_DATA` write can carry a chunk.
    ZeroMaxTransfer,
    /// The scratch buffer holds less than 1 FIFO entry.
    ScratchTooShort,
    /// The image source failed a read.
    ImageRead(ByteReadError),
    /// An earlier step ended the push. The step that returns `PushEnded`
    /// makes no access.
    PushEnded,
}

impl<E> From<AgentError<E>> for PushError<E> {
    fn from(error: AgentError<E>) -> Self {
        Self::Register(error)
    }
}

impl<E> From<ByteReadError> for PushError<E> {
    fn from(error: ByteReadError) -> Self {
        Self::ImageRead(error)
    }
}

impl<E: core::fmt::Display> core::fmt::Display for PushError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Register(error) => core::fmt::Display::fmt(error, f),
            Self::Protocol { command, error } => {
                write!(f, "{command:?} write reported protocol error {error:?}")
            }
            Self::CmsMismatch {
                announced,
                read_back,
            } => write!(
                f,
                "component memory space {} written, {} read back",
                announced.get(),
                read_back.get()
            ),
            Self::ImageSizeMismatch {
                announced,
                read_back,
            } => write!(
                f,
                "image size of {} entries written, {} read back",
                announced.get(),
                read_back.get()
            ),
            Self::RegionNotWritable(region) => {
                write!(f, "region type {region:?} is not writable")
            }
            Self::ZeroMaxTransfer => f.write_str("max transfer size of 0 entries"),
            Self::ScratchTooShort => f.write_str("scratch buffer shorter than 1 FIFO entry"),
            Self::ImageRead(error) => write!(f, "image read failed: {error}"),
            Self::PushEnded => f.write_str("the push has ended"),
        }
    }
}

impl<E: core::fmt::Debug + core::fmt::Display> core::error::Error for PushError<E> {}

/// What a step of [`ImagePush`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushProgress {
    /// The access succeeded, and the next step makes the next access.
    Continue,
    /// The step wrote a chunk to `INDIRECT_FIFO_DATA`. The field holds the
    /// length of the chunk in FIFO entries.
    ChunkWritten(FifoEntries),
    /// The FIFO holds entries the device has not read yet. The caller decides
    /// how long to wait before the next step.
    Waiting,
    /// The device took every chunk of the image without a protocol error.
    Pushed,
}

/// A write whose protocol error the next `DEVICE_STATUS` read checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingWrite {
    /// `INDIRECT_FIFO_CTRL` with the FIFO reset and the image size.
    Announcement,
    /// A chunk of `entries` FIFO entries to `INDIRECT_FIFO_DATA`.
    Chunk { entries: FifoEntries },
}

impl PendingWrite {
    const fn command(self) -> RecoveryCommand {
        match self {
            Self::Announcement => RecoveryCommand::IndirectFifoCtrl,
            Self::Chunk { .. } => RecoveryCommand::IndirectFifoData,
        }
    }
}

/// The access the next [`ImagePush::step`] makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Announce,
    ReadAnnouncement,
    ReadFifoStatus,
    /// `max_transfer` comes from the `INDIRECT_FIFO_STATUS` read before the
    /// write and holds at least 1 entry.
    WriteChunk {
        max_transfer: MaxTransfer,
    },
    Confirm(PendingWrite),
    Ended,
    Pushed,
}

/// The push of 1 image into a component memory space, from the
/// `INDIRECT_FIFO_CTRL` write to the confirmation of the last chunk.
///
/// `ImagePush` counts the image size and the progress of the push in FIFO
/// entries, as the FIFO registers do. [`ImagePush::new`] reads the image
/// length in bytes, and [`ImagePush::step`] takes `scratch` in bytes. An
/// [`ImageSizeError`] holds the size in bytes, because a refused size can
/// end inside an entry.
///
/// [`ImagePush::step`] makes 1 register access per call and returns without
/// waiting, so the caller decides how long to wait after
/// [`PushProgress::Waiting`]. After each write the next step reads
/// `DEVICE_STATUS`, because a write gets no response and the protocol error
/// in byte 1 is the only report of a refused write. Before each chunk the
/// step reads `INDIRECT_FIFO_STATUS`, and while the FIFO holds entries the
/// step returns [`PushProgress::Waiting`].
///
/// After an error the next step repeats the step that failed, except after
/// the errors below, which end the push. Every step after them returns
/// [`PushError::PushEnded`] and makes no access.
///
/// - [`PushError::Protocol`]: the device refused a write.
/// - [`PushError::Register`] from the `DEVICE_STATUS` read after a write: the
///   device clears the protocol error when it sends the response, so a
///   second read can report no error for a refused write.
/// - [`PushError::Register`] with [`AgentError::Access`] from a chunk write:
///   the device may have stored the chunk, so a second write could store the
///   chunk twice.
pub struct ImagePush<'a> {
    image: &'a dyn ByteSource,
    cms: ComponentMemorySpace,
    size: FifoEntries,
    phase: Phase,
    pushed: FifoEntries,
}

impl<'a> ImagePush<'a> {
    /// Prepares the push of `image` into `cms`.
    ///
    /// # Errors
    ///
    /// `new` returns [`ImageSizeError`] with the image size for a size the
    /// device cannot take. The doc of `ImageSizeError` lists the sizes.
    pub fn new(
        image: &'a dyn ByteSource,
        cms: ComponentMemorySpace,
        multiple: ImageMultiple,
    ) -> Result<Self, ImageSizeError> {
        let len = image.len();
        // A rounded-up count that gives back `len` means `len` holds whole
        // entries.
        let size = FifoEntries::from_bytes_rounded_up(len)
            .filter(|size| size.bytes() == len)
            .filter(|size| size.get() != 0 && size.get() % multiple.0.get() == 0)
            .ok_or(ImageSizeError(len))?;
        Ok(Self {
            image,
            cms,
            size,
            phase: Phase::Announce,
            pushed: FifoEntries::new(0),
        })
    }

    /// How many entries of the image the device took without a protocol
    /// error.
    pub fn pushed_entries(&self) -> FifoEntries {
        self.pushed
    }

    /// Makes the next register access of the push.
    ///
    /// `scratch` holds a chunk between the image read and the FIFO write. A
    /// chunk is the shortest of `scratch.len()`, the max transfer size the
    /// device reports and the rest of the image, rounded down to whole
    /// entries. The max transfer size of the device can exceed the write
    /// limit of the transport, such as 252 bytes on SMBus, so the caller
    /// passes a `scratch` no longer than that limit.
    ///
    /// # Errors
    ///
    /// `step` returns:
    ///
    /// - [`PushError::Register`]: the transport fails an access, which
    ///   [`AgentError::Access`] reports, or the Recovery Agent refuses a
    ///   response of a length the command table does not allow or with a
    ///   field value the spec does not define, which [`AgentError::Response`]
    ///   reports. The docs of [`read_device_status`] and
    ///   [`RecoveryRegister::parse`](openprot_ocp_recovery_api::regs::RecoveryRegister::parse)
    ///   name the [`ResponseError`](openprot_ocp_recovery_api::ResponseError)
    ///   for each refused response.
    /// - [`PushError::Protocol`]: the device reports a protocol error in the
    ///   response to the `DEVICE_STATUS` read after a write.
    /// - [`PushError::CmsMismatch`]: `INDIRECT_FIFO_CTRL` reads back a
    ///   different component memory space from the space the Recovery Agent
    ///   wrote.
    /// - [`PushError::ImageSizeMismatch`]: `INDIRECT_FIFO_CTRL` reads back a
    ///   different image size from the size the Recovery Agent wrote.
    /// - [`PushError::RegionNotWritable`]: `INDIRECT_FIFO_STATUS` reports a
    ///   region type that the Recovery Agent does not write.
    /// - [`PushError::ZeroMaxTransfer`]: `INDIRECT_FIFO_STATUS` reports a max
    ///   transfer size of 0 entries.
    /// - [`PushError::ScratchTooShort`]: `scratch` holds less than 1 FIFO
    ///   entry.
    /// - [`PushError::ImageRead`]: the image source failed the read of the
    ///   next chunk.
    /// - [`PushError::PushEnded`]: an earlier step ended the push.
    ///
    /// The doc of [`ImagePush`] lists the errors that end the push.
    pub fn step<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        scratch: &mut [u8],
    ) -> Result<PushProgress, PushError<R::Error>> {
        match self.phase {
            Phase::Announce => self.announce(regs),
            Phase::ReadAnnouncement => self.read_announcement(regs),
            Phase::ReadFifoStatus => self.read_fifo_status(regs),
            Phase::WriteChunk { max_transfer } => self.write_chunk(regs, scratch, max_transfer),
            Phase::Confirm(pending) => self.confirm(regs, pending),
            Phase::Ended => Err(PushError::PushEnded),
            Phase::Pushed => Ok(PushProgress::Pushed),
        }
    }

    fn announce<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<PushProgress, PushError<R::Error>> {
        let bytes = IndirectFifoCtrl::agent_write(self.cms, FifoReset::Reset, self.size);
        write_register(regs, RecoveryCommand::IndirectFifoCtrl, &bytes)?;
        Ok(self.advance(Phase::Confirm(PendingWrite::Announcement)))
    }

    fn read_announcement<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<PushProgress, PushError<R::Error>> {
        let ctrl = read_register::<IndirectFifoCtrl, _>(regs)?;
        if ctrl.cms() != self.cms {
            return Err(PushError::CmsMismatch {
                announced: self.cms,
                read_back: ctrl.cms(),
            });
        }
        if ctrl.image_size() != self.size {
            return Err(PushError::ImageSizeMismatch {
                announced: self.size,
                read_back: ctrl.image_size(),
            });
        }
        Ok(self.advance(Phase::ReadFifoStatus))
    }

    /// Checks the region type and the max transfer size before the empty
    /// bit, so for a region or a max transfer size the push cannot use, the
    /// step returns an error, not [`PushProgress::Waiting`].
    fn read_fifo_status<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
    ) -> Result<PushProgress, PushError<R::Error>> {
        let status = read_register::<IndirectFifoStatus, _>(regs)?;
        let region = status.region_type();
        if !agent_writes(region) {
            return Err(PushError::RegionNotWritable(region));
        }
        let max_transfer = status.max_transfer();
        if max_transfer.entries.get() == 0 {
            return Err(PushError::ZeroMaxTransfer);
        }
        if !status.status().contains(FifoStatusBits::EMPTY) {
            return Ok(PushProgress::Waiting);
        }
        Ok(self.advance(Phase::WriteChunk { max_transfer }))
    }

    fn write_chunk<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        scratch: &mut [u8],
        max_transfer: MaxTransfer,
    ) -> Result<PushProgress, PushError<R::Error>> {
        let (entries, chunk) = self
            .chunk_len(max_transfer, scratch.len())
            .and_then(|entries| {
                let len = usize::try_from(entries.bytes()).ok()?;
                Some((entries, scratch.get_mut(..len)?))
            })
            .ok_or(PushError::ScratchTooShort)?;
        self.image.read_at(self.pushed.bytes(), chunk)?;
        if let Err(error) = write_register(regs, RecoveryCommand::IndirectFifoData, chunk) {
            return Err(self.end(error.into()));
        }
        self.phase = Phase::Confirm(PendingWrite::Chunk { entries });
        Ok(PushProgress::ChunkWritten(entries))
    }

    fn confirm<R: RegisterAccess>(
        &mut self,
        regs: &mut R,
        pending: PendingWrite,
    ) -> Result<PushProgress, PushError<R::Error>> {
        let status = match read_device_status(regs) {
            Ok(status) => status,
            Err(error) => return Err(self.end(error.into())),
        };
        let error = status.protocol_error();
        if error != ProtocolError::NoError {
            let command = pending.command();
            return Err(self.end(PushError::Protocol { command, error }));
        }
        match pending {
            PendingWrite::Announcement => Ok(self.advance(Phase::ReadAnnouncement)),
            PendingWrite::Chunk { entries } => {
                self.pushed = FifoEntries::new(self.pushed.get().saturating_add(entries.get()));
                if self.pushed.get() < self.size.get() {
                    Ok(self.advance(Phase::ReadFifoStatus))
                } else {
                    self.phase = Phase::Pushed;
                    Ok(PushProgress::Pushed)
                }
            }
        }
    }

    fn advance(&mut self, next: Phase) -> PushProgress {
        self.phase = next;
        PushProgress::Continue
    }

    /// Every later step returns [`PushError::PushEnded`] and makes no access.
    fn end<E>(&mut self, error: PushError<E>) -> PushError<E> {
        self.phase = Phase::Ended;
        error
    }

    /// Entries in the next chunk, or `None` if `scratch_len` leaves no room
    /// for 1 entry. The chunk holds only whole entries, because the FIFO
    /// indices count entries and a chunk that ended inside an entry would
    /// shift every later byte.
    fn chunk_len(&self, max_transfer: MaxTransfer, scratch_len: usize) -> Option<FifoEntries> {
        let remaining = self.size.get().saturating_sub(self.pushed.get());
        let scratch_entries = u64::try_from(scratch_len).unwrap_or(u64::MAX) / FIFO_ENTRY_BYTES;
        let scratch_entries = u32::try_from(scratch_entries).unwrap_or(u32::MAX);
        let entries = remaining
            .min(max_transfer.entries.get())
            .min(scratch_entries);
        (entries != 0).then(|| FifoEntries::new(entries))
    }
}

/// Whether the Recovery Agent writes a FIFO of type `region`. The spec marks
/// the code region and the vendor-defined write-only region as write only,
/// the log and the vendor-defined read-only region as read only, and
/// `Unsupported` marks an address space out of range.
const fn agent_writes(region: FifoRegionType) -> bool {
    match region {
        FifoRegionType::Code | FifoRegionType::VendorWriteOnly => true,
        FifoRegionType::Log | FifoRegionType::VendorReadOnly | FifoRegionType::Unsupported => false,
    }
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_api::regs::ComponentMemorySpace;
    use openprot_ocp_recovery_api::ResponseError;
    use util_io::ByteReadError;

    use super::*;
    use crate::script::{BrokenImage, BusFault, Expect, ScriptedDevice, SliceImage};

    /// The component memory space the tests push into.
    const CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

    /// The max transfer size the scripted device reports.
    const MAX_TRANSFER_ENTRIES: u32 = 2;

    /// The FIFO size the scripted device reports.
    const FIFO_SIZE_ENTRIES: u32 = 16;

    /// An image of 1 chunk of the max transfer size, then 1 entry.
    const IMAGE: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];

    /// Room for a chunk of the max transfer size.
    const SCRATCH_BYTES: usize = 64;

    /// Upper bound on the steps of a test, far above what a push of
    /// [`IMAGE`] needs.
    const STEP_LIMIT: usize = 100;

    /// `DEVICE_STATUS` bytes 0 to 6: Recovery Pending (0x4), the protocol
    /// error in byte 1, then no reason code, heartbeat and vendor status.
    fn device_status(error: ProtocolError) -> Expect {
        Expect::Read(
            RecoveryCommand::DeviceStatus,
            vec![0x4, error as u8, 0, 0, 0, 0, 0],
        )
    }

    /// `INDIRECT_FIFO_STATUS` with the empty bit (bit 0), the region type and
    /// the max transfer size as given, the indices at 0 and
    /// [`FIFO_SIZE_ENTRIES`].
    fn fifo_status_with(empty: bool, region: FifoRegionType, max_transfer_entries: u32) -> Expect {
        let mut bytes = vec![u8::from(empty), region as u8, 0, 0];
        for field in [0, 0, FIFO_SIZE_ENTRIES, max_transfer_entries] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        Expect::Read(RecoveryCommand::IndirectFifoStatus, bytes)
    }

    /// [`fifo_status_with`] for the code region and [`MAX_TRANSFER_ENTRIES`].
    fn fifo_status(empty: bool) -> Expect {
        fifo_status_with(empty, FifoRegionType::Code, MAX_TRANSFER_ENTRIES)
    }

    /// The accesses that announce the image size of [`IMAGE`] for [`CMS`]:
    /// the `INDIRECT_FIFO_CTRL` write of the CMS byte, the reset byte 0x1
    /// and the image size in entries, the `DEVICE_STATUS` read without a
    /// protocol error, and the readback after the device cleared the reset
    /// byte.
    fn announcement() -> [Expect; 3] {
        [
            Expect::Write(RecoveryCommand::IndirectFifoCtrl, vec![2, 0x1, 3, 0, 0, 0]),
            device_status(ProtocolError::NoError),
            Expect::Read(RecoveryCommand::IndirectFifoCtrl, vec![2, 0x0, 3, 0, 0, 0]),
        ]
    }

    /// Steps `push` until it reports [`PushProgress::Pushed`] or returns an
    /// error, and returns every result.
    fn run(
        push: &mut ImagePush<'_>,
        device: &mut ScriptedDevice,
    ) -> Vec<Result<PushProgress, PushError<BusFault>>> {
        let mut scratch = [0u8; SCRATCH_BYTES];
        let mut results = Vec::new();
        let ended = (0..STEP_LIMIT).any(|_| {
            let result = push.step(device, &mut scratch);
            results.push(result);
            matches!(result, Ok(PushProgress::Pushed) | Err(_))
        });
        assert!(ended, "the push did not end within {STEP_LIMIT} steps");
        results
    }

    #[test]
    fn the_push_waits_for_an_empty_fifo_and_confirms_each_chunk() {
        use PushProgress::{ChunkWritten, Continue, Pushed, Waiting};
        let image = SliceImage(IMAGE.to_vec());
        let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
        let mut device = ScriptedDevice::new(announcement().into_iter().chain([
            fifo_status(false),
            fifo_status(true),
            Expect::Write(RecoveryCommand::IndirectFifoData, IMAGE[..8].to_vec()),
            device_status(ProtocolError::NoError),
            fifo_status(true),
            Expect::Write(RecoveryCommand::IndirectFifoData, IMAGE[8..].to_vec()),
            device_status(ProtocolError::NoError),
        ]));
        // 1 step per access in the script above, then 1 step after the push
        // that makes no access. `pushed_entries` counts a chunk once the
        // `DEVICE_STATUS` read confirms the chunk.
        let expected = [
            (Continue, 0),
            (Continue, 0),
            (Continue, 0),
            (Waiting, 0),
            (Continue, 0),
            (ChunkWritten(FifoEntries::new(2)), 0),
            (Continue, 2),
            (Continue, 2),
            (ChunkWritten(FifoEntries::new(1)), 2),
            (Pushed, 3),
            (Pushed, 3),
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

    #[test]
    fn new_refuses_a_size_the_fifo_registers_or_the_device_cannot_take() {
        let multiple = ImageMultiple::new(64).unwrap();
        // An empty image, a size that ends inside an entry, and whole entries
        // that are not a multiple of `multiple`.
        for len in [0, 13, 12] {
            let image = SliceImage(vec![0; len]);
            let refused = ImagePush::new(&image, CMS, multiple).err();
            assert_eq!(
                refused.map(ImageSizeError::get),
                Some(u64::try_from(len).unwrap()),
                "{len} bytes"
            );
        }
        // 1 entry past the 32-bit entry count of `INDIRECT_FIFO_CTRL`.
        let past_u32 = (u64::from(u32::MAX) + 1) * FIFO_ENTRY_BYTES;
        let image = BrokenImage(past_u32);
        let refused = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).err();
        assert_eq!(refused.map(ImageSizeError::get), Some(past_u32));
        // The smallest image size that `multiple` accepts.
        let image = SliceImage(vec![0; 256]);
        assert!(ImagePush::new(&image, CMS, multiple).is_ok());
        assert_eq!(ImageMultiple::new(0), None);
    }

    #[test]
    fn a_refused_chunk_ends_the_push_without_a_further_access() {
        let image = SliceImage(IMAGE.to_vec());
        let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
        let mut device = ScriptedDevice::new(announcement().into_iter().chain([
            fifo_status(true),
            Expect::Write(RecoveryCommand::IndirectFifoData, IMAGE[..8].to_vec()),
            device_status(ProtocolError::LengthWriteError),
        ]));
        let refused = PushError::Protocol {
            command: RecoveryCommand::IndirectFifoData,
            error: ProtocolError::LengthWriteError,
        };
        assert_eq!(run(&mut push, &mut device).last(), Some(&Err(refused)));
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Err(PushError::PushEnded)
        );
        device.assert_done();
        assert_eq!(push.pushed_entries().get(), 0);
    }

    #[test]
    fn a_failed_chunk_write_ends_the_push() {
        let image = SliceImage(IMAGE.to_vec());
        let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
        let mut device = ScriptedDevice::new(announcement().into_iter().chain([
            fifo_status(true),
            Expect::BusFault(RecoveryCommand::IndirectFifoData),
        ]));
        let lost = PushError::Register(AgentError::Access {
            command: RecoveryCommand::IndirectFifoData,
            error: BusFault,
        });
        assert_eq!(run(&mut push, &mut device).last(), Some(&Err(lost)));
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Err(PushError::PushEnded)
        );
        device.assert_done();
    }

    #[test]
    fn a_failed_announcement_write_returns_an_error_and_the_next_step_writes_again() {
        let image = SliceImage(IMAGE.to_vec());
        let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
        let [write, ..] = announcement();
        let mut device =
            ScriptedDevice::new([Expect::BusFault(RecoveryCommand::IndirectFifoCtrl), write]);
        let lost = PushError::Register(AgentError::Access {
            command: RecoveryCommand::IndirectFifoCtrl,
            error: BusFault,
        });
        assert_eq!(run(&mut push, &mut device).last(), Some(&Err(lost)));
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(PushProgress::Continue)
        );
        device.assert_done();
    }

    #[test]
    fn a_failed_or_short_status_read_after_a_write_ends_the_push() {
        // `device_status(NoError)` without the last byte.
        let Expect::Read(command, mut short) = device_status(ProtocolError::NoError) else {
            unreachable!("device_status() returns a read");
        };
        short.pop();
        let short_response = ResponseError::LengthMismatch {
            command,
            got: short.len(),
        };
        let cases = [
            (
                Expect::BusFault(command),
                AgentError::Access {
                    command,
                    error: BusFault,
                },
            ),
            (
                Expect::Read(command, short),
                AgentError::Response(short_response),
            ),
        ];
        for (status_read, error) in cases {
            let image = SliceImage(IMAGE.to_vec());
            let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
            let [write, ..] = announcement();
            let mut device = ScriptedDevice::new([write, status_read]);
            assert_eq!(
                run(&mut push, &mut device).last(),
                Some(&Err(PushError::Register(error)))
            );
            let mut scratch = [0u8; SCRATCH_BYTES];
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Err(PushError::PushEnded)
            );
            device.assert_done();
        }
    }

    #[test]
    fn a_readback_mismatch_returns_an_error_and_the_next_step_reads_again() {
        let other_cms = ComponentMemorySpace::new(3);
        let cases = [
            (
                vec![other_cms.get(), 0x0, 3, 0, 0, 0],
                PushError::CmsMismatch {
                    announced: CMS,
                    read_back: other_cms,
                },
            ),
            (
                vec![CMS.get(), 0x0, 2, 0, 0, 0],
                PushError::ImageSizeMismatch {
                    announced: FifoEntries::new(3),
                    read_back: FifoEntries::new(2),
                },
            ),
        ];
        for (readback, error) in cases {
            let image = SliceImage(IMAGE.to_vec());
            let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
            let [write, status, matching_readback] = announcement();
            let mut device = ScriptedDevice::new([
                write,
                status,
                Expect::Read(RecoveryCommand::IndirectFifoCtrl, readback),
                matching_readback,
            ]);
            assert_eq!(run(&mut push, &mut device).last(), Some(&Err(error)));
            let mut scratch = [0u8; SCRATCH_BYTES];
            assert_eq!(
                push.step(&mut device, &mut scratch),
                Ok(PushProgress::Continue)
            );
            device.assert_done();
        }
    }

    #[test]
    fn a_short_readback_returns_a_response_error_and_the_next_step_reads_again() {
        let image = SliceImage(IMAGE.to_vec());
        let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
        // The readback of `announcement()` without its last byte.
        let [write, status, Expect::Read(command, mut short)] = announcement() else {
            unreachable!("announcement() ends with the readback");
        };
        short.pop();
        let [.., readback] = announcement();
        let mut device = ScriptedDevice::new([
            write,
            status,
            Expect::Read(command, short.clone()),
            readback,
        ]);
        let short_response = ResponseError::LengthMismatch {
            command: RecoveryCommand::IndirectFifoCtrl,
            got: short.len(),
        };
        assert_eq!(
            run(&mut push, &mut device).last(),
            Some(&Err(PushError::Register(AgentError::Response(
                short_response
            ))))
        );
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(PushProgress::Continue)
        );
        device.assert_done();
    }

    #[test]
    fn a_short_fifo_status_returns_a_response_error_and_the_next_step_reads_again() {
        let image = SliceImage(IMAGE.to_vec());
        let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
        // The bytes of `fifo_status(true)` without the last byte.
        let Expect::Read(command, mut short) = fifo_status(true) else {
            unreachable!("fifo_status() returns a read");
        };
        short.pop();
        let mut device = ScriptedDevice::new(
            announcement()
                .into_iter()
                .chain([Expect::Read(command, short.clone()), fifo_status(true)]),
        );
        let short_response = ResponseError::LengthMismatch {
            command: RecoveryCommand::IndirectFifoStatus,
            got: short.len(),
        };
        assert_eq!(
            run(&mut push, &mut device).last(),
            Some(&Err(PushError::Register(AgentError::Response(
                short_response
            ))))
        );
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(PushProgress::Continue)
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
            let image = SliceImage(IMAGE.to_vec());
            let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
            let mut device =
                ScriptedDevice::new(announcement().into_iter().chain([fifo_status_with(
                    true,
                    region,
                    MAX_TRANSFER_ENTRIES,
                )]));
            let mut scratch = [0u8; SCRATCH_BYTES];
            for _ in announcement() {
                assert_eq!(
                    push.step(&mut device, &mut scratch),
                    Ok(PushProgress::Continue)
                );
            }
            let expected = if writable {
                Ok(PushProgress::Continue)
            } else {
                Err(PushError::RegionNotWritable(region))
            };
            assert_eq!(push.step(&mut device, &mut scratch), expected, "{region:?}");
            device.assert_done();
        }
    }

    #[test]
    fn a_zero_max_transfer_size_returns_an_error_before_the_empty_bit_and_the_next_step_reads_again(
    ) {
        let image = SliceImage(IMAGE.to_vec());
        let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
        // The FIFO of the first status is not empty, so a check of the empty
        // bit first would return `Waiting`.
        let mut device = ScriptedDevice::new(announcement().into_iter().chain([
            fifo_status_with(false, FifoRegionType::Code, 0),
            fifo_status(true),
            Expect::Write(RecoveryCommand::IndirectFifoData, IMAGE[..8].to_vec()),
        ]));
        assert_eq!(
            run(&mut push, &mut device).last(),
            Some(&Err(PushError::ZeroMaxTransfer))
        );
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(PushProgress::Continue)
        );
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(PushProgress::ChunkWritten(FifoEntries::new(2)))
        );
        device.assert_done();
    }

    #[test]
    fn a_chunk_ends_at_the_last_whole_entry_the_scratch_buffer_holds() {
        let entry = usize::try_from(FIFO_ENTRY_BYTES).unwrap();
        let image = SliceImage(IMAGE.to_vec());
        let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
        let mut device = ScriptedDevice::new(announcement().into_iter().chain([
            fifo_status(true),
            Expect::Write(RecoveryCommand::IndirectFifoData, IMAGE[..entry].to_vec()),
        ]));
        // Room for 1 entry and half of the next entry.
        let mut scratch = vec![0u8; entry + entry / 2];
        let mut result = Ok(PushProgress::Continue);
        while result == Ok(PushProgress::Continue) {
            result = push.step(&mut device, &mut scratch);
        }
        assert_eq!(result, Ok(PushProgress::ChunkWritten(FifoEntries::new(1))));
        device.assert_done();
    }

    #[test]
    fn a_scratch_buffer_shorter_than_an_entry_returns_an_error_and_a_longer_buffer_writes_the_chunk(
    ) {
        let image = SliceImage(IMAGE.to_vec());
        let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
        let mut device = ScriptedDevice::new(announcement().into_iter().chain([
            fifo_status(true),
            Expect::Write(RecoveryCommand::IndirectFifoData, IMAGE[..8].to_vec()),
        ]));
        let mut short = vec![0u8; usize::try_from(FIFO_ENTRY_BYTES).unwrap() - 1];
        let mut result = Ok(PushProgress::Continue);
        while result == Ok(PushProgress::Continue) {
            result = push.step(&mut device, &mut short);
        }
        assert_eq!(result, Err(PushError::ScratchTooShort));
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(
            push.step(&mut device, &mut scratch),
            Ok(PushProgress::ChunkWritten(FifoEntries::new(2)))
        );
        device.assert_done();
    }

    #[test]
    fn an_image_read_fault_stops_the_chunk_before_the_write_and_the_next_step_reads_again() {
        let image = BrokenImage(u64::try_from(IMAGE.len()).unwrap());
        let mut push = ImagePush::new(&image, CMS, ImageMultiple::ENTRY).unwrap();
        let mut device = ScriptedDevice::new(announcement().into_iter().chain([fifo_status(true)]));
        let fault = PushError::ImageRead(ByteReadError::Storage);
        assert_eq!(run(&mut push, &mut device).last(), Some(&Err(fault)));
        let mut scratch = [0u8; SCRATCH_BYTES];
        assert_eq!(push.step(&mut device, &mut scratch), Err(fault));
        device.assert_done();
    }

    #[test]
    fn push_error_display_prints_entry_counts_and_passes_register_errors_on() {
        let refused = ResponseError::UndefinedValue(RecoveryCommand::ProtCap);
        let cases = [
            (
                PushError::<BusFault>::Register(AgentError::Response(refused)),
                refused.to_string(),
            ),
            (
                PushError::Protocol {
                    command: RecoveryCommand::IndirectFifoData,
                    error: ProtocolError::LengthWriteError,
                },
                "IndirectFifoData write reported protocol error LengthWriteError".to_string(),
            ),
            (
                PushError::CmsMismatch {
                    announced: CMS,
                    read_back: ComponentMemorySpace::new(3),
                },
                "component memory space 2 written, 3 read back".to_string(),
            ),
            (
                PushError::ImageSizeMismatch {
                    announced: FifoEntries::new(3),
                    read_back: FifoEntries::new(2),
                },
                "image size of 3 entries written, 2 read back".to_string(),
            ),
            (
                PushError::RegionNotWritable(FifoRegionType::Log),
                "region type Log is not writable".to_string(),
            ),
            (
                PushError::ZeroMaxTransfer,
                "max transfer size of 0 entries".to_string(),
            ),
            (
                PushError::ScratchTooShort,
                "scratch buffer shorter than 1 FIFO entry".to_string(),
            ),
            (
                PushError::ImageRead(ByteReadError::Storage),
                format!("image read failed: {}", ByteReadError::Storage),
            ),
            (PushError::PushEnded, "the push has ended".to_string()),
        ];
        for (error, expected) in cases {
            assert_eq!(error.to_string(), expected);
        }
    }
}
