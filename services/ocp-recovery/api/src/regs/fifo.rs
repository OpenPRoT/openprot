// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! `INDIRECT_FIFO_CTRL` and `INDIRECT_FIFO_STATUS`, the FIFO the Recovery
//! Agent pushes an image through.
//!
//! The registers count sizes and indices in entries of [`FIFO_ENTRY_BYTES`]
//! bytes. [`FifoEntryCount`] holds an entry count, and byte counts are `u64`,
//! the smallest type that holds `u32::MAX` entries as a byte count.
//!
//! Both registers on the wire, with the struct field that holds each part.
//! Multi-byte fields are little endian. The `offset_of!` asserts below the
//! structs check the byte numbers.
//!
//! ```text
//! INDIRECT_FIFO_CTRL (IndirectFifoCtrl)
//!          +----------------------+
//! byte 0   | cms                  |  ComponentMemorySpace
//!          +----------------------+
//! byte 1   | reset                |  FifoReset: Idle or Reset
//!          +----------------------+
//! 2 to 5   | image_size           |  image size in entries
//!          +----------------------+
//!
//! INDIRECT_FIFO_STATUS (IndirectFifoStatus)
//!          +----------------------+
//! byte 0   | status               |  FifoStatusBits: bit 0 EMPTY,
//!          |                      |  bit 1 FULL, bits 2 to 7 reserved
//!          +----------------------+
//! byte 1   | region_type          |  FifoRegionType
//!          +----------------------+
//! 2 to 3   | reserved             |
//!          +----------------------+
//! 4 to 7   | write_index          |  in entries
//!          +----------------------+
//! 8 to 11  | read_index           |  in entries
//!          +----------------------+
//! 12 to 15 | fifo_size            |  FifoSize
//!          +----------------------+
//! 16 to 19 | max_transfer_size    |  MaxTransferSize
//!          +----------------------+
//! ```

use core::mem::offset_of;

use zerocopy::little_endian::{U16, U32};
use zerocopy::{Immutable, IntoBytes, KnownLayout, TryFromBytes};

use super::{
    decode_field, sized_write, struct_matches_command_table, ComponentMemorySpace, FieldAt,
    RecoveryRegister,
};
use crate::command::{Access, RecoveryCommand};
use crate::error::WireError;

// ============================================================================
// Entry counts, shared by both registers
// ============================================================================

/// Bytes in 1 FIFO entry, the "4B unit" of section 9.2.
pub const FIFO_ENTRY_BYTES: u64 = 4;

/// The number of entries that `bytes` bytes fill, rounded up as
/// [`FifoEntryCount::from_bytes_rounded_up`] explains. Returns a `u64` and not
/// a [`FifoEntryCount`], because the count for a long image or transfer can
/// exceed the 32-bit register field: `from_bytes_rounded_up` refuses such a
/// count, and [`IndirectFifoStatus::advance_indices`] wraps it at the FIFO
/// size.
const fn entry_count_rounded_up(bytes: u64) -> u64 {
    bytes.div_ceil(FIFO_ENTRY_BYTES)
}

/// A count of FIFO entries. The FIFO registers count in entries, not in
/// bytes, so a separate type keeps an entry count from passing as a byte
/// count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FifoEntryCount(u32);

impl FifoEntryCount {
    /// Builds a count from a number of entries, for the FIFO size and the
    /// max transfer size the device reports in `INDIRECT_FIFO_STATUS`.
    pub const fn new(entry_count: u32) -> Self {
        Self(entry_count)
    }

    /// Turns the length of an image in bytes into the entry count the
    /// Recovery Agent writes to `INDIRECT_FIFO_CTRL`. The last entry of an
    /// image whose length does not divide by [`FIFO_ENTRY_BYTES`] holds fewer
    /// bytes, so the count rounds up. Returns `None` if the count does not
    /// fit the 32-bit register field.
    pub const fn from_bytes_rounded_up(bytes: u64) -> Option<Self> {
        Self::from_u64(entry_count_rounded_up(bytes))
    }

    /// The number of whole entries that fit in `bytes` bytes. A partial
    /// entry at the end does not count. Returns `None` if the count does
    /// not fit 32 bits.
    pub const fn from_bytes_rounded_down(bytes: u64) -> Option<Self> {
        Self::from_u64(bytes / FIFO_ENTRY_BYTES)
    }

    /// The number of entries that `bytes` bytes fill, for a length that
    /// holds whole entries only. Returns `None` if `bytes` ends inside an
    /// entry or the count does not fit 32 bits.
    pub const fn from_bytes_exact(bytes: u64) -> Option<Self> {
        if !bytes.is_multiple_of(FIFO_ENTRY_BYTES) {
            return None;
        }
        Self::from_u64(bytes / FIFO_ENTRY_BYTES)
    }

    /// `entry_count` as a [`FifoEntryCount`], or `None` past `u32::MAX`.
    const fn from_u64(entry_count: u64) -> Option<Self> {
        if entry_count > u32::MAX as u64 {
            return None;
        }
        Some(Self(entry_count as u32))
    }

    /// The entry count as a number, for writing it to a 32-bit register
    /// field.
    pub const fn get(self) -> u32 {
        self.0
    }

    /// The count in bytes, for code that works with byte lengths, such as
    /// the FIFO formulas and the size of 1 transfer. `u32::MAX` entries
    /// times `FIFO_ENTRY_BYTES` fits a `u64`.
    pub const fn size_in_bytes(self) -> u64 {
        self.0 as u64 * FIFO_ENTRY_BYTES
    }

    /// The sum of the 2 counts, or [`u32::MAX`] entries for a sum past 32
    /// bits.
    pub const fn saturating_add(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }

    /// `self` minus `other`, or 0 entries when `other` holds more entries
    /// than `self`.
    pub const fn saturating_sub(self, other: Self) -> Self {
        Self(self.0.saturating_sub(other.0))
    }
}

/// The FIFO size field of `INDIRECT_FIFO_STATUS`. `FifoSize` and
/// [`MaxTransferSize`] are separate types, so a `code_region` call that swaps
/// the 2 arguments fails to compile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FifoSize {
    /// The FIFO size in entries.
    pub entry_count: FifoEntryCount,
}

