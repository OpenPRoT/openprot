// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Partition-relative access to the two flash devices of the emulator.
//!
//! The flash service serves each device as one flat range. [`PartitionFlash`]
//! takes a [`Partition`] and an offset inside it, checks the range against the
//! partition, and forwards the access to the partition's device at the
//! partition's offset.
//!
//! The range check runs in the caller's process and catches caller mistakes.
//! The flash server sees only device addresses, so a process that has a
//! channel to the server can reach every partition of that device. Limiting a
//! client to some partitions needs the server to enforce address ranges.

use caliptra_mcu_config::flash::FlashPartition;
use caliptra_mcu_config_emulator::flash::{
    CERT_STORE_PARTITION, EMULATED_EXT_OTP_PARTITION, IMAGE_A_PARTITION, IMAGE_B_PARTITION,
    PARTITION_TABLE, STAGING_PARTITION,
};
use hal_flash::{Flash, FlashAddress};
use util_types::PowerOf2Usize;

/// A flash device. Partition offsets are relative to their device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Primary,
    Secondary,
}

/// A partition of the emulator's flash: a region of one device.
///
/// caliptra-mcu-sw's `PartitionId` is a different thing. It is the A/B state
/// that the partition table stores, and has no offset or size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Partition {
    ImageA,
    PartitionTable,
    ExtOtp,
    ImageB,
    Staging,
    CertStore,
}

impl Partition {
    /// The device that holds the partition.
    pub const fn device(self) -> Device {
        match self {
            Self::ImageA | Self::PartitionTable | Self::ExtOtp => Device::Primary,
            Self::ImageB | Self::Staging | Self::CertStore => Device::Secondary,
        }
    }

    /// The partition's offset and size on its device.
    pub const fn region(self) -> &'static FlashPartition {
        match self {
            Self::ImageA => &IMAGE_A_PARTITION,
            Self::PartitionTable => &PARTITION_TABLE,
            Self::ExtOtp => &EMULATED_EXT_OTP_PARTITION,
            Self::ImageB => &IMAGE_B_PARTITION,
            Self::Staging => &STAGING_PARTITION,
            Self::CertStore => &CERT_STORE_PARTITION,
        }
    }
}

/// The error of a [`PartitionFlash`] operation.
///
/// `OutOfBounds` means the caller passed a range outside the partition.
/// Repeating the call fails the same way. `Flash` carries the error of the
/// flash device or flash service, and that error says whether a retry can
/// help. It also covers a request that the flash rejects, such as an erase
/// that is not aligned to its size.
#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    /// The range is not inside the partition. The flash was not accessed.
    OutOfBounds,
    /// The flash device reported an error. The operation may have changed the
    /// flash before it failed.
    Flash(E),
}

/// Access to the partitions of the primary and secondary flash devices, through
/// a [`Flash`] for each device.
///
/// Each operation blocks until the [`Flash`] returns. The layer adds no other
/// wait.
pub struct PartitionFlash<F> {
    primary: F,
    secondary: F,
}

impl<F: Flash> PartitionFlash<F> {
    /// Creates a `PartitionFlash` from the [`Flash`] of the primary device and
    /// the [`Flash`] of the secondary device.
    ///
    /// The two must serve different devices, and the layer cannot check this.
    /// If one of them serves the wrong device, the accesses meant for the other
    /// device go to it, at the offsets of the partitions.
    pub const fn new(primary: F, secondary: F) -> Self {
        Self { primary, secondary }
    }

    /// Reads `buf.len()` bytes at `offset` in the partition.
    ///
    /// The range may be empty if `offset` is at most the partition's size.
    ///
    /// After `Error::Flash`, `buf` may be partly written.
    pub fn read(
        &mut self,
        partition: Partition,
        offset: usize,
        buf: &mut [u8],
    ) -> Result<(), Error<F::Error>> {
        let addr = locate(partition, offset, buf.len())?;
        self.device(partition.device())
            .read(addr, buf)
            .map_err(Error::Flash)
    }

