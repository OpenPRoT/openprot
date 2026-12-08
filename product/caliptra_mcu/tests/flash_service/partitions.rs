// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Runs the partition layer and the boot configuration of `veer_flash_layout`
//! on the emulator's flash, through the flash service.

use hal_flash::Flash;
use veer_flash_layout::{
    BootConfig, BootConfigError, Partition, PartitionFlash, PartitionId, PartitionStatus,
    PartitionTable, RollbackEnable, TableError,
};

type Result = core::result::Result<(), &'static str>;

/// The partitions that [`run`] writes data to, one on each device, and the
/// seed of the data's [`pattern`](super::pattern).
pub const ROUTED: [(Partition, u8); 2] = [(Partition::ImageA, 0x3c), (Partition::Staging, 0xc3)];

/// Number of bytes [`run`] writes at the start of each partition in [`ROUTED`].
pub const ROUTED_LEN: usize = 16;

fn table(
    active: PartitionId,
    a: PartitionStatus,
    b: PartitionStatus,
    rollback: RollbackEnable,
) -> PartitionTable {
    PartitionTable::new(active, 0, a, 0, b, rollback)
}

fn write_and_read_back<F: Flash>(
    flash: &mut PartitionFlash<F>,
    table: &mut PartitionTable,
) -> Result {
    flash
        .write_partition_table(table)
        .map_err(|_| "table write failed")?;
    let read = flash
        .read_partition_table()
        .map_err(|_| "table read failed")?;
    if read != *table {
        return Err("read back the wrong table");
    }
    Ok(())
}

/// Writes data at the start of each partition in [`ROUTED`], writes the
/// partition table three times and reads each back, checks that an erased and
/// a corrupt table fail, and runs the table changes of caliptra-mcu-sw's
/// firmware update and image loader.
pub fn run<F: Flash>(mut primary: F, secondary: F) -> Result {
    let (_, block, _) = primary.geometry().map_err(|_| "geometry failed")?;
    let mut flash = PartitionFlash::new(primary, secondary);

    // The caller checks that the data is on the partition's device, at the
    // partition's offset.
    for (partition, seed) in ROUTED {
        flash
            .erase(partition, 0, block)
            .map_err(|_| "partition erase failed")?;
        let mut data = [0; ROUTED_LEN];
        for (i, byte) in data.iter_mut().enumerate() {
            *byte = super::pattern(seed)(i);
        }
        flash
            .program(partition, 0, &data)
            .map_err(|_| "partition program failed")?;
    }
    let staging_size = Partition::Staging.region().size;
    if flash
        .read(Partition::Staging, staging_size, &mut [0; 1])
        .is_ok()
    {
        return Err("read past the end of a partition succeeded");
    }

    // The VeeR flash driver ANDs programmed bytes into the stored ones, as NOR
    // flash does, so the second table reads back only if the write erased the
    // first.
    let mut first = table(
        PartitionId::A,
        PartitionStatus::BootSuccessful,
        PartitionStatus::Invalid,
        RollbackEnable::Disabled,
    );
    let mut second = table(
        PartitionId::B,
        PartitionStatus::BootFailed,
        PartitionStatus::Valid,
        RollbackEnable::Enabled,
    );
    write_and_read_back(&mut flash, &mut first)?;
    write_and_read_back(&mut flash, &mut second)?;
    write_and_read_back(&mut flash, &mut first)?;

    // Erased flash reads as 0xFF, which fails the checksum. Every boot
    // configuration operation then fails, including one that changes the table.
    flash
        .erase(Partition::PartitionTable, 0, block)
        .map_err(|_| "table erase failed")?;
    if !matches!(flash.read_partition_table(), Err(TableError::Checksum)) {
        return Err("an erased table passed the checksum");
    }
    if flash.get_active_partition() != Err(BootConfigError::ReadFailed)
        || flash.set_active_partition(PartitionId::A) != Err(BootConfigError::ReadFailed)
    {
        return Err("an operation on an erased table did not fail");
    }
    // The failed change wrote nothing: the table's bytes are still erased.
    let mut stored = [0; core::mem::size_of::<PartitionTable>()];
    flash
        .read(Partition::PartitionTable, 0, &mut stored)
        .map_err(|_| "table read failed")?;
    if stored.iter().any(|&byte| byte != 0xff) {
        return Err("a failed change wrote the table");
    }

    // Zeros programmed over the active partition field without an erase clear
    // its bits, which breaks the checksum.
    write_and_read_back(&mut flash, &mut first)?;
    flash
        .program(Partition::PartitionTable, 0, &[0; 4])
        .map_err(|_| "table program failed")?;
    if !matches!(flash.read_partition_table(), Err(TableError::Checksum)) {
        return Err("a corrupt table passed the checksum");
    }
    write_and_read_back(&mut flash, &mut first)?;

    // caliptra-mcu-sw's firmware update marks the inactive partition `Invalid`,
    // copies the image into it, and marks it `Valid`. This test copies no
    // image.
    let inactive = flash
        .get_inactive_partition()
        .map_err(|_| "get inactive failed")?;
    if inactive != PartitionId::B {
        return Err("wrong inactive partition");
    }
    flash
        .set_partition_status(inactive, PartitionStatus::Invalid)
        .map_err(|_| "set Invalid failed")?;
    flash
        .set_partition_status(inactive, PartitionStatus::Valid)
        .map_err(|_| "set Valid failed")?;
    if flash.get_active_partition() != Ok(PartitionId::A) {
        return Err("the update changed the active partition");
    }

    // After the reset, caliptra-mcu-sw's image loader loads the images from the
    // pending partition, marks it `BootSuccessful` and makes it the active one.
    // This test loads no images.
    let pending = flash
        .get_pending_partition()
        .map_err(|_| "no pending partition")?;
    if pending != PartitionId::B {
        return Err("wrong pending partition");
    }
    flash
        .set_partition_status(pending, PartitionStatus::BootSuccessful)
        .map_err(|_| "set BootSuccessful failed")?;
    flash
        .set_active_partition(pending)
        .map_err(|_| "set active failed")?;
    if flash.get_active_partition() != Ok(PartitionId::B)
        || flash.get_inactive_partition() != Ok(PartitionId::A)
        || flash.get_pending_partition() != Err(BootConfigError::InvalidStatus)
    {
        return Err("wrong partitions after the activation");
    }

    if flash.increment_boot_count(PartitionId::B) != Ok(1)
        || flash.get_boot_count(PartitionId::B) != Ok(1)
    {
        return Err("wrong boot count");
    }

    flash
        .set_rollback_enable(true)
        .map_err(|_| "set rollback failed")?;
    if flash.is_rollback_enabled() != Ok(true) {
        return Err("rollback not enabled");
    }
    Ok(())
}
