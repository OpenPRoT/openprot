// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Builds the flash contents that the flash-boot MCU ROM of caliptra-mcu-sw
//! boots from on the emulator.
//!
//! [`boot_flash_image`] packs the Caliptra firmware, the SoC manifest and the
//! MCU runtime into a v3 flash image, in the order of caliptra-mcu-sw's
//! `build_flash_image_bytes` but without its padding. [`flash_devices`] writes
//! the A/B partition table and the images into the primary and secondary flash
//! devices with `veer_flash_layout`, the code that writes them on the device,
//! over flash in RAM.

use core::num::NonZero;
use std::mem::{offset_of, size_of};

use caliptra_mcu_flash_image::{
    calculate_checksum, FlashHeaderV3, ImageHeaderV3, CALIPTRA_FMC_RT_IDENTIFIER, MAX_FILENAME_LEN,
    MCU_RT_IDENTIFIER, SOC_MANIFEST_IDENTIFIER,
};
use hal_flash::{Flash, FlashAddress};
use util_types::PowerOf2Usize;
use veer_flash_layout::{Device, Partition, PartitionFlash, PartitionTable};
use zerocopy::IntoBytes;

/// Smallest erase size of the in-RAM flash, as on the emulator's flash.
const ERASE_SIZE: usize = 4096;

/// Each image of a flash image starts at a multiple of this many bytes.
const IMAGE_ALIGNMENT: usize = 4;

// The headers before the images keep the first image aligned.
const _: () = assert!(
    size_of::<FlashHeaderV3>().is_multiple_of(IMAGE_ALIGNMENT)
        && size_of::<ImageHeaderV3>().is_multiple_of(IMAGE_ALIGNMENT)
);

/// Every partition of the emulator's layout.
const PARTITIONS: [Partition; 6] = [
    Partition::PartitionTable,
    Partition::ImageA,
    Partition::ExtOtp,
    Partition::ImageB,
    Partition::Staging,
    Partition::CertStore,
];

/// Returns a v3 flash image of `images`, each an identifier and its content,
/// in the given order.
///
/// The image starts with a `FlashHeaderV3`, then an `ImageHeaderV3` for each
/// image, then the images back to back. Each header's `offset` is from the
/// start of the flash image, its `size` is the image's length, and both of its
/// checksums are filled in.
///
/// Each image is stored as given, and its length must be a multiple of 4
/// bytes. The headers are too, so every image starts at a multiple of 4 bytes,
/// as caliptra-mcu-sw's flash layout page asks.
///
/// caliptra-mcu-sw's `build_flash_image_bytes` pads each image with zeros to a
/// multiple of 256 bytes and counts the zeros in the header's `size`. Its
/// firmware bundler already makes its MCU runtime a multiple of 256 bytes, so
/// there the padding changes nothing. OpenPRoT's MCU runtime is not a multiple
/// of 256 bytes. The ROM sends Caliptra `size` bytes of the runtime, so with the
/// padding, Caliptra would hash bytes that the SoC manifest's digest does not
/// cover, and the boot would fail.
///
/// Fails if `images` is empty, if an image's length is not a multiple of 4
/// bytes, or if a count, offset or size does not fit its header field. Such an
/// image is not padded: caliptra-mcu-sw's packers only write a `size` that is a
/// multiple of 4, and its ROM writes each image to Caliptra's recovery interface
/// in 4-byte words.
pub fn flash_image(images: &[(u32, &[u8])]) -> Result<Vec<u8>, String> {
    if images.is_empty() {
        return Err("a flash image needs at least one image".into());
    }
    let count = u16::try_from(images.len()).map_err(|_| "too many images")?;

    let mut bytes = FlashHeaderV3::new(count).as_bytes().to_vec();
    let mut offset = size_of::<FlashHeaderV3>() + size_of::<ImageHeaderV3>() * images.len();
    for (identifier, data) in images {
        if !data.len().is_multiple_of(IMAGE_ALIGNMENT) {
            return Err(format!(
                "image {identifier:#x} is {} bytes, not a multiple of {IMAGE_ALIGNMENT}",
                data.len()
            ));
        }
        let mut header = ImageHeaderV3 {
            identifier: *identifier,
            offset: u32::try_from(offset).map_err(|_| "image offset does not fit")?,
            size: u32::try_from(data.len()).map_err(|_| "image size does not fit")?,
            filename: [0; MAX_FILENAME_LEN],
            image_checksum: calculate_checksum(data),
            image_header_checksum: 0,
        };
        header.image_header_checksum = calculate_checksum(
            &header.as_bytes()[..offset_of!(ImageHeaderV3, image_header_checksum)],
        );
        bytes.extend_from_slice(header.as_bytes());
        offset += data.len();
    }
    for (_, data) in images {
        bytes.extend_from_slice(data);
    }
    Ok(bytes)
}

