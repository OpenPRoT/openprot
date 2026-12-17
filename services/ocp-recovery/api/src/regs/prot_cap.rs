// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! `PROT_CAP`, the capabilities the device advertises.
//!
//! The register on the wire, with the struct field that holds each part.
//! Multi-byte fields are little endian. The `offset_of!` asserts below
//! [`ProtCap`] check the byte numbers.
//!
//! ```text
//! PROT_CAP (ProtCap)
//!          +----------------------+
//! 0 to 7   | magic                |  PROT_CAP_MAGIC, "OCP RECV"
//!          +----------------------+
//! byte 8   | major_version        |  PROT_CAP_MAJOR_VERSION
//!          +----------------------+
//! byte 9   | minor_version        |  PROT_CAP_MINOR_VERSION
//!          +----------------------+
//! 10 to 11 | capabilities         |  Capabilities:
//!          |                      |  bit 0 IDENTIFICATION
//!          |                      |  bit 1 FORCED_RECOVERY
//!          |                      |  bit 2 MGMT_RESET
//!          |                      |  bit 3 DEVICE_RESET
//!          |                      |  bit 4 DEVICE_STATUS
//!          |                      |  bit 5 RECOVERY_MEMORY_ACCESS
//!          |                      |  bit 6 LOCAL_C_IMAGE_SUPPORT
//!          |                      |  bit 7 PUSH_C_IMAGE_SUPPORT
//!          |                      |  bit 8 INTERFACE_ISOLATION
//!          |                      |  bit 9 HARDWARE_STATUS
//!          |                      |  bit 10 VENDOR_COMMAND
//!          |                      |  bit 11 FLASHLESS_BOOT
//!          |                      |  bit 12 FIFO_CMS_SUPPORT
//!          |                      |  bits 13 to 15 reserved
//!          +----------------------+
//! byte 12  | cms_count            |  number of component memory spaces
//!          +----------------------+
//! byte 13  | max_response_time    |  MaxResponseTime
//!          +----------------------+
//! byte 14  | heartbeat_period     |  HeartbeatPeriod
//!          +----------------------+
//! ```

use core::mem::offset_of;

use zerocopy::little_endian::U16;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use super::recovery_register::parse_by_command_length;
use super::{struct_matches_command_table, Capabilities, ComponentMemorySpace, RecoveryRegister};
use crate::command::RecoveryCommand;
use crate::error::ResponseError;

// ============================================================================
// Field values and types of PROT_CAP
// ============================================================================

/// The magic string that opens `PROT_CAP`, "OCP RECV" in ASCII.
pub const PROT_CAP_MAGIC: [u8; 8] = *b"OCP RECV";

/// The major version that the crate implements. The device reports the major
/// version it implements in byte 8 of `PROT_CAP`.
pub const PROT_CAP_MAJOR_VERSION: u8 = 1;

const PROT_CAP_MINOR_VERSION: u8 = 1;

/// The max response time field of `PROT_CAP`: the device answers each
/// operation within 2^`exponent` microseconds.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct MaxResponseTime {
    /// The `x` in 2^`x` microseconds.
    pub exponent: u8,
}

/// The heartbeat period field of `PROT_CAP`: a heartbeat period of
/// 2^`exponent` microseconds.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct HeartbeatPeriod {
    /// The `x` in 2^`x` microseconds, 0 for a device without a heartbeat.
    pub exponent: u8,
}

impl HeartbeatPeriod {
    /// The device does not support the heartbeat.
    pub const NOT_SUPPORTED: Self = Self { exponent: 0 };
}

/// The capabilities field of `PROT_CAP`, the [`Capabilities`] bits in the
/// little-endian order of the wire.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout)]
struct CapabilityBits(U16);

impl CapabilityBits {
    const fn new(capabilities: Capabilities) -> Self {
        Self(U16::new(capabilities.bits()))
    }

    /// `from_bits_retain` keeps the bits the spec marks "Reserved" and
    /// gives no meaning, so a Recovery Agent sees every bit a device sends.
    fn get(self) -> Capabilities {
        Capabilities::from_bits_retain(self.0.get())
    }
}

