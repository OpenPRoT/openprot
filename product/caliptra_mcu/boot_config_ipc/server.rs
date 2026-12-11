// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The service side: decode a request, check it against the channel's
//! permission, and run it on a [`BootConfig`].

use util_error::ErrorCode;
use util_transport::{Dispatch, DispatchError};
use util_types::Opcode;
use veer_flash_layout::{BootConfig, BootConfigError, PartitionId, PartitionStatus};

use crate::wire::*;

/// What the client on one channel may do to the partition table.
///
/// Every channel may call the operations that read the table. This lists the
/// operations that change it. A `Permission` is configuration of the service,
/// chosen by the code that maps a channel to its client. It is never built from
/// anything a client sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permission {
    /// The statuses that `set_partition_status` may store.
    pub statuses: &'static [PartitionStatus],
    /// Whether `set_active_partition` may store partition A or B.
    pub set_active_partition: bool,
    /// Whether `increment_boot_count` is allowed.
    pub increment_boot_count: bool,
    /// Whether `set_rollback_enable` is allowed.
    pub set_rollback_enable: bool,
}

impl Permission {
    /// Reads only.
    pub const READ_ONLY: Self = Self {
        statuses: &[],
        set_active_partition: false,
        increment_boot_count: false,
        set_rollback_enable: false,
    };

    /// The firmware update: set the status of partition A or B to `Invalid`
    /// or `Valid`. It marks the inactive partition `Invalid`, copies the image
    /// into it, and marks it `Valid`, but the permission does not check which
    /// partition it names.
    pub const FIRMWARE_UPDATE: Self = Self {
        statuses: &[PartitionStatus::Invalid, PartitionStatus::Valid],
        ..Self::READ_ONLY
    };

    /// The image loader: set the status of partition A or B to
    /// `BootSuccessful`, and make partition A or B active. It marks the
    /// partition it booted and makes it active, but the permission does not
    /// check which partition it names, or that partition's status.
    pub const IMAGE_LOADER: Self = Self {
        statuses: &[PartitionStatus::BootSuccessful],
        set_active_partition: true,
        ..Self::READ_ONLY
    };
}

/// The service side of one channel: a [`Dispatch`] that runs each request on
/// a [`BootConfig`] with the channel's [`Permission`].
///
/// A request is untrusted. Its opcode, its length and its words are checked,
/// and then the permission, before the [`BootConfig`] is called, so a request
/// that fails a check changes nothing. Its status is [`UNKNOWN_OP`],
/// [`BAD_LEN`], [`BOOT_CONFIG_VEER_BAD_VALUE`] or
/// [`BOOT_CONFIG_VEER_NOT_PERMITTED`]. A request that passes runs one
/// operation, and its status is the operation's own error, as [`status_code_of`]
/// encodes it, or zero.
///
/// The server holds the [`BootConfig`] by `&mut` for its lifetime, so the
/// requests it runs cannot overlap. Each call blocks until the operation's
/// flash calls return and adds no other wait.
pub struct BootConfigServer<'a, C> {
    config: &'a mut C,
    permission: &'a Permission,
}

impl<'a, C: BootConfig> BootConfigServer<'a, C> {
    /// Creates a server that runs requests on `config` with `permission`.
    pub fn new(config: &'a mut C, permission: &'a Permission) -> Self {
        Self { config, permission }
    }
}

impl<C: BootConfig> Dispatch for BootConfigServer<'_, C> {
    /// Runs the request frame `request` and writes the reply frame to the
    /// front of `response`. Returns the reply's length, [`WORD_LEN`] or
    /// [`MAX_REPLY_LEN`].
    ///
    /// Fails with [`DispatchError::ResponseTooSmall`] if `response` is shorter
    /// than [`MAX_REPLY_LEN`]. Then the request does not run.
    fn dispatch(&mut self, request: &[u8], response: &mut [u8]) -> Result<usize, DispatchError> {
        if response.len() < MAX_REPLY_LEN {
            return Err(DispatchError::ResponseTooSmall);
        }
        let (status, word) = match run(self.config, self.permission, request) {
            Ok(word) => (0, word),
            Err(error) => (u32::from(error), None),
        };
        let (head, rest) = response
            .split_first_chunk_mut::<WORD_LEN>()
            .ok_or(DispatchError::ResponseTooSmall)?;
        *head = status.to_le_bytes();
        let Some(word) = word else {
            return Ok(WORD_LEN);
        };
        let (payload, _) = rest
            .split_first_chunk_mut::<WORD_LEN>()
            .ok_or(DispatchError::ResponseTooSmall)?;
        *payload = word.to_le_bytes();
        Ok(MAX_REPLY_LEN)
    }
}

