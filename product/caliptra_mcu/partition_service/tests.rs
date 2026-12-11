// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The flash client on window channels and the boot configuration client on
//! table channels of a [`PartitionService`], over in-memory transports. The
//! devices are RAM.

use core::cell::RefCell;
use core::num::NonZero;
use std::rc::Rc;

use hal_flash::FlashAddress;
use openprot_flash_client::{FlashClient, FlashTransport};
use util_error::{self as error, ErrorCode};
use util_transport::{Transport, TransportError};
use util_types::PowerOf2Usize;
use veer_boot_config_ipc::wire::{
    BOOT_CONFIG_VEER_NOT_PERMITTED, IPC_OP_GET_ACTIVE_PARTITION, IPC_OP_SET_ACTIVE_PARTITION,
};
use veer_boot_config_ipc::BootConfigClient;
use veer_flash_layout::{
    BootConfig, BootConfigError, PartitionId, PartitionStatus, PartitionTable, RollbackEnable,
};
use veer_flash_partition::Access;

use super::*;

const ERASE_SIZE: usize = 0x1000;
const DEVICE_SIZE: usize = 0x4_0000;
/// The table partition is the first 64 KiB of the primary device, so the
/// windows start after it.
const WINDOW_OFFSET: usize = 0x2_0000;
const WINDOW_SIZE: usize = 0x1_0000;

/// Flash in RAM. It starts erased, and programming ANDs, as on NOR flash.
struct RamFlash(Vec<u8>);

impl Flash for RamFlash {
    type Error = ErrorCode;

    fn geometry(&mut self) -> Result<(NonZero<usize>, PowerOf2Usize, u32), ErrorCode> {
        Ok((
            NonZero::new(self.0.len()).unwrap(),
            PowerOf2Usize::new(ERASE_SIZE).unwrap(),
            ERASE_SIZE as u32,
        ))
    }

    fn read(&mut self, addr: FlashAddress, buf: &mut [u8]) -> Result<(), ErrorCode> {
        let start = addr.offset() as usize;
        buf.copy_from_slice(&self.0[start..start + buf.len()]);
        Ok(())
    }

    fn erase(&mut self, addr: FlashAddress, size: PowerOf2Usize) -> Result<(), ErrorCode> {
        let start = addr.offset() as usize;
        self.0[start..start + size.get()].fill(0xff);
        Ok(())
    }

    fn program(&mut self, addr: FlashAddress, data: &[u8]) -> Result<(), ErrorCode> {
        let start = addr.offset() as usize;
        for (stored, new) in self.0[start..start + data.len()].iter_mut().zip(data) {
            *stored &= new;
        }
        Ok(())
    }
}

/// A read-write window on each device, at the same offset.
const WINDOWS: [Window; 2] = [
    Window {
        device: PRIMARY,
        offset: WINDOW_OFFSET,
        size: WINDOW_SIZE,
        access: Access::ReadWrite,
    },
    Window {
        device: SECONDARY,
        offset: WINDOW_OFFSET,
        size: WINDOW_SIZE,
        access: Access::ReadWrite,
    },
];

/// The table channels: channel 2 is the firmware update's and channel 3 the
/// image loader's.
const PERMISSIONS: [Permission; 2] = [Permission::FIRMWARE_UPDATE, Permission::IMAGE_LOADER];
const UPDATE: usize = 2;
const LOADER: usize = 3;

type Shared = Rc<RefCell<PartitionService<'static, RamFlash>>>;

fn service() -> Shared {
    let device = || RamFlash(vec![0xff; DEVICE_SIZE]);
    let service = PartitionService::new(device(), device(), &WINDOWS, &PERMISSIONS);
    Rc::new(RefCell::new(service.ok().unwrap()))
}

/// Writes the first table: A active and valid, B invalid, rollback enabled.
fn provision(service: &Shared) {
    let mut table = PartitionTable::new(
        PartitionId::A,
        0,
        PartitionStatus::Valid,
        0,
        PartitionStatus::Invalid,
        RollbackEnable::Enabled,
    );
    service
        .borrow_mut()
        .table()
        .write_partition_table(&mut table)
        .ok()
        .unwrap();
}

