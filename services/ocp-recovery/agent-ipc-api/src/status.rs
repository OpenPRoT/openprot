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
    /// The frame stores `count` in little-endian byte order on every target.
    pub const fn new(count: u32) -> Self {
        Self(U32::new(count))
    }

    /// The count in the byte order of the target.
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
    /// the downstream device.
    RegisterResponse = 2,
    /// The downstream device reported a protocol error in `DEVICE_STATUS`
    /// after a write, so the downstream device refused the write.
    Protocol = 3,
    /// The downstream device does not set a `PROT_CAP` bit that the sequence
    /// requires.
    MissingCapabilities = 4,
    /// The image source has no image for the index that the downstream
    /// device requested.
    NoImageForIndex = 5,
    /// The image source has the requested image, and the push refuses the
    /// size of the image.
    ImageSize = 6,
    /// The downstream device requested an image after as many activations as
    /// the activation limit allows.
    ActivationLimit = 7,
    /// `INDIRECT_FIFO_CTRL` read back another CMS or another image size than
    /// the Recovery Agent wrote.
    FifoCtrlReadback = 8,
    /// `INDIRECT_FIFO_STATUS` reported a region type the Recovery Agent does
    /// not write, or a max transfer size or a FIFO size that no chunk fits.
    /// When `RecoveryAgentBoardParameters::chunk_cap` is
    /// `FifoChunkCap::FifoSize`, each chunk fills the FIFO, so the push also
    /// ends with `FifoStatus` when the rest of the image is not a whole
    /// multiple of the FIFO size.
    FifoStatus = 9,
    /// The scratch buffer of the Recovery Agent process is smaller than 1
    /// chunk.
    ScratchTooShort = 10,
    /// The image source failed a read.
    ImageRead = 11,
    /// The `RECOVERY_CTRL` write with the activation failed, or the
    /// `DEVICE_STATUS` read after that write failed. The downstream device
    /// may have applied the activation write and be booting the pushed
    /// image.
    RegisterAtActivation = 12,
    /// The Recovery Agent ended the sequence with
    /// `SequenceError::Inconsistent`, which means a bug in the sequence code
    /// of the Recovery Agent.
    Inconsistent = 13,
}

