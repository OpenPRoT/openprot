// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Tests of the setup errors and the firmware step errors of
//! `LoopbackDevice`. The tests write the registers through `RegisterAccess`,
//! as the Recovery Agent would, without a `RecoverySequence`.

use openprot_ocp_recovery_agent::RegisterAccess;
use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, FifoEntryCount, FifoReset, IndirectFifoCtrl, RecoveryCtrl,
    RecoveryImageActivation,
};
use openprot_ocp_recovery_api::RecoveryCommand;

use crate::{FirmwareStepError, LoopbackDevice, SetupError, CODE_CMS, EXPECTED_ACTIVATION};

/// The capacity of the staging RAM of the Device, in bytes.
const STAGING_CAPACITY: usize = 64;

/// The Device of the tests, with a staging RAM of `STAGING_CAPACITY` bytes.
type Device = LoopbackDevice<STAGING_CAPACITY>;

/// The largest `INDIRECT_FIFO_DATA` write, in FIFO entries.
const MAX_TRANSFER_ENTRY_COUNT: FifoEntryCount = FifoEntryCount::new(2);

/// The length of 1 `INDIRECT_FIFO_DATA` write that fills the max transfer
/// size.
const CHUNK_LEN: usize = MAX_TRANSFER_ENTRY_COUNT.bytes() as usize;

/// The image that the `run_firmware` tests announce: 2 chunks of
/// `CHUNK_LEN` bytes, so a write of the first chunk leaves the image partial.
const IMAGE_ENTRY_COUNT: FifoEntryCount =
    MAX_TRANSFER_ENTRY_COUNT.saturating_add(MAX_TRANSFER_ENTRY_COUNT);

/// The value of each chunk byte. The tests read no staged byte.
const CHUNK_BYTE: u8 = 0xa5;

/// The 252 bytes of the SMBus cap of `INDIRECT_FIFO_DATA`. The tests write the
/// spec value again, to pin the limit of `new`.
const SMBUS_PAYLOAD_LEN: usize = 252;

/// `SMBUS_PAYLOAD_LEN` in FIFO entries of 4 bytes.
const SMBUS_PAYLOAD_ENTRY_COUNT: FifoEntryCount = FifoEntryCount::new(63);

/// A Device whose staging RAM holds 1 write of `SMBUS_PAYLOAD_LEN` bytes.
type SmbusPayloadDevice = LoopbackDevice<SMBUS_PAYLOAD_LEN>;

/// A component memory space other than `CODE_CMS`, for an activation that
/// differs from `EXPECTED_ACTIVATION`.
const OTHER_CMS: ComponentMemorySpace = ComponentMemorySpace::new(1);

/// A Device whose FIFO takes writes of `MAX_TRANSFER_ENTRY_COUNT` entries.
fn device() -> Device {
    Device::new(MAX_TRANSFER_ENTRY_COUNT)
        .expect("`MAX_TRANSFER_ENTRY_COUNT` is a valid max transfer size")
}

/// Writes `INDIRECT_FIFO_CTRL` with a FIFO reset, which announces an image of
/// `entry_count` entries in `CODE_CMS`.
fn announce_image<const N: usize>(device: &mut LoopbackDevice<N>, entry_count: FifoEntryCount) {
    let bytes = IndirectFifoCtrl::agent_write(CODE_CMS, FifoReset::Reset, entry_count);
    let Ok(()) = device.write(RecoveryCommand::IndirectFifoCtrl, &bytes);
}

/// Writes `chunk` to `INDIRECT_FIFO_DATA`.
fn write_chunk<const N: usize>(device: &mut LoopbackDevice<N>, chunk: &[u8]) {
    let Ok(()) = device.write(RecoveryCommand::IndirectFifoData, chunk);
}

/// Writes `RECOVERY_CTRL` with an activation request for the image in `cms`.
fn request_activation(device: &mut Device, cms: ComponentMemorySpace) {
    let bytes = RecoveryCtrl::agent_write(
        cms,
        EXPECTED_ACTIVATION.selection,
        RecoveryImageActivation::ActivateRecoveryImage,
    );
    let Ok(()) = device.write(RecoveryCommand::RecoveryCtrl, &bytes);
}

#[test]
fn new_with_a_max_transfer_size_of_no_entries_returns_code_region_refused() {
    assert_eq!(
        Device::new(FifoEntryCount::new(0)).err(),
        Some(SetupError::CodeRegionRefused)
    );
}

#[test]
fn new_with_the_max_transfer_size_of_the_smbus_payload_accepts_a_write_of_the_smbus_payload() {
    let mut device = SmbusPayloadDevice::new(SMBUS_PAYLOAD_ENTRY_COUNT)
        .expect("`new` accepts the max transfer size of the SMBus payload");
    announce_image(&mut device, SMBUS_PAYLOAD_ENTRY_COUNT);
    write_chunk(&mut device, &[CHUNK_BYTE; SMBUS_PAYLOAD_LEN]);

    assert_eq!(device.staging().staged_len(), SMBUS_PAYLOAD_LEN);
}

#[test]
fn new_with_a_max_transfer_size_above_the_smbus_payload_returns_max_transfer_above_smbus_payload() {
    assert_eq!(
        Device::new(SMBUS_PAYLOAD_ENTRY_COUNT.saturating_add(FifoEntryCount::new(1))).err(),
        Some(SetupError::MaxTransferAboveSmbusPayload)
    );
}

#[test]
fn new_with_a_max_transfer_size_of_u32_max_entries_returns_max_transfer_above_smbus_payload() {
    assert_eq!(
        Device::new(FifoEntryCount::new(u32::MAX)).err(),
        Some(SetupError::MaxTransferAboveSmbusPayload)
    );
}

#[test]
fn run_firmware_after_an_activation_of_a_partial_image_returns_partial_image_activation() {
    let mut device = device();
    announce_image(&mut device, IMAGE_ENTRY_COUNT);
    write_chunk(&mut device, &[CHUNK_BYTE; CHUNK_LEN]);
    request_activation(&mut device, CODE_CMS);

    assert_eq!(
        device.run_firmware(),
        Err(FirmwareStepError::PartialImageActivation)
    );
    assert_eq!(device.activation(), None);
}

#[test]
fn run_firmware_after_a_second_activation_returns_second_activation_and_keeps_the_first() {
    let mut device = device();
    announce_image(&mut device, IMAGE_ENTRY_COUNT);
    write_chunk(&mut device, &[CHUNK_BYTE; CHUNK_LEN]);
    write_chunk(&mut device, &[CHUNK_BYTE; CHUNK_LEN]);
    request_activation(&mut device, CODE_CMS);
    assert_eq!(device.run_firmware(), Ok(()));

    request_activation(&mut device, OTHER_CMS);

    assert_eq!(
        device.run_firmware(),
        Err(FirmwareStepError::SecondActivation)
    );
    assert_eq!(device.activation(), Some(EXPECTED_ACTIVATION));
}
