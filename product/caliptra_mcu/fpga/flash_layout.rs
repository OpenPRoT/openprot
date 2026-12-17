// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The partitions of the two flash devices of the Caliptra MCU FPGA (VCK190).
//!
//! The layout is OpenPRoT's own: caliptra-mcu-sw defines no partition table or
//! A/B images for the FPGA. It follows the emulator's partitions in size, and
//! it takes account of what the FPGA's MCU ROM does with the flash
//! (`platforms/fpga/rom/src/riscv.rs` and `rom/src/cold_boot.rs` in
//! caliptra-mcu-sw):
//!
//! - The ROM boots a flash image from a partition that covers all of the
//!   primary flash, and reads the image header at offset 0. [`IMAGE_A_PARTITION`]
//!   is at offset 0 so that the ROM boots it. The ROM does not read a partition
//!   table.
//! - The ROM reads the DOT blob at offset 0 of the secondary flash. The first
//!   block of the secondary flash is therefore in no partition.
//!
//! `//product/caliptra_mcu/fpga/README.md` shows the layout as a table.

#![cfg_attr(not(test), no_std)]

use caliptra_mcu_config::flash::FlashPartition;

/// The size of a block, which is the unit of the sizes and offsets below. It
/// is the block size of the emulator's partitions.
pub const BLOCK_SIZE: usize = 64 * 1024;

/// The size of each of the two flash devices: `DEFAULT_FLASH_SIZE` in
/// caliptra-sw `hw-model/src/model_fpga_subsystem.rs`, which is also
/// `FpgaFlashCtrl::SIZE` in `flash.rs`.
pub const DEVICE_SIZE: usize = 16 * 1024 * 1024;

/// The size of the DOT blob at offset 0 of the secondary flash: `DotBlob` in
/// caliptra-mcu-sw `rom/src/device_ownership_transfer.rs` is a 104-byte
/// `DotBlobFields` and a 64-byte HMAC.
pub const DOT_BLOB_SIZE: usize = 168;

/// The part of the secondary flash that no partition uses, from offset 0, for
/// the DOT blob.
pub const DOT_RESERVED_SIZE: usize = BLOCK_SIZE;

const _: () = assert!(DOT_BLOB_SIZE <= DOT_RESERVED_SIZE);

/// Image A, at the start of the primary flash, where the FPGA's MCU ROM
/// reads the flash image that it boots.
pub const IMAGE_A_PARTITION: FlashPartition = FlashPartition {
    name: "image_a",
    offset: 0,
    size: BLOCK_SIZE * 0x20,
    driver_num: 0x7000_0006,
};

/// A slot for the emulator's emulated external OTP. Nothing on the FPGA uses
/// it. It keeps the same partitions on both products.
pub const EXT_OTP_PARTITION: FlashPartition = FlashPartition {
    name: "ext_otp",
    offset: IMAGE_A_PARTITION.offset + IMAGE_A_PARTITION.size,
    size: BLOCK_SIZE * 0x8,
    driver_num: 0x7000_000B,
};

/// The partition table, in the last block of the primary flash.
pub const PARTITION_TABLE: FlashPartition = FlashPartition {
    name: "partition_table",
    offset: DEVICE_SIZE - BLOCK_SIZE,
    size: BLOCK_SIZE,
    driver_num: 0x7000_0008,
};

/// Image B, after the block of the secondary flash that is kept for the DOT
/// blob.
pub const IMAGE_B_PARTITION: FlashPartition = FlashPartition {
    name: "image_b",
    offset: DOT_RESERVED_SIZE,
    size: BLOCK_SIZE * 0x10,
    driver_num: 0x7000_0007,
};

/// Staging memory for an image that is being updated, on the secondary flash.
pub const STAGING_PARTITION: FlashPartition = FlashPartition {
    name: "staging",
    offset: IMAGE_B_PARTITION.offset + IMAGE_B_PARTITION.size,
    size: BLOCK_SIZE * 0x10,
    driver_num: 0x7000_0009,
};

