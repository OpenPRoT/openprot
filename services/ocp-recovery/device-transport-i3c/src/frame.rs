// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The byte layout of the recovery frames on I3C, and the parsing of a
//! received private write.
//!
//! OCP Recovery 1.2, section 8.4, gives the frames below. The code derives
//! each offset from `size_of` of the header structs.
//!
//! ```text
//! private write, write command        private write, read select
//! +--------------------------+        +--------------------------+
//! | command          (1)     |        | command          (1)     |
//! | length LSB, MSB  (2)     |        | PEC              (1)     |
//! | payload          (length)|        +--------------------------+
//! | PEC              (1)     |
//! +--------------------------+        private read, response
//!                                     +--------------------------+
//!                                     | length LSB, MSB  (2)     |
//!                                     | payload          (length)|
//!                                     | PEC              (1)     |
//!                                     +--------------------------+
//! ```
//!
//! The length counts the payload only. The frames above omit the address
//! byte. The PEC covers the address byte first, and the address byte is not
//! part of `frame`.

use core::mem::size_of;

use openprot_ocp_recovery_api::command::MAX_REGISTER_RESPONSE;
use zerocopy::little_endian::U16;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

/// The PEC holds a CRC-8, so the PEC takes 1 byte at the end of each frame.
pub const PEC_SIZE: usize = 1;

/// The largest frame that a private read returns. The payload holds up to
/// [`MAX_REGISTER_RESPONSE`] bytes.
pub const MAX_READ_RESPONSE_FRAME: usize =
    size_of::<ReadResponseHeader>() + MAX_REGISTER_RESPONSE + PEC_SIZE;

/// The length of a write frame without the payload: the command code, the
/// length field and the PEC.
pub(crate) const WRITE_FRAMING_LEN: usize = size_of::<WriteHeader>() + PEC_SIZE;

/// The first bytes of a write command: the command code and the length of the
/// payload that follows.
#[repr(C)]
#[derive(Debug, Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
pub struct WriteHeader {
    /// The command code, which `dispatch_read` and `dispatch_write` look up in
    /// the command table and refuse with `UnsupportedCommand` when the table
    /// has no such command.
    pub command: u8,
    /// The payload length, little endian.
    pub length: U16,
}

/// The bytes of a read select before the PEC: the command code, with no
/// length field.
#[repr(C)]
#[derive(Debug, Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
pub struct ReadSelectHeader {
    /// The command code, as in [`WriteHeader::command`].
    pub command: u8,
}

/// The first bytes of the frame that a private read returns.
#[repr(C)]
#[derive(Debug, Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
pub struct ReadResponseHeader {
    /// The payload length, little endian.
    pub length: U16,
}

// `Frame::parse` tells the 2 private writes apart by the frame length alone,
// so a read select has to be shorter than the shortest write.
const _: () = assert!(size_of::<ReadSelectHeader>() < size_of::<WriteHeader>());

// The length field holds every payload length up to `MAX_REGISTER_RESPONSE`.
const _: () = assert!(MAX_REGISTER_RESPONSE <= u16::MAX as usize);

/// A private write split into the bytes the PEC covers, the PEC the Recovery
/// Agent sent, and the kind of private write.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Frame<'a> {
    covered: &'a [u8],
    received_pec: u8,
    kind: PrivateWrite<'a>,
}

/// A private write that the Device received. The frame length tells a read
/// select from a write.
#[derive(Debug, Clone, Copy)]
pub(crate) enum PrivateWrite<'a> {
    /// A frame of a command code and a PEC, which selects a register for the
    /// private read that follows.
    ReadSelect {
        /// The command code the private read serves.
        command: u8,
    },
    /// A write command with the payload bytes that arrived.
    Write {
        /// The command code of the register the write targets.
        command: u8,
        /// The length the Recovery Agent put in the length field.
        declared_length: usize,
        /// The bytes after the header, PEC excluded.
        payload: &'a [u8],
    },
}

impl<'a> Frame<'a> {
    /// Splits `frame` without checking the PEC. Returns `None` for a frame of
    /// a length that [`DiscardCause::FrameLength`] names.
    ///
    /// [`DiscardCause::FrameLength`]: crate::DiscardCause::FrameLength
    pub(crate) fn parse(frame: &'a [u8]) -> Option<Self> {
        let (pec, covered) = frame.split_last()?;
        let kind = if covered.len() == size_of::<ReadSelectHeader>() {
            let (header, _) = ReadSelectHeader::ref_from_prefix(covered).ok()?;
            PrivateWrite::ReadSelect {
                command: header.command,
            }
        } else {
            let (header, payload) = WriteHeader::ref_from_prefix(covered).ok()?;
            PrivateWrite::Write {
                command: header.command,
                declared_length: usize::from(header.length.get()),
                payload,
            }
        };
        Some(Self {
            covered,
            received_pec: *pec,
            kind,
        })
    }

    /// The bytes the PEC covers after the address byte.
    pub(crate) fn covered(&self) -> &'a [u8] {
        self.covered
    }

    pub(crate) fn received_pec(&self) -> u8 {
        self.received_pec
    }

    pub(crate) fn kind(&self) -> PrivateWrite<'a> {
        self.kind
    }
}