/// The max transfer size field of `INDIRECT_FIFO_STATUS`, the largest
/// payload 1 `INDIRECT_FIFO_DATA` access may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxTransferSize {
    /// The max transfer size in entries.
    pub entry_count: FifoEntryCount,
}

/// The bytes of `u32::MAX` entries, the most a [`FifoEntryCount`] counts.
const MAX_ENTRY_COUNT_BYTES: u64 = u32::MAX as u64 * FIFO_ENTRY_BYTES;

// `FifoEntryCount::from_bytes_rounded_up` rounds a partial entry up, keeps a
// whole entry, accepts `u32::MAX` whole entries and refuses 1 byte more.
// `FifoEntryCount::size_in_bytes` turns `u32::MAX` entries back into the byte
// count without an overflow.
const _: () = {
    const fn rounds_up_to(bytes: u64, entry_count: u32) -> bool {
        match FifoEntryCount::from_bytes_rounded_up(bytes) {
            Some(rounded_entry_count) => rounded_entry_count.get() == entry_count,
            None => false,
        }
    }
    assert!(rounds_up_to(0, 0));
    assert!(rounds_up_to(FIFO_ENTRY_BYTES, 1));
    assert!(rounds_up_to(FIFO_ENTRY_BYTES + 1, 2));
    assert!(rounds_up_to(MAX_ENTRY_COUNT_BYTES, u32::MAX));
    assert!(FifoEntryCount::from_bytes_rounded_up(MAX_ENTRY_COUNT_BYTES + 1).is_none());
    assert!(FifoEntryCount::new(u32::MAX).size_in_bytes() == 0x3_ffff_fffc);
};

// `FifoEntryCount::saturating_add` stops at `u32::MAX` entries and
// `FifoEntryCount::saturating_sub` stops at 0 entries.
const _: () = {
    let one_entry = FifoEntryCount::new(1);
    assert!(
        FifoEntryCount::new(u32::MAX)
            .saturating_add(one_entry)
            .get()
            == u32::MAX
    );
    assert!(FifoEntryCount::new(0).saturating_sub(one_entry).get() == 0);
    assert!(FifoEntryCount::new(2).saturating_add(one_entry).get() == 3);
    assert!(FifoEntryCount::new(2).saturating_sub(one_entry).get() == 1);
};

// `FifoEntryCount::from_bytes_rounded_down` drops a partial entry, keeps a
// whole entry, accepts `u32::MAX` whole entries followed by a partial entry,
// and refuses 1 more whole entry.
const _: () = {
    const fn rounds_down_to(bytes: u64, entry_count: u32) -> bool {
        match FifoEntryCount::from_bytes_rounded_down(bytes) {
            Some(rounded_entry_count) => rounded_entry_count.get() == entry_count,
            None => false,
        }
    }
    assert!(rounds_down_to(FIFO_ENTRY_BYTES - 1, 0));
    assert!(rounds_down_to(FIFO_ENTRY_BYTES, 1));
    assert!(rounds_down_to(FIFO_ENTRY_BYTES + 1, 1));
    assert!(rounds_down_to(
        MAX_ENTRY_COUNT_BYTES + FIFO_ENTRY_BYTES - 1,
        u32::MAX
    ));
    assert!(
        FifoEntryCount::from_bytes_rounded_down(MAX_ENTRY_COUNT_BYTES + FIFO_ENTRY_BYTES).is_none()
    );
};

// `FifoEntryCount::from_bytes_exact` keeps 0 bytes and a whole entry, refuses
// 1 byte less and 1 byte more than a whole entry, accepts `u32::MAX` whole
// entries and refuses 1 more whole entry.
const _: () = {
    const fn is_exactly(bytes: u64, entry_count: u32) -> bool {
        match FifoEntryCount::from_bytes_exact(bytes) {
            Some(exact_entry_count) => exact_entry_count.get() == entry_count,
            None => false,
        }
    }
    assert!(is_exactly(0, 0));
    assert!(is_exactly(FIFO_ENTRY_BYTES, 1));
    assert!(FifoEntryCount::from_bytes_exact(FIFO_ENTRY_BYTES - 1).is_none());
    assert!(FifoEntryCount::from_bytes_exact(FIFO_ENTRY_BYTES + 1).is_none());
    assert!(is_exactly(MAX_ENTRY_COUNT_BYTES, u32::MAX));
    assert!(FifoEntryCount::from_bytes_exact(MAX_ENTRY_COUNT_BYTES + FIFO_ENTRY_BYTES).is_none());
};

// ============================================================================
// INDIRECT_FIFO_CTRL
// ============================================================================

/// The values of the `INDIRECT_FIFO_CTRL` reset byte.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(u8)]
pub enum FifoReset {
    /// No reset is in flight.
    #[default]
    Idle = 0x0,
    /// The Recovery Agent requests a reset of the FIFO indices.
    Reset = 0x1,
}

/// `INDIRECT_FIFO_CTRL`, which selects the FIFO region and sizes the image.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct IndirectFifoCtrl {
    cms: ComponentMemorySpace,
    reset: FifoReset,
    image_size: U32,
}

/// Field reads that the device and the Recovery Agent both use.
impl IndirectFifoCtrl {
    /// Encoded size in bytes.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// The component memory space the Recovery Agent selected.
    pub fn cms(&self) -> ComponentMemorySpace {
        self.cms
    }

    /// Whether the Recovery Agent requested a reset the device has not
    /// performed.
    pub fn reset_requested(&self) -> bool {
        self.reset == FifoReset::Reset
    }

    /// The size of the image the Recovery Agent announced.
    pub fn image_size(&self) -> FifoEntryCount {
        FifoEntryCount(self.image_size.get())
    }
}

/// Operations only the device performs.
impl IndirectFifoCtrl {
    /// Returns a write off the wire as the array
    /// [`Self::apply_agent_write`] takes.
    ///
    /// # Errors
    ///
    /// `from_wire` returns [`WireError::LengthMismatch`] for a write of a
    /// length other than [`Self::SIZE`].
    pub fn from_wire(bytes: &[u8]) -> Result<&[u8; Self::SIZE], WireError> {
        sized_write(RecoveryCommand::IndirectFifoCtrl, bytes)
    }

