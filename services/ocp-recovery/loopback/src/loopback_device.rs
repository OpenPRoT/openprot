// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Device behind `dispatch_read` and `dispatch_write`, and the firmware
//! step that stands in for the firmware of the Device.

use core::convert::Infallible;

use openprot_ocp_recovery_agent::RegisterAccess;
use openprot_ocp_recovery_api::command::MAX_REGISTER_RESPONSE;
use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, DeviceState, FifoEntryCount, FifoSize, HeartbeatPeriod,
    IndirectFifoStatus, MaxResponseTime, MaxTransferSize, ProtCap, RecoveryImageIndex,
    RecoveryImageSelection, RecoveryReason, RecoveryReasonCode,
};
use openprot_ocp_recovery_api::{Capabilities, Length, RecoveryCommand, Transport};
use openprot_ocp_recovery_server::{
    dispatch_read, dispatch_write, ActivationRequest, RamStaging, RecoveryInterface, RecoveryReport,
};

use crate::{FirmwareStepError, SetupError};

/// The capabilities `RecoverySequence` requires for a push, and
/// `FLASHLESS_BOOT` for the recovery reason `REASON`.
const CAPABILITIES: Capabilities = Capabilities::IDENTIFICATION
    .union(Capabilities::DEVICE_STATUS)
    .union(Capabilities::PUSH_C_IMAGE_SUPPORT)
    .union(Capabilities::FLASHLESS_BOOT)
    .union(Capabilities::FIFO_CMS_SUPPORT);

/// The length of the fixed fields of `DEVICE_ID`: the shortest length that
/// the command table of the api crate gives `DEVICE_ID`.
const DEVICE_ID_FIXED_LEN: usize = match RecoveryCommand::DeviceId.length() {
    Length::Range { min, .. } => min,
    Length::Fixed(_) | Length::Payload { .. } => {
        panic!("the command table gives DEVICE_ID a length range")
    }
};

/// The shortest `DEVICE_ID` that `RecoveryInterface::new` accepts: the fixed
/// fields with no vendor data. Byte 1, the Vendor Specific String Length,
/// reads 0, so the register announces no vendor data.
const DEVICE_ID: &[u8; DEVICE_ID_FIXED_LEN] = &[0; DEVICE_ID_FIXED_LEN];

/// The code region is the only component memory space of the Device.
const CMS_COUNT: u8 = 1;

/// The component memory space of the code region.
pub const CODE_CMS: ComponentMemorySpace = ComponentMemorySpace::new(0);

/// The activation that `RecoverySequence` writes for the image in
/// [`CODE_CMS`].
pub const EXPECTED_ACTIVATION: ActivationRequest = ActivationRequest {
    cms: CODE_CMS,
    selection: RecoveryImageSelection::UseRecoveryImageFromCms,
};

/// 2^0 microseconds: `dispatch_read` and `dispatch_write` answer inside the
/// register access.
const MAX_RESPONSE_TIME: MaxResponseTime = MaxResponseTime { exponent: 0 };

/// The recovery reason code that `DEVICE_STATUS` reports: a flashless
/// streaming boot, in which the Recovery Agent streams the image to the Device.
const REASON: RecoveryReasonCode = RecoveryReasonCode::spec(RecoveryReason::FlashlessStreamingBoot);

/// `dispatch_write` checks the length of each write of the Recovery Agent
/// against the SMBus block limit.
const TRANSPORT: Transport = Transport::Smbus;

/// The longest `INDIRECT_FIFO_DATA` write that `dispatch_write` accepts on
/// SMBus: the cap that the command table of the api crate gives the command.
const INDIRECT_FIFO_DATA_SMBUS_MAX_LEN: usize = match RecoveryCommand::IndirectFifoData.length() {
    Length::Payload { smbus_max } => smbus_max,
    Length::Fixed(_) | Length::Range { .. } => {
        panic!("the command table gives INDIRECT_FIFO_DATA a payload length")
    }
};

