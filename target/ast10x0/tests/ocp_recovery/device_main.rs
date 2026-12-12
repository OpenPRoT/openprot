// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The serving side of the OCP Recovery Device, with a Recovery Agent
//! stand-in in place of the transport.
//!
//! The app holds `LoopbackDevice` of the loopback crate: the register file
//! and `RamStaging`. The stand-in is `RecoverySequence` of the agent crate,
//! which reads and writes the registers through `dispatch_read` and
//! `dispatch_write`, as a transport server would with the bytes a Recovery
//! Agent sends. After each step of the stand-in, the app runs the firmware
//! step of the Device. The device process holds no channel to the flash
//! server: the recovery flow app takes the staged bytes over the `ocp`
//! channel.
//!
//! `target/ast10x0/tests/ocp_recovery/README.md` describes each take, from
//! the first chunk to the activation.

#![no_main]
#![no_std]

use core::convert::Infallible;

use app_ocp_device::handle;
use ocp_recovery_test_proto::{
    pattern, IMAGE_LEN, MAX_REPLY_LEN, MAX_TRANSFER, OP_TAKE, REGION_LEN, REPLY_BYTES,
    REPLY_HEADER_LEN, REPLY_IMAGE_COMPLETE,
};
use openprot_ocp_recovery_agent::{
    FifoChunkCap, ImageSizeAlignment, RecoverySequence, SequenceOutcome, SequenceProgress,
};
use openprot_ocp_recovery_api::regs::{FifoEntryCount, FIFO_ENTRY_BYTES};
use openprot_ocp_recovery_api::SMBUS_MAX_DATA_PAYLOAD;
use openprot_ocp_recovery_loopback::{LoopbackDevice, CODE_CMS, EXPECTED_ACTIVATION};
use pw_status::{Error, Result};
use userspace::entry;
use userspace::syscall::{self, Signals};
use userspace::time::Instant;
use util_io::{ByteReadError, ByteSource};
use util_ipc::{IpcHandle, IpcHandler};

/// The largest push, in FIFO entries.
const MAX_TRANSFER_ENTRY_COUNT: FifoEntryCount =
    match FifoEntryCount::from_bytes_exact(MAX_TRANSFER as u64) {
        Some(entry_count) => entry_count,
        None => panic!("MAX_TRANSFER is not a whole number of FIFO entries"),
    };

/// Far above the steps between 2 takes: the setup steps before the first
/// chunk, 1 chunk, or the activation steps after the last chunk. A sequence
/// that keeps waiting stops the device app and does not hang the test.
const TAKE_STEP_LIMIT: usize = 64;

const _: () = {
    assert!(MAX_TRANSFER <= SMBUS_MAX_DATA_PAYLOAD);
    // `INDIRECT_FIFO_CTRL` announces the image size in FIFO entries.
    assert!((IMAGE_LEN as u64).is_multiple_of(FIFO_ENTRY_BYTES));
    // `split_first_mut` in `serve` takes the reply kind as the whole header.
    assert!(REPLY_HEADER_LEN == 1);
};

/// The Device in the device app. The staging RAM refuses an announced size
/// above `REGION_LEN`.
type Device = LoopbackDevice<REGION_LEN>;

/// The image the stand-in pushes: the pattern the flow app checks in flash.
struct PatternImage;

impl ByteSource for PatternImage {
    fn len(&self) -> u64 {
        IMAGE_LEN as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> core::result::Result<(), ByteReadError> {
        let start = usize::try_from(offset).map_err(|_| ByteReadError::OutOfRange)?;
        let end = start
            .checked_add(buf.len())
            .ok_or(ByteReadError::OutOfRange)?;
        if end > IMAGE_LEN {
            return Err(ByteReadError::OutOfRange);
        }
        for (b, i) in buf.iter_mut().zip(start..) {
            *b = pattern(i);
        }
        Ok(())
    }
}

/// Whether the stand-in has more steps to run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SequenceState {
    /// The sequence has not ended.
    Running,
    /// The sequence ended with `SequenceOutcome::RecoverySuccessful` after 1
    /// activation of the whole image.
    Activated,
}

