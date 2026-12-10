// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`serve_private_write`], which checks 1 private write and passes the access
//! the frame holds to the dispatch of `openprot_ocp_recovery_server`.

use core::marker::PhantomData;
#[cfg(doc)]
use openprot_ocp_recovery_api::ProtocolError;

use openprot_hal_blocking::i3c_hardware::DynamicAddress;
use openprot_ocp_recovery_api::Transport;
use openprot_ocp_recovery_server::{FifoSink, RecoveryDeviceServer};
use util_pec::{address_byte, transfer_pec, Direction, Pec};

use crate::bus::{I3cTargetBus, MIN_MAX_WRITE_LENGTH};
use crate::frame::{Frame, PrivateWrite, ReadResponse, WRITE_FRAMING_LEN};

/// What [`serve_private_write`] did with a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameOutcome {
    /// The frame was a write with a matching PEC and length field, and
    /// `serve_private_write` called `dispatch_write` with the payload.
    /// `dispatch_write` may still refuse the write and set the protocol error
    /// for the Recovery Agent to read from `DEVICE_STATUS`.
    WritePassedToDispatchWrite,
    /// The frame was a read select, and `serve_private_write` staged the
    /// response frame of `payload_len` payload bytes for the next private
    /// read.
    ReadStaged {
        /// The number of payload bytes in the staged frame, without the length
        /// field and the PEC.
        payload_len: usize,
    },
    /// The frame was a read select and `serve_private_write` staged no
    /// response, so the next private read gets a NACK. Either `dispatch_read`
    /// refused the read and set the protocol error, or `serve_private_write`
    /// could not frame the payload and set no protocol error.
    ReadRefused,
    /// `serve_private_write` discarded the frame, called neither
    /// `dispatch_write` nor `dispatch_read`, and set the protocol error that
    /// the cause names.
    Discarded(DiscardCause),
}

/// Why [`serve_private_write`] discarded a frame, and the protocol error it
/// set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscardCause {
    /// The frame has 0, 1 or 3 bytes, so the frame is neither a read select (a
    /// command code and a PEC) nor a write (a whole header and a PEC).
    /// `serve_private_write` set [`ProtocolError::LengthWriteError`].
    FrameLength,
    /// The length field differs from the number of payload bytes that
    /// arrived. `serve_private_write` set
    /// [`ProtocolError::LengthWriteError`].
    LengthFieldMismatch,
    /// The PEC differs from the PEC that the address byte and the frame give.
    /// `serve_private_write` set [`ProtocolError::CrcError`].
    PecMismatch,
}

