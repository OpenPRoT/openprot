// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use openprot_ocp_recovery_api::regs::{
    DeviceRecoveryStatus, DeviceState, RecoveryImageIndex, RecoveryReasonCode,
};
use zerocopy::little_endian::U32;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, TryFromBytes};

use crate::MalformedFrame;

/// The count of images the Recovery Agent activated in the sequence since
/// the last `Start` request.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct ActivatedImages(U32);

impl ActivatedImages {
    /// Wraps `count` for the wire.
    pub const fn new(count: u32) -> Self {
        Self(U32::new(count))
    }

    /// The count as a `u32`, decoded from the little-endian bytes of the
    /// wire.
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

/// Why a step of the Recovery Agent sequence failed, without the error of the
/// transport, which only the Recovery Agent process can read. The values
/// start at 1, for the reason the [crate docs](crate) give.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub enum ErrorCause {
    /// The transport failed a register access.
    RegisterAccess = 1,
    /// The access completed, and the Recovery Agent refused the response of
    /// the downstream Device.
    RegisterResponse = 2,
    /// The downstream Device reported a protocol error in `DEVICE_STATUS`
    /// after a write, so the downstream Device refused the write.
    Protocol = 3,
    /// The downstream Device does not set a `PROT_CAP` bit that the sequence
    /// requires.
    MissingCapabilities = 4,
    /// The downstream Device requested an image that the image source does
    /// not hold.
    ImageNotHeld = 5,
    /// The image source holds the requested image, and the push refuses the
    /// size of the image.
    ImageSize = 6,
    /// The downstream Device requested an image after as many activations as
    /// the image limit allows.
    ImageLimit = 7,
    /// `INDIRECT_FIFO_CTRL` read back another CMS or another image size than
    /// the Recovery Agent wrote.
    IndirectFifoCtrlReadback = 8,
    /// `INDIRECT_FIFO_STATUS` reported a region type the Recovery Agent does
    /// not write, or a max transfer size or a FIFO size that no chunk fits.
    /// When `BoardParameters::chunk_cap` is `FifoChunkCap::FifoSize`, each
    /// chunk fills the FIFO, so the push also ends with `IndirectFifoStatus`
    /// when the rest of the image is not a whole multiple of the FIFO size.
    IndirectFifoStatus = 9,
    /// The scratch buffer of the Recovery Agent process holds less than 1
    /// chunk.
    ScratchTooShort = 10,
    /// The image source failed a read.
    ImageRead = 11,
}

/// How the sequence ended.
///
/// A successful end state names the register value that ended the sequence.
/// [`StatusPayload::activated`] tells whether the sequence pushed and
/// activated an image before the downstream Device reported the register value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndState {
    /// `DEVICE_STATUS` read `DeviceHealthy` (0x1) after an activation, or
    /// before the downstream Device requested an image.
    DeviceHealthy,
    /// `RECOVERY_STATUS` read `RecoverySuccessful` (0x3) after an activation.
    RecoverySuccessful,
    /// `DEVICE_STATUS` read `RunningRecoveryImage` (0x5) after an activation,
    /// or before the downstream Device requested an image.
    RunningRecoveryImage,
    /// `RECOVERY_STATUS` read a failure state after an activation.
    Failed {
        /// The failure state of `RECOVERY_STATUS`.
        device_recovery_status: DeviceRecoveryStatus,
        /// The image the failure state refers to.
        recovery_image_index: RecoveryImageIndex,
    },
    /// `DEVICE_STATUS` read `BootFailure` or `FatalError`.
    DeviceFailed {
        /// The state of `DEVICE_STATUS`.
        device_status: DeviceState,
        /// The reason code of `DEVICE_STATUS`.
        recovery_reason_code: RecoveryReasonCode,
    },
    /// A step failed with an error that ends the sequence.
    Error(ErrorCause),
}

/// The status of the sequence in the Recovery Agent process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStatus {
    /// No sequence exists: the Recovery Agent process has received no
    /// `Start` request, or `Stop` was the later of the last `Start` and the
    /// last `Stop` request.
    NoSequence,
    /// The sequence runs: a `Start` request started the sequence and no step
    /// has run yet, or the last step succeeded and the sequence has not
    /// ended.
    Running,
    /// The last step failed, and the next step repeats the failed step.
    Repeating(ErrorCause),
    /// A step failed without a register access after the repeats that the
    /// Recovery Agent process allows, so the Recovery Agent process stopped
    /// the sequence. The count of failed steps does not restart when the
    /// cause changes from `ScratchTooShort` to `ImageRead` or back, and
    /// `RepeatLimit` carries the cause of the last failed step. The status
    /// stays until the next `Start` or `Stop` request.
    RepeatLimit(ErrorCause),
    /// The sequence ended, and the Recovery Agent process makes no further
    /// register access for the sequence. The status stays until the next
    /// `Start` or `Stop` request.
    Ended(EndState),
}

