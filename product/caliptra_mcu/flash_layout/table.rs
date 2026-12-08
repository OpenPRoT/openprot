// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Reading and writing the A/B partition table in flash.
//!
//! The table is the packed [`PartitionTable`] at the start of
//! [`Partition::PartitionTable`], on the primary device. It ends with a
//! checksum over the preceding bytes. The contract is in the documentation of
//! [`PartitionFlash::read_partition_table`] and
//! [`PartitionFlash::write_partition_table`], because this module is private.

use caliptra_mcu_config_emulator::flash::{PartitionTable, StandAloneChecksumCalculator};
use hal_flash::Flash;
use zerocopy::IntoBytes;

use crate::partition::{Device, Error, Partition, PartitionFlash};

/// The error of reading or writing the partition table.
#[derive(Debug, PartialEq, Eq)]
pub enum TableError<E> {
    /// The flash access failed. See [`Error`] for what that says about retries
    /// and about the state of the flash.
    Access(Error<E>),
    /// The table was read, and its checksum does not match its contents. The
    /// table is not returned, since its fields cannot be trusted.
    ///
    /// Erased flash (all bytes 0xFF), a torn write and corruption all look like
    /// this, and the caller cannot tell them apart. A repeated read is safe. If
    /// the mismatch came from a failed read it can succeed. If the same
    /// mismatch comes back, the stored content is bad and retrying does not
    /// help. The caller then provisions a new table or recovers by its own
    /// policy.
    ///
    /// Zeroed flash does not give this error. See
    /// [`PartitionFlash::read_partition_table`].
    Checksum,
}

impl<E> From<Error<E>> for TableError<E> {
    fn from(error: Error<E>) -> Self {
        Self::Access(error)
    }
}

impl<F: Flash> PartitionFlash<F> {
    /// Reads the partition table and verifies its checksum.
    ///
    /// `Ok` means the checksum matched, and nothing more. The checksum is an
    /// unseeded sum, so a block of zero bytes also matches. It reads as a table
    /// whose active partition is [`PartitionId::None`](crate::PartitionId::None)
    /// and whose partitions are both
    /// [`PartitionStatus::Invalid`](crate::PartitionStatus::Invalid). The
    /// fields are not otherwise validated. The accessors of [`PartitionTable`]
    /// turn a value they do not know into `None` or `Invalid`.
    ///
    /// The caller must therefore handle an active partition of `None`, and must
    /// check the status of the partition it is about to boot.
    /// [`PartitionTable::get_active_partition`] returns the partition whatever
    /// its status is, so it does not do that check. Choosing what to boot is
    /// the caller's decision.
    ///
    /// Reading changes nothing in flash, and a repeated call is safe. For when
    /// to repeat it, see [`TableError::Checksum`].
    ///
    /// The call blocks until the [`Flash`] returns. The layer adds no other
    /// wait.
    pub fn read_partition_table(&mut self) -> Result<PartitionTable, TableError<F::Error>> {
        let mut table = PartitionTable::default();
        self.read(Partition::PartitionTable, 0, table.as_mut_bytes())?;
        if !table.verify_checksum(&StandAloneChecksumCalculator) {
            return Err(TableError::Checksum);
        }
        Ok(table)
    }