/// Steps the stand-in, and runs the firmware step after each step, until the
/// Device stages the next chunk or the sequence ends.
/// `target/ast10x0/tests/ocp_recovery/README.md` describes the take that calls
/// `step_until_staged`.
///
/// `step_until_staged` returns `SequenceState::Running` only after the staging
/// RAM grew. `step_until_staged` returns an error for an outcome other than
/// `RecoverySuccessful`, for an activation other than `EXPECTED_ACTIVATION`
/// and for an activation count other than 1. The host test in
/// `services/ocp-recovery/tests/image_push.rs` checks the same conditions.
/// After `TAKE_STEP_LIMIT` steps without a staged chunk or an end,
/// `step_until_staged` returns an error.
fn step_until_staged(
    stand_in: &mut RecoverySequence<'_>,
    device: &mut Device,
    scratch: &mut [u8],
) -> core::result::Result<SequenceState, &'static str> {
    let before = device.staging().staged_len();
    for _ in 0..TAKE_STEP_LIMIT {
        if let SequenceProgress::Done(outcome) = stand_in
            .step(device, scratch)
            .map_err(|_| "sequence step")?
        {
            if outcome != SequenceOutcome::RecoverySuccessful {
                return Err("sequence outcome");
            }
            if device.activation() != Some(EXPECTED_ACTIVATION)
                || stand_in.activation_count().get() != 1
            {
                return Err("activation");
            }
            return Ok(SequenceState::Activated);
        }
        device.run_firmware()?;
        if device.staging().staged_len() != before {
            return Ok(SequenceState::Running);
        }
    }
    Err("sequence step limit")
}

/// Answers each take request of the flow app, until an error stops the device
/// app.
fn serve() -> core::result::Result<Infallible, &'static str> {
    let mut device = Device::new(MAX_TRANSFER_ENTRY_COUNT)?;
    let image = PatternImage;
    let mut stand_in = RecoverySequence::new(
        &image,
        CODE_CMS,
        ImageSizeAlignment::ENTRY,
        FifoChunkCap::UsableCapacity,
    )
    .map_err(|_| "sequence setup")?;
    let mut scratch = [0u8; MAX_TRANSFER];
    let mut sequence_state = SequenceState::Running;
    // The staged bytes the flow took so far.
    let mut handed_over: usize = 0;

    let ipc = IpcHandle::new(handle::OCP);
    let mut reply = [0u8; MAX_REPLY_LEN];
    loop {
        syscall::object_wait(handle::OCP, Signals::READABLE, Instant::MAX).map_err(|_| "wait")?;
        let mut request = [0u8; 1];
        let len = ipc.read(0, &mut request).map_err(|_| "read request")?;
        if len != request.len() || request != [OP_TAKE] {
            return Err("unknown request");
        }

        if sequence_state == SequenceState::Running && handed_over == device.staging().staged_len()
        {
            sequence_state = step_until_staged(&mut stand_in, &mut device, &mut scratch)?;
        }
        let staged = device.staging().staged_len();
        let new_len = staged
            .checked_sub(handed_over)
            .ok_or("staging RAM shrank")?;
        if new_len == 0 {
            // See `step_until_staged`: `Running` means the staging RAM grew.
            if sequence_state != SequenceState::Activated {
                return Err("no new byte before the sequence ended");
            }
            ipc.respond(&[REPLY_IMAGE_COMPLETE])
                .map_err(|_| "respond")?;
            continue;
        }

        let (kind, payload) = reply.split_first_mut().ok_or("reply length")?;
        *kind = REPLY_BYTES;
        let bytes = payload.get_mut(..new_len).ok_or("reply length")?;
        let offset = u64::try_from(handed_over).map_err(|_| "staging offset")?;
        device
            .staging()
            .read_at(offset, bytes)
            .map_err(|_| "staging read")?;
        ipc.respond(
            reply
                .get(..REPLY_HEADER_LEN + new_len)
                .ok_or("reply length")?,
        )
        .map_err(|_| "respond")?;
        handed_over = staged;
    }
}

#[entry]
fn entry() -> Result<()> {
    // The flow app ends the test, so `serve` returns only on an error.
    let Err(reason) = serve();
    pw_log::error!("ocp device FAIL: {}", reason as &str);
    let result = Err(Error::Internal);
    let _ = syscall::debug_shutdown(result);
    result
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    #[expect(clippy::empty_loop)]
    loop {}
}
