// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! `HW_STATUS`, the hardware status bits, the vendor HW status byte, the
//! composite temperature and the length of the vendor-specific hardware
//! status.
//!
//! The register on the wire, with the struct field that holds each part.
//! The `offset_of!` asserts below [`HwStatus`] check the byte numbers.
//!
//! ```text
//! HW_STATUS (HwStatus)
//!          +-------------------------------------+
//! byte 0   | hw_status                           |  HwStatusBits: bit 0
//!          |                                     |  DEVICE_TEMPERATURE_CRITICAL,
//!          |                                     |  bit 1 HARDWARE_SOFT_ERROR,
//!          |                                     |  bit 2 HARDWARE_FATAL_ERROR,
//!          |                                     |  bits 3 to 7 reserved
//!          +-------------------------------------+
//! byte 1   | vendor_hw_status                    |  vendor HW status,
//!          |                                     |  vendor-defined bits
//!          +-------------------------------------+
//! byte 2   | composite_temp                      |  CompositeTemperature
//!          +-------------------------------------+
//! byte 3   | vendor_specific_hardware_status_len |  VendorSpecificHardwareStatusLen
//!          +-------------------------------------+
//! byte 4   | (not in HwStatus)                   |  vendor-specific hardware
//! onward   |                                     |  status, as many bytes as
//!          |                                     |  byte 3 gives, at most
//!          |                                     |  VendorSpecificHardwareStatusLen::MAX
//!          +-------------------------------------+
//! ```

use core::mem::offset_of;

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use super::struct_matches_command_table;
use crate::command::{Access, Length, RecoveryCommand};

// ============================================================================
// Field types of HW_STATUS
// ============================================================================

bitflags::bitflags! {
    /// The bits of the `HW_STATUS` status byte.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct HwStatusBits: u8 {
        /// The device temperature is critical, and a reset may clear the bit.
        const DEVICE_TEMPERATURE_CRITICAL = 1 << 0;
        /// A hardware soft error, which a reset may clear.
        const HARDWARE_SOFT_ERROR = 1 << 1;
        /// A hardware fatal error.
        const HARDWARE_FATAL_ERROR = 1 << 2;
    }
}

/// The composite temperature of `HW_STATUS`, which section 9.2 encodes in 1
/// byte, in the encoding of the NVMe-MI composite temperature.
///
/// [`CompositeTemperature::to_byte`] and
/// [`CompositeTemperature::from_byte`] convert between
/// `CompositeTemperature` and the byte. A reading in degrees Celsius is the
/// byte as an `i8`, saturated to [`CompositeTemperature::MIN_CELSIUS`] and
/// [`CompositeTemperature::MAX_CELSIUS`]. The 2 bytes above `MAX_CELSIUS`
/// encode [`CompositeTemperature::NoTemperatureData`] and
/// [`CompositeTemperature::TemperatureSensorFailure`]. Section 9.2 assigns no
/// temperature to the bytes between the `TemperatureSensorFailure` byte and the
/// `MIN_CELSIUS` byte, so no `CompositeTemperature` encodes to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositeTemperature {
    /// A reading in degrees Celsius. [`CompositeTemperature::MAX_CELSIUS`]
    /// means that temperature or higher, and
    /// [`CompositeTemperature::MIN_CELSIUS`] that temperature or lower, so a
    /// reading below `MIN_CELSIUS` decodes back as `MIN_CELSIUS`. A caller
    /// with a wider reading saturates it to `i8` first, because `130 as i8`
    /// is -126.
    Celsius(i8),
    /// No temperature reading, or a reading older than 5 seconds.
    NoTemperatureData,
    /// The temperature sensor failed.
    TemperatureSensorFailure,
}

impl CompositeTemperature {
    /// Highest reading the byte holds, for 127 degrees Celsius or higher.
    pub const MAX_CELSIUS: i8 = 127;
    /// Lowest reading the byte holds, for -60 degrees Celsius or lower.
    pub const MIN_CELSIUS: i8 = -60;

    const NO_TEMPERATURE_DATA_BYTE: u8 = 0x80;
    const TEMPERATURE_SENSOR_FAILURE_BYTE: u8 = 0x81;