/// Returns the flash image that the MCU ROM boots from: the Caliptra firmware,
/// the SoC manifest and the MCU runtime, in the order caliptra-mcu-sw's
/// `build_flash_image_bytes` writes them.
pub fn boot_flash_image(
    caliptra_firmware: &[u8],
    soc_manifest: &[u8],
    mcu_runtime: &[u8],
) -> Result<Vec<u8>, String> {
    flash_image(&[
        (CALIPTRA_FMC_RT_IDENTIFIER, caliptra_firmware),
        (SOC_MANIFEST_IDENTIFIER, soc_manifest),
        (MCU_RT_IDENTIFIER, mcu_runtime),
    ])
}

/// The contents of the emulator's two flash devices, each from address 0.
///
/// Each ends at its last byte that is not 0xFF. The emulator fills the rest of
/// a device with 0xFF, its erased value, so the device reads the same as if
/// all of it were given.
#[derive(Debug, PartialEq, Eq)]
pub struct FlashDevices {
    pub primary: Vec<u8>,
    pub secondary: Vec<u8>,
}

/// Writes `table` to the partition table, and each image to the start of its
/// partition, and returns the contents of the two devices.
///
/// The writes go through `veer_flash_layout`'s
/// [`PartitionFlash::write_partition_table`] and [`PartitionFlash::program`],
/// over flash in RAM that starts erased. `write_partition_table` fills in
/// `table`'s checksum.
///
/// Fails if an image is for the partition table partition, or if a write
/// fails, for example for an image larger than its partition. Also fails if
/// two images are for the same partition: programming ANDs into what is
/// stored, so the second write would corrupt the first.
pub fn flash_devices(
    table: &mut PartitionTable,
    images: &[(Partition, &[u8])],
) -> Result<FlashDevices, String> {
    for (i, (partition, _)) in images.iter().enumerate() {
        if *partition == Partition::PartitionTable {
            return Err("an image cannot go in the partition table partition".into());
        }
        if images
            .iter()
            .take(i)
            .any(|(earlier, _)| earlier == partition)
        {
            return Err(format!("two images for {partition:?}"));
        }
    }
    let mut primary = RamFlash::new(device_size(Device::Primary));
    let mut secondary = RamFlash::new(device_size(Device::Secondary));
    {
        let mut flash = PartitionFlash::new(&mut primary, &mut secondary);
        flash
            .write_partition_table(table)
            .map_err(|e| format!("table write failed: {e:?}"))?;
        for (partition, data) in images {
            flash
                .program(*partition, 0, data)
                .map_err(|e| format!("{partition:?} write failed: {e:?}"))?;
        }
    }
    Ok(FlashDevices {
        primary: trimmed(primary.data),
        secondary: trimmed(secondary.data),
    })
}

/// The end of the last partition on `device`.
fn device_size(device: Device) -> usize {
    PARTITIONS
        .iter()
        .filter(|partition| partition.device() == device)
        .map(|partition| partition.region().offset + partition.region().size)
        .max()
        .unwrap_or(0)
}

/// `data` without its trailing 0xFF bytes.
fn trimmed(mut data: Vec<u8>) -> Vec<u8> {
    let len = data
        .iter()
        .rposition(|&byte| byte != 0xff)
        .map_or(0, |i| i + 1);
    data.truncate(len);
    data
}