/// How the sequence ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndState {
    /// `DEVICE_STATUS` read `DeviceHealthy` or `RunningRecoveryImage` before
    /// the downstream device requested an image.
    DeviceHealthy,
    /// After an activation, `RECOVERY_STATUS` read `RecoverySuccessful`, or
    /// `DEVICE_STATUS` read `DeviceHealthy` or `RunningRecoveryImage`.
    Recovered,
    /// `RECOVERY_STATUS` read a failure state after an activation.
    Failed {
        /// The failure state of `RECOVERY_STATUS`.
        state: DeviceRecoveryStatus,
        /// The image the failure state refers to.
        image: RecoveryImageIndex,
    },
    /// `DEVICE_STATUS` read `BootFailure` or `FatalError`.
    DeviceFailed {
        /// The state of `DEVICE_STATUS`.
        state: DeviceState,
        /// The reason code of `DEVICE_STATUS`.
        reason: RecoveryReasonCode,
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
    /// the sequence. `RepeatLimit` carries the cause of the failed step. The
    /// status stays until the next `Start` or `Stop` request.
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
    Recovered = 6,
    Failed = 7,
    DeviceFailed = 8,
    Error = 9,
}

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
    #[must_use]
    pub fn encode(&self) -> [u8; Self::WIRE_LEN] {
        let unused = RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED;
        let (tag, detail, image, reason) = match self.status {
            AgentStatus::NoSequence => (StatusTag::NoSequence, 0, 0, unused),
            AgentStatus::Running => (StatusTag::Running, 0, 0, unused),
            AgentStatus::Repeating(cause) => (StatusTag::Repeating, cause as u8, 0, unused),
            AgentStatus::RepeatLimit(cause) => (StatusTag::RepeatLimit, cause as u8, 0, unused),
            AgentStatus::Ended(EndState::DeviceHealthy) => (StatusTag::DeviceHealthy, 0, 0, unused),
            AgentStatus::Ended(EndState::Recovered) => (StatusTag::Recovered, 0, 0, unused),
            AgentStatus::Ended(EndState::Failed { state, image }) => {
                (StatusTag::Failed, state as u8, image.get(), unused)
            }
            AgentStatus::Ended(EndState::DeviceFailed { state, reason }) => {
                (StatusTag::DeviceFailed, state as u8, 0, reason)
            }
            AgentStatus::Ended(EndState::Error(cause)) => {
                (StatusTag::Error, cause as u8, 0, unused)
            }
        };
        // `transmute!` checks at build time that the layout has `WIRE_LEN`
        // bytes, so the encoder has no copy that can panic.
        zerocopy::transmute!(StatusWire {
            activated: self.activated,
            reason,
            tag,
            detail,
            image,
        })
    }

    /// Decodes `bytes`, and ignores the fields the tag does not use.
    ///
    /// `decode` checks that each field has a defined value and does not check
    /// whether the sequence can report the combination, so `Failed` with the
    /// recovery state `RecoverySuccessful` decodes.
    ///
    /// # Errors
    ///
    /// `decode` returns [`MalformedFrame::Length`] when `bytes` has a length
    /// other than [`StatusPayload::WIRE_LEN`], and
    /// [`MalformedFrame::UndefinedValue`] for an undefined tag, a `detail`
    /// byte that the tag does not define or an image index above
    /// [`RecoveryImageIndex::MAX`].
    pub fn decode(bytes: &[u8]) -> Result<Self, MalformedFrame> {
        let wire = StatusWire::try_read_from_bytes(bytes)?;
        let status = match wire.tag {
            StatusTag::NoSequence => AgentStatus::NoSequence,
            StatusTag::Running => AgentStatus::Running,
            StatusTag::Repeating => AgentStatus::Repeating(decode_byte(wire.detail)?),
            StatusTag::RepeatLimit => AgentStatus::RepeatLimit(decode_byte(wire.detail)?),
            StatusTag::DeviceHealthy => AgentStatus::Ended(EndState::DeviceHealthy),
            StatusTag::Recovered => AgentStatus::Ended(EndState::Recovered),
            StatusTag::Failed => AgentStatus::Ended(EndState::Failed {
                state: decode_byte(wire.detail)?,
                image: RecoveryImageIndex::new(wire.image).ok_or(MalformedFrame::UndefinedValue)?,
            }),
            StatusTag::DeviceFailed => AgentStatus::Ended(EndState::DeviceFailed {
                state: decode_byte(wire.detail)?,
                reason: wire.reason,
            }),
            StatusTag::Error => AgentStatus::Ended(EndState::Error(decode_byte(wire.detail)?)),
        };
        Ok(Self {
            activated: wire.activated,
            status,
        })
    }
}