/// The request's words, after its opcode. Fails if there are not `N`.
fn words<const N: usize>(args: &[u8]) -> Result<[u32; N], ErrorCode> {
    if args.len() != N.saturating_mul(WORD_LEN) {
        return Err(BAD_LEN);
    }
    let mut words = [0; N];
    for (word, bytes) in words.iter_mut().zip(args.as_chunks::<WORD_LEN>().0) {
        *word = u32::from_le_bytes(*bytes);
    }
    Ok(words)
}

fn partition(word: u32) -> Result<PartitionId, ErrorCode> {
    partition_of(word).ok_or(BOOT_CONFIG_VEER_BAD_VALUE)
}

fn allowed(permitted: bool) -> Result<(), ErrorCode> {
    if permitted {
        Ok(())
    } else {
        Err(BOOT_CONFIG_VEER_NOT_PERMITTED)
    }
}

/// Runs the operation of the request. Returns its reply word, if it has one.
fn run<C: BootConfig>(
    config: &mut C,
    permission: &Permission,
    request: &[u8],
) -> Result<Option<u32>, ErrorCode> {
    let (opcode, args) = request.split_at_checked(WORD_LEN).ok_or(BAD_LEN)?;
    let opcode = Opcode::new(opcode.try_into().map_err(|_| BAD_LEN)?);
    let done = |result: Result<(), BootConfigError>| result.map(|()| None).map_err(status_code_of);
    let reply = |result: Result<u32, BootConfigError>| result.map(Some).map_err(status_code_of);
    let reply_partition =
        |result: Result<PartitionId, BootConfigError>| reply(result.map(partition_word));

    match opcode {
        IPC_OP_GET_ACTIVE_PARTITION => {
            words::<0>(args)?;
            reply_partition(config.get_active_partition())
        }
        IPC_OP_GET_INACTIVE_PARTITION => {
            words::<0>(args)?;
            reply_partition(config.get_inactive_partition())
        }
        IPC_OP_GET_PENDING_PARTITION => {
            words::<0>(args)?;
            reply_partition(config.get_pending_partition())
        }
        IPC_OP_SET_ACTIVE_PARTITION => {
            let [word] = words(args)?;
            let id = partition(word)?;
            allowed(
                permission.set_active_partition && matches!(id, PartitionId::A | PartitionId::B),
            )?;
            done(config.set_active_partition(id))
        }
        IPC_OP_GET_PARTITION_STATUS => {
            let [word] = words(args)?;
            let id = partition(word)?;
            reply(config.get_partition_status(id).map(status_word))
        }
        IPC_OP_SET_PARTITION_STATUS => {
            let [id, status] = words(args)?;
            let id = partition(id)?;
            let status = status_of_word(status).ok_or(BOOT_CONFIG_VEER_BAD_VALUE)?;
            allowed(permission.statuses.contains(&status))?;
            done(config.set_partition_status(id, status))
        }
        IPC_OP_GET_BOOT_COUNT => {
            let [word] = words(args)?;
            let id = partition(word)?;
            reply(config.get_boot_count(id).map(u32::from))
        }
        IPC_OP_INCREMENT_BOOT_COUNT => {
            let [word] = words(args)?;
            let id = partition(word)?;
            allowed(permission.increment_boot_count)?;
            reply(config.increment_boot_count(id).map(u32::from))
        }
        IPC_OP_IS_ROLLBACK_ENABLED => {
            words::<0>(args)?;
            reply(config.is_rollback_enabled().map(u32::from))
        }
        IPC_OP_SET_ROLLBACK_ENABLE => {
            let [word] = words(args)?;
            let enable = flag_of(word).ok_or(BOOT_CONFIG_VEER_BAD_VALUE)?;
            allowed(permission.set_rollback_enable)?;
            done(config.set_rollback_enable(enable))
        }
        _ => Err(UNKNOWN_OP),
    }
}
