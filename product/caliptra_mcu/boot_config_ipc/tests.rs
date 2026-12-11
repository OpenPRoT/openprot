// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The service side and the client side, connected in memory, over a
//! [`BootConfig`] that records its calls.

use std::cell::RefCell;
use std::rc::Rc;

use util_error::ErrorCode;
use util_transport::{Dispatch, DispatchError, Transport, TransportError};
use util_types::Opcode;
use veer_flash_layout::{BootConfig, BootConfigError, PartitionId, PartitionStatus};

use crate::wire::*;
use crate::{BootConfigClient, BootConfigServer, Permission};

use PartitionId::{A, B};
use PartitionStatus::{BootSuccessful, Invalid, Valid};

/// A [`BootConfig`] in RAM. `calls` counts the operations that reached it, and
/// `fail` makes them fail.
struct Fake {
    active: PartitionId,
    status: [PartitionStatus; 2],
    boot_count: [u16; 2],
    rollback: bool,
    fail: Option<BootConfigError>,
    calls: usize,
}

impl Fake {
    fn new() -> Self {
        Self {
            active: A,
            status: [Valid, Invalid],
            boot_count: [7, 0],
            rollback: false,
            fail: None,
            calls: 0,
        }
    }

    fn call(&mut self) -> Result<(), BootConfigError> {
        self.calls += 1;
        self.fail.map_or(Ok(()), Err)
    }

    fn slot(partition: PartitionId) -> Result<usize, BootConfigError> {
        match partition {
            A => Ok(0),
            B => Ok(1),
            _ => Err(BootConfigError::InvalidPartition),
        }
    }

    fn other(&self) -> PartitionId {
        if self.active == A {
            B
        } else {
            A
        }
    }
}

impl BootConfig for Fake {
    fn get_active_partition(&mut self) -> Result<PartitionId, BootConfigError> {
        self.call().map(|()| self.active)
    }

    fn get_inactive_partition(&mut self) -> Result<PartitionId, BootConfigError> {
        self.call().map(|()| self.other())
    }

    fn get_pending_partition(&mut self) -> Result<PartitionId, BootConfigError> {
        self.call()?;
        let pending = self.other();
        if self.status[Self::slot(pending)?] == Valid {
            Ok(pending)
        } else {
            Err(BootConfigError::InvalidStatus)
        }
    }

    fn set_active_partition(&mut self, partition: PartitionId) -> Result<(), BootConfigError> {
        self.call().map(|()| self.active = partition)
    }

    fn set_partition_status(
        &mut self,
        partition: PartitionId,
        status: PartitionStatus,
    ) -> Result<(), BootConfigError> {
        self.call()?;
        self.status[Self::slot(partition)?] = status;
        Ok(())
    }

    fn get_partition_status(
        &mut self,
        partition: PartitionId,
    ) -> Result<PartitionStatus, BootConfigError> {
        self.call()?;
        Ok(self.status[Self::slot(partition)?])
    }

    fn increment_boot_count(&mut self, partition: PartitionId) -> Result<u16, BootConfigError> {
        self.call()?;
        let count = &mut self.boot_count[Self::slot(partition)?];
        *count = count.wrapping_add(1);
        Ok(*count)
    }

    fn get_boot_count(&mut self, partition: PartitionId) -> Result<u16, BootConfigError> {
        self.call()?;
        Ok(self.boot_count[Self::slot(partition)?])
    }

    fn is_rollback_enabled(&mut self) -> Result<bool, BootConfigError> {
        self.call().map(|()| self.rollback)
    }

    fn set_rollback_enable(&mut self, enable: bool) -> Result<(), BootConfigError> {
        self.call().map(|()| self.rollback = enable)
    }
}

type Shared = Rc<RefCell<Fake>>;

/// Everything the client's channel may do, for tests of the operations.
const ALL: Permission = Permission {
    statuses: &[Invalid, Valid, PartitionStatus::BootFailed, BootSuccessful],
    set_active_partition: true,
    increment_boot_count: true,
    set_rollback_enable: true,
};

/// The service side as a transport: runs each request through a
/// [`BootConfigServer`] on the shared [`Fake`].
struct Service {
    config: Shared,
    permission: Permission,
}

impl Transport for Service {
    fn transact(&mut self, req: &[u8], resp: &mut [u8]) -> Result<usize, TransportError> {
        let mut config = self.config.borrow_mut();
        Ok(BootConfigServer::new(&mut *config, &self.permission).dispatch(req, resp)?)
    }
}

/// A transport that answers with a fixed reply, whatever the request.
struct Canned(Vec<u8>);