/// The frame of a private read, built in place so `dispatch_read` writes the
/// payload behind the length field. `seal` writes the PEC behind the last
/// payload byte, and `pec_room` keeps 1 byte for the PEC of a full payload.
#[repr(C)]
#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
pub(crate) struct ReadResponse {
    header: ReadResponseHeader,
    payload: [u8; MAX_REGISTER_RESPONSE],
    pec_room: u8,
}

// The buffer holds the header, the largest payload and the PEC, so a frame of
// any payload fits.
const _: () = assert!(size_of::<ReadResponse>() == MAX_READ_RESPONSE_FRAME);

impl ReadResponse {
    pub(crate) const fn new() -> Self {
        Self {
            header: ReadResponseHeader {
                length: U16::new(0),
            },
            payload: [0; MAX_REGISTER_RESPONSE],
            pec_room: 0,
        }
    }

    /// The space for the payload, which `dispatch_read` fills.
    pub(crate) fn payload_mut(&mut self) -> &mut [u8] {
        &mut self.payload
    }

    /// Writes the length field and the PEC around a payload of `payload_len`
    /// bytes, and returns the frame. `pec_of` computes the PEC over the length
    /// field and the payload. Returns `None` for a `payload_len` above
    /// [`MAX_REGISTER_RESPONSE`].
    pub(crate) fn seal(
        &mut self,
        payload_len: usize,
        pec_of: impl FnOnce(&[u8]) -> u8,
    ) -> Option<&[u8]> {
        if payload_len > MAX_REGISTER_RESPONSE {
            return None;
        }
        self.header.length = U16::new(u16::try_from(payload_len).ok()?);
        let covered_len = size_of::<ReadResponseHeader>().checked_add(payload_len)?;
        let frame_len = covered_len.checked_add(PEC_SIZE)?;
        let bytes = self.as_mut_bytes();
        let pec = pec_of(bytes.get(..covered_len)?);
        *bytes.get_mut(covered_len)? = pec;
        bytes.get(..frame_len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_of_0_bytes_has_no_pec_and_no_command() {
        assert!(Frame::parse(&[]).is_none());
    }

    #[test]
    fn a_frame_of_1_byte_has_a_pec_and_no_command() {
        assert!(Frame::parse(&[0x22]).is_none());
    }

    #[test]
    fn a_frame_of_3_bytes_is_neither_a_read_select_nor_a_write() {
        assert!(Frame::parse(&[0x26, 0x00, 0x00]).is_none());
    }

    #[test]
    fn a_frame_of_2_bytes_is_a_read_select_with_the_command_and_the_pec() {
        let frame = Frame::parse(&[0x22, 0xa2]).expect("a read select frame parses");
        assert!(matches!(
            frame.kind(),
            PrivateWrite::ReadSelect { command: 0x22 }
        ));
        assert_eq!(frame.covered(), &[0x22]);
        assert_eq!(frame.received_pec(), 0xa2);
    }

    /// The parts of a write frame, or `None` for another frame.
    fn write_parts(frame: &Frame<'_>) -> Option<(u8, usize, Vec<u8>)> {
        match frame.kind() {
            PrivateWrite::Write {
                command,
                declared_length,
                payload,
            } => Some((command, declared_length, payload.to_vec())),
            PrivateWrite::ReadSelect { .. } => None,
        }
    }

    #[test]
    fn a_frame_of_4_bytes_is_a_write_of_an_empty_payload() {
        let frame = Frame::parse(&[0x26, 0x00, 0x00, 0x99])
            .expect("a write frame with an empty payload parses");
        assert_eq!(write_parts(&frame), Some((0x26, 0, vec![])));
        assert_eq!(frame.covered(), &[0x26, 0x00, 0x00]);
        assert_eq!(frame.received_pec(), 0x99);
    }

    #[test]
    fn a_write_reads_the_length_field_little_endian_and_keeps_the_payload_apart() {
        let frame = Frame::parse(&[0x2f, 0x02, 0x01, 0xaa, 0xbb, 0x55])
            .expect("a write frame with a payload parses");
        assert_eq!(write_parts(&frame), Some((0x2f, 0x0102, vec![0xaa, 0xbb])));
        assert_eq!(frame.received_pec(), 0x55);
    }

    #[test]
    fn the_read_response_header_stores_the_length_little_endian() {
        let header = ReadResponseHeader {
            length: U16::new(0x0102),
        };
        assert_eq!(header.as_bytes(), &[0x02, 0x01]);
    }

    #[test]
    fn seal_puts_the_length_field_before_the_payload_and_the_pec_after_it() {
        let mut response = ReadResponse::new();
        response.payload_mut()[..3].copy_from_slice(&[0xaa, 0xbb, 0xcc]);

        let mut covered_seen = [0u8; 5];
        let frame = response
            .seal(3, |covered| {
                covered_seen.copy_from_slice(covered);
                0x77
            })
            .expect("the payload fits the largest register response");

        assert_eq!(frame, &[0x03, 0x00, 0xaa, 0xbb, 0xcc, 0x77]);
        assert_eq!(covered_seen, [0x03, 0x00, 0xaa, 0xbb, 0xcc]);
    }

    #[test]
    fn seal_refuses_a_payload_larger_than_the_largest_register_response() {
        let mut response = ReadResponse::new();
        assert!(response.seal(MAX_REGISTER_RESPONSE + 1, |_| 0).is_none());
        assert!(response.seal(MAX_REGISTER_RESPONSE, |_| 0).is_some());
    }
}
