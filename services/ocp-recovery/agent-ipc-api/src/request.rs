// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use zerocopy::{Immutable, IntoBytes, KnownLayout, TryFromBytes};

use crate::frame::RESERVED_LEN;
use crate::MalformedFrame;

/// The operation of a request. The values start at 1, for the reason the
/// [crate docs](crate) give.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub enum Op {
    /// The Recovery Agent process drops any earlier sequence and starts a new
    /// sequence, whose first step reads `PROT_CAP`.
    Start = 1,
    /// The Recovery Agent process drops the sequence and makes no register
    /// access until the next `Start` request.
    Stop = 2,
    /// The Recovery Agent process starts and drops no sequence, and responds
    /// with the status.
    QueryStatus = 3,
}

/// A request from the orchestrator to the Recovery Agent process. No
/// operation has a payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    /// The first byte of the request frame.
    pub op: Op,
}

/// The bytes of a [`Request`]. The encoder writes `reserved` as 0, and the
/// decoder ignores `reserved`.
#[derive(Debug, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
struct RequestWire {
    op: Op,
    reserved: [u8; RESERVED_LEN],
}

impl Request {
    /// The length of the request layout in the [crate docs](crate).
    /// [`Request::decode`] refuses a frame of any other length.
    pub const WIRE_LEN: usize = size_of::<RequestWire>();

    /// Writes the op byte, and 0 to each reserved byte.
    pub fn encode(&self) -> [u8; Self::WIRE_LEN] {
        // `transmute!` checks at build time that the layout has `WIRE_LEN`
        // bytes, so the encoder has no copy that can panic.
        zerocopy::transmute!(RequestWire {
            op: self.op,
            reserved: [0; RESERVED_LEN],
        })
    }

    /// Decodes `bytes`, and ignores the reserved bytes.
    ///
    /// # Errors
    ///
    /// `decode` returns [`MalformedFrame::Length`] when `bytes` has a length
    /// other than [`Request::WIRE_LEN`], and [`MalformedFrame::UndefinedValue`]
    /// for an undefined operation.
    pub fn decode(bytes: &[u8]) -> Result<Self, MalformedFrame> {
        if bytes.len() != Self::WIRE_LEN {
            return Err(MalformedFrame::Length(bytes.len()));
        }
        let wire =
            RequestWire::try_read_from_bytes(bytes).map_err(|_| MalformedFrame::UndefinedValue)?;
        Ok(Self { op: wire.op })
    }
}

#[cfg(test)]
mod tests {
    use core::mem::offset_of;

    use super::*;

    #[test]
    fn each_op_decodes_to_the_op_it_encodes() {
        for op in [Op::Start, Op::Stop, Op::QueryStatus] {
            let sent = Request { op };
            assert_eq!(Request::decode(&sent.encode()), Ok(sent));
        }
    }

    #[test]
    fn a_request_encodes_the_op_and_zeroed_reserved_bytes() {
        assert_eq!(Request { op: Op::Stop }.encode(), [2, 0, 0, 0]);
    }

    #[test]
    fn decode_ignores_nonzero_reserved_bytes() {
        let mut bytes = Request { op: Op::Start }.encode();
        bytes[offset_of!(RequestWire, reserved)..].fill(u8::MAX);
        assert_eq!(Request::decode(&bytes), Ok(Request { op: Op::Start }));
    }

    #[test]
    fn decode_refuses_an_undefined_op() {
        for op in [0, Op::QueryStatus as u8 + 1] {
            let mut bytes = Request { op: Op::Start }.encode();
            bytes[offset_of!(RequestWire, op)] = op;
            assert_eq!(
                Request::decode(&bytes),
                Err(MalformedFrame::UndefinedValue),
                "op {op}"
            );
        }
    }

    #[test]
    fn decode_refuses_a_short_or_a_long_frame() {
        let bytes = Request { op: Op::Start }.encode();
        assert_eq!(
            Request::decode(&bytes[1..]),
            Err(MalformedFrame::Length(Request::WIRE_LEN - 1))
        );
        let long = [bytes.as_slice(), &[0]].concat();
        assert_eq!(
            Request::decode(&long),
            Err(MalformedFrame::Length(Request::WIRE_LEN + 1))
        );
    }
}