impl Transport for Canned {
    fn transact(&mut self, _: &[u8], resp: &mut [u8]) -> Result<usize, TransportError> {
        let out = resp
            .get_mut(..self.0.len())
            .ok_or(TransportError::TooLarge)?;
        out.copy_from_slice(&self.0);
        Ok(self.0.len())
    }
}

/// A transport that fails.
struct Broken;

impl Transport for Broken {
    fn transact(&mut self, _: &[u8], _: &mut [u8]) -> Result<usize, TransportError> {
        Err(TransportError::Failed)
    }
}

fn client(permission: Permission) -> (BootConfigClient<Service>, Shared) {
    let config = Rc::new(RefCell::new(Fake::new()));
    let service = Service {
        config: config.clone(),
        permission,
    };
    (BootConfigClient::new(service), config)
}

fn calls(config: &Shared) -> usize {
    config.borrow().calls
}

/// A reply frame: the status, then the word if there is one.
fn reply(status: ErrorCode, word: Option<u32>) -> Vec<u8> {
    let mut frame = u32::from(status).to_le_bytes().to_vec();
    frame.extend(word.iter().flat_map(|word| word.to_le_bytes()));
    frame
}

/// A request frame: the opcode, then the words.
fn request(opcode: Opcode, words: &[u32]) -> Vec<u8> {
    let mut frame = u32::from(opcode).to_le_bytes().to_vec();
    frame.extend(words.iter().flat_map(|word| word.to_le_bytes()));
    frame
}

/// Runs `request` on a fresh [`Fake`] and returns the reply frame and the
/// number of calls that reached the fake.
fn serve(permission: &Permission, request: &[u8]) -> (Vec<u8>, usize) {
    let mut config = Fake::new();
    let mut response = vec![0; MAX_REPLY_LEN];
    let len = BootConfigServer::new(&mut config, permission)
        .dispatch(request, &mut response)
        .unwrap();
    response.truncate(len);
    (response, config.calls)
}

fn status_frame(status: ErrorCode) -> Vec<u8> {
    reply(status, None)
}

#[test]
fn every_operation_runs_on_the_service_and_returns_its_result() {
    let (mut client, config) = client(ALL);

    assert_eq!(client.get_active_partition(), Ok(A));
    assert_eq!(client.get_inactive_partition(), Ok(B));
    assert_eq!(
        client.get_pending_partition(),
        Err(BootConfigError::InvalidStatus)
    );

    assert_eq!(client.set_partition_status(B, Valid), Ok(()));
    assert_eq!(client.get_partition_status(B), Ok(Valid));
    assert_eq!(client.get_pending_partition(), Ok(B));

    assert_eq!(client.set_active_partition(B), Ok(()));
    assert_eq!(config.borrow().active, B);
    assert_eq!(client.get_active_partition(), Ok(B));
    assert_eq!(client.get_inactive_partition(), Ok(A));

    assert_eq!(client.get_boot_count(A), Ok(7));
    assert_eq!(client.increment_boot_count(A), Ok(8));
    assert_eq!(client.get_boot_count(A), Ok(8));
    config.borrow_mut().boot_count[1] = u16::MAX;
    assert_eq!(client.increment_boot_count(B), Ok(0));

    assert_eq!(client.is_rollback_enabled(), Ok(false));
    assert_eq!(client.set_rollback_enable(true), Ok(()));
    assert_eq!(client.is_rollback_enabled(), Ok(true));
}

#[test]
fn the_staging_partition_id_reaches_the_service_as_itself() {
    let (mut client, config) = client(ALL);
    assert_eq!(
        client.get_boot_count(PartitionId::Staging),
        Err(BootConfigError::InvalidPartition)
    );
    // Staging is a `PartitionId` of the trait, so the wire carries it. Only
    // the service's permission stops it from becoming the active partition.
    assert_eq!(calls(&config), 1);
}

#[test]
fn an_error_of_the_operation_reaches_the_client_as_the_same_variant() {
    let errors = [
        BootConfigError::InvalidPartition,
        BootConfigError::InvalidStatus,
        BootConfigError::StorageError,
        BootConfigError::ReadFailed,
        BootConfigError::WriteFailed,
        BootConfigError::Unknown,
    ];
    for error in errors {
        let (mut client, config) = client(ALL);
        config.borrow_mut().fail = Some(error);
        assert_eq!(client.get_active_partition(), Err(error));
        assert_eq!(client.set_partition_status(A, Valid), Err(error));
        assert_eq!(client.get_boot_count(B), Err(error));
        assert_eq!(client.is_rollback_enabled(), Err(error));
    }
}