// ============================================================================
// PROT_CAP
// ============================================================================

/// `PROT_CAP`, the capabilities the device advertises.
///
/// The device fills `PROT_CAP` at init, because the Recovery Agent reads it
/// whenever the recovery interface is up.
#[repr(C)]
#[derive(Debug, Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct ProtCap {
    magic: [u8; 8],
    major_version: u8,
    minor_version: u8,
    capabilities: CapabilityBits,
    cms_count: u8,
    max_response_time: MaxResponseTime,
    heartbeat_period: HeartbeatPeriod,
}

/// Field reads that the device and the Recovery Agent both use.
impl ProtCap {
    /// Encoded size in bytes.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// The advertised capability bits, the reserved bits included.
    pub fn capabilities(&self) -> Capabilities {
        self.capabilities.get()
    }

    /// Whether the device advertises every bit in `bits`.
    pub fn advertises(&self, bits: Capabilities) -> bool {
        self.capabilities().contains(bits)
    }

    /// Whether the device advertises the component memory space `cms`. The
    /// CMS count in byte 12 counts the spaces from index 0.
    pub fn advertises_cms(&self, cms: ComponentMemorySpace) -> bool {
        cms.get() < self.cms_count
    }

    /// The Maximum Response Time field of `PROT_CAP`.
    pub fn max_response_time(&self) -> MaxResponseTime {
        self.max_response_time
    }
}

/// Operations only the device performs.
impl ProtCap {
    /// Builds `PROT_CAP` for a device.
    pub const fn new(
        capabilities: Capabilities,
        cms_count: u8,
        max_response_time: MaxResponseTime,
        heartbeat_period: HeartbeatPeriod,
    ) -> Self {
        Self {
            magic: PROT_CAP_MAGIC,
            major_version: PROT_CAP_MAJOR_VERSION,
            minor_version: PROT_CAP_MINOR_VERSION,
            capabilities: CapabilityBits::new(capabilities),
            cms_count,
            max_response_time,
            heartbeat_period,
        }
    }
}

impl RecoveryRegister for ProtCap {
    const COMMAND: RecoveryCommand = RecoveryCommand::ProtCap;

    /// Reads `PROT_CAP` as a Recovery Agent receives it. `parse` does not
    /// check the minor version field, so `parse` also returns the `PROT_CAP`
    /// of a device that reports another minor version.
    ///
    /// # Errors
    ///
    /// `parse` returns:
    ///
    /// - [`ResponseError::LengthMismatch`]: the response has a length other
    ///   than [`Self::SIZE`].
    /// - [`ResponseError::ProtCapMagicMismatch`]: the response does not open
    ///   with [`PROT_CAP_MAGIC`].
    /// - [`ResponseError::ProtCapMajorVersionMismatch`]: the major version
    ///   differs from [`PROT_CAP_MAJOR_VERSION`].
    ///
    /// `parse` checks the length, then the magic string, then the major
    /// version, so a response with both a wrong magic string and a wrong
    /// major version returns [`ResponseError::ProtCapMagicMismatch`].
    fn parse(bytes: &[u8]) -> Result<Self, ResponseError> {
        let cap: Self = parse_by_command_length(bytes)?;
        if cap.magic != PROT_CAP_MAGIC {
            return Err(ResponseError::ProtCapMagicMismatch(cap.magic));
        }
        if cap.major_version != PROT_CAP_MAJOR_VERSION {
            return Err(ResponseError::ProtCapMajorVersionMismatch(
                cap.major_version,
            ));
        }
        Ok(cap)
    }
}

const _: () = assert!(struct_matches_command_table::<ProtCap>(ProtCap::COMMAND));

// The byte numbers of section 9.2 are the truth for the field order.
const _: () = {
    assert!(offset_of!(ProtCap, major_version) == 8);
    assert!(offset_of!(ProtCap, minor_version) == 9);
    assert!(offset_of!(ProtCap, capabilities) == 10);
    assert!(offset_of!(ProtCap, cms_count) == 12);
    assert!(offset_of!(ProtCap, max_response_time) == 13);
    assert!(offset_of!(ProtCap, heartbeat_period) == 14);
};

