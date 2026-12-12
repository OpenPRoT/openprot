// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Recovery Agent pushes an image into the Recovery Device on the host.
//!
//! `RecoverySequence` makes each register access through `LoopbackDevice`,
//! and `run` calls `LoopbackDevice::run_firmware` between 2 steps.

use std::convert::Infallible;

use openprot_ocp_recovery_agent::{
    ActivationCount, FifoChunkCap, FifoPushError, ImageSizeAlignment, RecoverySequence,
    SequenceError, SequenceOutcome, SequenceProgress,
};
use openprot_ocp_recovery_api::regs::{DeviceState, FifoEntryCount, FIFO_ENTRY_BYTES};
use openprot_ocp_recovery_api::{ProtocolError, RecoveryCommand, SMBUS_MAX_DATA_PAYLOAD};
use openprot_ocp_recovery_loopback::{LoopbackDevice, CODE_CMS, EXPECTED_ACTIVATION};
use util_io::{ByteReadError, ByteSource};

/// The largest `INDIRECT_FIFO_DATA` payload of 1 SMBus access, in entries.
const MAX_TRANSFER_ENTRY_COUNT: FifoEntryCount =
    match FifoEntryCount::from_bytes_exact(SMBUS_MAX_DATA_PAYLOAD as u64) {
        Some(entry_count) => entry_count,
        None => panic!("SMBUS_MAX_DATA_PAYLOAD is not a whole number of FIFO entries"),
    };

/// The capacity of the staging RAM of the Device, in bytes.
const STAGING_CAPACITY: usize = 1024;

/// The Device on the host, with a staging RAM of `STAGING_CAPACITY` bytes.
type HostDevice = LoopbackDevice<STAGING_CAPACITY>;

/// An image length below `STAGING_CAPACITY`. The length is a whole number of
/// FIFO entries and no multiple of `SMBUS_MAX_DATA_PAYLOAD`, so the push ends
/// with a short chunk.
const IMAGE_LEN: usize = 1000;

const _: () = {
    assert!((STAGING_CAPACITY as u64).is_multiple_of(FIFO_ENTRY_BYTES));
    assert!(IMAGE_LEN < STAGING_CAPACITY);
    assert!((IMAGE_LEN as u64).is_multiple_of(FIFO_ENTRY_BYTES));
    assert!(!IMAGE_LEN.is_multiple_of(SMBUS_MAX_DATA_PAYLOAD));
};

/// The image bytes repeat with a prime period, so a chunk that the Device
/// stages at the wrong offset does not match the image.
const PATTERN_PERIOD: u8 = 251;

/// Far above the steps a push of `IMAGE_LEN` bytes takes, so a sequence that
/// keeps waiting fails the test and does not hang it.
const STEP_LIMIT: usize = 1000;

fn pattern_image(len: usize) -> VecImage {
    VecImage((0..PATTERN_PERIOD).cycle().take(len).collect())
}

/// An image in RAM, for the Recovery Agent to push.
struct VecImage(Vec<u8>);

impl ByteSource for VecImage {
    fn len(&self) -> u64 {
        u64::try_from(self.0.len()).expect("the image length fits u64")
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

/// The bytes in the staging RAM of `device`.
fn staged(device: &HostDevice) -> Vec<u8> {
    let mut bytes = vec![0; device.staging().staged_len()];
    device
        .staging()
        .read_at(0, &mut bytes)
        .expect("the staging RAM holds staged_len bytes");
    bytes
}

/// Steps `sequence` against `device` until the sequence ends, and runs the
/// firmware of the Device after each step.
fn run(
    device: &mut HostDevice,
    sequence: &mut RecoverySequence<'_>,
) -> Result<SequenceOutcome, SequenceError<Infallible>> {
    let mut scratch = [0u8; SMBUS_MAX_DATA_PAYLOAD];
    for _ in 0..STEP_LIMIT {
        if let SequenceProgress::Done(outcome) = sequence.step(device, &mut scratch)? {
            return Ok(outcome);
        }
        device
            .run_firmware()
            .expect("the Recovery Agent activates the whole image once");
    }
    panic!("the sequence did not end within {STEP_LIMIT} steps");
}

/// The state after a push of 1 image: the Device, the result of the
/// sequence, the activations the Recovery Agent counted and the pushed image.
struct Pushed {
    device: HostDevice,
    result: Result<SequenceOutcome, SequenceError<Infallible>>,
    activation_count: ActivationCount,
    image: VecImage,
}

/// Pushes an image of `len` bytes into a new Device, and runs the firmware
/// of the Device after each step.
fn push(len: usize) -> Pushed {
    let mut device =
        HostDevice::new(MAX_TRANSFER_ENTRY_COUNT).expect("1 SMBus payload fits the FIFO");
    let image = pattern_image(len);
    let mut sequence = RecoverySequence::new(
        &image,
        CODE_CMS,
        ImageSizeAlignment::ENTRY,
        FifoChunkCap::UsableCapacity,
    )
    .expect("the image is a whole number of entries");
    let result = run(&mut device, &mut sequence);
    let activation_count = sequence.activation_count();
    Pushed {
        device,
        result,
        activation_count,
        image,
    }
}

/// Pushes an image of `len` bytes, and checks that the Device stages the
/// image unchanged and that the Recovery Agent sends 1 activation request.
fn assert_pushed_staged_and_activated(len: usize) {
    let pushed = push(len);

    assert_eq!(pushed.result, Ok(SequenceOutcome::RecoverySuccessful));
    assert_eq!(staged(&pushed.device), pushed.image.0);
    assert_eq!(pushed.device.activation(), Some(EXPECTED_ACTIVATION));
    assert_eq!(pushed.activation_count.get(), 1);
}

#[test]
fn the_recovery_agent_pushes_and_activates_an_image_below_the_staging_capacity_that_the_device_stages_unchanged(
) {
    assert_pushed_staged_and_activated(IMAGE_LEN);
}

#[test]
fn the_recovery_agent_pushes_and_activates_an_image_that_fills_the_staging_capacity() {
    assert_pushed_staged_and_activated(STAGING_CAPACITY);
}

#[test]
fn the_device_refuses_an_image_above_the_staging_capacity_and_stages_nothing() {
    const OVERSIZED_LEN: usize = STAGING_CAPACITY + FIFO_ENTRY_BYTES as usize;
    let pushed = push(OVERSIZED_LEN);

    // `RamStaging::begin_image` refuses the announced size, so
    // `dispatch_write` sets the protocol error byte of `DEVICE_STATUS`, and the
    // push reads the byte after the `INDIRECT_FIFO_CTRL` write.
    assert_eq!(
        pushed.result,
        Err(SequenceError::Push(FifoPushError::Protocol {
            command: RecoveryCommand::IndirectFifoCtrl,
            error: ProtocolError::UnsupportedParameter,
        }))
    );
    assert!(pushed.device.staging().staged_is_empty());
    assert_eq!(pushed.device.activation(), None);
    assert_eq!(pushed.activation_count.get(), 0);
    assert_eq!(pushed.device.device_state(), DeviceState::RecoveryMode);
}