    /// Stores a write from the Recovery Agent.
    ///
    /// The reset byte holds the FIFO reset the Recovery Agent requests, and
    /// the device clears the reset byte with `clear_reset` when it resets the
    /// FIFO. The device starts a FIFO reset only on the reset request in the
    /// reset byte, because a reset the device started without the request
    /// would zero the indices while the Recovery Agent pushes the next image.
    ///
    /// # Errors
    ///
    /// `apply_agent_write` returns [`WireError::UnsupportedParameter`] when
    /// the reset byte holds a value that [`FifoReset`] does not define.
    /// A refused write stores no byte: `apply_agent_write` decodes every byte
    /// before it stores any.
    pub fn apply_agent_write(&mut self, bytes: &[u8; Self::SIZE]) -> Result<(), WireError> {
        let command = RecoveryCommand::IndirectFifoCtrl;
        *self = Self {
            cms: FieldAt::<{ offset_of!(Self, cms) }>::read(bytes),
            reset: decode_field(command, bytes, offset_of!(Self, reset))?,
            image_size: FieldAt::<{ offset_of!(Self, image_size) }>::read(bytes),
        };
        Ok(())
    }

    /// Writes [`FifoReset::Idle`] to the reset byte after the device reset the
    /// FIFO indices.
    pub fn clear_reset(&mut self) {
        self.reset = FifoReset::Idle;
    }
}

/// Operations only the Recovery Agent performs.
impl IndirectFifoCtrl {
    /// The bytes a Recovery Agent writes to select a FIFO region, request a
    /// reset and announce the image size. The caller builds `image_size`
    /// from the image length with [`FifoEntryCount::from_bytes_exact`].
    pub fn agent_write(
        cms: ComponentMemorySpace,
        reset: FifoReset,
        image_size: FifoEntryCount,
    ) -> [u8; Self::SIZE] {
        zerocopy::transmute!(Self {
            cms,
            reset,
            image_size: U32::new(image_size.get()),
        })
    }
}

impl RecoveryRegister for IndirectFifoCtrl {
    const COMMAND: RecoveryCommand = RecoveryCommand::IndirectFifoCtrl;
}

// `IndirectFifoCtrl` has the length the command table gives
// `INDIRECT_FIFO_CTRL`, and the command table lets the Recovery Agent write the
// register.
const _: () = assert!(struct_matches_command_table::<IndirectFifoCtrl>(
    IndirectFifoCtrl::COMMAND
));
const _: () = assert!(matches!(
    RecoveryCommand::IndirectFifoCtrl.access(),
    Access::ReadWrite
));

// The byte numbers of section 9.2 are the truth for the field order.
const _: () = {
    assert!(offset_of!(IndirectFifoCtrl, reset) == 1);
    assert!(offset_of!(IndirectFifoCtrl, image_size) == 2);
};

// ============================================================================
// INDIRECT_FIFO_STATUS
// ============================================================================

bitflags::bitflags! {
    /// The bits of the `INDIRECT_FIFO_STATUS` status byte.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct FifoStatusBits: u8 {
        /// The FIFO is empty.
        const EMPTY = 1 << 0;
        /// The FIFO is full.
        const FULL = 1 << 1;
    }
}

/// The region types of the `INDIRECT_FIFO_STATUS` region type byte.
///
/// `INDIRECT_STATUS` gives the [`Self::VendorDefinedRegionReadOnly`] code the
/// meaning read/write and adds a read-only code that `INDIRECT_FIFO_STATUS`
/// does not list, so `FifoRegionType` decodes only the `INDIRECT_FIFO_STATUS`
/// region type byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(u8)]
pub enum FifoRegionType {
    /// Code space the Recovery Agent writes the recovery image into.
    Code = 0b000,
    /// A log in the debug format, which the Recovery Agent reads.
    Log = 0b001,
    /// A vendor-defined region the Recovery Agent writes.
    VendorDefinedRegionWriteOnly = 0b100,
    /// A vendor-defined region the Recovery Agent reads.
    VendorDefinedRegionReadOnly = 0b101,
    /// The address space is out of range.
    UnsupportedRegion = 0b111,
}

/// The access the Recovery Agent has to a FIFO region, from the access type
/// that section 9.2 gives each [`FifoRegionType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FifoRegionAccess {
    /// Write access only, as for the code space that the Recovery Agent
    /// pushes an image into.
    WriteOnly,
    /// Read access only, as for the log that the Recovery Agent reads.
    ReadOnly,
    /// No access: the Device reports the address space as out of range.
    Unsupported,
}

impl FifoRegionType {
    /// The access that section 9.2 lists for the region type.
    pub const fn access(self) -> FifoRegionAccess {
        match self {
            Self::Code | Self::VendorDefinedRegionWriteOnly => FifoRegionAccess::WriteOnly,
            Self::Log | Self::VendorDefinedRegionReadOnly => FifoRegionAccess::ReadOnly,
            Self::UnsupportedRegion => FifoRegionAccess::Unsupported,
        }
    }
}

// Section 9.2 access types, stated again to pin `FifoRegionType::access`.
const _: () = {
    assert!(matches!(
        FifoRegionType::Code.access(),
        FifoRegionAccess::WriteOnly
    ));
    assert!(matches!(
        FifoRegionType::Log.access(),
        FifoRegionAccess::ReadOnly
    ));
    assert!(matches!(
        FifoRegionType::VendorDefinedRegionWriteOnly.access(),
        FifoRegionAccess::WriteOnly
    ));
    assert!(matches!(
        FifoRegionType::VendorDefinedRegionReadOnly.access(),
        FifoRegionAccess::ReadOnly
    ));
    assert!(matches!(
        FifoRegionType::UnsupportedRegion.access(),
        FifoRegionAccess::Unsupported
    ));
};

/// `INDIRECT_FIFO_STATUS`, the FIFO indices and sizes.
///
/// The indices count entries. For the write-only code region the Recovery
/// Agent advances the write index and the device advances the read index.
#[repr(C)]
#[derive(Debug, Clone, Copy, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct IndirectFifoStatus {
    status: u8,
    region_type: FifoRegionType,
    reserved: U16,
    write_index: U32,
    read_index: U32,
    fifo_size: U32,
    max_transfer_size: U32,
}

