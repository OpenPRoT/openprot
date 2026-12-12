// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use zerocopy::{Immutable, IntoBytes, KnownLayout, TryFromBytes};

use crate::frame::RESERVED_LEN;
use crate::{MalformedFrame, StatusPayload};

/// Whether the Recovery Agent process took the request.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub enum ResponseCode {
    /// The Recovery Agent process applied the request.
    Ok = 0,
    /// The request frame did not decode, so the Recovery Agent process applied
    /// no request and changed neither the status nor the [user signal](crate).
    Malformed = 1,
}

/// A response of the Recovery Agent process. Each response carries the
/// status after the request, so the orchestrator reads the status from the
/// response to `Start` and `Stop` as well as from the response to
/// `QueryStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Response {
    /// The first byte of the response frame.
    pub code: ResponseCode,
    /// The status after the Recovery Agent process applied the request. For a
    /// `Malformed` response the Recovery Agent process applied no request, so
    /// the response carries the status from before the request.
    pub payload: StatusPayload,
}

/// The bytes in front of the status. The encoder writes `reserved` as 0,
/// and the decoder ignores `reserved`.
#[repr(C)]
#[derive(Debug, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
struct ResponseHeader {
    code: ResponseCode,
    reserved: [u8; RESERVED_LEN],
}

const HEADER_LEN: usize = size_of::<ResponseHeader>();

/// The header, then the status as [`StatusPayload::encode`] writes the status.
#[repr(C)]
#[derive(IntoBytes, Immutable)]
struct ResponseWire {
    header: ResponseHeader,
    payload: [u8; StatusPayload::WIRE_LEN],
}

impl Response {
    /// The length of the response layout in the [crate docs](crate).
    /// [`Response::decode`] refuses a frame of any other length.
    pub const WIRE_LEN: usize = HEADER_LEN + StatusPayload::WIRE_LEN;

    /// Writes the code byte, 0 to each reserved byte, then the status as
    /// [`StatusPayload::encode`] writes the status.
    pub fn encode(&self) -> [u8; Self::WIRE_LEN] {
        // `transmute!` checks at build time that the layout has `WIRE_LEN`
        // bytes, so the encoder has no copy that can panic.
        zerocopy::transmute!(ResponseWire {
            header: ResponseHeader {
                code: self.code,
                reserved: [0; RESERVED_LEN],
            },
            payload: self.payload.encode(),
        })
    }

    /// Decodes `bytes`, and ignores the reserved bytes.
    ///
    /// # Errors
    ///
    /// `decode` returns [`MalformedFrame::Length`] when `bytes` has a length
    /// other than [`Response::WIRE_LEN`], and
    /// [`MalformedFrame::UndefinedValue`] for an undefined code or a status
    /// that [`StatusPayload::decode`] refuses.
    pub fn decode(bytes: &[u8]) -> Result<Self, MalformedFrame> {
        if bytes.len() != Self::WIRE_LEN {
            return Err(MalformedFrame::Length(bytes.len()));
        }
        let (header, payload) = bytes.split_at(HEADER_LEN);
        let header = ResponseHeader::try_read_from_bytes(header)
            .map_err(|_| MalformedFrame::UndefinedValue)?;
        Ok(Self {
            code: header.code,
            payload: StatusPayload::decode(payload)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use core::mem::offset_of;

    use super::*;
    use crate::{ActivatedImages, AgentStatus};

    const RUNNING: StatusPayload = StatusPayload {
        activated: ActivatedImages::new(0),
        status: AgentStatus::Running,
    };

    #[test]
    fn each_code_decodes_to_the_code_it_encodes() {
        for code in [ResponseCode::Ok, ResponseCode::Malformed] {
            let sent = Response {
                code,
                payload: RUNNING,
            };
            assert_eq!(Response::decode(&sent.encode()), Ok(sent));
        }
    }

    #[test]
    fn a_response_encodes_the_code_zeroed_reserved_bytes_and_the_status() {
        let bytes = Response {
            code: ResponseCode::Malformed,
            payload: RUNNING,
        }
        .encode();
        assert_eq!(bytes[..HEADER_LEN], [1, 0, 0, 0]);
        assert_eq!(bytes[HEADER_LEN..], RUNNING.encode());
    }

    #[test]
    fn decode_ignores_nonzero_reserved_bytes() {
        let sent = Response {
            code: ResponseCode::Ok,
            payload: RUNNING,
        };
        let mut bytes = sent.encode();
        bytes[offset_of!(ResponseHeader, reserved)..HEADER_LEN].fill(u8::MAX);
        assert_eq!(Response::decode(&bytes), Ok(sent));
    }

    #[test]
    fn decode_refuses_an_undefined_code_or_another_length() {
        let mut bytes = Response {
            code: ResponseCode::Ok,
            payload: RUNNING,
        }
        .encode();
        assert_eq!(
            Response::decode(&bytes[1..]),
            Err(MalformedFrame::Length(Response::WIRE_LEN - 1))
        );
        let long = [bytes.as_slice(), &[0]].concat();
        assert_eq!(
            Response::decode(&long),
            Err(MalformedFrame::Length(Response::WIRE_LEN + 1))
        );
        bytes[offset_of!(ResponseHeader, code)] = ResponseCode::Malformed as u8 + 1;
        assert_eq!(
            Response::decode(&bytes),
            Err(MalformedFrame::UndefinedValue)
        );
    }

    #[test]
    fn decode_refuses_a_status_that_the_status_decode_refuses() {
        let mut bytes = Response {
            code: ResponseCode::Ok,
            payload: RUNNING,
        }
        .encode();
        // A zeroed status carries the undefined status tag 0.
        bytes[HEADER_LEN..].fill(0);
        assert_eq!(
            StatusPayload::decode(&bytes[HEADER_LEN..]),
            Err(MalformedFrame::UndefinedValue)
        );
        assert_eq!(
            Response::decode(&bytes),
            Err(MalformedFrame::UndefinedValue)
        );
    }
}
