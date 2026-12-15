// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The responses of the MCU mailbox commands of
//! [caliptra-mcu-sw](https://github.com/chipsalliance/caliptra-mcu-sw) that
//! its shared crates do not build.
//!
//! `caliptra_mcu_mbox_common::messages` (caliptra-mcu-sw `common/mcu-mbox`)
//! defines the command codes, the request and response structures and the
//! checksum. `caliptra_mcu_config::capabilities` defines the capability
//! bits. This crate adds:
//!
//! - [`firmware_version`]: the response to `MC_FIRMWARE_VERSION` for a
//!   packed version, with the text that caliptra-mcu-sw's runtime writes.
//! - [`DeviceCapabilities`]: the 64 bytes of capabilities in the response to
//!   `MC_DEVICE_CAPABILITIES`. caliptra-mcu-sw defines the same layout in
//!   `runtime/userspace/api/caliptra-common-commands`, which depends on its
//!   runtime.
//!
//! The crate does not depend on the mailbox hardware.

#![no_std]

use caliptra_mcu_mbox_common::messages::{
    DeviceCapsResp, FirmwareVersionResp, MailboxRespHeader, MailboxRespHeaderVarSize,
    MAX_FW_VERSION_STR_LEN,
};
use zerocopy::{FromBytes, FromZeros, Immutable, IntoBytes, KnownLayout};

/// The response to `MC_FIRMWARE_VERSION` for the version `packed`, with the
/// checksum left at 0.
///
/// `packed` holds the major version in bits 31:24, the minor version in
/// bits 23:16 and the patch in bits 15:0, as caliptra-mcu-sw packs one. The
/// text is `major.minor.patch`, each part in decimal.
pub fn firmware_version(packed: u32) -> FirmwareVersionResp {
    let mut text = Text::default();
    text.push_decimal(packed >> 24);
    text.push(b'.');
    text.push_decimal((packed >> 16) & 0xff);
    text.push(b'.');
    text.push_decimal(packed & 0xffff);
    FirmwareVersionResp {
        hdr: MailboxRespHeaderVarSize {
            // The text is at most 13 bytes.
            data_len: text.len as u32,
            ..Default::default()
        },
        version: text.bytes,
    }
}

/// Version text being built.
#[derive(Default)]
struct Text {
    len: usize,
    bytes: [u8; MAX_FW_VERSION_STR_LEN],
}

impl Text {
    /// Appends `byte`. The text of [`firmware_version`] is at most 13 bytes,
    /// so this does not run out of room.
    fn push(&mut self, byte: u8) {
        if let Some(slot) = self.bytes.get_mut(self.len) {
            *slot = byte;
            self.len += 1;
        }
    }

    fn push_decimal(&mut self, value: u32) {
        // A u32 has at most 10 decimal digits.
        let mut digits = [0u8; 10];
        let mut count = 0;
        let mut rest = value;
        for digit in digits.iter_mut() {
            *digit = b'0' + (rest % 10) as u8;
            rest /= 10;
            count += 1;
            if rest == 0 {
                break;
            }
        }
        for digit in digits.iter().take(count).rev() {
            self.push(*digit);
        }
    }
}

/// The capabilities in the response to `MC_DEVICE_CAPABILITIES`. Each
/// capability field holds a value in big-endian order, as caliptra-mcu-sw
/// sends it.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct DeviceCapabilities {
    /// The capabilities of the Caliptra runtime, as the Caliptra core
    /// reports them.
    pub caliptra_rt: [u8; 8],
    /// The capabilities of the Caliptra FMC, as the Caliptra core reports
    /// them.
    pub caliptra_fmc: [u8; 4],
    /// The capabilities of the Caliptra ROM, as the Caliptra core reports
    /// them.
    pub caliptra_rom: [u8; 4],
    /// The capabilities of the MCU ROM.
    pub mcu_rom: [u8; 4],
    /// The capabilities of the MCU runtime: bits of
    /// `caliptra_mcu_config::capabilities::McuRuntimeCapabilities`.
    pub mcu_rt: [u8; 4],
    /// The common commands that the device carries: bits of
    /// `ExternalCommandCapabilities`.
    pub external_commands: [u8; 4],
    /// The subcommands of the authorized command that the device carries:
    /// bits of `AuthorizedSubcommandCapabilities`.
    pub authorized_subcommands: [u8; 4],
    /// Zero.
    pub reserved: [u8; 16],
    /// Capabilities that the vendor defines.
    pub vendor: [u8; 16],
}

/// Length in bytes of the Caliptra core's capabilities: the first three
/// fields of [`DeviceCapabilities`].
pub const CALIPTRA_CAPABILITIES_LEN: usize = 16;

impl DeviceCapabilities {
    /// The capabilities with `caliptra` as the capabilities that the
    /// Caliptra core reports (its `CAPABILITIES` command), and the other
    /// values as words that this function stores in big-endian order. The
    /// reserved and vendor fields are zero.
    pub fn new(
        caliptra: &[u8; CALIPTRA_CAPABILITIES_LEN],
        mcu_rom: u32,
        mcu_rt: u32,
        external_commands: u32,
        authorized_subcommands: u32,
    ) -> Self {
        let mut caps = Self::new_zeroed();
        if let Some(core) = caps.as_mut_bytes().get_mut(..CALIPTRA_CAPABILITIES_LEN) {
            core.copy_from_slice(caliptra);
        }
        caps.mcu_rom = mcu_rom.to_be_bytes();
        caps.mcu_rt = mcu_rt.to_be_bytes();
        caps.external_commands = external_commands.to_be_bytes();
        caps.authorized_subcommands = authorized_subcommands.to_be_bytes();
        caps
    }

    /// The response to `MC_DEVICE_CAPABILITIES` with these capabilities,
    /// with the checksum left at 0.
    pub fn response(&self) -> DeviceCapsResp {
        DeviceCapsResp {
            hdr: MailboxRespHeader::default(),
            caps: zerocopy::transmute!(*self),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use caliptra_mcu_mbox_common::messages::McuResponseVarSize;

    #[test]
    fn a_packed_version_is_major_minor_patch() {
        let text = |packed| firmware_version(packed).data().unwrap().to_vec();
        assert_eq!(text(0x0200_0001), b"2.0.1");
        assert_eq!(text(0xffff_ffff), b"255.255.65535");
        assert_eq!(text(0), b"0.0.0");
    }

    #[test]
    fn a_version_response_is_header_length_and_text() {
        let response = firmware_version(0x0102_0003);
        assert_eq!(
            response.as_bytes_partial().unwrap(),
            b"\0\0\0\0\0\0\0\0\x05\0\0\x001.2.3"
        );
    }

    #[test]
    fn capabilities_are_64_bytes_in_big_endian_order() {
        let caliptra: [u8; 16] = core::array::from_fn(|i| i as u8);
        let caps = DeviceCapabilities::new(&caliptra, 0x0102_0304, 0x40, 0, 0x8000_0001);
        let response = caps.response();
        let bytes = response.as_bytes();
        assert_eq!(bytes.len(), 72);
        assert_eq!(&bytes[..8], &[0; 8]);
        let caps = &bytes[8..];
        assert_eq!(&caps[..16], &caliptra);
        assert_eq!(&caps[16..20], &[1, 2, 3, 4]);
        assert_eq!(&caps[20..24], &[0, 0, 0, 0x40]);
        assert_eq!(&caps[24..28], &[0; 4]);
        assert_eq!(&caps[28..32], &[0x80, 0, 0, 1]);
        assert_eq!(&caps[32..], &[0; 32]);
    }
}
