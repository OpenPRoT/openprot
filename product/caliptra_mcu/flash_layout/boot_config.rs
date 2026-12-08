// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The boot configuration operations on the A/B partition table. See
//! [`BootConfig`].

use caliptra_mcu_config::boot::{BootConfigError, PartitionId, PartitionStatus, RollbackEnable};
use caliptra_mcu_config_emulator::flash::PartitionTable;
use hal_flash::Flash;

use crate::partition::PartitionFlash;

/// The boot configuration operations on the A/B partition table.
///
/// The operations, results and errors follow caliptra-mcu-sw's `BootConfig`
/// trait (ROM) and `BootConfigAsync` trait (runtime). The methods take
/// `&mut self`, because reading flash through [`Flash`] needs exclusive access.
/// [`PartitionFlash`] implements the trait on the partition table of the
/// primary device.
///
/// Each operation reads the whole table and verifies its checksum. An operation
/// that changes a field writes the whole table back. See
/// [`PartitionFlash::write_partition_table`] for how, and for what a failure
/// leaves behind. A change is not atomic, and updates must not overlap. Each
/// operation blocks until its [`Flash`] calls return and adds no other wait.
///
/// If the new value equals the stored one, nothing is written and the result
/// is `Ok`, even if the flash cannot be written. caliptra-mcu-sw writes the
/// table in that case.
///
/// # Errors
///
/// - [`BootConfigError::ReadFailed`] means the flash read failed, or the
///   checksum of the table did not match. The two cannot be told apart.
/// - [`BootConfigError::WriteFailed`] means querying the erase size, the
///   erase, or the program failed. If the query failed, the flash was not
///   changed. Otherwise the old table may be gone.
/// - [`BootConfigError::InvalidPartition`] means the operation takes partition
///   A or B and got another [`PartitionId`]. A failed read takes precedence.
///   The flash is not written.
/// - [`BootConfigError::InvalidStatus`] means the inactive partition's status
///   is not `Valid`. Only [`BootConfig::get_pending_partition`] returns it.
///
/// # Creating and recovering the table
///
/// Every operation reads the table first. On a table that is blank, corrupt or
/// lost to a torn write, every operation returns `ReadFailed`, including the
/// ones that change the table. This trait cannot create a table. A caller
/// writes the first table, and rebuilds a lost one, with
/// [`PartitionFlash::write_partition_table`].
///
/// # Retrying
///
/// Reading is safe to repeat. A change that returns `WriteFailed` may have
/// erased the table before the program failed, and repeating the same call
/// then returns `ReadFailed`. To recover, the caller writes the whole intended
/// table with [`PartitionFlash::write_partition_table`].
pub trait BootConfig {
    /// Returns the stored active partition. It does not check the partition's
    /// status. A stored value that is not A, B or `None`, including
    /// [`PartitionId::Staging`], reads as `None`.
    fn get_active_partition(&mut self) -> Result<PartitionId, BootConfigError>;

    /// Returns the other of A and B, or A if the active partition is neither.
    fn get_inactive_partition(&mut self) -> Result<PartitionId, BootConfigError>;

    /// Returns the inactive partition if its status is `Valid`. Otherwise the
    /// result is [`BootConfigError::InvalidStatus`]. The status of the active
    /// partition is not checked.
    ///
    /// `InvalidStatus` means no update is pending, and a failed read is
    /// `ReadFailed`. A caller must not treat `ReadFailed` as no update pending.
    fn get_pending_partition(&mut self) -> Result<PartitionId, BootConfigError>;

    /// Stores `partition` as the active partition. Any [`PartitionId`] is
    /// stored, including `None` and `Staging`, and the partition's status is
    /// not checked.
    fn set_active_partition(&mut self, partition: PartitionId) -> Result<(), BootConfigError>;

    /// Stores the status of partition A or B. Another partition gives
    /// [`BootConfigError::InvalidPartition`].
    fn set_partition_status(
        &mut self,
        partition: PartitionId,
        status: PartitionStatus,
    ) -> Result<(), BootConfigError>;

    /// Returns the status of partition A or B. Another partition gives
    /// [`BootConfigError::InvalidPartition`]. A stored value that is not a
    /// [`PartitionStatus`] reads as `Invalid`.
    fn get_partition_status(
        &mut self,
        partition: PartitionId,
    ) -> Result<PartitionStatus, BootConfigError>;