/// The status of the sequence and the count of activated images, as each
/// response carries them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusPayload {
    /// The count of images the current sequence activated. A `Start` or
    /// `Stop` request sets the count to 0.
    pub activated: ActivatedImages,
    /// The state of the current sequence, or `NoSequence` before the first
    /// `Start` request and after a `Stop` request.
    pub status: AgentStatus,
}

/// The status tag, whose values and fields the table in the
/// [crate docs](crate) lists.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
enum StatusTag {
    NoSequence = 1,
    Running = 2,
    Repeating = 3,
    RepeatLimit = 4,
    DeviceHealthy = 5,
    RecoverySuccessful = 6,
    Failed = 7,
    DeviceFailed = 8,
    Error = 9,
    RunningRecoveryImage = 10,
}

/// The first tag byte that no [`StatusTag`] value uses. A patch that adds a
/// tag after `RunningRecoveryImage` changes `FIRST_UNDEFINED_TAG` to the byte
/// after the new tag.
#[cfg(test)]
const FIRST_UNDEFINED_TAG: u8 = StatusTag::RunningRecoveryImage as u8 + 1;

/// The bytes of a [`StatusPayload`], in the layout of the
/// [crate docs](crate).
#[repr(C)]
#[derive(Debug, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
struct StatusWire {
    activated: ActivatedImages,
    reason: RecoveryReasonCode,
    tag: StatusTag,
    detail: u8,
    image: u8,
}

impl StatusPayload {
    /// The length of the status layout in the [crate docs](crate).
    /// [`StatusPayload::decode`] refuses a status of any other length.
    pub const WIRE_LEN: usize = size_of::<StatusWire>();

    /// Writes each multi-byte field little-endian, and 0 to each field the
    /// tag does not use.
    pub fn encode(&self) -> [u8; Self::WIRE_LEN] {
        let unused = RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED;
        let (tag, detail, image, reason) = match self.status {
            AgentStatus::NoSequence => (StatusTag::NoSequence, 0, 0, unused),
            AgentStatus::Running => (StatusTag::Running, 0, 0, unused),
            AgentStatus::Repeating(cause) => (StatusTag::Repeating, cause as u8, 0, unused),
            AgentStatus::RepeatLimit(cause) => (StatusTag::RepeatLimit, cause as u8, 0, unused),
            AgentStatus::Ended(EndState::DeviceHealthy) => (StatusTag::DeviceHealthy, 0, 0, unused),
            AgentStatus::Ended(EndState::RecoverySuccessful) => {
                (StatusTag::RecoverySuccessful, 0, 0, unused)
            }
            AgentStatus::Ended(EndState::RunningRecoveryImage) => {
                (StatusTag::RunningRecoveryImage, 0, 0, unused)
            }
            AgentStatus::Ended(EndState::Failed {
                device_recovery_status,
                recovery_image_index,
            }) => (
                StatusTag::Failed,
                device_recovery_status as u8,
                recovery_image_index.get(),
                unused,
            ),
            AgentStatus::Ended(EndState::DeviceFailed {
                device_status,
                recovery_reason_code,
            }) => (
                StatusTag::DeviceFailed,
                device_status as u8,
                0,
                recovery_reason_code,
            ),
            AgentStatus::Ended(EndState::Error(cause)) => {
                (StatusTag::Error, cause as u8, 0, unused)
            }
        };
        let wire = StatusWire {
            activated: self.activated,
            reason,
            tag,
            detail,
            image,
        };
        let mut bytes = [0; Self::WIRE_LEN];
        bytes.copy_from_slice(wire.as_bytes());
        bytes
    }