/// The largest max transfer size that `new` accepts:
/// `INDIRECT_FIFO_DATA_SMBUS_MAX_LEN` in whole FIFO entries.
const SMBUS_MAX_TRANSFER_ENTRY_COUNT: FifoEntryCount =
    match FifoEntryCount::from_bytes_rounded_down(INDIRECT_FIFO_DATA_SMBUS_MAX_LEN as u64) {
        Some(entry_count) => entry_count,
        None => panic!("the SMBus cap of INDIRECT_FIFO_DATA fits the FIFO entry count"),
    };

/// The image the Device waits for and reports in `RECOVERY_STATUS`. The build
/// fails if the index does not fit the field.
const FIRST_IMAGE: RecoveryImageIndex = match RecoveryImageIndex::new(0) {
    Some(index) => index,
    None => panic!("the image index 0 fits the field"),
};

/// The Device of a test: the register file and the staging RAM behind
/// `dispatch_read` and `dispatch_write`, and the activation that the firmware
/// step recorded.
///
/// `LoopbackDevice` hands each register access of the Recovery Agent to
/// `dispatch_read` or `dispatch_write`, as a transport server would, with no
/// bus in between. `N` is the capacity of the staging RAM in bytes, and the
/// staging RAM refuses an announced image size above `N`.
///
/// # Examples
///
/// The test steps `RecoverySequence` against the Device and runs the
/// firmware step after each step, until a step returns
/// [`SequenceProgress::Done`](openprot_ocp_recovery_agent::SequenceProgress).
///
/// ```
/// use openprot_ocp_recovery_agent::{
///     FifoChunkCap, ImageSizeAlignment, RecoverySequence, SequenceOutcome,
///     SequenceProgress,
/// };
/// use openprot_ocp_recovery_api::SMBUS_MAX_DATA_PAYLOAD;
/// use openprot_ocp_recovery_api::regs::{FIFO_ENTRY_BYTES, FifoEntryCount};
/// use openprot_ocp_recovery_loopback::{
///     CODE_CMS, EXPECTED_ACTIVATION, LoopbackDevice,
/// };
/// use util_io::{ByteReadError, ByteSource};
///
/// /// The capacity of the staging RAM, in bytes.
/// const STAGING_CAPACITY: usize = 64;
/// /// The length of the image, a whole number of FIFO entries.
/// const IMAGE_LEN: u64 = 4 * FIFO_ENTRY_BYTES;
/// /// The largest `INDIRECT_FIFO_DATA` write, in FIFO entries.
/// const MAX_TRANSFER_ENTRY_COUNT: FifoEntryCount = FifoEntryCount::new(2);
/// /// The most steps the test makes before it stops the push.
/// const STEP_LIMIT: usize = 1_000;
/// /// The value of each image byte.
/// const IMAGE_BYTE: u8 = 0xa5;
///
/// /// The Device of the example, with a staging RAM of `STAGING_CAPACITY`
/// /// bytes.
/// type Device = LoopbackDevice<STAGING_CAPACITY>;
///
/// /// An image of `IMAGE_LEN` bytes, each `IMAGE_BYTE`.
/// struct FilledImage;
///
/// impl ByteSource for FilledImage {
///     fn len(&self) -> u64 {
///         IMAGE_LEN
///     }
///
///     fn read_at(
///         &self,
///         offset: u64,
///         buf: &mut [u8],
///     ) -> Result<(), ByteReadError> {
///         let len = u64::try_from(buf.len())
///             .map_err(|_| ByteReadError::OutOfRange)?;
///         match offset.checked_add(len) {
///             Some(end) if end <= IMAGE_LEN => {
///                 buf.fill(IMAGE_BYTE);
///                 Ok(())
///             }
///             _ => Err(ByteReadError::OutOfRange),
///         }
///     }
/// }
///
/// let mut device = Device::new(MAX_TRANSFER_ENTRY_COUNT)
///     .expect("`MAX_TRANSFER_ENTRY_COUNT` is a valid max transfer size");
/// let image = FilledImage;
/// let mut sequence = RecoverySequence::new(
///     &image,
///     CODE_CMS,
///     ImageSizeAlignment::ENTRY,
///     FifoChunkCap::UsableCapacity,
/// )
/// .expect("the image is a whole number of entries");
/// let mut scratch = [0u8; SMBUS_MAX_DATA_PAYLOAD];
/// let mut outcome = None;
/// for _ in 0..STEP_LIMIT {
///     if let SequenceProgress::Done(end) = sequence
///         .step(&mut device, &mut scratch)
///         .expect("the Device serves every access")
///     {
///         outcome = Some(end);
///         break;
///     }
///     device
///         .run_firmware()
///         .expect("the Recovery Agent activates the whole image once");
/// }
/// assert_eq!(outcome, Some(SequenceOutcome::RecoverySuccessful));
/// assert_eq!(device.activation(), Some(EXPECTED_ACTIVATION));
/// ```
pub struct LoopbackDevice<const N: usize> {
    iface: RecoveryInterface,
    staging: RamStaging<N>,
    activation: Option<ActivationRequest>,
}