    /// Adds one to the boot count of partition A or B and returns the new
    /// count. The count wraps from 65535 to 0. Another partition gives
    /// [`BootConfigError::InvalidPartition`].
    fn increment_boot_count(&mut self, partition: PartitionId) -> Result<u16, BootConfigError>;

    /// Returns the boot count of partition A or B. Another partition gives
    /// [`BootConfigError::InvalidPartition`].
    fn get_boot_count(&mut self, partition: PartitionId) -> Result<u16, BootConfigError>;

    /// Returns whether rollback is enabled. A stored value other than
    /// [`RollbackEnable::Enabled`] reads as disabled.
    fn is_rollback_enabled(&mut self) -> Result<bool, BootConfigError>;

    /// Enables or disables rollback.
    fn set_rollback_enable(&mut self, enable: bool) -> Result<(), BootConfigError>;
}

/// The other partition of the A/B pair. Neither A nor B gives A.
fn other(active: PartitionId) -> PartitionId {
    match active {
        PartitionId::A => PartitionId::B,
        PartitionId::B => PartitionId::A,
        _ => PartitionId::A,
    }
}

fn status_of(
    table: &PartitionTable,
    partition: PartitionId,
) -> Result<PartitionStatus, BootConfigError> {
    let raw = match partition {
        PartitionId::A => table.partition_a_status,
        PartitionId::B => table.partition_b_status,
        _ => return Err(BootConfigError::InvalidPartition),
    };
    Ok(PartitionStatus::try_from(raw).unwrap_or(PartitionStatus::Invalid))
}

impl<F: Flash> PartitionFlash<F> {
    fn load_table(&mut self) -> Result<PartitionTable, BootConfigError> {
        self.read_partition_table()
            .map_err(|_| BootConfigError::ReadFailed)
    }

    /// Reads the table, applies `change`, and writes the table back if a field
    /// changed.
    fn update_table<R>(
        &mut self,
        change: impl FnOnce(&mut PartitionTable) -> Result<R, BootConfigError>,
    ) -> Result<R, BootConfigError> {
        let mut table = self.load_table()?;
        let stored = table.clone();
        let result = change(&mut table)?;
        if table != stored {
            self.write_partition_table(&mut table)
                .map_err(|_| BootConfigError::WriteFailed)?;
        }
        Ok(result)
    }
}

impl<F: Flash> BootConfig for PartitionFlash<F> {
    fn get_active_partition(&mut self) -> Result<PartitionId, BootConfigError> {
        let table = self.load_table()?;
        Ok(table.get_active_partition().0)
    }

    fn get_inactive_partition(&mut self) -> Result<PartitionId, BootConfigError> {
        let table = self.load_table()?;
        Ok(other(table.get_active_partition().0))
    }

    fn get_pending_partition(&mut self) -> Result<PartitionId, BootConfigError> {
        let table = self.load_table()?;
        let pending = other(table.get_active_partition().0);
        if status_of(&table, pending)? == PartitionStatus::Valid {
            Ok(pending)
        } else {
            Err(BootConfigError::InvalidStatus)
        }
    }

    fn set_active_partition(&mut self, partition: PartitionId) -> Result<(), BootConfigError> {
        self.update_table(|table| {
            table.set_active_partition(partition);
            Ok(())
        })
    }

    fn set_partition_status(
        &mut self,
        partition: PartitionId,
        status: PartitionStatus,
    ) -> Result<(), BootConfigError> {
        self.update_table(|table| {
            match partition {
                PartitionId::A => table.partition_a_status = status as u16,
                PartitionId::B => table.partition_b_status = status as u16,
                _ => return Err(BootConfigError::InvalidPartition),
            }
            Ok(())
        })
    }

    fn get_partition_status(
        &mut self,
        partition: PartitionId,
    ) -> Result<PartitionStatus, BootConfigError> {
        let table = self.load_table()?;
        status_of(&table, partition)
    }

    fn increment_boot_count(&mut self, partition: PartitionId) -> Result<u16, BootConfigError> {
        self.update_table(|table| match partition {
            PartitionId::A => {
                let count = table.partition_a_boot_count.wrapping_add(1);
                table.partition_a_boot_count = count;
                Ok(count)
            }
            PartitionId::B => {
                let count = table.partition_b_boot_count.wrapping_add(1);
                table.partition_b_boot_count = count;
                Ok(count)
            }
            _ => Err(BootConfigError::InvalidPartition),
        })
    }

    fn get_boot_count(&mut self, partition: PartitionId) -> Result<u16, BootConfigError> {
        let table = self.load_table()?;
        match partition {
            PartitionId::A => Ok(table.partition_a_boot_count),
            PartitionId::B => Ok(table.partition_b_boot_count),
            _ => Err(BootConfigError::InvalidPartition),
        }
    }

