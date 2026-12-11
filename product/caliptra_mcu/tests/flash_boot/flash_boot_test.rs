// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Boots the `flash_boot` image from flash with the caliptra-mcu-sw flash-boot
//! MCU ROM, from a partition table and flash images written by OpenPRoT's
//! `veer_flash_layout`. The image reports `PASS` and never writes the flash.
//!
//! The scenarios are those of caliptra-mcu-sw's flash-based boot tests
//! (`tests/integration/src/test_soc_boot.rs`): boot from A, boot from B, roll
//! back from A to B and from B to A, no rollback to an `Invalid` partition,
//! and a table with a bad checksum. Those tests also put an owner auth
//! manifest and SoC images in the flash image, which the `flash_boot` image
//! does not have.

use std::mem::{offset_of, size_of};
use std::path::PathBuf;
use std::time::Duration;

use flash_boot_images::{boot_flash_image, flash_devices, FlashDevices};
use flash_boot_runner::{FlashBoot, Outcome, Report};
use runfiles::{rlocation, Runfiles};
use test_boot_files::BootFiles;
use veer_flash_layout::{
    Device, FlashHeaderV3, Partition, PartitionId, PartitionStatus, PartitionTable, RollbackEnable,
};

/// The runfile named by the environment variable `var`.
fn runfile(var: &str) -> PathBuf {
    let runfiles = Runfiles::create().expect("runfiles");
    let path = std::env::var(var).unwrap_or_else(|_| panic!("{var} is not set"));
    rlocation!(runfiles, &path).unwrap_or_else(|| panic!("{path} is not a runfile"))
}

fn table(
    active: PartitionId,
    a: PartitionStatus,
    b: PartitionStatus,
    rollback: RollbackEnable,
) -> PartitionTable {
    PartitionTable::new(active, 0, a, 0, b, rollback)
}

/// Overwrites `bytes` at `offset` of a device's contents, extending them with
/// 0xFF, the erased value, if they end before.
fn patch(device: &mut Vec<u8>, offset: usize, bytes: &[u8]) {
    let end = offset + bytes.len();
    if device.len() < end {
        device.resize(end, 0xff);
    }
    device[offset..end].copy_from_slice(bytes);
}

/// The contents of the device that holds `partition`.
fn device_of(flash: &mut FlashDevices, partition: Partition) -> &mut Vec<u8> {
    match partition.device() {
        Device::Primary => &mut flash.primary,
        Device::Secondary => &mut flash.secondary,
    }
}

/// Zeros the flash image header at the start of `partition`, as
/// caliptra-mcu-sw's rollback tests do, so the ROM cannot boot from it.
fn break_image(flash: &mut FlashDevices, partition: Partition) {
    let offset = partition.region().offset;
    patch(
        device_of(flash, partition),
        offset,
        &[0; size_of::<FlashHeaderV3>()],
    );
}

/// Writes `table` and the `flash_boot` image into each of `images` with
/// `veer_flash_layout`, lets `change` alter the result, and boots it.
fn boot(
    mut table: PartitionTable,
    images: &[Partition],
    change: impl FnOnce(&mut FlashDevices),
) -> Report {
    let boot = BootFiles::from_env();
    let image = boot_flash_image(&boot.caliptra_fw, &boot.soc_manifest, &boot.mcu_fw).unwrap();
    let images: Vec<(Partition, &[u8])> = images.iter().map(|p| (*p, &image[..])).collect();
    let mut flash = flash_devices(&mut table, &images).unwrap();
    change(&mut flash);

    FlashBoot {
        emulator: &runfile("MCU_EMULATOR"),
        rom: &runfile("MCU_FLASH_BOOT_ROM"),
        boot: &boot,
        primary_flash: &flash.primary,
        secondary_flash: &flash.secondary,
        time_limit: Duration::from_secs(120),
    }
    .run()
    .unwrap()
}

fn printed(report: &Report, text: &str) -> bool {
    report.log.iter().any(|line| line.contains(text))
}

#[test]
fn the_rom_boots_partition_a() {
    let report = boot(
        table(
            PartitionId::A,
            PartitionStatus::Valid,
            PartitionStatus::Invalid,
            RollbackEnable::Disabled,
        ),
        &[Partition::ImageA],
        |_| {},
    );
    assert_eq!(report.outcome, Outcome::Passed);
    assert_eq!(report.booted_from.first(), Some(&'A'));
}