/// One channel of the service. It carries a request as the kernel channel
/// does.
struct Channel {
    service: Shared,
    channel: usize,
}

impl Channel {
    /// Runs `request` on the channel and returns the reply frame.
    fn run(&self, request: &[u8]) -> Vec<u8> {
        let mut buf = vec![0; 1024];
        buf[..request.len()].copy_from_slice(request);
        let len = self
            .service
            .borrow_mut()
            .handle_frame(self.channel, &mut buf, request.len());
        buf.truncate(len);
        buf
    }
}

impl FlashTransport for Channel {
    fn transact(&mut self, send: &[&[u8]], recv: &mut [&mut [u8]]) -> Result<usize, ErrorCode> {
        let reply = self.run(&send.concat());
        let mut rest = &reply[..];
        for piece in recv.iter_mut() {
            let take = piece.len().min(rest.len());
            piece[..take].copy_from_slice(&rest[..take]);
            rest = &rest[take..];
        }
        if rest.is_empty() {
            Ok(reply.len())
        } else {
            Err(error::IPC_ERROR_RSP_TOO_LARGE)
        }
    }
}

impl Transport for Channel {
    fn transact(&mut self, req: &[u8], resp: &mut [u8]) -> Result<usize, TransportError> {
        let reply = self.run(req);
        let out = resp
            .get_mut(..reply.len())
            .ok_or(TransportError::TooLarge)?;
        out.copy_from_slice(&reply);
        Ok(reply.len())
    }
}

fn channel(service: &Shared, channel: usize) -> Channel {
    Channel {
        service: service.clone(),
        channel,
    }
}

fn window(service: &Shared, index: usize) -> FlashClient<Channel> {
    FlashClient::new(channel(service, index)).ok().unwrap()
}

fn table(service: &Shared, index: usize) -> BootConfigClient<Channel> {
    BootConfigClient::new(channel(service, index))
}

fn addr(offset: usize) -> FlashAddress {
    FlashAddress::new(offset as u32)
}

/// The bytes of device `device` at `offset`.
fn stored(service: &Shared, device: usize, offset: usize, len: usize) -> Vec<u8> {
    service.borrow_mut().server.devices_mut()[device].0[offset..offset + len].to_vec()
}

#[test]
fn there_is_a_channel_for_each_window_and_each_permission() {
    assert_eq!(service().borrow().channel_count(), 4);
}

#[test]
fn a_window_channel_reaches_its_window_on_its_device() {
    let service = service();
    let mut secondary = window(&service, 1);
    secondary.program(addr(0x10), &[1, 2, 3, 4]).ok().unwrap();
    assert_eq!(
        stored(&service, SECONDARY, WINDOW_OFFSET + 0x10, 4),
        [1, 2, 3, 4]
    );
    assert_eq!(
        stored(&service, PRIMARY, WINDOW_OFFSET + 0x10, 4),
        [0xff; 4]
    );
}

#[test]
fn each_table_channel_makes_the_changes_its_permission_allows() {
    let service = service();
    provision(&service);
    let (mut update, mut loader) = (table(&service, UPDATE), table(&service, LOADER));

    assert_eq!(
        update.set_partition_status(PartitionId::B, PartitionStatus::Valid),
        Ok(())
    );
    assert_eq!(
        update.set_active_partition(PartitionId::B),
        Err(BootConfigError::Unknown)
    );
    assert_eq!(loader.get_pending_partition(), Ok(PartitionId::B));
    assert_eq!(loader.set_active_partition(PartitionId::B), Ok(()));
    assert_eq!(
        loader.set_partition_status(PartitionId::B, PartitionStatus::Valid),
        Err(BootConfigError::Unknown)
    );

    // The table on the primary device has the changes.
    let mut flash = service.borrow_mut();
    let mut table = flash.table();
    assert_eq!(table.get_active_partition(), Ok(PartitionId::B));
    assert_eq!(
        table.get_partition_status(PartitionId::B),
        Ok(PartitionStatus::Valid)
    );
}