    /// Computes the checksum of `table`, stores it in `table`, and writes the
    /// table to flash. This is also how a table is first written, and how a
    /// lost table is rebuilt.
    ///
    /// The write erases the first erase block of the partition and programs the
    /// table into it. The flash service requires an erase before a program.
    /// caliptra-mcu-sw writes the table in place with no erase, which its
    /// emulated flash allows, and its builder places only the table in this
    /// partition, so the table bytes are the same. The erase is as wide as the
    /// device's smallest erase size.
    ///
    /// The write is not atomic, and the old table is gone once the erase
    /// starts. If power is lost before the program ends, the next
    /// [`read_partition_table`] returns [`TableError::Checksum`]. The caller
    /// decides how to recover. After an error, the old table may be gone. The
    /// error does not say whether the erase happened, so the caller must not
    /// assume that the old table can still be read. `table` holds the new
    /// checksum even if the call failed.
    ///
    /// `Ok` means the flash accepted the erase and the program. It does not
    /// mean the table was read back. A caller that must know can call
    /// [`read_partition_table`] and compare.
    ///
    /// Changing the table is a read, a change and a write. In caliptra-mcu-sw
    /// the ROM and the runtime both do this. The ROM runs before the runtime,
    /// so their updates do not overlap. The flash service and this method do
    /// not coordinate callers. Two updates that overlap can lose one of the
    /// changes, so a caller that updates the table must be the only one doing
    /// so at that time.
    ///
    /// The table is stored in the byte order of the CPU, as zerocopy lays it
    /// out. The readers of the table, such as the ROM, must share it.
    ///
    /// The call blocks until the [`Flash`] returns. The layer adds no other
    /// wait.
    ///
    /// [`read_partition_table`]: Self::read_partition_table
    pub fn write_partition_table(
        &mut self,
        table: &mut PartitionTable,
    ) -> Result<(), TableError<F::Error>> {
        table.populate_checksum(&StandAloneChecksumCalculator);
        let (_, erase_size, _) = self
            .device(Device::Primary)
            .geometry()
            .map_err(|e| TableError::Access(Error::Flash(e)))?;
        self.erase(Partition::PartitionTable, 0, erase_size)?;
        self.program(Partition::PartitionTable, 0, table.as_bytes())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use caliptra_mcu_config::boot::{PartitionId, PartitionStatus, RollbackEnable};

    use super::*;
    use crate::fake_flash::FakeFlash;

    fn flash() -> PartitionFlash<FakeFlash> {
        PartitionFlash::new(FakeFlash::new(), FakeFlash::new())
    }

    fn table() -> PartitionTable {
        PartitionTable::new(
            PartitionId::B,
            3,
            PartitionStatus::BootFailed,
            1,
            PartitionStatus::Valid,
            RollbackEnable::Enabled,
        )
    }

    #[test]
    fn a_written_table_reads_back() {
        let mut flash = flash();
        flash.write_partition_table(&mut table()).unwrap();

        let read = flash.read_partition_table().unwrap();
        assert_eq!(read.get_active_partition().0, PartitionId::B);
        assert_eq!(
            read.get_partition_status(PartitionId::A),
            PartitionStatus::BootFailed
        );
        assert_eq!(
            read.get_partition_status(PartitionId::B),
            PartitionStatus::Valid
        );
        assert!(read.is_rollback_enabled());
        assert!({ read.partition_a_boot_count } == 3 && { read.partition_b_boot_count } == 1);
    }

    #[test]
    fn the_table_is_on_the_primary_device_only() {
        let mut flash = flash();
        flash.write_partition_table(&mut table()).unwrap();

        let size = size_of::<PartitionTable>();
        let start = Partition::PartitionTable.region().offset;
        assert_ne!(flash.primary.data[start..start + size], vec![0xff; size]);
        assert!(flash.secondary.data.iter().all(|&b| b == 0xff));
    }

    #[test]
    fn blank_flash_is_not_a_table() {
        let mut flash = flash();
        assert_eq!(flash.read_partition_table(), Err(TableError::Checksum));
    }

    #[test]
    fn a_changed_byte_is_detected() {
        let mut flash = flash();
        flash.write_partition_table(&mut table()).unwrap();
        // Flip one bit of the active partition field.
        flash.primary.data[Partition::PartitionTable.region().offset] ^= 0x04;
        assert_eq!(flash.read_partition_table(), Err(TableError::Checksum));
    }

    #[test]
    fn writing_a_table_replaces_the_old_one() {
        let mut flash = flash();
        flash.write_partition_table(&mut table()).unwrap();

        let mut next = table();
        next.set_active_partition(PartitionId::A);
        next.set_partition_status(PartitionId::A, PartitionStatus::BootSuccessful);
        flash.write_partition_table(&mut next).unwrap();

        let read = flash.read_partition_table().unwrap();
        assert_eq!(read.get_active_partition().0, PartitionId::A);
        assert_eq!(
            read.get_partition_status(PartitionId::A),
            PartitionStatus::BootSuccessful
        );
    }

    #[test]
    fn a_write_erases_the_block_around_the_table() {
        let mut flash = flash();
        flash
            .program(Partition::PartitionTable, 100, &[0; 4])
            .unwrap();
        flash.write_partition_table(&mut table()).unwrap();

        let mut buf = [0; 4];
        flash
            .read(Partition::PartitionTable, 100, &mut buf)
            .unwrap();
        assert_eq!(buf, [0xff; 4]);
    }

    #[test]
    fn flash_errors_are_passed_on() {
        let mut flash = flash();
        flash.primary.fail = true;
        assert_eq!(
            flash.read_partition_table(),
            Err(TableError::Access(Error::Flash(())))
        );
        assert_eq!(
            flash.write_partition_table(&mut table()),
            Err(TableError::Access(Error::Flash(())))
        );
    }

    #[test]
    fn zeroed_flash_passes_the_checksum_and_reads_as_no_active_partition() {
        // The contract of `read_partition_table`: the checksum is a sum, so
        // zero bytes match it. Callers must handle `PartitionId::None`.
        let mut flash = flash();
        let start = Partition::PartitionTable.region().offset;
        flash.primary.data[start..start + size_of::<PartitionTable>()].fill(0);

        let read = flash.read_partition_table().unwrap();
        assert_eq!(read.get_active_partition().0, PartitionId::None);
        assert_eq!(
            read.get_partition_status(PartitionId::A),
            PartitionStatus::Invalid
        );
        assert_eq!(
            read.get_partition_status(PartitionId::B),
            PartitionStatus::Invalid
        );
    }

    #[test]
    fn an_active_partition_can_be_invalid() {
        // `get_active_partition` does not look at the status. The caller has to.
        let mut flash = flash();
        let mut bad = PartitionTable::new(
            PartitionId::A,
            0,
            PartitionStatus::Invalid,
            0,
            PartitionStatus::Valid,
            RollbackEnable::Disabled,
        );
        flash.write_partition_table(&mut bad).unwrap();

        let read = flash.read_partition_table().unwrap();
        let (active, _) = read.get_active_partition();
        assert_eq!(active, PartitionId::A);
        assert_eq!(read.get_partition_status(active), PartitionStatus::Invalid);
    }

    #[test]
    fn a_failed_write_still_stores_the_checksum_in_the_table() {
        let mut flash = flash();
        flash.primary.fail = true;
        let mut t = table();
        assert!(flash.write_partition_table(&mut t).is_err());
        assert!(t.verify_checksum(&StandAloneChecksumCalculator));
    }
}
