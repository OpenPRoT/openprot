// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! A scripted device for the unit tests. A test lists the accesses it
//! expects from the Recovery Agent, in order, with the response of each read.

use std::collections::VecDeque;

use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, DeviceStatus, FifoEntryCount, FifoRegionType, FifoReset, FifoSize,
    FifoStatusBits, HeartbeatPeriod, MaxResponseTime, MaxTransferSize, ProtCap, ProtocolError,
    ReportedState,
};
use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};
use util_io::{ByteReadError, ByteSource};
use zerocopy::IntoBytes;

use crate::RegisterAccess;

/// The transport lost the device during the access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusFault;

impl core::fmt::Display for BusFault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("bus fault")
    }
}

/// An access the test expects from the Recovery Agent.
#[derive(Debug, Clone)]
pub enum ExpectedRegisterAccess {
    /// A read of the command, and the bytes of the response the device
    /// returns.
    Read(RecoveryCommand, Vec<u8>),
    /// A write to the command, and the bytes the test expects the Recovery
    /// Agent to write.
    Write(RecoveryCommand, Vec<u8>),
    /// An access to the command that fails with [`BusFault`].
    BusFault(RecoveryCommand),
}

/// Serves the accesses of a test in the order the test lists them.
///
/// An access the test did not list next fails the test.
pub struct ScriptedDevice {
    expected: VecDeque<ExpectedRegisterAccess>,
}

impl ScriptedDevice {
    pub fn new(expected: impl IntoIterator<Item = ExpectedRegisterAccess>) -> Self {
        Self {
            expected: expected.into_iter().collect(),
        }
    }

    /// Fails the test if the Recovery Agent skipped an access the test
    /// listed.
    pub fn assert_done(&self) {
        assert!(
            self.expected.is_empty(),
            "accesses left: {:?}",
            self.expected
        );
    }

    fn next(&mut self, command: RecoveryCommand) -> ExpectedRegisterAccess {
        let expected = self
            .expected
            .pop_front()
            .expect("the test lists no further access");
        let listed = match &expected {
            ExpectedRegisterAccess::Read(listed, _)
            | ExpectedRegisterAccess::Write(listed, _)
            | ExpectedRegisterAccess::BusFault(listed) => *listed,
        };
        assert_eq!(
            command, listed,
            "the Recovery Agent accessed another command"
        );
        expected
    }
}

impl RegisterAccess for ScriptedDevice {
    type Error = BusFault;

    // `ScriptedDevice` models no transport, and `write` compares `bytes`
    // with the script at any length.
    const MAX_WRITE_PAYLOAD_BYTES: usize = usize::MAX;

    fn write(&mut self, command: RecoveryCommand, bytes: &[u8]) -> Result<(), BusFault> {
        match self.next(command) {
            ExpectedRegisterAccess::Write(_, expected) => {
                assert_eq!(
                    bytes, expected,
                    "the Recovery Agent wrote other bytes to {command:?}"
                );
                Ok(())
            }
            ExpectedRegisterAccess::Read(..) => {
                panic!("the test lists a read of {command:?}, not a write")
            }
            ExpectedRegisterAccess::BusFault(_) => Err(BusFault),
        }
    }