/// Holds the write index and the read index, each wrapped at the FIFO size,
/// which is above 0. Each field counts entries.
struct WrappedIndices {
    write_index: u64,
    read_index: u64,
    fifo_size: u64,
}

/// Field reads that the device and the Recovery Agent both use.
impl IndirectFifoStatus {
    /// Encoded size in bytes.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// How many entries the FIFO keeps free, so that a full FIFO and an
    /// empty FIFO show different indices (section 8.2.5).
    pub const RESERVED_ENTRY_COUNT: u32 = 1;

    /// The bits of the status byte.
    pub fn status(&self) -> FifoStatusBits {
        FifoStatusBits::from_bits_retain(self.status)
    }

    /// The region type.
    pub fn region_type(&self) -> FifoRegionType {
        self.region_type
    }

    /// The write index in entries.
    pub const fn write_index(&self) -> u32 {
        self.write_index.get()
    }

    /// The read index in entries.
    pub const fn read_index(&self) -> u32 {
        self.read_index.get()
    }

    /// The FIFO size.
    pub const fn fifo_size(&self) -> FifoSize {
        FifoSize {
            entry_count: FifoEntryCount::new(self.fifo_size.get()),
        }
    }

    /// The max transfer size.
    pub const fn max_transfer_size(&self) -> MaxTransferSize {
        MaxTransferSize {
            entry_count: FifoEntryCount::new(self.max_transfer_size.get()),
        }
    }

    /// The usable capacity of the FIFO (section 8.2.5): the FIFO size minus
    /// [`Self::RESERVED_ENTRY_COUNT`].
    pub const fn usable_capacity(&self) -> FifoEntryCount {
        let usable_entry_count = self
            .fifo_size
            .get()
            .saturating_sub(Self::RESERVED_ENTRY_COUNT);
        FifoEntryCount(usable_entry_count)
    }

    /// [`Self::usable_capacity`] in bytes.
    pub const fn usable_capacity_bytes(&self) -> u64 {
        self.usable_capacity().size_in_bytes()
    }

    /// FIFO Space Remaining of section 8.2.5, in bytes:
    /// (Read Index - (Write Index + 1) + FIFO Size) % FIFO Size entries, where
    /// the 1 is [`Self::RESERVED_ENTRY_COUNT`].
    /// `space_remaining_bytes` returns 0 for a FIFO size of 0.
    pub const fn space_remaining_bytes(&self) -> u64 {
        let Some(WrappedIndices {
            write_index,
            read_index,
            fifo_size,
        }) = self.wrapped_indices()
        else {
            return 0;
        };
        (read_index + fifo_size - (write_index + Self::RESERVED_ENTRY_COUNT as u64) % fifo_size)
            % fifo_size
            * FIFO_ENTRY_BYTES
    }

    /// FIFO Occupancy of section 8.2.5, in bytes:
    /// (Write Index - Read Index + FIFO Size) % FIFO Size entries.
    /// `occupancy_bytes` returns 0 for a FIFO size of 0.
    pub const fn occupancy_bytes(&self) -> u64 {
        let Some(WrappedIndices {
            write_index,
            read_index,
            fifo_size,
        }) = self.wrapped_indices()
        else {
            return 0;
        };
        (write_index + fifo_size - read_index) % fifo_size * FIFO_ENTRY_BYTES
    }

    /// Both indices wrapped at the FIFO size, or `None` for a FIFO size of
    /// 0. The wrap keeps each subtraction in the formulas of section
    /// 8.2.5 at 0 or above.
    const fn wrapped_indices(&self) -> Option<WrappedIndices> {
        let fifo_size = self.fifo_size.get() as u64;
        if fifo_size == 0 {
            return None;
        }
        Some(WrappedIndices {
            write_index: self.write_index.get() as u64 % fifo_size,
            read_index: self.read_index.get() as u64 % fifo_size,
            fifo_size,
        })
    }
}

/// Operations only the device performs.
impl IndirectFifoStatus {
    /// Describes the code region the Recovery Agent pushes an image into, or
    /// returns `None` for sizes `code_region` refuses. A caller with constant
    /// sizes can unwrap the result in a `const` item, so a refused pair fails
    /// the build.
    ///
    /// Section 9.2 recommends a FIFO size bigger than the max transfer size,
    /// and `code_region` requires a max transfer size of at most
    /// [`Self::usable_capacity_bytes`], because the device NACKs a transfer
    /// that does not fit in the FIFO (section 8.2.5). A max transfer size of
    /// 0 lets the Recovery Agent push no byte, so `code_region` refuses it
    /// too.
    pub const fn code_region(
        fifo_size: FifoSize,
        max_transfer_size: MaxTransferSize,
    ) -> Option<Self> {
        let mut region = Self {
            status: FifoStatusBits::empty().bits(),
            region_type: FifoRegionType::Code,
            reserved: U16::ZERO,
            write_index: U32::ZERO,
            read_index: U32::ZERO,
            fifo_size: U32::new(fifo_size.entry_count.get()),
            max_transfer_size: U32::new(max_transfer_size.entry_count.get()),
        };
        let max_transfer_bytes = max_transfer_size.entry_count.size_in_bytes();
        if max_transfer_bytes == 0 || max_transfer_bytes > region.usable_capacity_bytes() {
            return None;
        }
        region.update_status();
        Some(region)
    }

    /// The status the device serves while the CMS index in
    /// `INDIRECT_FIFO_CTRL` does not support the access type. Section 8.2.5
    /// requires [`FifoRegionType::UnsupportedRegion`] for that CMS index.
    ///
    /// Both sizes are 0, so the status byte reads `EMPTY` and `FULL`, and a
    /// Recovery Agent that checks `FULL` before a write does not write.
    pub const fn unsupported_region() -> Self {
        let mut region = Self {
            status: FifoStatusBits::empty().bits(),
            region_type: FifoRegionType::UnsupportedRegion,
            reserved: U16::ZERO,
            write_index: U32::ZERO,
            read_index: U32::ZERO,
            fifo_size: U32::ZERO,
            max_transfer_size: U32::ZERO,
        };
        region.update_status();
        region
    }

