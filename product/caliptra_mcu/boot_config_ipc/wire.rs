// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Opcodes, status codes and value encodings of the boot configuration
//! protocol.
//!
//! Every argument and result is one `u32` word.
//!
//! | Operation | Request words | Reply word |
//! |---|---|---|
//! | `get_active_partition`, `get_inactive_partition`, `get_pending_partition` | none | the [`PartitionId`] |
//! | `set_active_partition` | the [`PartitionId`] | none |
//! | `get_partition_status` | the [`PartitionId`] | the [`PartitionStatus`] |
//! | `set_partition_status` | the [`PartitionId`], the [`PartitionStatus`] | none |
//! | `get_boot_count`, `increment_boot_count` | the [`PartitionId`] | the count |
//! | `is_rollback_enabled` | none | 0 or 1 |
//! | `set_rollback_enable` | 0 or 1 | none |
//!
//! A [`PartitionId`] is 0 for none, 1 for A, 2 for B and 3 for staging, and a
//! [`PartitionStatus`] is 0 to 3 in the order of its variants.

use util_error::{self as error, ErrorCode, ErrorModule};
use util_types::Opcode;
use veer_flash_layout::{BootConfigError, PartitionId, PartitionStatus};

/// Opcode of `get_active_partition`.
pub const IPC_OP_GET_ACTIVE_PARTITION: Opcode = Opcode::new(*b"BCGA");
/// Opcode of `get_inactive_partition`.
pub const IPC_OP_GET_INACTIVE_PARTITION: Opcode = Opcode::new(*b"BCGI");
/// Opcode of `get_pending_partition`.
pub const IPC_OP_GET_PENDING_PARTITION: Opcode = Opcode::new(*b"BCGP");
/// Opcode of `set_active_partition`.
pub const IPC_OP_SET_ACTIVE_PARTITION: Opcode = Opcode::new(*b"BCSA");
/// Opcode of `get_partition_status`.
pub const IPC_OP_GET_PARTITION_STATUS: Opcode = Opcode::new(*b"BCGS");
/// Opcode of `set_partition_status`.
pub const IPC_OP_SET_PARTITION_STATUS: Opcode = Opcode::new(*b"BCSS");
/// Opcode of `get_boot_count`.
pub const IPC_OP_GET_BOOT_COUNT: Opcode = Opcode::new(*b"BCGB");
/// Opcode of `increment_boot_count`.
pub const IPC_OP_INCREMENT_BOOT_COUNT: Opcode = Opcode::new(*b"BCIB");
/// Opcode of `is_rollback_enabled`.
pub const IPC_OP_IS_ROLLBACK_ENABLED: Opcode = Opcode::new(*b"BCGR");
/// Opcode of `set_rollback_enable`.
pub const IPC_OP_SET_ROLLBACK_ENABLE: Opcode = Opcode::new(*b"BCSR");

/// The error module of the boot configuration protocol.
pub const BOOT_CONFIG_VEER: ErrorModule = ErrorModule::new(0x4243); // ascii `BC`.

/// [`BootConfigError::InvalidPartition`].
pub const BOOT_CONFIG_VEER_INVALID_PARTITION: ErrorCode =
    BOOT_CONFIG_VEER.from_pw(0, pw_status::Error::InvalidArgument);
/// [`BootConfigError::InvalidStatus`].
pub const BOOT_CONFIG_VEER_INVALID_STATUS: ErrorCode =
    BOOT_CONFIG_VEER.from_pw(1, pw_status::Error::FailedPrecondition);
/// [`BootConfigError::StorageError`].
pub const BOOT_CONFIG_VEER_STORAGE_ERROR: ErrorCode =
    BOOT_CONFIG_VEER.from_pw(2, pw_status::Error::Internal);
/// [`BootConfigError::ReadFailed`].
pub const BOOT_CONFIG_VEER_READ_FAILED: ErrorCode =
    BOOT_CONFIG_VEER.from_pw(3, pw_status::Error::Internal);
/// [`BootConfigError::WriteFailed`].
pub const BOOT_CONFIG_VEER_WRITE_FAILED: ErrorCode =
    BOOT_CONFIG_VEER.from_pw(4, pw_status::Error::Internal);
/// [`BootConfigError::Unknown`].
pub const BOOT_CONFIG_VEER_UNKNOWN: ErrorCode =
    BOOT_CONFIG_VEER.from_pw(5, pw_status::Error::Unknown);