#[test]
fn a_status_that_is_not_an_error_of_an_operation_is_unknown() {
    for error in [
        BOOT_CONFIG_VEER_NOT_PERMITTED,
        BOOT_CONFIG_VEER_BAD_VALUE,
        BAD_LEN,
        UNKNOWN_OP,
        ErrorCode::new(1),
    ] {
        assert_eq!(error_of(error), BootConfigError::Unknown);
    }
    let errors = [
        BootConfigError::InvalidPartition,
        BootConfigError::InvalidStatus,
        BootConfigError::StorageError,
        BootConfigError::ReadFailed,
        BootConfigError::WriteFailed,
        BootConfigError::Unknown,
    ];
    for error in errors {
        assert_eq!(error_of(status_code_of(error)), error);
    }
}

#[test]
fn the_firmware_update_may_mark_a_partition_invalid_or_valid_and_do_nothing_else() {
    let (mut client, config) = client(Permission::FIRMWARE_UPDATE);
    assert_eq!(client.get_inactive_partition(), Ok(B));
    assert_eq!(client.set_partition_status(B, Invalid), Ok(()));
    assert_eq!(client.set_partition_status(B, Valid), Ok(()));
    assert_eq!(calls(&config), 3);

    let denied = BootConfigError::Unknown;
    assert_eq!(client.set_partition_status(B, BootSuccessful), Err(denied));
    assert_eq!(
        client.set_partition_status(B, PartitionStatus::BootFailed),
        Err(denied)
    );
    assert_eq!(client.set_active_partition(B), Err(denied));
    assert_eq!(client.increment_boot_count(B), Err(denied));
    assert_eq!(client.set_rollback_enable(true), Err(denied));
    // A request that is not permitted does not reach the table.
    assert_eq!(calls(&config), 3);
    assert_eq!(config.borrow().active, A);
    assert!(!config.borrow().rollback);
}

#[test]
fn the_image_loader_may_mark_boot_successful_and_make_a_or_b_active() {
    let (mut client, config) = client(Permission::IMAGE_LOADER);
    assert_eq!(client.get_active_partition(), Ok(A));
    assert_eq!(client.set_partition_status(B, BootSuccessful), Ok(()));
    assert_eq!(client.set_active_partition(B), Ok(()));
    assert_eq!(calls(&config), 3);

    let denied = BootConfigError::Unknown;
    assert_eq!(client.set_partition_status(B, Invalid), Err(denied));
    assert_eq!(client.set_partition_status(B, Valid), Err(denied));
    assert_eq!(client.set_active_partition(PartitionId::None), Err(denied));
    assert_eq!(
        client.set_active_partition(PartitionId::Staging),
        Err(denied)
    );
    assert_eq!(client.increment_boot_count(B), Err(denied));
    assert_eq!(client.set_rollback_enable(true), Err(denied));
    assert_eq!(calls(&config), 3);
    assert_eq!(config.borrow().active, B);
}

#[test]
fn a_read_only_channel_reads_everything_and_changes_nothing() {
    let (mut client, config) = client(Permission::READ_ONLY);
    assert_eq!(client.get_active_partition(), Ok(A));
    assert_eq!(client.get_inactive_partition(), Ok(B));
    assert_eq!(client.get_partition_status(A), Ok(Valid));
    assert_eq!(client.get_boot_count(A), Ok(7));
    assert_eq!(client.is_rollback_enabled(), Ok(false));
    assert_eq!(calls(&config), 5);

    let denied = BootConfigError::Unknown;
    assert_eq!(client.set_active_partition(B), Err(denied));
    assert_eq!(client.set_partition_status(B, Valid), Err(denied));
    assert_eq!(client.increment_boot_count(A), Err(denied));
    assert_eq!(client.set_rollback_enable(true), Err(denied));
    assert_eq!(calls(&config), 5);
}

#[test]
fn a_malformed_request_fails_without_reaching_the_table() {
    let none = Permission::READ_ONLY;
    let cases = [
        (vec![], BAD_LEN),
        (vec![1, 2, 3], BAD_LEN),
        (request(Opcode::new(*b"ZZZZ"), &[]), UNKNOWN_OP),
        (request(IPC_OP_GET_ACTIVE_PARTITION, &[0]), BAD_LEN),
        (request(IPC_OP_SET_ACTIVE_PARTITION, &[]), BAD_LEN),
        (request(IPC_OP_SET_ACTIVE_PARTITION, &[1, 1]), BAD_LEN),
        (request(IPC_OP_SET_PARTITION_STATUS, &[1]), BAD_LEN),
        (request(IPC_OP_GET_PARTITION_STATUS, &[1, 0]), BAD_LEN),
        (
            request(IPC_OP_GET_BOOT_COUNT, &[4]),
            BOOT_CONFIG_VEER_BAD_VALUE,
        ),
        (
            request(IPC_OP_GET_PARTITION_STATUS, &[u32::MAX]),
            BOOT_CONFIG_VEER_BAD_VALUE,
        ),
        (
            request(IPC_OP_SET_PARTITION_STATUS, &[1, 4]),
            BOOT_CONFIG_VEER_BAD_VALUE,
        ),
        (
            request(IPC_OP_SET_PARTITION_STATUS, &[1, 0x1_0000]),
            BOOT_CONFIG_VEER_BAD_VALUE,
        ),
        (
            request(IPC_OP_SET_ROLLBACK_ENABLE, &[2]),
            BOOT_CONFIG_VEER_BAD_VALUE,
        ),
    ];
    for (frame, status) in cases {
        let (reply, calls) = serve(&none, &frame);
        assert_eq!(reply, status_frame(status), "request {frame:?}");
        assert_eq!(calls, 0, "request {frame:?}");
    }
}