    fn is_rollback_enabled(&mut self) -> Result<bool, BootConfigError> {
        let table = self.load_table()?;
        Ok(table.is_rollback_enabled())
    }

    fn set_rollback_enable(&mut self, enable: bool) -> Result<(), BootConfigError> {
        self.update_table(|table| {
            table.set_rollback_enable(if enable {
                RollbackEnable::Enabled
            } else {
                RollbackEnable::Disabled
            });
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_flash::FakeFlash;
    use crate::partition::Partition;

    fn flash_with(mut table: PartitionTable) -> PartitionFlash<FakeFlash> {
        let mut flash = PartitionFlash::new(FakeFlash::new(), FakeFlash::new());
        flash.write_partition_table(&mut table).unwrap();
        flash
    }

    /// Partition A is running and partition B is empty.
    fn running_a() -> PartitionFlash<FakeFlash> {
        flash_with(PartitionTable::new(
            PartitionId::A,
            0,
            PartitionStatus::BootSuccessful,
            0,
            PartitionStatus::Invalid,
            RollbackEnable::Disabled,
        ))
    }

    fn table_bytes(flash: &PartitionFlash<FakeFlash>) -> Vec<u8> {
        let start = Partition::PartitionTable.region().offset;
        flash.primary.data[start..start + size_of::<PartitionTable>()].to_vec()
    }

    fn zeroed() -> PartitionFlash<FakeFlash> {
        let mut flash = PartitionFlash::new(FakeFlash::new(), FakeFlash::new());
        let start = Partition::PartitionTable.region().offset;
        flash.primary.data[start..start + size_of::<PartitionTable>()].fill(0);
        flash
    }

    #[test]
    fn an_update_marks_the_inactive_partition_valid_and_leaves_the_active_one() {
        // The sequence of the runtime's firmware update.
        let mut flash = running_a();
        let inactive = flash.get_inactive_partition().unwrap();
        assert_eq!(inactive, PartitionId::B);
        flash
            .set_partition_status(inactive, PartitionStatus::Invalid)
            .unwrap();
        flash
            .set_partition_status(inactive, PartitionStatus::Valid)
            .unwrap();

        assert_eq!(flash.get_pending_partition(), Ok(PartitionId::B));
        assert_eq!(flash.get_active_partition(), Ok(PartitionId::A));
        assert_eq!(
            flash.get_partition_status(PartitionId::A),
            Ok(PartitionStatus::BootSuccessful)
        );
    }

    #[test]
    fn a_normal_boot_does_not_write_the_table() {
        // The calls of the runtime's image loader when no update is pending.
        // The values are already stored, so nothing is written, and a flash
        // that cannot be written still succeeds.
        let mut flash = running_a();
        let before = table_bytes(&flash);
        flash.primary.fail_writes = true;

        assert_eq!(
            flash.get_pending_partition(),
            Err(BootConfigError::InvalidStatus)
        );
        let active = flash.get_active_partition().unwrap();
        assert_eq!(
            flash.set_partition_status(active, PartitionStatus::BootSuccessful),
            Ok(())
        );
        assert_eq!(flash.set_active_partition(active), Ok(()));
        assert_eq!(flash.set_rollback_enable(false), Ok(()));
        assert_eq!(table_bytes(&flash), before);
    }

    #[test]
    fn activating_the_loaded_partition_swaps_the_roles() {
        // The sequence of the runtime's image loader after the update reset.
        let mut flash = running_a();
        flash
            .set_partition_status(PartitionId::B, PartitionStatus::Valid)
            .unwrap();
        let pending = flash.get_pending_partition().unwrap();
        flash
            .set_partition_status(pending, PartitionStatus::BootSuccessful)
            .unwrap();
        flash.set_active_partition(pending).unwrap();

        assert_eq!(flash.get_active_partition(), Ok(PartitionId::B));
        assert_eq!(flash.get_inactive_partition(), Ok(PartitionId::A));
        // A is BootSuccessful, not Valid, so nothing is pending.
        assert_eq!(
            flash.get_pending_partition(),
            Err(BootConfigError::InvalidStatus)
        );
    }

    #[test]
    fn only_a_valid_inactive_partition_is_pending() {
        for status in [
            PartitionStatus::Invalid,
            PartitionStatus::BootFailed,
            PartitionStatus::BootSuccessful,
        ] {
            let mut flash = running_a();
            flash.set_partition_status(PartitionId::B, status).unwrap();
            assert_eq!(
                flash.get_pending_partition(),
                Err(BootConfigError::InvalidStatus)
            );
        }
    }

    #[test]
    fn the_active_partition_is_returned_whatever_its_status() {
        let mut flash = running_a();
        flash
            .set_partition_status(PartitionId::A, PartitionStatus::Invalid)
            .unwrap();
        assert_eq!(flash.get_active_partition(), Ok(PartitionId::A));
    }

    #[test]
    fn with_no_active_partition_the_inactive_one_is_a() {
        let mut flash = zeroed();
        assert_eq!(flash.get_active_partition(), Ok(PartitionId::None));
        assert_eq!(flash.get_inactive_partition(), Ok(PartitionId::A));
        // A has status Invalid, so it is not pending.
        assert_eq!(
            flash.get_pending_partition(),
            Err(BootConfigError::InvalidStatus)
        );
    }

    #[test]
    fn staging_can_be_stored_as_active_and_reads_back_as_none() {
        let mut flash = running_a();
        flash.set_active_partition(PartitionId::Staging).unwrap();
        assert_eq!(flash.get_active_partition(), Ok(PartitionId::None));
        assert_eq!(flash.get_inactive_partition(), Ok(PartitionId::A));
    }

    #[test]
    fn operations_on_a_partition_that_is_not_a_or_b_are_rejected_without_a_write() {
        let mut flash = running_a();
        let before = table_bytes(&flash);
        for id in [PartitionId::None, PartitionId::Staging] {
            let invalid = BootConfigError::InvalidPartition;
            assert_eq!(
                flash.set_partition_status(id, PartitionStatus::Valid),
                Err(invalid)
            );
            assert_eq!(flash.get_partition_status(id), Err(invalid));
            assert_eq!(flash.increment_boot_count(id), Err(invalid));
            assert_eq!(flash.get_boot_count(id), Err(invalid));
        }
        assert_eq!(table_bytes(&flash), before);
    }

    #[test]
    fn an_unknown_status_value_reads_as_invalid() {
        let mut table = PartitionTable::new(
            PartitionId::A,
            0,
            PartitionStatus::Valid,
            0,
            PartitionStatus::Valid,
            RollbackEnable::Disabled,
        );
        table.partition_b_status = 7;
        let mut flash = flash_with(table);
        assert_eq!(
            flash.get_partition_status(PartitionId::B),
            Ok(PartitionStatus::Invalid)
        );
        assert_eq!(
            flash.get_partition_status(PartitionId::A),
            Ok(PartitionStatus::Valid)
        );
    }

    #[test]
    fn boot_counts_are_per_partition_and_wrap_without_a_panic() {
        let mut flash = running_a();
        assert_eq!(flash.increment_boot_count(PartitionId::A), Ok(1));
        assert_eq!(flash.increment_boot_count(PartitionId::A), Ok(2));
        assert_eq!(flash.increment_boot_count(PartitionId::B), Ok(1));
        assert_eq!(flash.get_boot_count(PartitionId::A), Ok(2));
        assert_eq!(flash.get_boot_count(PartitionId::B), Ok(1));

        let mut flash = flash_with(PartitionTable::new(
            PartitionId::A,
            u16::MAX,
            PartitionStatus::Valid,
            0,
            PartitionStatus::Valid,
            RollbackEnable::Disabled,
        ));
        assert_eq!(flash.increment_boot_count(PartitionId::A), Ok(0));
        assert_eq!(flash.get_boot_count(PartitionId::A), Ok(0));
    }

    #[test]
    fn rollback_can_be_enabled_and_disabled() {
        let mut flash = running_a();
        assert_eq!(flash.is_rollback_enabled(), Ok(false));
        flash.set_rollback_enable(true).unwrap();
        assert_eq!(flash.is_rollback_enabled(), Ok(true));
        flash.set_rollback_enable(false).unwrap();
        assert_eq!(flash.is_rollback_enabled(), Ok(false));
    }

    #[test]
    fn an_unknown_rollback_value_reads_as_disabled() {
        let mut table = PartitionTable::new(
            PartitionId::A,
            0,
            PartitionStatus::Valid,
            0,
            PartitionStatus::Invalid,
            RollbackEnable::Disabled,
        );
        table.rollback_enable = 1;
        let mut flash = flash_with(table);
        assert_eq!(flash.is_rollback_enabled(), Ok(false));
    }

    #[test]
    fn a_change_leaves_the_other_fields_alone() {
        let mut flash = flash_with(PartitionTable::new(
            PartitionId::B,
            5,
            PartitionStatus::BootFailed,
            9,
            PartitionStatus::Valid,
            RollbackEnable::Enabled,
        ));
        flash
            .set_partition_status(PartitionId::A, PartitionStatus::Invalid)
            .unwrap();

        assert_eq!(flash.get_active_partition(), Ok(PartitionId::B));
        assert_eq!(flash.get_boot_count(PartitionId::A), Ok(5));
        assert_eq!(flash.get_boot_count(PartitionId::B), Ok(9));
        assert_eq!(
            flash.get_partition_status(PartitionId::B),
            Ok(PartitionStatus::Valid)
        );
        assert_eq!(flash.is_rollback_enabled(), Ok(true));
    }

    #[test]
    fn blank_or_corrupt_flash_fails_every_operation_with_read_failed() {
        let mut blank = PartitionFlash::new(FakeFlash::new(), FakeFlash::new());
        let mut corrupt = running_a();
        let start = Partition::PartitionTable.region().offset;
        corrupt.primary.data[start] ^= 1;

        for flash in [&mut blank, &mut corrupt] {
            let failed = BootConfigError::ReadFailed;
            assert_eq!(flash.get_active_partition(), Err(failed));
            assert_eq!(flash.get_inactive_partition(), Err(failed));
            assert_eq!(flash.get_pending_partition(), Err(failed));
            assert_eq!(flash.set_active_partition(PartitionId::A), Err(failed));
            assert_eq!(
                flash.set_partition_status(PartitionId::A, PartitionStatus::Valid),
                Err(failed)
            );
            assert_eq!(flash.get_partition_status(PartitionId::A), Err(failed));
            assert_eq!(flash.increment_boot_count(PartitionId::A), Err(failed));
            assert_eq!(flash.get_boot_count(PartitionId::A), Err(failed));
            assert_eq!(flash.is_rollback_enabled(), Err(failed));
            assert_eq!(flash.set_rollback_enable(true), Err(failed));
        }
    }

    #[test]
    fn a_failed_read_is_reported_before_an_invalid_partition() {
        let mut flash = PartitionFlash::new(FakeFlash::new(), FakeFlash::new());
        assert_eq!(
            flash.get_boot_count(PartitionId::None),
            Err(BootConfigError::ReadFailed)
        );
    }

    #[test]
    fn a_failed_erase_is_write_failed_and_leaves_the_table_unchanged() {
        let mut flash = running_a();
        let before = table_bytes(&flash);
        flash.primary.fail_writes = true;

        let failed = BootConfigError::WriteFailed;
        assert_eq!(flash.set_active_partition(PartitionId::B), Err(failed));
        assert_eq!(
            flash.set_partition_status(PartitionId::B, PartitionStatus::Valid),
            Err(failed)
        );
        assert_eq!(flash.increment_boot_count(PartitionId::A), Err(failed));
        assert_eq!(flash.set_rollback_enable(true), Err(failed));

        // The erase failed first, so nothing was written.
        assert_eq!(table_bytes(&flash), before);
        assert_eq!(flash.get_active_partition(), Ok(PartitionId::A));
    }

    #[test]
    fn every_operation_fails_on_a_blank_table_and_a_written_table_fixes_it() {
        let mut flash = PartitionFlash::new(FakeFlash::new(), FakeFlash::new());
        // The trait cannot create a table.
        assert_eq!(
            flash.set_active_partition(PartitionId::A),
            Err(BootConfigError::ReadFailed)
        );

        let mut table = PartitionTable::new(
            PartitionId::A,
            0,
            PartitionStatus::BootSuccessful,
            0,
            PartitionStatus::Invalid,
            RollbackEnable::Disabled,
        );
        flash.write_partition_table(&mut table).unwrap();
        assert_eq!(flash.get_active_partition(), Ok(PartitionId::A));
    }

    #[test]
    fn repeating_a_change_after_a_failed_program_reads_a_blank_table() {
        let mut flash = running_a();
        flash.primary.fail_program = true;
        assert_eq!(
            flash.set_partition_status(PartitionId::B, PartitionStatus::Valid),
            Err(BootConfigError::WriteFailed)
        );

        // The erase went through, so the old table is gone.
        flash.primary.fail_program = false;
        assert_eq!(
            flash.set_partition_status(PartitionId::B, PartitionStatus::Valid),
            Err(BootConfigError::ReadFailed)
        );
    }
}
