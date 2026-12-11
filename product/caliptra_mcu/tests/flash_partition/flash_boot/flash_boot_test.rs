// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Boots the partition service's flash-boot image from flash with the
//! caliptra-mcu-sw flash-boot MCU ROM, twice, to check that the ROM reads a
//! partition table that the firmware changed through the partition service.
//!
//! The host writes a table with A active and valid and B invalid, and the same
//! flash image into A and B. On the first boot the firmware switches the table
//! to B. The second boot is a cold boot of a new emulator from the flash that
//! the first one left behind, as after a power cycle.

use std::mem::size_of;
use std::path::PathBuf;
use std::time::Duration;

use flash_boot_images::{boot_flash_image, flash_devices};
use flash_boot_runner::{FlashBoot, Outcome, Report};
use runfiles::{rlocation, Runfiles};
use test_boot_files::BootFiles;
use veer_flash_layout::{Partition, PartitionId, PartitionStatus, PartitionTable, RollbackEnable};
use zerocopy::FromBytes;

/// The runfile named by the environment variable `var`.
fn runfile(var: &str) -> PathBuf {
    let runfiles = Runfiles::create().expect("runfiles");
    let path = std::env::var(var).unwrap_or_else(|_| panic!("{var} is not set"));
    rlocation!(runfiles, &path).unwrap_or_else(|| panic!("{path} is not a runfile"))
}

/// Boots the emulator from `primary` and `secondary`.
fn run(boot: &BootFiles, primary: &[u8], secondary: &[u8]) -> Report {
    FlashBoot {
        emulator: &runfile("MCU_EMULATOR"),
        rom: &runfile("MCU_FLASH_BOOT_ROM"),
        boot,
        primary_flash: primary,
        secondary_flash: secondary,
        time_limit: Duration::from_secs(120),
    }
    .run()
    .unwrap()
}

/// The partition table stored on the primary device `primary`.
fn stored_table(primary: &[u8]) -> PartitionTable {
    let offset = Partition::PartitionTable.region().offset;
    let mut bytes = vec![0xff; size_of::<PartitionTable>()];
    let stored = primary.get(offset..).unwrap_or(&[]);
    let len = stored.len().min(bytes.len());
    bytes[..len].copy_from_slice(&stored[..len]);
    PartitionTable::read_from_bytes(&bytes).unwrap()
}

fn status_b(table: &PartitionTable) -> Option<PartitionStatus> {
    PartitionStatus::try_from(table.partition_b_status).ok()
}

fn printed(report: &Report, text: &str) -> bool {
    report.log.iter().any(|line| line.contains(text))
}

#[test]
fn the_rom_boots_the_partition_that_the_firmware_made_active() {
    let boot = BootFiles::from_env();
    let image = boot_flash_image(&boot.caliptra_fw, &boot.soc_manifest, &boot.mcu_fw).unwrap();
    let mut table = PartitionTable::new(
        PartitionId::A,
        0,
        PartitionStatus::Valid,
        0,
        PartitionStatus::Invalid,
        RollbackEnable::Enabled,
    );
    let flash = flash_devices(
        &mut table,
        &[
            (Partition::ImageA, &image[..]),
            (Partition::ImageB, &image[..]),
        ],
    )
    .unwrap();

    // The ROM boots A, and the firmware switches the table to B.
    let first = run(&boot, &flash.primary, &flash.secondary);
    assert_eq!(first.outcome, Outcome::Passed, "{:?}", first.log.last());
    assert_eq!(first.booted_from.first(), Some(&'A'));
    assert!(printed(&first, "switched the active partition to B"));
    let table = stored_table(&first.primary_flash);
    assert_eq!(table.get_active_partition().0, PartitionId::B);
    assert_eq!(status_b(&table), Some(PartitionStatus::Valid));

    // A cold boot from that flash: the ROM boots B, and the firmware marks it
    // boot successful.
    let second = run(&boot, &first.primary_flash, &first.secondary_flash);
    assert_eq!(second.outcome, Outcome::Passed, "{:?}", second.log.last());
    assert_eq!(second.booted_from.first(), Some(&'B'));
    assert!(printed(&second, "marked B boot successful"));
    let table = stored_table(&second.primary_flash);
    assert_eq!(table.get_active_partition().0, PartitionId::B);
    assert_eq!(status_b(&table), Some(PartitionStatus::BootSuccessful));
}
