// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The client side: [`BootConfig`] over a [`Transport`].

use util_error::ErrorCode;
use util_transport::Transport;
use util_types::Opcode;
use veer_flash_layout::{BootConfig, BootConfigError, PartitionId, PartitionStatus};

use crate::wire::*;

/// The partition table's operations, run by the partition service on a channel.
///
/// Each operation sends one request and waits for its reply, for as long as the
/// transport waits. `util_ipc::ChannelTransport` sets no deadline. The
/// operations return the errors of [`BootConfig`], and a failure that is not an
/// error of the operation is [`BootConfigError::Unknown`]: the service did not
/// permit the request or could not decode it, the transport failed, or the reply
/// is not one this client understands. See [`error_of`].
///
/// `Unknown` does not say whether the operation ran. A request that was not
/// permitted or could not be decoded changed nothing, and repeating it fails the
/// same way. A transport failure or an unusable reply can come after the service
/// ran a change, so after `Unknown` from an operation that changes the table, read
/// the table again before deciding what to do.
///
/// Where the permission refuses a request, the client gets `Unknown` and not
/// the error that [`BootConfig`] documents for that case. For example,
/// `set_active_partition` with `None` or `Staging` is `Unknown` on every
/// channel, and `set_partition_status` on a channel that may not set a status
/// is `Unknown` even for a partition other than A or B.
///
/// [`BootConfig`] says that after `WriteFailed` a caller rewrites the whole
/// table. A client of the partition service cannot: the service offers no
/// operation that writes the table, so `WriteFailed`, and a `ReadFailed` that
/// follows it, last until the table is written again from outside the service.
pub struct BootConfigClient<T: Transport> {
    transport: T,
}

impl<T: Transport> BootConfigClient<T> {
    /// Creates a client that sends its requests over `transport`.
    pub const fn new(transport: T) -> Self {
        Self { transport }
    }

    /// Sends `opcode` and the words `args`, and returns the reply word, or 0 if
    /// the operation has none. `has_reply` says whether it has one.
    fn call(
        &mut self,
        opcode: Opcode,
        args: &[u32],
        has_reply: bool,
    ) -> Result<u32, BootConfigError> {
        let mut request = [0u8; MAX_REQUEST_LEN];
        let len = args.len().saturating_add(1).saturating_mul(WORD_LEN);
        let request = request.get_mut(..len).ok_or(BootConfigError::Unknown)?;
        let (head, rest) = request
            .split_first_chunk_mut::<WORD_LEN>()
            .ok_or(BootConfigError::Unknown)?;
        *head = u32::from(opcode).to_le_bytes();
        for (bytes, word) in rest.as_chunks_mut::<WORD_LEN>().0.iter_mut().zip(args) {
            *bytes = word.to_le_bytes();
        }

        let mut reply = [0u8; MAX_REPLY_LEN];
        let received = self
            .transport
            .transact(request, &mut reply)
            .map_err(|_| BootConfigError::Unknown)?;
        let reply = reply.get(..received).ok_or(BootConfigError::Unknown)?;
        let (status, rest) = reply
            .split_first_chunk::<WORD_LEN>()
            .ok_or(BootConfigError::Unknown)?;
        if let Err(error) = ErrorCode::check_status(u32::from_le_bytes(*status)) {
            return Err(error_of(error));
        }
        match (has_reply, rest.first_chunk::<WORD_LEN>()) {
            (true, Some(word)) if rest.len() == WORD_LEN => Ok(u32::from_le_bytes(*word)),
            (false, None) if rest.is_empty() => Ok(0),
            _ => Err(BootConfigError::Unknown),
        }
    }

    fn partition(&mut self, opcode: Opcode) -> Result<PartitionId, BootConfigError> {
        let word = self.call(opcode, &[], true)?;
        partition_of(word).ok_or(BootConfigError::Unknown)
    }

    fn count(&mut self, opcode: Opcode, partition: PartitionId) -> Result<u16, BootConfigError> {
        let word = self.call(opcode, &[partition_word(partition)], true)?;
        u16::try_from(word).map_err(|_| BootConfigError::Unknown)
    }
}

impl<T: Transport> BootConfig for BootConfigClient<T> {
    fn get_active_partition(&mut self) -> Result<PartitionId, BootConfigError> {
        self.partition(IPC_OP_GET_ACTIVE_PARTITION)
    }

    fn get_inactive_partition(&mut self) -> Result<PartitionId, BootConfigError> {
        self.partition(IPC_OP_GET_INACTIVE_PARTITION)
    }

    fn get_pending_partition(&mut self) -> Result<PartitionId, BootConfigError> {
        self.partition(IPC_OP_GET_PENDING_PARTITION)
    }

    fn set_active_partition(&mut self, partition: PartitionId) -> Result<(), BootConfigError> {
        self.call(
            IPC_OP_SET_ACTIVE_PARTITION,
            &[partition_word(partition)],
            false,
        )
        .map(|_| ())
    }

    fn set_partition_status(
        &mut self,
        partition: PartitionId,
        status: PartitionStatus,
    ) -> Result<(), BootConfigError> {
        self.call(
            IPC_OP_SET_PARTITION_STATUS,
            &[partition_word(partition), status_word(status)],
            false,
        )
        .map(|_| ())
    }

    fn get_partition_status(
        &mut self,
        partition: PartitionId,
    ) -> Result<PartitionStatus, BootConfigError> {
        let word = self.call(
            IPC_OP_GET_PARTITION_STATUS,
            &[partition_word(partition)],
            true,
        )?;
        status_of_word(word).ok_or(BootConfigError::Unknown)
    }

    fn increment_boot_count(&mut self, partition: PartitionId) -> Result<u16, BootConfigError> {
        self.count(IPC_OP_INCREMENT_BOOT_COUNT, partition)
    }

    fn get_boot_count(&mut self, partition: PartitionId) -> Result<u16, BootConfigError> {
        self.count(IPC_OP_GET_BOOT_COUNT, partition)
    }

    fn is_rollback_enabled(&mut self) -> Result<bool, BootConfigError> {
        let word = self.call(IPC_OP_IS_ROLLBACK_ENABLED, &[], true)?;
        flag_of(word).ok_or(BootConfigError::Unknown)
    }

    fn set_rollback_enable(&mut self, enable: bool) -> Result<(), BootConfigError> {
        self.call(IPC_OP_SET_ROLLBACK_ENABLE, &[u32::from(enable)], false)
            .map(|_| ())
    }
}