/// The value of the `#[repr(u8)]` enum `T` that `byte` encodes. The const
/// assert refuses a `T` of another size at compile time, so the read can only
/// fail with [`MalformedFrame::UndefinedValue`].
fn decode_byte<T: TryFromBytes + KnownLayout + Immutable>(byte: u8) -> Result<T, MalformedFrame> {
    const { assert!(size_of::<T>() == size_of::<u8>()) };
    Ok(T::try_read_from_bytes(&[byte])?)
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
        let image = RecoveryImageIndex::new(RecoveryImageIndex::MAX)
            .expect("RecoveryImageIndex::MAX is a valid index");
        let reason = RecoveryReasonCode::spec(RecoveryReason::GenericHardwareError);
        for status in [
            AgentStatus::NoSequence,
            AgentStatus::Running,
            AgentStatus::Repeating(ErrorCause::ImageRead),
            AgentStatus::RepeatLimit(ErrorCause::ScratchTooShort),
            AgentStatus::Ended(EndState::DeviceHealthy),
            AgentStatus::Ended(EndState::Recovered),
            AgentStatus::Ended(EndState::Failed {
                state: DeviceRecoveryStatus::RecoveryImageAuthenticationError,
                image,
            }),
            AgentStatus::Ended(EndState::DeviceFailed {
                state: DeviceState::BootFailure,
                reason,
            }),
            AgentStatus::Ended(EndState::Error(ErrorCause::ActivationLimit)),
        ] {
            let sent = payload(status);
            assert_eq!(StatusPayload::decode(&sent.encode()), Ok(sent));
        }
    }

    /// Pins each row of the tag table in the crate docs.
    #[test]
    fn each_status_encodes_the_tag_of_the_table() {
        let image = RecoveryImageIndex::new(0).expect("index 0 is a valid RecoveryImageIndex");
        let cause = ErrorCause::ImageRead;
        let rows = [
            (AgentStatus::NoSequence, 1),
            (AgentStatus::Running, 2),
            (AgentStatus::Repeating(cause), 3),
            (AgentStatus::RepeatLimit(cause), 4),
            (AgentStatus::Ended(EndState::DeviceHealthy), 5),
            (AgentStatus::Ended(EndState::Recovered), 6),
            (
                AgentStatus::Ended(EndState::Failed {
                    state: DeviceRecoveryStatus::RecoveryFailed,
                    image,
                }),
                7,
            ),
            (
                AgentStatus::Ended(EndState::DeviceFailed {
                    state: DeviceState::FatalError,
                    reason: RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
                }),
                8,
            ),
            (AgentStatus::Ended(EndState::Error(cause)), 9),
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
            (ErrorCause::NoImageForIndex, 5),
            (ErrorCause::ImageSize, 6),
            (ErrorCause::ActivationLimit, 7),
            (ErrorCause::FifoCtrlReadback, 8),
            (ErrorCause::FifoStatus, 9),
            (ErrorCause::ScratchTooShort, 10),
            (ErrorCause::ImageRead, 11),
            (ErrorCause::RegisterAtActivation, 12),
            (ErrorCause::Inconsistent, 13),
        ];
        for (cause, value) in values {
            assert_eq!(cause as u8, value, "{cause:?}");
        }
    }

    #[test]
    fn a_status_encodes_count_reason_tag_detail_and_image() {
        let bytes = payload(AgentStatus::Ended(EndState::Failed {
            state: DeviceRecoveryStatus::RecoveryImageAuthenticationError,
            image: RecoveryImageIndex::new(3).expect("index 3 is a valid RecoveryImageIndex"),
        }))
        .encode();
        assert_eq!(bytes, [0x02, 0x01, 0, 0, 0, 0, 7, 0xd, 3]);
    }

    #[test]
    fn a_device_failure_encodes_the_reason_code_and_the_device_state() {
        let bytes = payload(AgentStatus::Ended(EndState::DeviceFailed {
            state: DeviceState::BootFailure,
            reason: RecoveryReasonCode::vendor_unique(RecoveryReasonCode::VENDOR_UNIQUE_FIRST)
                .expect("VENDOR_UNIQUE_FIRST is a vendor unique reason code"),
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
    fn decode_refuses_a_short_or_a_long_frame() {
        let bytes = payload(AgentStatus::Running).encode();
        assert_eq!(
            StatusPayload::decode(&bytes[1..]),
            Err(MalformedFrame::Length(StatusPayload::WIRE_LEN - 1))
        );
        let long = [bytes.as_slice(), &[0]].concat();
        assert_eq!(
            StatusPayload::decode(&long),
            Err(MalformedFrame::Length(StatusPayload::WIRE_LEN + 1))
        );
    }

    #[test]
    fn decode_refuses_an_undefined_tag_detail_or_image() {
        let tag = offset_of!(StatusWire, tag);
        let detail = offset_of!(StatusWire, detail);
        let image = offset_of!(StatusWire, image);
        let failed = payload(AgentStatus::Ended(EndState::Failed {
            state: DeviceRecoveryStatus::RecoveryFailed,
            image: RecoveryImageIndex::new(0).expect("index 0 is a valid RecoveryImageIndex"),
        }))
        .encode();
        let repeating = payload(AgentStatus::Repeating(ErrorCause::ImageRead)).encode();
        let cases = [
            (failed, tag, 0),
            (failed, tag, StatusTag::Error as u8 + 1),
            // `DeviceRecoveryStatus` defines no state between 0x3 and 0xc.
            (failed, detail, 0x4),
            (failed, image, RecoveryImageIndex::MAX + 1),
            (repeating, detail, 0),
            (repeating, detail, ErrorCause::Inconsistent as u8 + 1),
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