/// Flash in RAM. It starts erased. Erasing sets bytes to 0xFF, and programming
/// ANDs the new bytes into the stored ones, as on NOR flash.
struct RamFlash {
    data: Vec<u8>,
}

impl RamFlash {
    fn new(size: usize) -> Self {
        Self {
            data: vec![0xff; size],
        }
    }

    fn range(&self, addr: FlashAddress, len: usize) -> Result<std::ops::Range<usize>, ()> {
        let start = addr.offset() as usize;
        let end = start.checked_add(len).ok_or(())?;
        if end > self.data.len() {
            return Err(());
        }
        Ok(start..end)
    }
}

impl Flash for RamFlash {
    type Error = ();

    fn geometry(&mut self) -> Result<(NonZero<usize>, PowerOf2Usize, u32), ()> {
        let size = NonZero::new(self.data.len()).ok_or(())?;
        let erase = PowerOf2Usize::new(ERASE_SIZE).ok_or(())?;
        Ok((size, erase, ERASE_SIZE as u32))
    }

    fn read(&mut self, addr: FlashAddress, buf: &mut [u8]) -> Result<(), ()> {
        let range = self.range(addr, buf.len())?;
        buf.copy_from_slice(&self.data[range]);
        Ok(())
    }

    fn erase(&mut self, addr: FlashAddress, size: PowerOf2Usize) -> Result<(), ()> {
        let range = self.range(addr, size.get())?;
        self.data[range].fill(0xff);
        Ok(())
    }