    /// Programs `data` at `offset` in the partition.
    ///
    /// The flash must be erased there first. The range may be empty if
    /// `offset` is at most the partition's size.
    ///
    /// After `Error::Flash`, part of `data` may be programmed. A caller that
    /// stores a checksummed structure, such as the partition table, detects
    /// that when it reads the structure back.
    pub fn program(
        &mut self,
        partition: Partition,
        offset: usize,
        data: &[u8],
    ) -> Result<(), Error<F::Error>> {
        let addr = locate(partition, offset, data.len())?;
        self.device(partition.device())
            .program(addr, data)
            .map_err(Error::Flash)
    }

    /// Erases `size` bytes at `offset` in the partition.
    ///
    /// `size` must be an erase size of the device. The block's device address,
    /// which is the partition's offset plus `offset`, must be a multiple of
    /// `size`. The flash service rejects any other erase and the result is
    /// `Error::Flash`. The emulator's partitions start at multiples of 64 KiB,
    /// so for a `size` up to 64 KiB it is enough that `offset` is a multiple of
    /// `size`.
    ///
    /// After `Error::Flash`, the block may be partly erased.
    pub fn erase(
        &mut self,
        partition: Partition,
        offset: usize,
        size: PowerOf2Usize,
    ) -> Result<(), Error<F::Error>> {
        let addr = locate(partition, offset, size.get())?;
        self.device(partition.device())
            .erase(addr, size)
            .map_err(Error::Flash)
    }

    fn device(&mut self, device: Device) -> &mut F {
        match device {
            Device::Primary => &mut self.primary,
            Device::Secondary => &mut self.secondary,
        }
    }
}

/// Returns the device address of `offset` in the partition, if `len` bytes from
/// there are inside the partition.
fn locate<E>(partition: Partition, offset: usize, len: usize) -> Result<FlashAddress, Error<E>> {
    let region = partition.region();
    let end = offset.checked_add(len).ok_or(Error::OutOfBounds)?;
    if end > region.size {
        return Err(Error::OutOfBounds);
    }
    let addr = u32::try_from(region.offset + offset).map_err(|_| Error::OutOfBounds)?;
    Ok(FlashAddress::new(addr))
}

#[cfg(test)]
mod tests {
    use core::num::NonZero;

    use super::*;

    const DEVICE_SIZE: usize = 4 * 1024 * 1024;
    const ERASE_SIZE: usize = 4096;

    /// A flash that keeps its contents in memory and counts accesses.
    struct FakeFlash {
        data: Vec<u8>,
        accesses: usize,
        fail: bool,
    }

    impl FakeFlash {
        fn new() -> Self {
            Self {
                data: vec![0xff; DEVICE_SIZE],
                accesses: 0,
                fail: false,
            }
        }

        fn access(&mut self, addr: FlashAddress, len: usize) -> Result<usize, ()> {
            self.accesses += 1;
            let start = addr.offset() as usize;
            if self.fail || start + len > self.data.len() {
                return Err(());
            }
            Ok(start)
        }
    }

    impl Flash for FakeFlash {
        type Error = ();

        fn geometry(&mut self) -> Result<(NonZero<usize>, PowerOf2Usize, u32), ()> {
            Ok((
                NonZero::new(DEVICE_SIZE).unwrap(),
                PowerOf2Usize::new(ERASE_SIZE).unwrap(),
                ERASE_SIZE as u32,
            ))
        }

        fn read(&mut self, addr: FlashAddress, buf: &mut [u8]) -> Result<(), ()> {
            let start = self.access(addr, buf.len())?;
            buf.copy_from_slice(&self.data[start..start + buf.len()]);
            Ok(())
        }

        fn erase(&mut self, addr: FlashAddress, size: PowerOf2Usize) -> Result<(), ()> {
            let start = self.access(addr, size.get())?;
            self.data[start..start + size.get()].fill(0xff);
            Ok(())
        }

        fn program(&mut self, addr: FlashAddress, data: &[u8]) -> Result<(), ()> {
            let start = self.access(addr, data.len())?;
            self.data[start..start + data.len()].copy_from_slice(data);
            Ok(())
        }
    }

    fn flash() -> PartitionFlash<FakeFlash> {
        PartitionFlash::new(FakeFlash::new(), FakeFlash::new())
    }