#[test]
fn a_request_is_decoded_before_its_permission_is_checked() {
    // A value that is not a partition is a bad value even where the channel
    // may not make the change.
    let (reply, calls) = serve(
        &Permission::READ_ONLY,
        &request(IPC_OP_SET_ACTIVE_PARTITION, &[9]),
    );
    assert_eq!(reply, status_frame(BOOT_CONFIG_VEER_BAD_VALUE));
    assert_eq!(calls, 0);

    let (reply, calls) = serve(
        &Permission::READ_ONLY,
        &request(IPC_OP_SET_ACTIVE_PARTITION, &[2]),
    );
    assert_eq!(reply, status_frame(BOOT_CONFIG_VEER_NOT_PERMITTED));
    assert_eq!(calls, 0);
}

#[test]
fn the_reply_frame_is_the_status_and_at_most_one_word() {
    // A zero status, then the active partition's word.
    let (frame, _) = serve(&ALL, &request(IPC_OP_GET_ACTIVE_PARTITION, &[]));
    assert_eq!(frame, [0u32.to_le_bytes(), 1u32.to_le_bytes()].concat());
    // A zero status alone.
    let (frame, _) = serve(&ALL, &request(IPC_OP_SET_ROLLBACK_ENABLE, &[1]));
    assert_eq!(frame, 0u32.to_le_bytes());
}

#[test]
fn a_response_buffer_shorter_than_a_reply_runs_nothing() {
    let mut config = Fake::new();
    for len in 0..MAX_REPLY_LEN {
        let mut response = vec![0; len];
        let result = BootConfigServer::new(&mut config, &ALL)
            .dispatch(&request(IPC_OP_SET_ROLLBACK_ENABLE, &[1]), &mut response);
        assert_eq!(result, Err(DispatchError::ResponseTooSmall), "{len} bytes");
    }
    assert_eq!(config.calls, 0);
    assert!(!config.rollback);
}

#[test]
fn a_request_longer_than_any_operation_is_a_bad_length() {
    let (reply, calls) = serve(&ALL, &request(IPC_OP_SET_PARTITION_STATUS, &[1, 1, 1]));
    assert_eq!(reply, status_frame(BAD_LEN));
    assert_eq!(calls, 0);
}

#[test]
fn a_transport_failure_or_an_unusable_reply_is_unknown() {
    let unknown = BootConfigError::Unknown;
    assert_eq!(
        BootConfigClient::new(Broken).get_active_partition(),
        Err(unknown)
    );
    assert_eq!(
        BootConfigClient::new(Broken).set_rollback_enable(true),
        Err(unknown)
    );

    // A reply shorter than a status.
    assert_eq!(
        BootConfigClient::new(Canned(vec![0, 0])).get_active_partition(),
        Err(unknown)
    );
    // A status that is not one of the protocol's.
    let status = reply(ErrorCode::new(1), None);
    assert_eq!(
        BootConfigClient::new(Canned(status)).get_active_partition(),
        Err(unknown)
    );
    // No word where the operation has one, and a word where it has none.
    assert_eq!(
        BootConfigClient::new(Canned(vec![0; 4])).get_active_partition(),
        Err(unknown)
    );
    assert_eq!(
        BootConfigClient::new(Canned(vec![0; 8])).set_rollback_enable(true),
        Err(unknown)
    );
    // A word that is not a value of its type.
    let value = |word| {
        let mut frame = vec![0; 4];
        frame.extend(u32::to_le_bytes(word));
        BootConfigClient::new(Canned(frame))
    };
    assert_eq!(value(9).get_active_partition(), Err(unknown));
    assert_eq!(value(9).get_partition_status(A), Err(unknown));
    assert_eq!(value(2).is_rollback_enabled(), Err(unknown));
    assert_eq!(value(0x1_0000).get_boot_count(A), Err(unknown));
    assert_eq!(value(1).get_active_partition(), Ok(A));
}