    /// The device calls `reset_indices` after the Recovery Agent requests a
    /// reset in the `INDIRECT_FIFO_CTRL` reset byte.
    pub fn reset_indices(&mut self) {
        self.write_index = U32::ZERO;
        self.read_index = U32::ZERO;
        self.update_status();
    }

    /// Advances the write index by 1 `INDIRECT_FIFO_DATA` transfer of
    /// `transfer_bytes` bytes and sets the read index to the new write index.
    ///
    /// The device drains each transfer before it answers, so both indices
    /// advance together and the FIFO reports empty again. The indices count
    /// entries and the device rounds a shorter transfer up to the next entry,
    /// which covers the last chunk of an image whose size does not divide by
    /// [`FIFO_ENTRY_BYTES`]. Both indices wrap at the FIFO size, as the
    /// indices of the Caliptra i3c-core do. A Recovery Agent that counts the
    /// write index modulo the FIFO size reads the same value in
    /// `INDIRECT_FIFO_STATUS`.
    ///
    /// `advance_indices` accepts any `transfer_bytes` and wraps the new index
    /// at the FIFO size. After a transfer of exactly the FIFO size, both
    /// indices hold the values they held before. With a FIFO size of 0,
    /// `advance_indices` sets both indices to 0.
    pub fn advance_indices(&mut self, transfer_bytes: u64) {
        let entry_count = entry_count_rounded_up(transfer_bytes);
        let next = match self.wrapped_indices() {
            Some(WrappedIndices {
                write_index,
                fifo_size,
                ..
            }) => (write_index + entry_count % fifo_size) % fifo_size,
            None => 0,
        };
        // `next` is 0 or below the FIFO size, so `next` fits a `u32`.
        let next = U32::new(next as u32);
        self.write_index = next;
        self.read_index = next;
        self.update_status();
    }

    /// Sets the status byte from the indices: `EMPTY` when the FIFO
    /// Occupancy is 0 and `FULL` when the FIFO Space Remaining is 0 (section
    /// 9.2).
    const fn update_status(&mut self) {
        let mut bits = FifoStatusBits::empty();
        if self.occupancy_bytes() == 0 {
            bits = bits.union(FifoStatusBits::EMPTY);
        }
        if self.space_remaining_bytes() == 0 {
            bits = bits.union(FifoStatusBits::FULL);
        }
        self.status = bits.bits();
    }
}

impl RecoveryRegister for IndirectFifoStatus {
    const COMMAND: RecoveryCommand = RecoveryCommand::IndirectFifoStatus;
}

// `IndirectFifoStatus` has the length the command table gives
// `INDIRECT_FIFO_STATUS`, and the command table makes the register read-only to
// the Recovery Agent, so `IndirectFifoStatus` has no `apply_agent_write`.
const _: () = assert!(struct_matches_command_table::<IndirectFifoStatus>(
    IndirectFifoStatus::COMMAND
));
const _: () = assert!(matches!(
    RecoveryCommand::IndirectFifoStatus.access(),
    Access::ReadOnly
));

// The byte numbers of section 9.2 are the truth for the field order.
const _: () = {
    assert!(offset_of!(IndirectFifoStatus, region_type) == 1);
    assert!(offset_of!(IndirectFifoStatus, write_index) == 4);
    assert!(offset_of!(IndirectFifoStatus, read_index) == 8);
    assert!(offset_of!(IndirectFifoStatus, fifo_size) == 12);
    assert!(offset_of!(IndirectFifoStatus, max_transfer_size) == 16);
};

// The size pairs `code_region` refuses, and the nearest pairs it accepts.
const _: () = {
    const fn region(fifo_size: u32, max_transfer_size: u32) -> Option<IndirectFifoStatus> {
        IndirectFifoStatus::code_region(
            FifoSize {
                entry_count: FifoEntryCount::new(fifo_size),
            },
            MaxTransferSize {
                entry_count: FifoEntryCount::new(max_transfer_size),
            },
        )
    }
    // The FIFO size of the pairs that check the max transfer size. Any size
    // with more than `RESERVED_ENTRY_COUNT` entries works.
    const CHECKED_FIFO_SIZE: u32 = 64;
    let reserved_entry_count = IndirectFifoStatus::RESERVED_ENTRY_COUNT;
    // A max transfer size above the usable capacity, which is
    // `RESERVED_ENTRY_COUNT` below the FIFO size.
    assert!(region(CHECKED_FIFO_SIZE, CHECKED_FIFO_SIZE).is_none());
    assert!(region(CHECKED_FIFO_SIZE, CHECKED_FIFO_SIZE - reserved_entry_count).is_some());
    // A FIFO that takes no transfer. A FIFO of `RESERVED_ENTRY_COUNT` entries
    // reserves each entry it has, so its usable capacity is 0. The smallest
    // FIFO `code_region` accepts has 1 entry more.
    assert!(region(0, 0).is_none());
    assert!(region(CHECKED_FIFO_SIZE, 0).is_none());
    assert!(region(reserved_entry_count, 0).is_none());
    assert!(region(reserved_entry_count, reserved_entry_count).is_none());
    assert!(region(reserved_entry_count + 1, 1).is_some());
};

#[cfg(test)]
mod tests {
    use core::mem::size_of;

    use super::*;
    use crate::regs::{
        assert_from_wire_accepts_only_the_exact_length, assert_write_refused, IMAGE_CMS, OTHER_CMS,
    };

    /// An image size whose 4 bytes all differ, so a swapped byte order shows.
    const IMAGE_SIZE: FifoEntryCount = FifoEntryCount::new(0x0102_0304);

    /// A second image size, different from [`IMAGE_SIZE`].
    const OTHER_IMAGE_SIZE: FifoEntryCount = FifoEntryCount::new(0x200);

    /// The value above [`FifoReset::Reset`], which the spec does not define
    /// for the reset byte.
    const UNDEFINED_FIFO_RESET: u8 = FifoReset::Reset as u8 + 1;