#[cfg(test)]
mod tests {
    use core::mem::size_of;

    use super::*;

    /// Capability bits from both bytes of the capabilities field, so a
    /// swapped byte order shows.
    const CAPABILITIES: Capabilities = Capabilities::IDENTIFICATION
        .union(Capabilities::PUSH_C_IMAGE_SUPPORT)
        .union(Capabilities::FIFO_CMS_SUPPORT);

    /// The capabilities field for [`CAPABILITIES`], stated again from section
    /// 9.2 (bits 0, 7 and 12, low byte first) to pin the bit numbers of
    /// [`Capabilities`].
    const CAPABILITY_BYTES: [u8; size_of::<u16>()] = [0x81, 0x10];

    /// A CMS count other than 0 and 1.
    const CMS_COUNT: u8 = 3;

    /// The CMS count of [`PUSH_ONLY`], 1 component memory space.
    const PUSH_ONLY_CMS_COUNT: u8 = 1;

    /// A max response time exponent other than the exponent of [`HEARTBEAT`],
    /// so a test of [`ProtCap::new`] fails when `new` writes each exponent
    /// into the byte of the other.
    const RESPONSE_TIME: MaxResponseTime = MaxResponseTime { exponent: 10 };

    /// A heartbeat period exponent. [`RESPONSE_TIME`] says why the 2
    /// exponents differ.
    const HEARTBEAT: HeartbeatPeriod = HeartbeatPeriod { exponent: 20 };

    /// The `PROT_CAP` the parse tests start from.
    const PUSH_ONLY: ProtCap = ProtCap::new(
        Capabilities::PUSH_C_IMAGE_SUPPORT,
        PUSH_ONLY_CMS_COUNT,
        MaxResponseTime { exponent: 0 },
        HeartbeatPeriod::NOT_SUPPORTED,
    );

    /// The bit above [`Capabilities::FIFO_CMS_SUPPORT`], which the spec marks
    /// "Reserved".
    const RESERVED_CAPABILITY: u16 = Capabilities::FIFO_CMS_SUPPORT.bits() << 1;

    /// Returns a copy of `cap` with 1 byte changed, so a test can check how
    /// [`ProtCap::parse`] treats a change to 1 field.
    fn with_byte(cap: &ProtCap, offset: usize, value: u8) -> [u8; ProtCap::SIZE] {
        let mut bytes = [0u8; ProtCap::SIZE];
        bytes.copy_from_slice(cap.as_bytes());
        bytes[offset] = value;
        bytes
    }

    #[test]
    fn prot_cap_new_writes_the_magic_string_the_version_and_the_exponents() {
        let cap = ProtCap::new(CAPABILITIES, CMS_COUNT, RESPONSE_TIME, HEARTBEAT);
        let bytes = cap.as_bytes();
        assert_eq!(bytes.len(), ProtCap::SIZE);
        assert_eq!(
            &bytes[offset_of!(ProtCap, magic)..][..PROT_CAP_MAGIC.len()],
            &PROT_CAP_MAGIC
        );
        assert_eq!(
            bytes[offset_of!(ProtCap, major_version)],
            PROT_CAP_MAJOR_VERSION
        );
        assert_eq!(
            bytes[offset_of!(ProtCap, minor_version)],
            PROT_CAP_MINOR_VERSION
        );
        assert_eq!(
            bytes[offset_of!(ProtCap, capabilities)..][..size_of::<u16>()],
            CAPABILITY_BYTES
        );
        assert_eq!(bytes[offset_of!(ProtCap, cms_count)], CMS_COUNT);
        assert_eq!(
            bytes[offset_of!(ProtCap, max_response_time)],
            RESPONSE_TIME.exponent
        );
        assert_eq!(cap.max_response_time(), RESPONSE_TIME);
        assert_eq!(
            bytes[offset_of!(ProtCap, heartbeat_period)],
            HEARTBEAT.exponent
        );
        assert!(cap.advertises(Capabilities::PUSH_C_IMAGE_SUPPORT | Capabilities::FIFO_CMS_SUPPORT));
        assert!(!cap.advertises(Capabilities::HARDWARE_STATUS));
        assert!(!cap.advertises(Capabilities::PUSH_C_IMAGE_SUPPORT | Capabilities::HARDWARE_STATUS));
    }

