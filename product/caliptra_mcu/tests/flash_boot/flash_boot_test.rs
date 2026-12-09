// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Boots the `flash_boot` image from flash with the caliptra-mcu-sw flash-boot
//! MCU ROM, from a partition table and flash images written by OpenPRoT's
//! `veer_flash_layout`. The image reports `PASS` and never writes the flash.

use std::path::PathBuf;
use std::time::Duration;

use flash_boot_images::{boot_flash_image, flash_devices};
use flash_boot_runner::{FlashBoot, Outcome};
use runfiles::{rlocation, Runfiles};
use test_boot_files::BootFiles;
use veer_flash_layout::{Partition, PartitionId, PartitionStatus, PartitionTable, RollbackEnable};

/// The runfile named by the environment variable `var`.
fn runfile(var: &str) -> PathBuf {
    let runfiles = Runfiles::create().expect("runfiles");
    let path = std::env::var(var).unwrap_or_else(|_| panic!("{var} is not set"));
    rlocation!(runfiles, &path).unwrap_or_else(|| panic!("{path} is not a runfile"))
}

#[test]
fn the_rom_boots_partition_a_from_a_table_written_by_openprot() {
    let boot = BootFiles::from_env();
    let image = boot_flash_image(&boot.caliptra_fw, &boot.soc_manifest, &boot.mcu_fw).unwrap();
    let mut table = PartitionTable::new(
        PartitionId::A,
        0,
        PartitionStatus::Valid,
        0,
        PartitionStatus::Invalid,
        RollbackEnable::Disabled,
    );
    let flash = flash_devices(&mut table, &[(Partition::ImageA, &image)]).unwrap();

    let report = FlashBoot {
        emulator: &runfile("MCU_EMULATOR"),
        rom: &runfile("MCU_FLASH_BOOT_ROM"),
        boot: &boot,
        primary_flash: &flash.primary,
        secondary_flash: &flash.secondary,
        time_limit: Duration::from_secs(120),
    }
    .run()
    .unwrap();

    assert_eq!(report.outcome, Outcome::Passed);
    assert_eq!(report.booted_from.first(), Some(&'A'));
}