/// The certificate store, on the secondary flash.
pub const CERT_STORE_PARTITION: FlashPartition = FlashPartition {
    name: "cert_store",
    offset: STAGING_PARTITION.offset + STAGING_PARTITION.size,
    size: BLOCK_SIZE * 0x8,
    driver_num: 0x7000_000A,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// The size of a page of the FPGA's flash controllers, which is also the
    /// erase size: `PAGE_SIZE` in `flash.rs`.
    const ERASE_SIZE: usize = 256;

    const PRIMARY: [FlashPartition; 3] = [IMAGE_A_PARTITION, EXT_OTP_PARTITION, PARTITION_TABLE];

    const SECONDARY: [FlashPartition; 3] =
        [IMAGE_B_PARTITION, STAGING_PARTITION, CERT_STORE_PARTITION];

    /// The partitions of one device, in order of offset.
    fn sorted(device: &[FlashPartition]) -> Vec<FlashPartition> {
        let mut partitions = device.to_vec();
        partitions.sort_by_key(|partition| partition.offset);
        partitions
    }

    #[test]
    fn partitions_do_not_overlap() {
        for device in [&PRIMARY[..], &SECONDARY[..]] {
            for pair in sorted(device).windows(2) {
                assert!(
                    pair[0].offset + pair[0].size <= pair[1].offset,
                    "{} overlaps {}",
                    pair[0].name,
                    pair[1].name
                );
            }
        }
    }

    #[test]
    fn partitions_are_inside_the_device() {
        for partition in PRIMARY.iter().chain(&SECONDARY) {
            assert!(
                partition.offset + partition.size <= DEVICE_SIZE,
                "{} ends after the device",
                partition.name
            );
        }
    }

    #[test]
    fn partitions_are_aligned_to_blocks_and_the_erase_size() {
        assert_eq!(BLOCK_SIZE % ERASE_SIZE, 0);
        for partition in PRIMARY.iter().chain(&SECONDARY) {
            assert_eq!(partition.offset % BLOCK_SIZE, 0, "{}", partition.name);
            assert_eq!(partition.size % BLOCK_SIZE, 0, "{}", partition.name);
        }
    }

    #[test]
    fn image_a_is_where_the_rom_reads_the_flash_image() {
        assert_eq!(IMAGE_A_PARTITION.offset, 0);
    }

    #[test]
    fn the_partition_table_is_in_the_last_block() {
        assert_eq!(
            PARTITION_TABLE.offset + PARTITION_TABLE.size,
            DEVICE_SIZE,
            "the table does not end the primary flash"
        );
        assert_eq!(PARTITION_TABLE.size, BLOCK_SIZE);
    }

    #[test]
    fn no_partition_uses_the_dot_blob() {
        for partition in SECONDARY {
            assert!(
                partition.offset >= DOT_RESERVED_SIZE,
                "{} is on the DOT blob",
                partition.name
            );
        }
    }

    #[test]
    fn sizes_and_driver_numbers_match_the_emulator_layout() {
        use caliptra_mcu_config_emulator::flash as emulator;

        let pairs = [
            (IMAGE_A_PARTITION, emulator::IMAGE_A_PARTITION),
            (IMAGE_B_PARTITION, emulator::IMAGE_B_PARTITION),
            (STAGING_PARTITION, emulator::STAGING_PARTITION),
            (CERT_STORE_PARTITION, emulator::CERT_STORE_PARTITION),
            (EXT_OTP_PARTITION, emulator::EMULATED_EXT_OTP_PARTITION),
            (PARTITION_TABLE, emulator::PARTITION_TABLE),
        ];
        for (fpga, emulator) in pairs {
            assert_eq!(fpga.size, emulator.size, "size of {}", fpga.name);
            assert_eq!(
                fpga.driver_num, emulator.driver_num,
                "driver number of {}",
                fpga.name
            );
        }
    }
}