#[test]
fn a_table_change_leaves_the_windows_alone() {
    let service = service();
    provision(&service);
    let mut primary = window(&service, 0);
    primary.program(addr(0), &[0x5a; 8]).ok().unwrap();

    let mut loader = table(&service, LOADER);
    assert_eq!(loader.set_active_partition(PartitionId::B), Ok(()));

    let mut data = [0; 8];
    primary.read(addr(0), &mut data).ok().unwrap();
    assert_eq!(data, [0x5a; 8]);
}

#[test]
fn without_a_table_every_operation_fails_to_read_it() {
    let service = service();
    let mut loader = table(&service, LOADER);
    assert_eq!(
        loader.get_active_partition(),
        Err(BootConfigError::ReadFailed)
    );
    assert_eq!(
        loader.set_active_partition(PartitionId::B),
        Err(BootConfigError::ReadFailed)
    );
}

#[test]
fn a_channel_past_the_last_gets_no_reply() {
    let service = service();
    let reply = channel(&service, 4).run(&u32::from(IPC_OP_SET_ACTIVE_PARTITION).to_le_bytes());
    assert!(reply.is_empty());
}

#[test]
fn a_read_whose_reply_does_not_fit_the_buffer_gets_no_reply() {
    let service = service();
    provision(&service);
    let mut buf = u32::from(IPC_OP_GET_ACTIVE_PARTITION)
        .to_le_bytes()
        .to_vec();
    let len = buf.len();
    assert_eq!(service.borrow_mut().handle_frame(LOADER, &mut buf, len), 0);
}

#[test]
fn a_refusal_on_a_table_channel_has_a_reason() {
    let service = service();
    provision(&service);
    let mut request = u32::from(IPC_OP_SET_ACTIVE_PARTITION)
        .to_le_bytes()
        .to_vec();
    request.extend(2u32.to_le_bytes());

    let refused = channel(&service, UPDATE).run(&request);
    assert_eq!(
        refused,
        u32::from(BOOT_CONFIG_VEER_NOT_PERMITTED).to_le_bytes()
    );
    let service = service.borrow();
    assert_eq!(service.refusal(UPDATE, &refused), Some("not permitted"));
    assert_eq!(service.refusal(UPDATE, &[0; 4]), None);
    // A window channel's reply is in the flash protocol, so it has no
    // refusal reason.
    assert_eq!(service.refusal(0, &refused), None);
}

#[test]
fn a_window_over_the_partition_table_is_rejected() {
    let device = || RamFlash(vec![0xff; DEVICE_SIZE]);
    let table = Partition::PartitionTable.region();
    let window = |device, offset| Window {
        device,
        offset,
        size: WINDOW_SIZE,
        access: Access::ReadOnly,
    };
    let new = |windows: &'static [Window]| {
        PartitionService::new(device(), device(), windows, &PERMISSIONS).err()
    };
    // The whole table, and a window that starts inside it.
    let over: &'static [Window] = Box::leak(Box::new([window(PRIMARY, table.offset)]));
    assert!(new(over) == Some(PARTITION_SERVICE_VEER_TABLE_WINDOW));
    let into: &'static [Window] = Box::leak(Box::new([window(PRIMARY, 0x1_0000 - 0x1000)]));
    assert!(new(into) == Some(PARTITION_SERVICE_VEER_TABLE_WINDOW));
    // The same range on the secondary device, and the range right after the
    // table on the primary device, are allowed.
    let secondary: &'static [Window] = Box::leak(Box::new([window(SECONDARY, table.offset)]));
    assert!(new(secondary).is_none());
    let after: &'static [Window] =
        Box::leak(Box::new([window(PRIMARY, table.offset + table.size)]));
    assert!(new(after).is_none());
}