    /// `SMBUS_MAX_DATA_PAYLOAD` bytes in entries, the most data 1 SMBus
    /// write carries.
    const SMBUS_MAX_TRANSFER_SIZE: FifoEntryCount =
        FifoEntryCount::new((crate::SMBUS_MAX_DATA_PAYLOAD as u64 / FIFO_ENTRY_BYTES) as u32);

    // The division drops the remainder of a payload that does not divide by
    // `FIFO_ENTRY_BYTES`, so the assert checks that no byte goes missing.
    const _: () =
        assert!(SMBUS_MAX_TRANSFER_SIZE.size_in_bytes() == crate::SMBUS_MAX_DATA_PAYLOAD as u64);

    /// The FIFO size whose usable capacity holds exactly
    /// [`SMBUS_MAX_TRANSFER_SIZE`].
    const FIFO_SIZE: FifoEntryCount = FifoEntryCount::new(
        SMBUS_MAX_TRANSFER_SIZE.get() + IndirectFifoStatus::RESERVED_ENTRY_COUNT,
    );

    /// The FIFO size of the rows in
    /// `the_fifo_formulas_give_occupancy_and_space_remaining`, small enough to
    /// compute each row by hand.
    const FORMULA_FIFO_SIZE: u32 = 8;

    /// A FIFO size small enough that the transfers of
    /// `a_transfer_wraps_both_indices_at_the_fifo_size` wrap the indices.
    const WRAP_FIFO_SIZE: u32 = 4;

    /// `INDIRECT_FIFO_STATUS` bytes with the given indices and FIFO size, in
    /// entries, read back through `try_read_from_bytes`.
    fn parsed(write_index: u32, read_index: u32, fifo_size: u32) -> IndirectFifoStatus {
        let mut bytes = [0u8; IndirectFifoStatus::SIZE];
        for (offset, value) in [
            (offset_of!(IndirectFifoStatus, write_index), write_index),
            (offset_of!(IndirectFifoStatus, read_index), read_index),
            (offset_of!(IndirectFifoStatus, fifo_size), fifo_size),
        ] {
            bytes[offset..][..size_of::<U32>()].copy_from_slice(&value.to_le_bytes());
        }
        IndirectFifoStatus::try_read_from_bytes(&bytes)
            .expect("the test bytes hold an `INDIRECT_FIFO_STATUS` response")
    }

    /// The little-endian `u32` at `offset` of `bytes`.
    fn le_u32_at(bytes: &[u8], offset: usize) -> u32 {
        let field: [u8; size_of::<u32>()] = bytes[offset..][..size_of::<u32>()]
            .try_into()
            .expect("the slice holds `size_of::<u32>()` bytes");
        u32::from_le_bytes(field)
    }

    fn indices(region: &IndirectFifoStatus) -> (u32, u32) {
        (region.write_index(), region.read_index())
    }

    fn code_region_of(
        fifo_size: FifoEntryCount,
        max_transfer_size: FifoEntryCount,
    ) -> IndirectFifoStatus {
        IndirectFifoStatus::code_region(
            FifoSize {
                entry_count: fifo_size,
            },
            MaxTransferSize {
                entry_count: max_transfer_size,
            },
        )
        .expect("the sizes are a valid code region")
    }

    #[test]
    fn fifo_ctrl_bytes_match_the_fields_both_ways() {
        let mut wire = [0u8; IndirectFifoCtrl::SIZE];
        wire[offset_of!(IndirectFifoCtrl, cms)] = IMAGE_CMS.get();
        wire[offset_of!(IndirectFifoCtrl, reset)] = FifoReset::Reset as u8;
        wire[offset_of!(IndirectFifoCtrl, image_size)..]
            .copy_from_slice(&IMAGE_SIZE.get().to_le_bytes());

        let mut ctrl = IndirectFifoCtrl::default();
        let write = IndirectFifoCtrl::from_wire(&wire)
            .expect("the test wire holds `IndirectFifoCtrl::SIZE` bytes");
        ctrl.apply_agent_write(write)
            .expect("the `INDIRECT_FIFO_CTRL` write holds a reset value `FifoReset` defines");
        assert_eq!(ctrl.cms(), IMAGE_CMS);
        assert!(ctrl.reset_requested());
        assert_eq!(ctrl.image_size(), IMAGE_SIZE);
        assert_eq!(ctrl.as_bytes(), wire);
        let written = IndirectFifoCtrl::agent_write(IMAGE_CMS, FifoReset::Reset, IMAGE_SIZE);
        assert_eq!(written, wire);

        ctrl.clear_reset();
        wire[offset_of!(IndirectFifoCtrl, reset)] = FifoReset::Idle as u8;
        assert_eq!(ctrl.as_bytes(), wire);
    }

    #[test]
    fn fifo_ctrl_from_wire_accepts_only_the_exact_length() {
        assert_from_wire_accepts_only_the_exact_length(
            IndirectFifoCtrl::from_wire,
            RecoveryCommand::IndirectFifoCtrl,
        );
    }

    #[test]
    fn a_refused_fifo_ctrl_write_keeps_the_earlier_fields() {
        let mut ctrl = IndirectFifoCtrl::default();
        let earlier = IndirectFifoCtrl::agent_write(IMAGE_CMS, FifoReset::Reset, IMAGE_SIZE);
        ctrl.apply_agent_write(&earlier)
            .expect("the `INDIRECT_FIFO_CTRL` write holds a reset value `FifoReset` defines");

        // `OTHER_CMS` and `OTHER_IMAGE_SIZE` differ from the stored fields, so
        // `assert_write_refused` panics on a partial store.
        assert_write_refused(
            &mut ctrl,
            IndirectFifoCtrl::apply_agent_write,
            RecoveryCommand::IndirectFifoCtrl,
            IndirectFifoCtrl::agent_write(OTHER_CMS, FifoReset::Idle, OTHER_IMAGE_SIZE),
            offset_of!(IndirectFifoCtrl, reset),
            UNDEFINED_FIFO_RESET,
        );
    }

