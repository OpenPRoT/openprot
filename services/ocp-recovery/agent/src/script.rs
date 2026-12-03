// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! A scripted device for the unit tests. A test lists the accesses it
//! expects from the Recovery Agent, in order, with the response of each read.

use std::collections::VecDeque;

use openprot_ocp_recovery_api::RecoveryCommand;
use util_io::{ByteReadError, ByteSource};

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
pub enum Expect {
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
    expected: VecDeque<Expect>,
}

impl ScriptedDevice {
    pub fn new(expected: impl IntoIterator<Item = Expect>) -> Self {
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

    fn next(&mut self, command: RecoveryCommand) -> Expect {
        let expected = self
            .expected
            .pop_front()
            .expect("the test lists no further access");
        let listed = match &expected {
            Expect::Read(listed, _) | Expect::Write(listed, _) | Expect::BusFault(listed) => {
                *listed
            }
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

    fn write(&mut self, command: RecoveryCommand, bytes: &[u8]) -> Result<(), BusFault> {
        match self.next(command) {
            Expect::Write(_, expected) => {
                assert_eq!(bytes, expected, "the Recovery Agent wrote other bytes");
                Ok(())
            }
            Expect::Read(..) => panic!("the test lists a read of {command:?}, not a write"),
            Expect::BusFault(_) => Err(BusFault),
        }
    }

    fn read<T>(
        &mut self,
        command: RecoveryCommand,
        parse: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, BusFault> {
        match self.next(command) {
            Expect::Read(_, response) => Ok(parse(&response)),
            Expect::Write(..) => panic!("the test lists a write of {command:?}, not a read"),
            Expect::BusFault(_) => Err(BusFault),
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

/// An image of the given length whose storage fails every read.
pub struct BrokenImage(pub u64);

impl ByteSource for BrokenImage {
    fn len(&self) -> u64 {
        self.0
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> Result<(), ByteReadError> {
        Err(ByteReadError::Storage)
    }
}