/// Serves 1 private write of the Recovery Agent.
///
/// `frame` holds the bytes of the private write without the address byte, PEC
/// included. `address` is the dynamic address the write arrived on, and `pec`
/// computes the CRC-8 that the PEC holds. The PEC of a private write covers the
/// address byte and every frame byte before the PEC. The PEC of a response
/// covers the address byte of the private read, the length field and the
/// payload, and does not cover the read select. The caller passes the address
/// with each call, because the controller can assign the target a new dynamic
/// address. `DynamicAddress` refuses the reserved addresses 0x00, 0x7e and
/// 0x7f.
///
/// `serve_private_write` first discards the response that an earlier read
/// select staged and the Recovery Agent did not read, so a private read
/// returns only the response to the latest read select. Then
/// `serve_private_write` checks the frame length, the length field of a write
/// and the PEC, in this order, and discards a frame with a wrong frame length,
/// length field or PEC, as [`FrameOutcome::Discarded`] and [`DiscardCause`]
/// describe. For a write with a correct frame length, length field and PEC,
/// `serve_private_write` calls `dispatch_write` with the payload. For a read
/// select, `serve_private_write` calls `dispatch_read` and stages the length
/// field, the payload and the PEC for a non-empty response.
///
/// The check order follows the i3c-core receiver
/// (`src/recovery/recovery_receiver.sv`), which sets the length write error for
/// a frame that ends before the declared payload and the PEC have arrived or
/// has more bytes than declared, and compares the PEC only for a frame with the
/// declared number of bytes. The PEC check runs before `dispatch_write`, which
/// checks the register size against the payload length, so a frame with a wrong
/// PEC and a wrong register size gets the CRC error, as in the i3c-core
/// receiver. OCP Recovery 1.2 says that the Device should discard a write with
/// a wrong PEC, and `serve_private_write` discards a frame with a wrong frame
/// length or a wrong length field in the same way.
///
/// The caller passes a frame with no mark for a stop or a repeated start, so
/// `serve_private_write` takes a frame of 2 bytes as a read select in both
/// cases. The i3c-core receiver takes the 2 bytes as a read select only before
/// a repeated start, and sets the length write error after a stop.
///
/// When `dispatch_read` serves a read select of `DEVICE_STATUS`, the staged
/// frame holds the protocol error that `dispatch_read`, `dispatch_write` or
/// `serve_private_write` set earlier and the Recovery Agent has not read yet.
/// Then `dispatch_read` clears the protocol error byte before the Recovery
/// Agent reads the staged frame. After a bus error from the staging, the
/// protocol error byte stays cleared. OCP Recovery 1.2 does not say when the
/// Device clears the protocol error byte for a read in 2 transfers.
///
/// # Errors
///
/// Returns the [`I3cTargetBus::Error`] of the first bus call that fails. After
/// a failed discard, `serve_private_write` served no part of the frame and
/// set no protocol error, so the caller can pass the same frame again. After a
/// failed staging, `dispatch_read` already served the read select, and the
/// next private read gets a NACK.
pub fn serve_private_write<S, B, P>(
    device: &mut RecoveryDeviceServer<S>,
    bus: &mut B,
    pec: &P,
    address: DynamicAddress,
    frame: &[u8],
) -> Result<FrameOutcome, B::Error>
where
    S: FifoSink,
    B: I3cTargetBus,
    P: Pec,
{
    bus.discard_staged_private_read()?;

    let Some(frame) = Frame::parse(frame) else {
        device.set_length_write_error();
        return Ok(FrameOutcome::Discarded(DiscardCause::FrameLength));
    };
    // The i3c-core receiver counts the payload bytes against the length field
    // while the bytes arrive, so a mismatch comes before the PEC comparison.
    if let PrivateWrite::Write {
        declared_length,
        payload,
        ..
    } = frame.kind()
        && declared_length != payload.len()
    {
        device.set_length_write_error();
        return Ok(FrameOutcome::Discarded(DiscardCause::LengthFieldMismatch));
    }
    let address = u8::from(address);
    let write_byte = address_byte(address, Direction::Write);
    if transfer_pec(pec, write_byte, frame.covered()) != frame.received_pec() {
        device.set_crc_error();
        return Ok(FrameOutcome::Discarded(DiscardCause::PecMismatch));
    }

    let transport = Transport::Negotiated(WritePayloadLimit::<B>::VALUE);
    match frame.kind() {
        PrivateWrite::Write {
            command, payload, ..
        } => {
            device.dispatch_write(command, payload, transport);
            Ok(FrameOutcome::WritePassedToDispatchWrite)
        }
        PrivateWrite::ReadSelect { command } => {
            let mut response = ReadResponse::new();
            let Some(payload_len) = device.dispatch_read(command, response.payload_mut()) else {
                return Ok(FrameOutcome::ReadRefused);
            };
            let read_byte = address_byte(address, Direction::Read);
            // `dispatch_read` copies at most `payload_mut().len()` bytes, so
            // `seal` returns `None` only if `dispatch_read` breaks that bound.
            let Some(response_frame) =
                response.seal(payload_len, |covered| transfer_pec(pec, read_byte, covered))
            else {
                return Ok(FrameOutcome::ReadRefused);
            };
            bus.stage_private_read(response_frame)?;
            Ok(FrameOutcome::ReadStaged { payload_len })
        }
    }
}

// The minimum leaves room for a payload byte, so the subtraction in
// `WritePayloadLimit::VALUE` cannot underflow.
const _: () = assert!(MIN_MAX_WRITE_LENGTH > WRITE_FRAMING_LEN);

/// The payload limit that `serve_private_write` derives from
/// [`I3cTargetBus::MAX_WRITE_LENGTH`] by taking off the command code, the
/// length field and the PEC. The build fails for a `MAX_WRITE_LENGTH` below
/// [`MIN_MAX_WRITE_LENGTH`].
struct WritePayloadLimit<B>(PhantomData<B>);

impl<B: I3cTargetBus> WritePayloadLimit<B> {
    const VALUE: usize = {
        assert!(B::MAX_WRITE_LENGTH >= MIN_MAX_WRITE_LENGTH);
        B::MAX_WRITE_LENGTH - WRITE_FRAMING_LEN
    };
}