    #[test]
    fn a_later_write_replaces_a_pending_fifo_reset_request() {
        let mut ctrl = IndirectFifoCtrl::default();
        ctrl.apply_agent_write(&IndirectFifoCtrl::agent_write(
            ComponentMemorySpace::default(),
            FifoReset::Reset,
            IMAGE_SIZE,
        ))
        .expect("the `INDIRECT_FIFO_CTRL` write holds a reset value `FifoReset` defines");

        // The Recovery Agent writes again before the device resets the FIFO.
        let later = IndirectFifoCtrl::agent_write(IMAGE_CMS, FifoReset::Idle, OTHER_IMAGE_SIZE);
        ctrl.apply_agent_write(&later)
            .expect("the `INDIRECT_FIFO_CTRL` write holds a reset value `FifoReset` defines");
        assert_eq!(ctrl.as_bytes(), later);
    }

    #[test]
    fn fifo_ctrl_reset_byte_accepts_only_idle_and_reset() {
        let mut ctrl = IndirectFifoCtrl::default();
        let mut write = [0u8; IndirectFifoCtrl::SIZE];
        for value in 0..=u8::MAX {
            write[offset_of!(IndirectFifoCtrl, reset)] = value;
            let accepted = ctrl.apply_agent_write(&write).is_ok();
            // Section 9.2 values, stated again to pin `FifoReset`: idle and
            // reset.
            assert_eq!(accepted, value <= 0x1, "reset byte = {value:#x}");
            if accepted {
                assert_eq!(
                    ctrl.reset_requested(),
                    value == 0x1,
                    "reset byte = {value:#x}"
                );
            }
        }
    }

    #[test]
    fn fifo_status_fields_hold_entry_counts() {
        let region = code_region_of(FIFO_SIZE, SMBUS_MAX_TRANSFER_SIZE);
        let bytes = region.as_bytes();
        assert_eq!(
            bytes[offset_of!(IndirectFifoStatus, status)],
            // Section 9.2 value, stated again to pin `FifoStatusBits::EMPTY`.
            0b01
        );
        assert_eq!(
            bytes[offset_of!(IndirectFifoStatus, region_type)],
            FifoRegionType::Code as u8
        );
        let reserved =
            offset_of!(IndirectFifoStatus, reserved)..offset_of!(IndirectFifoStatus, write_index);
        assert!(bytes[reserved].iter().all(|byte| *byte == 0));
        assert_eq!(
            le_u32_at(bytes, offset_of!(IndirectFifoStatus, write_index)),
            0
        );
        assert_eq!(
            le_u32_at(bytes, offset_of!(IndirectFifoStatus, read_index)),
            0
        );
        assert_eq!(
            le_u32_at(bytes, offset_of!(IndirectFifoStatus, fifo_size)),
            FIFO_SIZE.get()
        );
        assert_eq!(
            le_u32_at(bytes, offset_of!(IndirectFifoStatus, max_transfer_size)),
            SMBUS_MAX_TRANSFER_SIZE.get()
        );
    }

    #[test]
    fn fifo_status_getters_read_the_index_and_size_fields() {
        // 3 different values, so a getter that reads the wrong field shows.
        let (write_index, read_index, fifo_size) = (3, 5, 8);
        let region = parsed(write_index, read_index, fifo_size);
        assert_eq!(region.write_index(), write_index);
        assert_eq!(region.read_index(), read_index);
        assert_eq!(region.fifo_size().entry_count.get(), fifo_size);
    }

    #[test]
    fn an_unsupported_region_reads_empty_and_full() {
        let region = IndirectFifoStatus::unsupported_region();
        assert_eq!(
            region.status(),
            FifoStatusBits::EMPTY | FifoStatusBits::FULL
        );
        // Section 9.2 values, stated again to pin `FifoStatusBits::EMPTY` and
        // `FifoStatusBits::FULL`: bits 0 and 1.
        assert_eq!(region.status().bits(), 0b11);
        assert_eq!(region.region_type(), FifoRegionType::UnsupportedRegion);
        let after_region_type = offset_of!(IndirectFifoStatus, reserved);
        assert!(region.as_bytes()[after_region_type..]
            .iter()
            .all(|byte| *byte == 0));
    }

    #[test]
    fn fifo_status_region_type_byte_accepts_only_the_region_types() {
        // Section 9.2 values, stated again to pin `FifoRegionType`.
        let defined = [
            (0b000, FifoRegionType::Code),
            (0b001, FifoRegionType::Log),
            (0b100, FifoRegionType::VendorDefinedRegionWriteOnly),
            (0b101, FifoRegionType::VendorDefinedRegionReadOnly),
            (0b111, FifoRegionType::UnsupportedRegion),
        ];
        let mut bytes = [0u8; IndirectFifoStatus::SIZE];
        for value in 0..=u8::MAX {
            bytes[offset_of!(IndirectFifoStatus, region_type)] = value;
            let region = IndirectFifoStatus::try_read_from_bytes(&bytes).ok();
            let expected = defined
                .iter()
                .find(|(byte, _)| *byte == value)
                .map(|(_, region_type)| *region_type);
            assert_eq!(
                region.map(|region| region.region_type()),
                expected,
                "region type byte = {value:#x}"
            );
        }
    }

    #[test]
    fn fifo_status_keeps_status_bits_the_spec_does_not_define() {
        let mut bytes = [0u8; IndirectFifoStatus::SIZE];
        bytes[offset_of!(IndirectFifoStatus, status)] = u8::MAX;
        let region = IndirectFifoStatus::try_read_from_bytes(&bytes)
            .expect("the test bytes hold an `INDIRECT_FIFO_STATUS` response");
        assert_eq!(region.status().bits(), u8::MAX);
    }

    #[test]
    fn the_fifo_formulas_give_occupancy_and_space_remaining() {
        // Each row: write index, read index, then occupancy and space
        // remaining in entries, for a FIFO of `FORMULA_FIFO_SIZE` entries.
        let rows = [
            (5, 5, 0, 7),  // empty
            (3, 1, 2, 5),  // part full
            (1, 2, 7, 0),  // full: 1 more entry would make write equal read
            (7, 0, 7, 0),  // full without a wrap
            (0, 7, 1, 6),  // the write index wrapped, 1 entry held
            (0, 5, 3, 4),  // the write index wrapped, the read index did not
            (11, 1, 2, 5), // 11 % 8 is 3, the part-full row again
            (0, 9, 7, 0),  // 9 % 8 is 1, so the FIFO is full
        ];
        for (write_index, read_index, occupancy_entry_count, space_entry_count) in rows {
            let region = parsed(write_index, read_index, FORMULA_FIFO_SIZE);
            assert_eq!(
                region.occupancy_bytes(),
                occupancy_entry_count * FIFO_ENTRY_BYTES,
                "{write_index}, {read_index}"
            );
            assert_eq!(
                region.space_remaining_bytes(),
                space_entry_count * FIFO_ENTRY_BYTES,
                "{write_index}, {read_index}"
            );
            assert_eq!(
                region.occupancy_bytes() + region.space_remaining_bytes(),
                region.usable_capacity_bytes(),
                "{write_index}, {read_index}"
            );
        }
    }

