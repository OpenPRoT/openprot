// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! A scripted device for the unit tests. A test lists the accesses it
//! expects from the Recovery Agent, in order, with the response of each read.

use std::collections::VecDeque;

use openprot_ocp_recovery_api::regs::{HeartbeatPeriod, MaxResponseTime, ProtCap};
use openprot_ocp_recovery_api::{Capabilities, RecoveryCommand};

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
#[derive(Debug)]
pub enum ExpectedRegisterAccess {
    /// A read of the command, and the bytes of the response the device
    /// returns.
    Read(RecoveryCommand, Vec<u8>),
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
            ExpectedRegisterAccess::Read(listed, _) | ExpectedRegisterAccess::BusFault(listed) => {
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

    fn read<T>(
        &mut self,
        command: RecoveryCommand,
        parse: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, BusFault> {
        match self.next(command) {
            ExpectedRegisterAccess::Read(_, response) => Ok(parse(&response)),
            ExpectedRegisterAccess::BusFault(_) => Err(BusFault),
        }
    }
}

/// The CMS count of the test `PROT_CAP`. No test reads a CMS, so any
/// count works.
const TEST_CMS_COUNT: u8 = 1;

/// The exponent of the maximum response time in the test `PROT_CAP`.
/// No test reads the response time, so any exponent works.
const TEST_MAX_RESPONSE_TIME_EXPONENT: u8 = 0;

/// A `PROT_CAP` that advertises `capabilities` and holds a fixed test value
/// in every other field.
pub fn prot_cap_with_test_defaults(capabilities: Capabilities) -> ProtCap {
    ProtCap::new(
        capabilities,
        TEST_CMS_COUNT,
        MaxResponseTime {
            exponent: TEST_MAX_RESPONSE_TIME_EXPONENT,
        },
        HeartbeatPeriod::NOT_SUPPORTED,
    )
}