    /// The byte the device writes to the temperature field. A reading
    /// outside [`Self::MIN_CELSIUS`] to [`Self::MAX_CELSIUS`] saturates.
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Celsius(celsius) => {
                let clamped = if celsius < Self::MIN_CELSIUS {
                    Self::MIN_CELSIUS
                } else {
                    celsius
                };
                // A reading below 0 encodes as the signed byte.
                clamped as u8
            }
            Self::NoTemperatureData => Self::NO_TEMPERATURE_DATA_BYTE,
            Self::TemperatureSensorFailure => Self::TEMPERATURE_SENSOR_FAILURE_BYTE,
        }
    }

    /// The temperature a byte of the temperature field reports, or `None`
    /// for a byte between the `TemperatureSensorFailure` byte and the
    /// `MIN_CELSIUS` byte.
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            Self::NO_TEMPERATURE_DATA_BYTE => Some(Self::NoTemperatureData),
            Self::TEMPERATURE_SENSOR_FAILURE_BYTE => Some(Self::TemperatureSensorFailure),
            // Every reading is an `i8` from `MIN_CELSIUS` up. The bytes
            // without a temperature read as `i8` values below `MIN_CELSIUS`.
            _ if byte as i8 >= Self::MIN_CELSIUS => Some(Self::Celsius(byte as i8)),
            _ => None,
        }
    }
}

// `MAX_CELSIUS` is `i8::MAX`, so `to_byte` needs no upper clamp, and the
// `NoTemperatureData` and `TemperatureSensorFailure` bytes follow the
// `MAX_CELSIUS` byte.
const _: () = assert!(CompositeTemperature::MAX_CELSIUS == i8::MAX);
const _: () = assert!(
    CompositeTemperature::NO_TEMPERATURE_DATA_BYTE == CompositeTemperature::MAX_CELSIUS as u8 + 1
);
const _: () = assert!(
    CompositeTemperature::TEMPERATURE_SENSOR_FAILURE_BYTE
        == CompositeTemperature::NO_TEMPERATURE_DATA_BYTE + 1
);

// Section 9.2 values, stated again to pin the encoding in both directions.
// A reading below `MIN_CELSIUS` saturates to the `MIN_CELSIUS` byte. The
// `is_none` lines pin the first and the last byte without a temperature.
const _: () = {
    use CompositeTemperature as T;
    assert!(T::Celsius(0).to_byte() == 0x00);
    assert!(T::Celsius(-1).to_byte() == 0xff);
    assert!(T::Celsius(T::MIN_CELSIUS).to_byte() == 0xc4);
    assert!(T::Celsius(T::MIN_CELSIUS - 1).to_byte() == 0xc4);
    assert!(T::Celsius(i8::MIN).to_byte() == 0xc4);
    assert!(T::Celsius(T::MAX_CELSIUS).to_byte() == 0x7f);
    assert!(T::NoTemperatureData.to_byte() == 0x80);
    assert!(T::TemperatureSensorFailure.to_byte() == 0x81);
    assert!(matches!(T::from_byte(0x00), Some(T::Celsius(0))));
    assert!(matches!(T::from_byte(0xff), Some(T::Celsius(-1))));
    assert!(matches!(T::from_byte(0xc4), Some(T::Celsius(-60))));
    assert!(matches!(T::from_byte(0x7f), Some(T::Celsius(127))));
    assert!(matches!(T::from_byte(0x80), Some(T::NoTemperatureData)));
    assert!(matches!(
        T::from_byte(0x81),
        Some(T::TemperatureSensorFailure)
    ));
    assert!(T::from_byte(0x82).is_none());
    assert!(T::from_byte(0xc3).is_none());
};

/// A temperature byte that no [`CompositeTemperature`] encodes to, a byte
/// between the `TemperatureSensorFailure` byte and the `MIN_CELSIUS` byte.
/// Section 9.2 marks 0x82 and 0x83 reserved and gives no meaning to the bytes
/// from 0x84 up to the `MIN_CELSIUS` byte. Only
/// [`HwStatus::composite_temperature`] builds a `ReservedTemperatureByte`, from
/// the temperature byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReservedTemperatureByte(u8);

impl ReservedTemperatureByte {
    /// The temperature byte, byte 2 of `HW_STATUS`.
    pub const fn get(self) -> u8 {
        self.0
    }
}

/// The length of the vendor-specific hardware status that follows
/// [`HwStatus`], bounded to the bytes the command table leaves after the
/// fixed fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VendorSpecificHardwareStatusLen(u8);