impl<const N: usize> LoopbackDevice<N> {
    /// Builds a Device in recovery mode that waits for the first image, with
    /// a FIFO whose usable capacity holds 1 write of
    /// `max_transfer_entry_count` entries.
    ///
    /// # Errors
    ///
    /// `new` returns [`SetupError::MaxTransferAboveSmbusPayload`] when
    /// `max_transfer_entry_count` holds more bytes than the SMBus cap of
    /// `INDIRECT_FIFO_DATA`, and [`SetupError::CodeRegionRefused`] for a
    /// `max_transfer_entry_count` of 0, which
    /// `IndirectFifoStatus::code_region` refuses.
    pub fn new(max_transfer_entry_count: FifoEntryCount) -> Result<Self, SetupError> {
        // `dispatch_write` checks each write against the SMBus block limit of
        // `TRANSPORT`. With a larger max transfer size, `INDIRECT_FIFO_STATUS`
        // would announce writes that `dispatch_write` refuses.
        if max_transfer_entry_count > SMBUS_MAX_TRANSFER_ENTRY_COUNT {
            return Err(SetupError::MaxTransferAboveSmbusPayload);
        }
        // `PROT_CAP` is the first register the Recovery Agent reads. The
        // register lists what the Device supports: the capability bits, the
        // count of component memory spaces and the maximum response time.
        let prot_cap = ProtCap::new(
            CAPABILITIES,
            CMS_COUNT,
            MAX_RESPONSE_TIME,
            HeartbeatPeriod::NOT_SUPPORTED,
        );
        // The FIFO size is the max transfer size plus `RESERVED_ENTRY_COUNT`,
        // so 1 `INDIRECT_FIFO_DATA` write of the max transfer size fills the
        // usable capacity. The reserved entries stay free, so that a full FIFO
        // and an empty FIFO show different indices. The SMBus check caps the
        // max transfer size, so the sum fits a `u32` and `saturating_add`
        // returns the exact sum.
        let fifo_size = FifoSize {
            entry_count: max_transfer_entry_count.saturating_add(FifoEntryCount::new(
                IndirectFifoStatus::RESERVED_ENTRY_COUNT,
            )),
        };
        // The max transfer size is the largest payload that 1
        // `INDIRECT_FIFO_DATA` write may carry. The Recovery Agent reads the
        // value from `INDIRECT_FIFO_STATUS`.
        let max_transfer_size = MaxTransferSize {
            entry_count: max_transfer_entry_count,
        };
        // `INDIRECT_FIFO_STATUS` describes the FIFO that carries the image.
        // "Indirect" means that the Recovery Agent writes the image into the
        // fixed register `INDIRECT_FIFO_DATA`, and the Device decides where the
        // bytes go: memory, registers or flash (section 8.2 of the spec).
        // `code_region` builds the start value of `INDIRECT_FIFO_STATUS`:
        // region type Code, an empty FIFO and both indices at 0.
        let indirect_fifo_status = IndirectFifoStatus::code_region(fifo_size, max_transfer_size)
            .ok_or(SetupError::CodeRegionRefused)?;
        let mut iface = RecoveryInterface::new(prot_cap, DEVICE_ID, indirect_fifo_status);
        iface.set_recovery_report(RecoveryReport::RecoveryMode {
            recovery_reason_code: REASON,
            recovery_image_index: FIRST_IMAGE,
        });
        Ok(Self {
            iface,
            staging: RamStaging::new(),
            activation: None,
        })
    }