    fn block() -> PowerOf2Usize {
        PowerOf2Usize::new(ERASE_SIZE).unwrap()
    }

    #[test]
    fn access_goes_to_the_partitions_device_at_its_offset() {
        let mut flash = flash();
        flash.program(Partition::ImageA, 0x10, b"image a").unwrap();
        flash.program(Partition::ImageB, 0x10, b"image b").unwrap();

        let a = IMAGE_A_PARTITION.offset + 0x10;
        let b = IMAGE_B_PARTITION.offset + 0x10;
        assert_eq!(flash.primary.data[a..a + 7], *b"image a");
        assert_eq!(flash.secondary.data[b..b + 7], *b"image b");
        // Neither write went to the other device.
        assert_eq!(flash.primary.data[b..b + 7], [0xff; 7]);
        assert_eq!(flash.secondary.data[a..a + 7], [0xff; 7]);

        let mut buf = [0; 7];
        flash.read(Partition::ImageA, 0x10, &mut buf).unwrap();
        assert_eq!(buf, *b"image a");
        flash.read(Partition::ImageB, 0x10, &mut buf).unwrap();
        assert_eq!(buf, *b"image b");
    }

    #[test]
    fn partitions_on_a_device_do_not_share_data() {
        let mut flash = flash();
        flash.program(Partition::ImageB, 0, b"b").unwrap();
        flash.program(Partition::Staging, 0, b"s").unwrap();

        let mut buf = [0; 1];
        flash.read(Partition::ImageB, 0, &mut buf).unwrap();
        assert_eq!(buf, *b"b");
        flash.read(Partition::Staging, 0, &mut buf).unwrap();
        assert_eq!(buf, *b"s");
    }

    #[test]
    fn erase_is_relative_to_the_partition() {
        let mut flash = flash();
        flash.program(Partition::Staging, 0, &[0; 8]).unwrap();
        flash
            .program(Partition::Staging, ERASE_SIZE, &[0; 8])
            .unwrap();
        flash.erase(Partition::Staging, 0, block()).unwrap();

        let mut buf = [0; 8];
        flash.read(Partition::Staging, 0, &mut buf).unwrap();
        assert_eq!(buf, [0xff; 8]);
        flash
            .read(Partition::Staging, ERASE_SIZE, &mut buf)
            .unwrap();
        assert_eq!(buf, [0; 8]);
    }

    #[test]
    fn the_whole_partition_is_accessible() {
        let mut flash = flash();
        let size = Partition::PartitionTable.region().size;
        flash
            .program(Partition::PartitionTable, size - 4, &[1; 4])
            .unwrap();
        flash
            .erase(Partition::PartitionTable, size - ERASE_SIZE, block())
            .unwrap();
        flash
            .read(Partition::PartitionTable, size, &mut [])
            .unwrap();
    }

    #[test]
    fn ranges_outside_the_partition_are_rejected_without_touching_the_flash() {
        let mut flash = flash();
        let size = Partition::CertStore.region().size;
        let out_of_bounds = Err(Error::OutOfBounds);

        assert_eq!(
            flash.read(Partition::CertStore, size - 1, &mut [0; 2]),
            out_of_bounds
        );
        assert_eq!(
            flash.read(Partition::CertStore, size + 1, &mut []),
            out_of_bounds
        );
        assert_eq!(
            flash.read(Partition::CertStore, usize::MAX, &mut [0; 2]),
            out_of_bounds
        );
        assert_eq!(
            flash.program(Partition::CertStore, size - 1, &[0; 2]),
            out_of_bounds
        );
        assert_eq!(
            flash.erase(Partition::CertStore, size - ERASE_SIZE + 1, block()),
            out_of_bounds
        );
        assert_eq!(flash.primary.accesses + flash.secondary.accesses, 0);
    }

    #[test]
    fn flash_errors_are_passed_on() {
        let mut flash = flash();
        flash.secondary.fail = true;
        assert_eq!(
            flash.read(Partition::Staging, 0, &mut [0; 1]),
            Err(Error::Flash(()))
        );
        // The primary device still works.
        flash.read(Partition::ImageA, 0, &mut [0; 1]).unwrap();
    }
}