impl VendorSpecificHardwareStatusLen {
    /// Longest vendor-specific hardware status: the largest minus the
    /// smallest `HW_STATUS` length in the command table. The smallest length
    /// equals [`HwStatus::SIZE`].
    pub const MAX: u8 = match RecoveryCommand::HwStatus.length() {
        Length::Range { min, max } if max - min <= u8::MAX as usize => (max - min) as u8,
        _ => panic!("HW_STATUS needs a vendor-specific hardware status length that fits a u8"),
    };

    /// No vendor-specific hardware status follows the fixed fields.
    pub const NONE: Self = Self(0);

    /// Names a vendor-specific hardware status length, or `None` if `len` is
    /// above [`Self::MAX`].
    pub const fn new(len: u8) -> Option<Self> {
        if len > Self::MAX {
            return None;
        }
        Some(Self(len))
    }

    /// The length in bytes.
    pub const fn get(self) -> u8 {
        self.0
    }
}

// The asserts catch a `>=` in `VendorSpecificHardwareStatusLen::new`, which
// would refuse `VendorSpecificHardwareStatusLen::MAX`, and a missing bound,
// which would accept `VendorSpecificHardwareStatusLen::MAX + 1`.
const _: () = assert!(VendorSpecificHardwareStatusLen::new(
    VendorSpecificHardwareStatusLen::MAX + 1
)
.is_none());
const _: () = assert!(matches!(
    VendorSpecificHardwareStatusLen::new(VendorSpecificHardwareStatusLen::MAX),
    Some(len) if len.get() == VendorSpecificHardwareStatusLen::MAX
));

/// A vendor-specific hardware status length byte above
/// [`VendorSpecificHardwareStatusLen::MAX`]. Only
/// [`HwStatus::vendor_specific_hardware_status_len`] builds a
/// `VendorSpecificHardwareStatusLenTooLarge`, from the length byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VendorSpecificHardwareStatusLenTooLarge(u8);

impl VendorSpecificHardwareStatusLenTooLarge {
    /// The vendor-specific hardware status length byte, byte 3 of
    /// `HW_STATUS`.
    pub const fn get(self) -> u8 {
        self.0
    }
}

// ============================================================================
// HW_STATUS
// ============================================================================

/// The fixed fields of `HW_STATUS`, before the vendor-specific hardware
/// status.
#[repr(C)]
#[derive(Debug, Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct HwStatus {
    hw_status: u8,
    vendor_hw_status: u8,
    composite_temp: u8,
    vendor_specific_hardware_status_len: u8,
}

impl Default for HwStatus {
    /// No status bits, a vendor HW status byte of 0, no vendor-specific
    /// hardware status and [`CompositeTemperature::NoTemperatureData`], because
    /// a temperature byte of 0 reads as 0 degrees Celsius.
    fn default() -> Self {
        Self {
            hw_status: HwStatusBits::empty().bits(),
            vendor_hw_status: 0,
            composite_temp: CompositeTemperature::NoTemperatureData.to_byte(),
            vendor_specific_hardware_status_len: VendorSpecificHardwareStatusLen::NONE.get(),
        }
    }
}

/// Field reads that the device and the Recovery Agent both use.
impl HwStatus {
    /// Encoded size in bytes. The vendor-specific hardware status follows,
    /// with the length the vendor-specific hardware status length byte
    /// gives.
    pub const SIZE: usize = core::mem::size_of::<Self>();

    /// The bits of the status byte. `hw_status` also returns the bits above
    /// [`HwStatusBits::HARDWARE_FATAL_ERROR`], which section 9.2 marks
    /// "Reserved", so a Recovery Agent sees every bit the device sends.
    pub fn hw_status(&self) -> HwStatusBits {
        HwStatusBits::from_bits_retain(self.hw_status)
    }

    /// The vendor HW status byte. The vendor defines the bits.
    pub fn vendor_hw_status(&self) -> u8 {
        self.vendor_hw_status
    }

    /// The composite temperature.
    ///
    /// # Errors
    ///
    /// `composite_temperature` returns [`ReservedTemperatureByte`] for a
    /// temperature byte that no [`CompositeTemperature`] encodes to.
    pub fn composite_temperature(&self) -> Result<CompositeTemperature, ReservedTemperatureByte> {
        CompositeTemperature::from_byte(self.composite_temp)
            .ok_or(ReservedTemperatureByte(self.composite_temp))
    }