    /// Decodes `bytes`, and ignores the fields the tag does not use.
    ///
    /// `decode` checks that each field holds a defined value and does not check
    /// whether the sequence can report the combination, so `Failed` with the
    /// Device recovery status `RecoverySuccessful` decodes.
    ///
    /// # Errors
    ///
    /// `decode` returns [`MalformedFrame::Length`] when `bytes` does not hold
    /// [`StatusPayload::WIRE_LEN`] bytes, and
    /// [`MalformedFrame::UndefinedValue`] for an undefined tag, a `detail`
    /// byte that the tag does not define or an image index above
    /// [`RecoveryImageIndex::MAX`].
    pub fn decode(bytes: &[u8]) -> Result<Self, MalformedFrame> {
        if bytes.len() != Self::WIRE_LEN {
            return Err(MalformedFrame::Length(bytes.len()));
        }
        let wire =
            StatusWire::try_read_from_bytes(bytes).map_err(|_| MalformedFrame::UndefinedValue)?;
        let status = match wire.tag {
            StatusTag::NoSequence => AgentStatus::NoSequence,
            StatusTag::Running => AgentStatus::Running,
            StatusTag::Repeating => AgentStatus::Repeating(decode_byte(wire.detail)?),
            StatusTag::RepeatLimit => AgentStatus::RepeatLimit(decode_byte(wire.detail)?),
            StatusTag::DeviceHealthy => AgentStatus::Ended(EndState::DeviceHealthy),
            StatusTag::RecoverySuccessful => AgentStatus::Ended(EndState::RecoverySuccessful),
            StatusTag::RunningRecoveryImage => AgentStatus::Ended(EndState::RunningRecoveryImage),
            StatusTag::Failed => AgentStatus::Ended(EndState::Failed {
                device_recovery_status: decode_byte(wire.detail)?,
                recovery_image_index: RecoveryImageIndex::new(wire.image)
                    .ok_or(MalformedFrame::UndefinedValue)?,
            }),
            StatusTag::DeviceFailed => AgentStatus::Ended(EndState::DeviceFailed {
                device_status: decode_byte(wire.detail)?,
                recovery_reason_code: wire.reason,
            }),
            StatusTag::Error => AgentStatus::Ended(EndState::Error(decode_byte(wire.detail)?)),
        };
        Ok(Self {
            activated: wire.activated,
            status,
        })
    }
}

/// The value of the `#[repr(u8)]` enum `T` that `byte` holds.
fn decode_byte<T: TryFromBytes + KnownLayout + Immutable>(byte: u8) -> Result<T, MalformedFrame> {
    T::try_read_from_bytes(&[byte]).map_err(|_| MalformedFrame::UndefinedValue)
}

#[cfg(test)]
mod tests {
    use core::mem::offset_of;

    use openprot_ocp_recovery_api::regs::RecoveryReason;

    use super::*;

    /// The count of activated images in each test payload. The value needs 2
    /// bytes, so swapped bytes change the decoded count.
    const ACTIVATED: u32 = 0x0102;

    fn payload(status: AgentStatus) -> StatusPayload {
        StatusPayload {
            activated: ActivatedImages::new(ACTIVATED),
            status,
        }
    }

    #[test]
    fn each_status_and_each_end_state_decodes_to_the_status_it_encodes() {
        let recovery_image_index = RecoveryImageIndex::new(RecoveryImageIndex::MAX).unwrap();
        let recovery_reason_code = RecoveryReasonCode::spec(RecoveryReason::GenericHardwareError);
        for status in [
            AgentStatus::NoSequence,
            AgentStatus::Running,
            AgentStatus::Repeating(ErrorCause::ImageRead),
            AgentStatus::RepeatLimit(ErrorCause::ScratchTooShort),
            AgentStatus::Ended(EndState::DeviceHealthy),
            AgentStatus::Ended(EndState::RecoverySuccessful),
            AgentStatus::Ended(EndState::RunningRecoveryImage),
            AgentStatus::Ended(EndState::Failed {
                device_recovery_status: DeviceRecoveryStatus::RecoveryImageAuthenticationError,
                recovery_image_index,
            }),
            AgentStatus::Ended(EndState::DeviceFailed {
                device_status: DeviceState::BootFailure,
                recovery_reason_code,
            }),
            AgentStatus::Ended(EndState::Error(ErrorCause::ImageLimit)),
        ] {
            let sent = payload(status);
            assert_eq!(StatusPayload::decode(&sent.encode()), Ok(sent));
        }
    }

    /// Pins each row of the tag table in the crate docs.
    #[test]
    fn each_status_encodes_the_tag_of_the_table() {
        let recovery_image_index = RecoveryImageIndex::new(0).unwrap();
        let cause = ErrorCause::ImageRead;
        let rows = [
            (AgentStatus::NoSequence, 1),
            (AgentStatus::Running, 2),
            (AgentStatus::Repeating(cause), 3),
            (AgentStatus::RepeatLimit(cause), 4),
            (AgentStatus::Ended(EndState::DeviceHealthy), 5),
            (AgentStatus::Ended(EndState::RecoverySuccessful), 6),
            (
                AgentStatus::Ended(EndState::Failed {
                    device_recovery_status: DeviceRecoveryStatus::RecoveryFailed,
                    recovery_image_index,
                }),
                7,
            ),
            (
                AgentStatus::Ended(EndState::DeviceFailed {
                    device_status: DeviceState::FatalError,
                    recovery_reason_code: RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
                }),
                8,
            ),
            (AgentStatus::Ended(EndState::Error(cause)), 9),
            (AgentStatus::Ended(EndState::RunningRecoveryImage), 10),
        ];
        for (status, tag) in rows {
            assert_eq!(
                payload(status).encode()[offset_of!(StatusWire, tag)],
                tag,
                "{status:?}"
            );
        }
    }