    #[test]
    fn advertises_cms_holds_for_the_last_index_below_the_cms_count_and_not_for_the_count() {
        let cap = ProtCap::new(CAPABILITIES, CMS_COUNT, RESPONSE_TIME, HEARTBEAT);
        assert!(cap.advertises_cms(ComponentMemorySpace::new(CMS_COUNT - 1)));
        assert!(!cap.advertises_cms(ComponentMemorySpace::new(CMS_COUNT)));
    }

    #[test]
    fn prot_cap_parse_checks_the_length_the_magic_string_and_the_major_version() {
        let cap = PUSH_ONLY;
        let parsed = ProtCap::parse(cap.as_bytes()).expect("`PUSH_ONLY` parses as `PROT_CAP`");
        assert!(parsed.advertises(Capabilities::PUSH_C_IMAGE_SUPPORT));

        let wrong_magic = with_byte(&cap, offset_of!(ProtCap, magic), b'X');
        assert_eq!(
            ProtCap::parse(&wrong_magic).expect_err("`parse` refuses a wrong magic string"),
            ResponseError::ProtCapMagicMismatch(*b"XCP RECV")
        );

        let next_major = with_byte(
            &cap,
            offset_of!(ProtCap, major_version),
            PROT_CAP_MAJOR_VERSION + 1,
        );
        assert_eq!(
            ProtCap::parse(&next_major).expect_err("`parse` refuses the next major version"),
            ResponseError::ProtCapMajorVersionMismatch(PROT_CAP_MAJOR_VERSION + 1)
        );

        // `parse` checks the magic string before the major version.
        let mut both_wrong = next_major;
        both_wrong[offset_of!(ProtCap, magic)] = b'X';
        assert_eq!(
            ProtCap::parse(&both_wrong)
                .expect_err("`parse` refuses a wrong magic string and a wrong major version"),
            ResponseError::ProtCapMagicMismatch(*b"XCP RECV")
        );

        let next_minor = with_byte(
            &cap,
            offset_of!(ProtCap, minor_version),
            PROT_CAP_MINOR_VERSION + 1,
        );
        assert!(ProtCap::parse(&next_minor).is_ok());

        let short = &cap.as_bytes()[1..];
        assert_eq!(
            ProtCap::parse(short)
                .expect_err("`parse` refuses a response of `ProtCap::SIZE - 1` bytes"),
            ResponseError::LengthMismatch {
                command: RecoveryCommand::ProtCap,
                got: ProtCap::SIZE - 1,
            }
        );
        let mut long = [0u8; ProtCap::SIZE + 1];
        long[..ProtCap::SIZE].copy_from_slice(cap.as_bytes());
        assert_eq!(
            ProtCap::parse(&long)
                .expect_err("`parse` refuses a response of `ProtCap::SIZE + 1` bytes"),
            ResponseError::LengthMismatch {
                command: RecoveryCommand::ProtCap,
                got: ProtCap::SIZE + 1,
            }
        );
    }

    #[test]
    fn prot_cap_keeps_a_reserved_capability_bit() {
        let mut bytes = [0u8; ProtCap::SIZE];
        bytes.copy_from_slice(PUSH_ONLY.as_bytes());
        bytes[offset_of!(ProtCap, capabilities)..][..size_of::<u16>()]
            .copy_from_slice(&RESERVED_CAPABILITY.to_le_bytes());
        let parsed = ProtCap::parse(&bytes)
            .expect("a `PROT_CAP` response with a reserved capability bit parses");
        assert_eq!(parsed.capabilities().bits(), RESERVED_CAPABILITY);
    }
}