    /// How many bytes of vendor-specific hardware status follow the fixed
    /// fields.
    ///
    /// # Errors
    ///
    /// `vendor_specific_hardware_status_len` returns
    /// [`VendorSpecificHardwareStatusLenTooLarge`] when the length byte is
    /// above [`VendorSpecificHardwareStatusLen::MAX`].
    pub fn vendor_specific_hardware_status_len(
        &self,
    ) -> Result<VendorSpecificHardwareStatusLen, VendorSpecificHardwareStatusLenTooLarge> {
        VendorSpecificHardwareStatusLen::new(self.vendor_specific_hardware_status_len).ok_or(
            VendorSpecificHardwareStatusLenTooLarge(self.vendor_specific_hardware_status_len),
        )
    }
}

/// Operations only the device performs.
impl HwStatus {
    /// Reports `bits` in the status byte.
    pub fn set_hw_status(&mut self, bits: HwStatusBits) {
        self.hw_status = bits.bits();
    }

    /// Reports `vendor_hw_status` in the vendor HW status byte.
    pub fn set_vendor_hw_status(&mut self, vendor_hw_status: u8) {
        self.vendor_hw_status = vendor_hw_status;
    }

    /// Reports `temperature` in the temperature byte. No
    /// [`CompositeTemperature`] encodes to the bytes between the
    /// `TemperatureSensorFailure` byte and the `MIN_CELSIUS` byte, so the
    /// device cannot write one of those bytes.
    pub fn set_composite_temperature(&mut self, temperature: CompositeTemperature) {
        self.composite_temp = temperature.to_byte();
    }

    /// Reports `len` in the vendor-specific hardware status length byte.
    /// `HwStatus` holds only the fixed fields, so the device sends exactly
    /// `len` bytes of vendor-specific hardware status after them.
    pub fn set_vendor_specific_hardware_status_len(
        &mut self,
        len: VendorSpecificHardwareStatusLen,
    ) {
        self.vendor_specific_hardware_status_len = len.get();
    }
}

// `HwStatus` has the smallest length the command table gives `HW_STATUS`,
// because the vendor-specific hardware status follows the length byte. The
// command table makes the register read-only to the Recovery Agent, so
// `HwStatus` has no `apply_agent_write`.
const _: () = assert!(struct_matches_command_table::<HwStatus>(
    RecoveryCommand::HwStatus
));
const _: () = assert!(matches!(
    RecoveryCommand::HwStatus.access(),
    Access::ReadOnly
));

// The byte numbers of section 9.2 are the truth for the field order.
const _: () = {
    assert!(offset_of!(HwStatus, vendor_hw_status) == 1);
    assert!(offset_of!(HwStatus, composite_temp) == 2);
    assert!(offset_of!(HwStatus, vendor_specific_hardware_status_len) == 3);
};

#[cfg(test)]
mod tests {
    use super::*;

    /// A vendor HW status byte other than the default 0, so the test sees
    /// `set_vendor_hw_status` change the byte.
    const VENDOR_HW_STATUS: u8 = u8::MAX;

    #[test]
    fn a_new_hw_status_reports_no_temperature_reading() {
        let status = HwStatus::default();
        assert_eq!(status.hw_status(), HwStatusBits::empty());
        assert_eq!(status.vendor_hw_status(), 0);
        assert_eq!(
            status.composite_temperature(),
            Ok(CompositeTemperature::NoTemperatureData)
        );
        assert_eq!(
            status.vendor_specific_hardware_status_len(),
            Ok(VendorSpecificHardwareStatusLen::NONE)
        );
    }

    #[test]
    fn hw_status_reads_keep_reserved_bits_and_decode_the_temperature() {
        let mut bytes = [0u8; HwStatus::SIZE];
        bytes[offset_of!(HwStatus, hw_status)] = u8::MAX;
        bytes[offset_of!(HwStatus, composite_temp)] =
            CompositeTemperature::TemperatureSensorFailure.to_byte();
        let status =
            HwStatus::read_from_bytes(&bytes).expect("the test array holds `HwStatus::SIZE` bytes");
        assert_eq!(status.hw_status().bits(), u8::MAX);
        assert!(status
            .hw_status()
            .contains(HwStatusBits::HARDWARE_FATAL_ERROR));
        assert_eq!(
            status.composite_temperature(),
            Ok(CompositeTemperature::TemperatureSensorFailure)
        );
    }

