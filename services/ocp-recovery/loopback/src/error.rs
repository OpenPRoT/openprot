// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The errors of [`LoopbackDevice`](crate::LoopbackDevice).
//!
//! A `no_std` test app reports an error as a `&'static str`, so each error
//! converts into a `&'static str` with `From`.

/// `LoopbackDevice::new` refused the max transfer size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SetupError {
    /// The max transfer size holds more bytes than the SMBus cap of
    /// `INDIRECT_FIFO_DATA`, so `dispatch_write` would refuse an
    /// `INDIRECT_FIFO_DATA` write of the max transfer size.
    MaxTransferAboveSmbusPayload,
    /// `IndirectFifoStatus::code_region` refused a max transfer size of 0
    /// entries.
    CodeRegionRefused,
}

impl From<SetupError> for &'static str {
    fn from(error: SetupError) -> Self {
        match error {
            SetupError::MaxTransferAboveSmbusPayload => "max transfer above SMBus payload",
            SetupError::CodeRegionRefused => "code region",
        }
    }
}

/// The firmware step refused an activation request of the Recovery Agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FirmwareStepError {
    /// The Recovery Agent requested an activation before the staging RAM
    /// held the announced image.
    PartialImageActivation,
    /// The firmware step had recorded an activation, and the Recovery Agent
    /// requested another activation.
    SecondActivation,
}

impl From<FirmwareStepError> for &'static str {
    fn from(error: FirmwareStepError) -> Self {
        match error {
            FirmwareStepError::PartialImageActivation => "activation of a partial image",
            FirmwareStepError::SecondActivation => "second activation",
        }
    }
}
