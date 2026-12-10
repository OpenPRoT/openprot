// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The I3C target address the recovery PEC covers.

/// The R/W# bit of the address byte, which the bus puts in bit 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Direction {
    /// A private write, from the Recovery Agent to the Device.
    Write = 0,
    /// A private read, from the Device to the Recovery Agent.
    Read = 1,
}

/// The 7-bit address the Device answers on as an I3C target.
///
/// The PEC of a transfer covers the address byte first. The address byte is
/// the 7-bit address shifted left once, with the R/W# bit in bit 0, and
/// `TargetAddress` derives the byte of a private write and the byte of a
/// private read from the 7-bit value. The caller passes the address with each
/// call to `serve_private_write`, because the controller can assign the
/// target a new dynamic address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetAddress(u8);

impl TargetAddress {
    /// The largest address [`Self::new`] accepts. The address byte holds the
    /// address shifted left by 1 bit plus the R/W# bit, so a larger address
    /// does not fit in the byte.
    pub const MAX: u8 = 0x7f;

    /// Returns the address, or `None` for a value above [`Self::MAX`], which
    /// does not fit in 7 bits. `new` checks the 7-bit range only and does not
    /// refuse an address that I3C reserves, because the controller assigns the
    /// address.
    pub const fn new(address: u8) -> Option<Self> {
        if address <= Self::MAX {
            Some(Self(address))
        } else {
            None
        }
    }

    /// The 7-bit address, which [`Self::write_byte`] and [`Self::read_byte`]
    /// shift into bits 1 to 7 of the address byte.
    pub const fn get(self) -> u8 {
        self.0
    }

    /// The address byte that opens a private write, with the R/W# bit (bit 0)
    /// at 0.
    pub const fn write_byte(self) -> u8 {
        self.byte(Direction::Write)
    }

    /// The address byte that opens a private read, with the R/W# bit (bit 0)
    /// at 1.
    pub const fn read_byte(self) -> u8 {
        self.byte(Direction::Read)
    }

    const fn byte(self, direction: Direction) -> u8 {
        (self.0 << 1) | direction as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_above_target_address_max_is_refused() {
        assert_eq!(TargetAddress::new(TargetAddress::MAX + 1), None);
        assert!(TargetAddress::new(TargetAddress::MAX).is_some());
    }

    #[test]
    fn the_address_bytes_carry_the_r_w_bit_in_the_lowest_bit() {
        let address = TargetAddress::new(0x52).unwrap();
        assert_eq!(address.get(), 0x52);
        assert_eq!(address.write_byte(), 0xa4);
        assert_eq!(address.read_byte(), 0xa5);
    }

    #[test]
    fn the_largest_address_keeps_every_bit_in_the_address_byte() {
        let address = TargetAddress::new(TargetAddress::MAX).unwrap();
        assert_eq!(address.write_byte(), 0xfe);
        assert_eq!(address.read_byte(), 0xff);
    }
}