    #[test]
    fn the_fifo_formulas_hold_at_the_largest_fifo_size() {
        let region = parsed(u32::MAX - 1, 0, u32::MAX);
        assert_eq!(region.space_remaining_bytes(), 0);
        assert_eq!(
            region.occupancy_bytes(),
            u64::from(u32::MAX - 1) * FIFO_ENTRY_BYTES
        );
    }

    #[test]
    fn a_drained_fifo_stays_empty() {
        let mut region = code_region_of(FIFO_SIZE, SMBUS_MAX_TRANSFER_SIZE);
        // `FIFO_SIZE` is `SMBUS_MAX_TRANSFER_SIZE` plus the reserved entries.
        let usable_bytes = SMBUS_MAX_TRANSFER_SIZE.size_in_bytes();
        assert_eq!(region.usable_capacity_bytes(), usable_bytes);
        assert_eq!(region.occupancy_bytes(), 0);
        assert_eq!(region.space_remaining_bytes(), usable_bytes);

        // The device drains each transfer, so the FIFO stays empty, also after
        // the indices wrap at the FIFO size: `FIFO_SIZE` transfers of
        // `SMBUS_MAX_TRANSFER_SIZE` entries wrap the indices
        // `SMBUS_MAX_TRANSFER_SIZE` times.
        for _ in 0..FIFO_SIZE.get() {
            region.advance_indices(SMBUS_MAX_TRANSFER_SIZE.size_in_bytes());
            assert_eq!(region.occupancy_bytes(), 0);
            assert_eq!(region.space_remaining_bytes(), usable_bytes);
        }
    }

    #[test]
    fn a_transfer_wraps_both_indices_at_the_fifo_size() {
        let max_transfer_size = WRAP_FIFO_SIZE - IndirectFifoStatus::RESERVED_ENTRY_COUNT;
        let mut region = code_region_of(
            FifoEntryCount::new(WRAP_FIFO_SIZE),
            FifoEntryCount::new(max_transfer_size),
        );
        region.advance_indices(FifoEntryCount::new(max_transfer_size).size_in_bytes());
        assert_eq!(indices(&region), (max_transfer_size, max_transfer_size));

        // 1 byte past a whole entry rounds up to the next entry.
        let bytes = FIFO_ENTRY_BYTES + 1;
        region.advance_indices(bytes);
        let rounded_entry_count = FifoEntryCount::from_bytes_rounded_up(bytes)
            .expect("the entry count of `FIFO_ENTRY_BYTES + 1` bytes fits a `FifoEntryCount`")
            .get();
        let wrapped = (max_transfer_size + rounded_entry_count) % WRAP_FIFO_SIZE;
        assert_eq!(indices(&region), (wrapped, wrapped));
        assert_eq!(region.occupancy_bytes(), 0);
        // A transfer of exactly the FIFO size keeps both indices.
        region.advance_indices(FifoEntryCount::new(WRAP_FIFO_SIZE).size_in_bytes());
        assert_eq!(indices(&region), (wrapped, wrapped));
        // A transfer of 0 bytes keeps both indices.
        region.advance_indices(0);
        assert_eq!(indices(&region), (wrapped, wrapped));
    }

    #[test]
    fn a_transfer_wraps_at_the_largest_fifo_size() {
        // With a FIFO size of u32::MAX, (u32::MAX - 1) + 2 entries is
        // u32::MAX + 1, which is 1 modulo u32::MAX.
        let mut region = parsed(u32::MAX - 1, u32::MAX - 1, u32::MAX);
        region.advance_indices(2 * FIFO_ENTRY_BYTES);
        assert_eq!(indices(&region), (1, 1));
    }

    #[test]
    fn a_transfer_into_a_fifo_of_0_entries_sets_both_indices_to_0() {
        // `code_region` refuses a FIFO size of 0, so the test parses bytes
        // with a nonzero write index and FIFO size 0.
        let mut region = parsed(3, 0, 0);
        assert_eq!(region.usable_capacity_bytes(), 0);
        assert_eq!(region.space_remaining_bytes(), 0);
        assert_eq!(region.occupancy_bytes(), 0);
        region.advance_indices(FIFO_ENTRY_BYTES);
        assert_eq!(indices(&region), (0, 0));
    }

    #[test]
    fn a_transfer_into_a_fifo_of_1_entry_reports_empty_and_full() {
        // `code_region` refuses a FIFO of 1 entry, so the test parses bytes
        // with FIFO size 1.
        let mut region = parsed(0, 0, 1);
        region.advance_indices(FIFO_ENTRY_BYTES);
        assert_eq!(
            region.status(),
            FifoStatusBits::EMPTY | FifoStatusBits::FULL
        );
    }

    #[test]
    fn resetting_the_fifo_zeroes_both_indices_and_keeps_the_sizes() {
        let mut region = code_region_of(FIFO_SIZE, SMBUS_MAX_TRANSFER_SIZE);
        region.advance_indices(SMBUS_MAX_TRANSFER_SIZE.size_in_bytes());
        assert_ne!(indices(&region), (0, 0));
        region.reset_indices();
        assert_eq!(indices(&region), (0, 0));
        assert_eq!(region.status(), FifoStatusBits::EMPTY);
        assert_eq!(region.region_type(), FifoRegionType::Code);
        assert_eq!(region.fifo_size().entry_count, FIFO_SIZE);
        assert_eq!(
            region.max_transfer_size().entry_count,
            SMBUS_MAX_TRANSFER_SIZE
        );
    }
}