    fn read<T>(
        &mut self,
        command: RecoveryCommand,
        parse: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, BusFault> {
        match self.next(command) {
            ExpectedRegisterAccess::Read(_, response) => Ok(parse(&response)),
            ExpectedRegisterAccess::Write(..) => {
                panic!("the test lists a write of {command:?}, not a read")
            }
            ExpectedRegisterAccess::BusFault(_) => Err(BusFault),
        }
    }
}

/// An image in RAM. A read past the end returns
/// [`ByteReadError::OutOfRange`].
pub struct VecImage(pub Vec<u8>);

impl ByteSource for VecImage {
    fn len(&self) -> u64 {
        u64::try_from(self.0.len()).unwrap_or(u64::MAX)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ByteReadError> {
        let start = usize::try_from(offset).map_err(|_| ByteReadError::OutOfRange)?;
        let bytes = start
            .checked_add(buf.len())
            .and_then(|end| self.0.get(start..end))
            .ok_or(ByteReadError::OutOfRange)?;
        buf.copy_from_slice(bytes);
        Ok(())
    }
}

/// An image of `len_bytes` bytes whose storage fails every read.
pub struct BrokenImage {
    pub len_bytes: u64,
}

impl ByteSource for BrokenImage {
    fn len(&self) -> u64 {
        self.len_bytes
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> Result<(), ByteReadError> {
        Err(ByteReadError::Storage)
    }
}

/// The CMS count of each `PROT_CAP` from [`prot_cap_with_response_time`].
/// The Recovery Agent does not read the CMS count, so any count works.
const TEST_CMS_COUNT: u8 = 1;

/// The maximum response time in each `PROT_CAP` from
/// [`prot_cap_with_test_defaults`]. The `RecoverySequence` tests compare
/// `RecoverySequence::max_response_time` after the read of such a `PROT_CAP`
/// with `TEST_MAX_RESPONSE_TIME`, so any exponent works.
pub const TEST_MAX_RESPONSE_TIME: MaxResponseTime = MaxResponseTime { exponent: 0 };

/// A `PROT_CAP` that advertises `capabilities` and holds a fixed test value
/// in every other field.
pub fn prot_cap_with_test_defaults(capabilities: Capabilities) -> ProtCap {
    prot_cap_with_response_time(capabilities, TEST_MAX_RESPONSE_TIME)
}

/// A `PROT_CAP` that advertises `capabilities` and `max_response_time` and
/// holds a fixed test value in every other field.
pub fn prot_cap_with_response_time(
    capabilities: Capabilities,
    max_response_time: MaxResponseTime,
) -> ProtCap {
    ProtCap::new(
        capabilities,
        TEST_CMS_COUNT,
        max_response_time,
        HeartbeatPeriod::NOT_SUPPORTED,
    )
}

/// A read of `DEVICE_STATUS` with the state and the reason code of
/// `reported`, `error` in the protocol error field, and the other fields of
/// [`DeviceStatus::status_pending`].
pub fn device_status(reported: ReportedState, error: ProtocolError) -> ExpectedRegisterAccess {
    let mut status = DeviceStatus::status_pending();
    status.set_device_status(reported);
    status.set_protocol_error(error);
    ExpectedRegisterAccess::Read(RecoveryCommand::DeviceStatus, status.as_bytes().to_vec())
}

/// A `PROT_CAP` read of `capabilities`.
pub fn prot_cap_read(capabilities: Capabilities) -> ExpectedRegisterAccess {
    ExpectedRegisterAccess::Read(
        RecoveryCommand::ProtCap,
        prot_cap_with_test_defaults(capabilities)
            .as_bytes()
            .to_vec(),
    )
}

/// [`device_status`] of `reported` without a protocol error.
pub fn device_status_no_error(reported: ReportedState) -> ExpectedRegisterAccess {
    device_status(reported, ProtocolError::NoProtocolError)
}

/// The FIFO size the scripted device reports.
pub const FIFO_SIZE_ENTRY_COUNT: u32 = 16;

/// The empty bit of the `INDIRECT_FIFO_STATUS` status byte that the scripted
/// device reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FifoFill {
    /// The empty bit is set.
    Empty,
    /// The empty bit is clear, so the FIFO holds entries the Device has not
    /// read yet.
    NotEmpty,
}

impl FifoFill {
    /// The status byte bits for `self`. `FifoStatusBits::empty()` is the
    /// bitflags value with no bit set, which here means a FIFO that is not
    /// empty.
    const fn status_bits(self) -> FifoStatusBits {
        match self {
            Self::Empty => FifoStatusBits::EMPTY,
            Self::NotEmpty => FifoStatusBits::empty(),
        }
    }
}

/// A FIFO size of `entry_count` entries.
pub const fn fifo_size(entry_count: u32) -> FifoSize {
    FifoSize {
        entry_count: FifoEntryCount::new(entry_count),
    }
}

/// A max transfer size of `entry_count` entries.
pub const fn max_transfer_size(entry_count: u32) -> MaxTransferSize {
    MaxTransferSize {
        entry_count: FifoEntryCount::new(entry_count),
    }
}

/// A read of `INDIRECT_FIFO_STATUS` with the empty bit from `fill`, the region
/// type, the FIFO size and the max transfer size as given, and both indices
/// at 0.
///
/// The push refusal tests need region types other than code and a max
/// transfer size of 0 or above the usable capacity.
/// `IndirectFifoStatus::code_region` builds only a code region and refuses
/// those sizes, so `indirect_fifo_status_with` writes the bytes itself.
pub fn indirect_fifo_status_with(
    fill: FifoFill,
    region: FifoRegionType,
    fifo_size: FifoSize,
    max_transfer_size: MaxTransferSize,
) -> ExpectedRegisterAccess {
    // The status byte, the region type and 2 reserved bytes, then the write
    // index, the read index, the FIFO size and the max transfer size, each a
    // little-endian u32.
    let mut bytes = vec![fill.status_bits().bits(), region as u8, 0, 0];
    let write_index = 0u32;
    let read_index = 0u32;
    for field in [
        write_index,
        read_index,
        fifo_size.entry_count.get(),
        max_transfer_size.entry_count.get(),
    ] {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
    ExpectedRegisterAccess::Read(RecoveryCommand::IndirectFifoStatus, bytes)
}

/// `INDIRECT_FIFO_CTRL` bytes: the CMS in byte 0, the reset byte, then the
/// image size in entries, little endian.
pub fn indirect_fifo_ctrl_bytes(
    cms: ComponentMemorySpace,
    reset: FifoReset,
    image_size: u32,
) -> Vec<u8> {
    let mut bytes = vec![cms.get(), reset as u8];
    bytes.extend_from_slice(&image_size.to_le_bytes());
    bytes
}