    fn program(&mut self, addr: FlashAddress, data: &[u8]) -> Result<(), ()> {
        let range = self.range(addr, data.len())?;
        for (stored, new) in self.data[range].iter_mut().zip(data) {
            *stored &= new;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use veer_flash_layout::{PartitionId, PartitionStatus, RollbackEnable};
    use zerocopy::FromBytes;

    use super::*;

    /// The header and image headers of `image`, read and checked as the
    /// ROM's flash image provider does.
    fn headers(image: &[u8]) -> (FlashHeaderV3, Vec<ImageHeaderV3>) {
        let header = FlashHeaderV3::read_from_bytes(&image[..size_of::<FlashHeaderV3>()]).unwrap();
        assert!(header.verify(), "flash header");
        let start = header.image_headers_offset as usize;
        let entries = (0..header.image_count as usize)
            .map(|i| {
                let at = start + i * size_of::<ImageHeaderV3>();
                let entry =
                    ImageHeaderV3::read_from_bytes(&image[at..at + size_of::<ImageHeaderV3>()])
                        .unwrap();
                assert!(entry.verify(), "image header {i}");
                entry
            })
            .collect();
        (header, entries)
    }

    #[test]
    fn a_flash_image_passes_the_checks_the_rom_makes() {
        let (one, two, three) = ([0x11; 300], [0x22; 4], [0x33; 512]);
        let image = flash_image(&[(7, &one), (8, &two), (9, &three)]).unwrap();
        let (header, entries) = headers(&image);

        assert_eq!(header.image_count, 3);
        let table_end = header.image_headers_offset as usize + 3 * size_of::<ImageHeaderV3>();
        let mut expected_offset = table_end;
        for (entry, (identifier, data)) in
            entries.iter().zip([(7, &one[..]), (8, &two), (9, &three)])
        {
            let (offset, size) = (entry.offset as usize, entry.size as usize);
            assert_eq!(entry.identifier, identifier);
            assert_eq!(offset, expected_offset);
            assert_eq!(offset % 4, 0, "image {identifier} is not 4-byte aligned");
            assert!(offset >= table_end && offset + size <= image.len());
            // The image is stored as given, without padding.
            assert_eq!(size, data.len());
            assert_eq!(&image[offset..offset + size], data);
            assert_eq!(entry.image_checksum, calculate_checksum(data));
            expected_offset += size;
        }
        assert_eq!(image.len(), expected_offset);
    }

    #[test]
    fn the_boot_flash_image_has_the_images_the_rom_loads_in_order() {
        let image = boot_flash_image(&[1; 12], &[2; 20], &[3; 32]).unwrap();
        let (_, entries) = headers(&image);
        let identifiers: Vec<u32> = entries.iter().map(|e| e.identifier).collect();
        assert_eq!(
            identifiers,
            [
                CALIPTRA_FMC_RT_IDENTIFIER,
                SOC_MANIFEST_IDENTIFIER,
                MCU_RT_IDENTIFIER
            ]
        );
    }

    #[test]
    fn a_flash_image_without_images_is_rejected() {
        assert!(flash_image(&[]).is_err());
    }

    #[test]
    fn an_image_whose_length_is_not_a_multiple_of_4_is_rejected() {
        for len in [1, 2, 3, 5, 254] {
            let data = vec![0x5a; len];
            assert!(flash_image(&[(7, &data)]).is_err(), "{len} bytes");
            // Later in the list too, where it would move the next image.
            assert!(flash_image(&[(7, &[0; 8]), (8, &data), (9, &[0; 8])]).is_err());
        }
        assert!(flash_image(&[(7, &[0x5a; 256])]).is_ok());
    }

    fn table() -> PartitionTable {
        PartitionTable::new(
            PartitionId::A,
            0,
            PartitionStatus::Valid,
            0,
            PartitionStatus::Valid,
            RollbackEnable::Enabled,
        )
    }

    #[test]
    fn the_table_and_the_images_are_at_their_partitions_offsets() {
        let (image_a, image_b) = ([0xa5; 600], [0x5a; 700]);
        let mut table = table();
        let devices = flash_devices(
            &mut table,
            &[(Partition::ImageA, &image_a), (Partition::ImageB, &image_b)],
        )
        .unwrap();

        // The table is at the start of the partition table partition on the
        // primary device, with the checksum that was filled in.
        let start = Partition::PartitionTable.region().offset;
        let size = size_of::<PartitionTable>();
        let stored =
            PartitionTable::read_from_bytes(&devices.primary[start..start + size]).unwrap();
        assert_eq!(stored, table);
        assert!(stored.verify_checksum(&veer_flash_layout::StandAloneChecksumCalculator));

        let a = Partition::ImageA.region().offset;
        assert_eq!(devices.primary[a..a + image_a.len()], image_a);
        let b = Partition::ImageB.region().offset;
        assert_eq!(devices.secondary[b..b + image_b.len()], image_b);
        // Each device ends at its last written byte.
        assert_eq!(devices.primary.len(), a + image_a.len());
        assert_eq!(devices.secondary.len(), b + image_b.len());
    }

    #[test]
    fn trailing_erased_bytes_are_left_to_the_emulator() {
        let mut table = table();
        let devices = flash_devices(&mut table, &[]).unwrap();
        assert!(devices.secondary.is_empty());
        // The primary device holds only the table. Its last bytes may be 0xFF
        // and trimmed; padded back with 0xFF, it reads as the table.
        let size = size_of::<PartitionTable>();
        assert!(devices.primary.len() <= size);
        let mut padded = devices.primary.clone();
        padded.resize(size, 0xff);
        assert_eq!(padded, table.as_bytes());
    }

    #[test]
    fn an_image_for_the_table_partition_or_a_second_one_for_a_partition_is_rejected() {
        let image = [0u8; 16];
        assert!(flash_devices(&mut table(), &[(Partition::PartitionTable, &image)]).is_err());
        assert!(flash_devices(
            &mut table(),
            &[(Partition::ImageA, &image), (Partition::ImageA, &image)]
        )
        .is_err());
        // The same image in both A and B is fine.
        assert!(flash_devices(
            &mut table(),
            &[(Partition::ImageA, &image), (Partition::ImageB, &image)]
        )
        .is_ok());
    }

    #[test]
    fn an_image_larger_than_its_partition_is_rejected() {
        let too_large = vec![0; Partition::ImageB.region().size + 1];
        assert!(flash_devices(&mut table(), &[(Partition::ImageB, &too_large)]).is_err());
    }
}