    #[test]
    fn a_vendor_specific_hardware_status_len_above_max_reads_as_err_with_the_byte() {
        let byte = VendorSpecificHardwareStatusLen::MAX + 1;
        let mut bytes = [0u8; HwStatus::SIZE];
        bytes[offset_of!(HwStatus, vendor_specific_hardware_status_len)] = byte;
        let status =
            HwStatus::read_from_bytes(&bytes).expect("the test array holds `HwStatus::SIZE` bytes");
        assert_eq!(
            status.vendor_specific_hardware_status_len(),
            Err(VendorSpecificHardwareStatusLenTooLarge(byte))
        );
    }

    #[test]
    fn each_hw_status_setter_writes_only_its_byte() {
        let len = VendorSpecificHardwareStatusLen::new(VendorSpecificHardwareStatusLen::MAX)
            .expect("`VendorSpecificHardwareStatusLen::MAX` is a valid length");
        let bits = HwStatusBits::all();
        // A setter case: the offset of a byte in `HwStatus`, the value the
        // setter writes into that byte, and the setter.
        type SetterCase = (usize, u8, fn(&mut HwStatus));
        // 1 case per byte, so a new field without a setter case fails the
        // build.
        let setters: [SetterCase; HwStatus::SIZE] = [
            (offset_of!(HwStatus, hw_status), bits.bits(), |s| {
                s.set_hw_status(HwStatusBits::all())
            }),
            (
                offset_of!(HwStatus, vendor_hw_status),
                VENDOR_HW_STATUS,
                |s| s.set_vendor_hw_status(VENDOR_HW_STATUS),
            ),
            (
                offset_of!(HwStatus, composite_temp),
                CompositeTemperature::TemperatureSensorFailure.to_byte(),
                |s| s.set_composite_temperature(CompositeTemperature::TemperatureSensorFailure),
            ),
            (
                offset_of!(HwStatus, vendor_specific_hardware_status_len),
                VendorSpecificHardwareStatusLen::MAX,
                |s| {
                    s.set_vendor_specific_hardware_status_len(
                        VendorSpecificHardwareStatusLen::new(VendorSpecificHardwareStatusLen::MAX)
                            .expect("`VendorSpecificHardwareStatusLen::MAX` is a valid length"),
                    )
                },
            ),
        ];
        for (offset, value, set) in setters {
            let mut status = HwStatus::default();
            let mut expected = [0u8; HwStatus::SIZE];
            expected.copy_from_slice(status.as_bytes());
            expected[offset] = value;
            set(&mut status);
            assert_eq!(status.as_bytes(), expected, "offset {offset}");
        }

        let mut status = HwStatus::default();
        status.set_hw_status(bits);
        status.set_vendor_hw_status(VENDOR_HW_STATUS);
        status.set_composite_temperature(CompositeTemperature::TemperatureSensorFailure);
        status.set_vendor_specific_hardware_status_len(len);
        assert_eq!(status.hw_status(), bits);
        assert_eq!(status.vendor_hw_status(), VENDOR_HW_STATUS);
        assert_eq!(
            status.composite_temperature(),
            Ok(CompositeTemperature::TemperatureSensorFailure)
        );
        assert_eq!(status.vendor_specific_hardware_status_len(), Ok(len));
    }

    #[test]
    fn every_temperature_byte_decodes_and_encodes_back_or_reads_as_none() {
        // The bytes without a `CompositeTemperature` run from the byte after
        // `TemperatureSensorFailure` to the byte before `MIN_CELSIUS`.
        let unassigned = CompositeTemperature::TemperatureSensorFailure.to_byte() + 1
            ..CompositeTemperature::Celsius(CompositeTemperature::MIN_CELSIUS).to_byte();
        for byte in 0..=u8::MAX {
            let decoded = CompositeTemperature::from_byte(byte);
            if unassigned.contains(&byte) {
                assert_eq!(decoded, None, "temperature byte = {byte:#x}");
            } else {
                assert_eq!(
                    decoded.map(CompositeTemperature::to_byte),
                    Some(byte),
                    "temperature byte = {byte:#x}"
                );
            }
        }
    }

    #[test]
    fn a_temperature_byte_without_a_temperature_reads_as_err_with_the_byte() {
        let byte = CompositeTemperature::TemperatureSensorFailure.to_byte() + 1;
        let mut bytes = [0u8; HwStatus::SIZE];
        bytes[offset_of!(HwStatus, composite_temp)] = byte;
        let status =
            HwStatus::read_from_bytes(&bytes).expect("the test array holds `HwStatus::SIZE` bytes");
        assert_eq!(
            status.composite_temperature(),
            Err(ReservedTemperatureByte(byte))
        );
    }
}