    #[test]
    fn each_error_cause_keeps_the_wire_value() {
        let values = [
            (ErrorCause::RegisterAccess, 1),
            (ErrorCause::RegisterResponse, 2),
            (ErrorCause::Protocol, 3),
            (ErrorCause::MissingCapabilities, 4),
            (ErrorCause::ImageNotHeld, 5),
            (ErrorCause::ImageSize, 6),
            (ErrorCause::ImageLimit, 7),
            (ErrorCause::IndirectFifoCtrlReadback, 8),
            (ErrorCause::IndirectFifoStatus, 9),
            (ErrorCause::ScratchTooShort, 10),
            (ErrorCause::ImageRead, 11),
        ];
        for (cause, value) in values {
            assert_eq!(cause as u8, value, "{cause:?}");
        }
    }

    #[test]
    fn a_status_encodes_count_reason_tag_detail_and_image() {
        let bytes = payload(AgentStatus::Ended(EndState::Failed {
            device_recovery_status: DeviceRecoveryStatus::RecoveryImageAuthenticationError,
            recovery_image_index: RecoveryImageIndex::new(3).unwrap(),
        }))
        .encode();
        assert_eq!(bytes, [0x02, 0x01, 0, 0, 0, 0, 7, 0xd, 3]);
    }

    #[test]
    fn a_device_failure_encodes_the_reason_code_and_the_device_state() {
        let bytes = payload(AgentStatus::Ended(EndState::DeviceFailed {
            device_status: DeviceState::BootFailure,
            recovery_reason_code: RecoveryReasonCode::vendor_unique(
                RecoveryReasonCode::VENDOR_UNIQUE_FIRST,
            )
            .unwrap(),
        }))
        .encode();
        assert_eq!(bytes, [0x02, 0x01, 0, 0, 0x80, 0, 8, 0xe, 0]);
    }

    #[test]
    fn decode_ignores_the_fields_the_tag_does_not_use() {
        let mut bytes = payload(AgentStatus::Running).encode();
        let reason = offset_of!(StatusWire, reason);
        bytes[reason..reason + size_of::<RecoveryReasonCode>()].fill(u8::MAX);
        bytes[offset_of!(StatusWire, detail)] = u8::MAX;
        bytes[offset_of!(StatusWire, image)] = u8::MAX;
        assert_eq!(
            StatusPayload::decode(&bytes),
            Ok(payload(AgentStatus::Running))
        );
    }

    #[test]
    fn decode_refuses_another_length() {
        let bytes = payload(AgentStatus::Running).encode();
        assert_eq!(
            StatusPayload::decode(&bytes[1..]),
            Err(MalformedFrame::Length(StatusPayload::WIRE_LEN - 1))
        );
    }

    #[test]
    fn decode_refuses_an_undefined_tag_detail_or_image() {
        let tag = offset_of!(StatusWire, tag);
        let detail = offset_of!(StatusWire, detail);
        let image = offset_of!(StatusWire, image);
        let failed = payload(AgentStatus::Ended(EndState::Failed {
            device_recovery_status: DeviceRecoveryStatus::RecoveryFailed,
            recovery_image_index: RecoveryImageIndex::new(0).unwrap(),
        }))
        .encode();
        let repeating = payload(AgentStatus::Repeating(ErrorCause::ImageRead)).encode();
        let cases = [
            (failed, tag, 0),
            (failed, tag, FIRST_UNDEFINED_TAG),
            // `DeviceRecoveryStatus` defines no value between 0x3 and 0xc.
            (failed, detail, 0x4),
            (failed, image, RecoveryImageIndex::MAX + 1),
            (repeating, detail, 0),
            (repeating, detail, ErrorCause::ImageRead as u8 + 1),
        ];
        for (sent, field, value) in cases {
            let mut bytes = sent;
            bytes[field] = value;
            assert_eq!(
                StatusPayload::decode(&bytes),
                Err(MalformedFrame::UndefinedValue),
                "byte {field} = {value:#x}"
            );
        }
    }
}