#[test]
fn the_rom_boots_partition_b_from_the_secondary_flash() {
    let report = boot(
        table(
            PartitionId::B,
            PartitionStatus::Invalid,
            PartitionStatus::Valid,
            RollbackEnable::Disabled,
        ),
        &[Partition::ImageB],
        |_| {},
    );
    assert_eq!(report.outcome, Outcome::Passed);
    assert_eq!(report.booted_from.first(), Some(&'B'));
}

#[test]
fn the_rom_rolls_back_from_a_broken_partition_a_to_b() {
    let report = boot(
        table(
            PartitionId::A,
            PartitionStatus::Valid,
            PartitionStatus::Valid,
            RollbackEnable::Enabled,
        ),
        &[Partition::ImageA, Partition::ImageB],
        |flash| break_image(flash, Partition::ImageA),
    );
    assert_eq!(report.outcome, Outcome::Passed);
    assert_eq!(report.booted_from.first(), Some(&'A'));
    assert!(printed(&report, "Partition B available for rollback"));
}

#[test]
fn the_rom_rolls_back_from_a_broken_partition_b_to_a() {
    let report = boot(
        table(
            PartitionId::B,
            PartitionStatus::Valid,
            PartitionStatus::Valid,
            RollbackEnable::Enabled,
        ),
        &[Partition::ImageA, Partition::ImageB],
        |flash| break_image(flash, Partition::ImageB),
    );
    assert_eq!(report.outcome, Outcome::Passed);
    assert_eq!(report.booted_from.first(), Some(&'B'));
    assert!(printed(&report, "Partition A available for rollback"));
}

#[test]
fn the_rom_does_not_roll_back_to_an_invalid_partition() {
    let report = boot(
        table(
            PartitionId::A,
            PartitionStatus::Valid,
            PartitionStatus::Invalid,
            RollbackEnable::Enabled,
        ),
        &[Partition::ImageA, Partition::ImageB],
        |flash| break_image(flash, Partition::ImageA),
    );
    assert!(
        matches!(report.outcome, Outcome::Fatal(_)),
        "{:?}",
        report.outcome
    );
    assert_eq!(report.booted_from.first(), Some(&'A'));
    assert!(!printed(&report, "available for rollback"));
}

#[test]
fn the_rom_rejects_a_table_with_a_bad_checksum() {
    let report = boot(
        table(
            PartitionId::B,
            PartitionStatus::Invalid,
            PartitionStatus::Valid,
            RollbackEnable::Disabled,
        ),
        &[Partition::ImageB],
        // Zero the checksum, as caliptra-mcu-sw's test leaves it unfilled.
        |flash| {
            let offset =
                Partition::PartitionTable.region().offset + offset_of!(PartitionTable, checksum);
            patch(&mut flash.primary, offset, &[0; 4]);
        },
    );
    assert!(
        matches!(report.outcome, Outcome::Fatal(_)),
        "{:?}",
        report.outcome
    );
    // The ROM stops before it picks a partition.
    assert!(report.booted_from.is_empty());
}

#[test]
fn a_boot_from_the_flash_a_boot_left_behind_boots_again() {
    let first = boot(
        table(
            PartitionId::A,
            PartitionStatus::Valid,
            PartitionStatus::Invalid,
            RollbackEnable::Disabled,
        ),
        &[Partition::ImageA],
        |_| {},
    );
    assert_eq!(first.outcome, Outcome::Passed);
    assert!(!first.primary_flash.is_empty());

    let boot_files = BootFiles::from_env();
    let second = FlashBoot {
        emulator: &runfile("MCU_EMULATOR"),
        rom: &runfile("MCU_FLASH_BOOT_ROM"),
        boot: &boot_files,
        primary_flash: &first.primary_flash,
        secondary_flash: &first.secondary_flash,
        time_limit: Duration::from_secs(120),
    }
    .run()
    .unwrap();
    assert_eq!(second.outcome, Outcome::Passed, "{:?}", second.log.last());
    assert_eq!(second.booted_from.first(), Some(&'A'));
}