    /// Runs the firmware step of the Device once. The firmware step reports
    /// `RecoveryPending` once the staging RAM holds the announced image. On an
    /// activation request the firmware step records the request and reports
    /// `RecoverySuccessful` and `RunningRecoveryImage`. The image stays in the
    /// staging RAM, where the test reads the image.
    ///
    /// # Errors
    ///
    /// `run_firmware` returns [`FirmwareStepError::PartialImageActivation`]
    /// when the Recovery Agent requests an activation before the staging RAM
    /// holds the announced image, and [`FirmwareStepError::SecondActivation`]
    /// when the firmware step recorded an activation before. In both cases
    /// the firmware step records no activation, so [`Self::activation`]
    /// returns the value it returned before the call.
    pub fn run_firmware(&mut self) -> Result<(), FirmwareStepError> {
        if self.iface.device_state() == DeviceState::RecoveryMode && self.staging.is_complete() {
            self.iface
                .set_recovery_report(RecoveryReport::RecoveryPending {
                    recovery_reason_code: REASON,
                    recovery_image_index: FIRST_IMAGE,
                });
        }
        if let Some(request) = self.iface.take_activation() {
            if !self.staging.is_complete() {
                return Err(FirmwareStepError::PartialImageActivation);
            }
            if self.activation.is_some() {
                return Err(FirmwareStepError::SecondActivation);
            }
            self.activation = Some(request);
            self.iface
                .set_recovery_report(RecoveryReport::RunningRecoveryImage {
                    recovery_image_index: FIRST_IMAGE,
                });
        }
        Ok(())
    }

    /// The staging RAM, which holds the bytes the Device staged so far.
    pub fn staging(&self) -> &RamStaging<N> {
        &self.staging
    }

    /// The activation that the firmware step recorded, or `None` until the
    /// firmware step records an activation request.
    pub fn activation(&self) -> Option<ActivationRequest> {
        self.activation
    }

    /// The device state that `DEVICE_STATUS` reports.
    pub fn device_state(&self) -> DeviceState {
        self.iface.device_state()
    }
}

impl<const N: usize> RegisterAccess for LoopbackDevice<N> {
    type Error = Infallible;

    fn write(&mut self, command: RecoveryCommand, bytes: &[u8]) -> Result<(), Self::Error> {
        dispatch_write(
            &mut self.iface,
            &mut self.staging,
            command as u8,
            bytes,
            TRANSPORT,
        );
        Ok(())
    }

    fn read<T>(
        &mut self,
        command: RecoveryCommand,
        parse: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, Self::Error> {
        let mut resp = [0u8; MAX_REGISTER_RESPONSE];
        // `dispatch_read` copies at most `resp.len()` bytes, so `get` returns
        // the response, without the panic path of a slice index. `Error` is
        // `Infallible`, so `LoopbackDevice` hands `parse` an empty response
        // for a refused read.
        let payload = dispatch_read(&mut self.iface, command as u8, &mut resp)
            .and_then(|len| resp.get(..len))
            .unwrap_or_default();
        Ok(parse(payload))
    }
}