/// The channel's permission does not allow the request. No operation ran.
pub const BOOT_CONFIG_VEER_NOT_PERMITTED: ErrorCode =
    BOOT_CONFIG_VEER.from_pw(6, pw_status::Error::PermissionDenied);
/// A word of the request is not a value of its type. No operation ran.
pub const BOOT_CONFIG_VEER_BAD_VALUE: ErrorCode =
    BOOT_CONFIG_VEER.from_pw(7, pw_status::Error::InvalidArgument);

/// The status that a failed operation is reported with.
pub fn status_code_of(error: BootConfigError) -> ErrorCode {
    match error {
        BootConfigError::InvalidPartition => BOOT_CONFIG_VEER_INVALID_PARTITION,
        BootConfigError::InvalidStatus => BOOT_CONFIG_VEER_INVALID_STATUS,
        BootConfigError::StorageError => BOOT_CONFIG_VEER_STORAGE_ERROR,
        BootConfigError::ReadFailed => BOOT_CONFIG_VEER_READ_FAILED,
        BootConfigError::WriteFailed => BOOT_CONFIG_VEER_WRITE_FAILED,
        BootConfigError::Unknown => BOOT_CONFIG_VEER_UNKNOWN,
    }
}

/// The error that a client reports for a nonzero status.
///
/// Every other status is [`BootConfigError::Unknown`]. That covers a request
/// that was not permitted, a malformed request, and any status this client
/// does not know, because `BootConfigError` has no variant for them.
pub fn error_of(status: ErrorCode) -> BootConfigError {
    const ERRORS: [(ErrorCode, BootConfigError); 5] = [
        (
            BOOT_CONFIG_VEER_INVALID_PARTITION,
            BootConfigError::InvalidPartition,
        ),
        (
            BOOT_CONFIG_VEER_INVALID_STATUS,
            BootConfigError::InvalidStatus,
        ),
        (
            BOOT_CONFIG_VEER_STORAGE_ERROR,
            BootConfigError::StorageError,
        ),
        (BOOT_CONFIG_VEER_READ_FAILED, BootConfigError::ReadFailed),
        (BOOT_CONFIG_VEER_WRITE_FAILED, BootConfigError::WriteFailed),
    ];
    ERRORS
        .iter()
        .find(|(code, _)| *code == status)
        .map_or(BootConfigError::Unknown, |(_, error)| *error)
}

/// The word of a [`PartitionId`].
pub fn partition_word(partition: PartitionId) -> u32 {
    match partition {
        PartitionId::None => 0,
        PartitionId::A => 1,
        PartitionId::B => 2,
        PartitionId::Staging => 3,
    }
}

/// The [`PartitionId`] of a word, or `None` if the word is not one.
///
/// This accepts staging, which `PartitionId::try_from` does not, because the
/// trait's operations take any `PartitionId`.
pub fn partition_of(word: u32) -> Option<PartitionId> {
    match word {
        0 => Some(PartitionId::None),
        1 => Some(PartitionId::A),
        2 => Some(PartitionId::B),
        3 => Some(PartitionId::Staging),
        _ => None,
    }
}

/// The word of a [`PartitionStatus`].
pub fn status_word(status: PartitionStatus) -> u32 {
    match status {
        PartitionStatus::Invalid => 0,
        PartitionStatus::Valid => 1,
        PartitionStatus::BootFailed => 2,
        PartitionStatus::BootSuccessful => 3,
    }
}

/// The [`PartitionStatus`] of a word, or `None` if the word is not one.
pub fn status_of_word(word: u32) -> Option<PartitionStatus> {
    u16::try_from(word)
        .ok()
        .and_then(|word| PartitionStatus::try_from(word).ok())
}

/// The bool of a word, or `None` if the word is neither 0 nor 1.
pub fn flag_of(word: u32) -> Option<bool> {
    match word {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// The length of a request or reply's opcode or status word.
pub const WORD_LEN: usize = core::mem::size_of::<u32>();

/// The length of the longest request: an opcode and two words.
pub const MAX_REQUEST_LEN: usize = 3 * WORD_LEN;

/// The length of the longest reply: a status and one word.
pub const MAX_REPLY_LEN: usize = 2 * WORD_LEN;

/// A request whose length is not the operation's.
pub const BAD_LEN: ErrorCode = error::IPC_ERROR_BAD_REQ_LEN;

/// A request whose opcode is not one of the protocol's.
pub const UNKNOWN_OP: ErrorCode = error::IPC_ERROR_UNKNOWN_OP;
