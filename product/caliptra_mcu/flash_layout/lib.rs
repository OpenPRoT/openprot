// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0
#![cfg_attr(not(test), no_std)]

//! Flash layout of the veer products: the caliptra-mcu-sw flash partition,
//! partition table and image types, access to partitions through the flash
//! service, the partition table in flash, and the boot configuration
//! operations on it.

pub use caliptra_mcu_config::boot::{
    BootConfigError, PartitionId, PartitionStatus, RollbackEnable,
};
pub use caliptra_mcu_config::flash::FlashPartition;
// The partition table has the same format on every product: its type is
// caliptra-mcu-sw's, the type that the emulator's ROM reads.
pub use caliptra_mcu_config_emulator::flash::{
    ChecksumCalculator, PartitionTable, StandAloneChecksumCalculator,
};
pub use caliptra_mcu_flash_image::{FlashHeaderV3, ImageHeaderV3};
pub use caliptra_mcu_product::{IMAGE_A_PARTITION, IMAGE_B_PARTITION, STAGING_PARTITION};

mod boot_config;
#[cfg(test)]
mod fake_flash;
mod partition;
mod table;
pub use boot_config::BootConfig;
pub use partition::{Device, Error, Partition, PartitionFlash};
pub use table::TableError;
