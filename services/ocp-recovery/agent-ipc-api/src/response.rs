// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use util_error::{ErrorCode, IPC_STATUS_LEN};
use zerocopy::little_endian::U32;
use zerocopy::{Immutable, IntoBytes};

use crate::{MalformedFrame, StatusPayload};

/// A response of the Recovery Agent process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    /// The Recovery Agent process applied the request. The response carries
    /// the status after the request, so the orchestrator reads the status
    /// from the response to `Start` and `Stop` as well as from the response
    /// to `QueryStatus`.
    Applied(StatusPayload),
    /// The request frame did not decode, so the Recovery Agent process
    /// applied no request and changed neither the status nor the
    /// [user signal](crate).
    Refused(ErrorCode),
}

/// The bytes of an `Applied` response. [`Response::encode`] builds a
/// `Refused` response in the same layout, with a zeroed `payload`, and
/// returns the length of the status word alone.
#[repr(C)]
#[derive(IntoBytes, Immutable)]
struct ResponseWire {
    status_word: U32,
    payload: [u8; StatusPayload::WIRE_LEN],
}

impl Response {
    /// The length of an `Applied` response, the longer of the 2 layouts in
    /// the [crate docs](crate).
    pub const WIRE_LEN: usize = size_of::<ResponseWire>();

    /// Writes the response into `frame` and returns the length of the
    /// response: [`Response::WIRE_LEN`] for `Applied`, and
    /// [`IPC_STATUS_LEN`] for `Refused`. The caller sends the first bytes of
    /// `frame` up to that length.
    #[must_use]
    pub fn encode(&self, frame: &mut [u8; Self::WIRE_LEN]) -> usize {
        let (wire, len) = match self {
            Self::Applied(payload) => (
                ResponseWire {
                    status_word: U32::new(0),
                    payload: payload.encode(),
                },
                Self::WIRE_LEN,
            ),
            Self::Refused(code) => (
                ResponseWire {
                    status_word: U32::new(u32::from(*code)),
                    payload: [0; StatusPayload::WIRE_LEN],
                },
                IPC_STATUS_LEN,
            ),
        };
        // `transmute!` checks at build time that the layout has `WIRE_LEN`
        // bytes, so the encoder has no copy that can panic.
        *frame = zerocopy::transmute!(wire);
        len
    }

    /// Decodes `bytes`.
    ///
    /// # Errors
    ///
    /// `decode` returns [`MalformedFrame::Length`] for a frame shorter than
    /// [`IPC_STATUS_LEN`], for a status word of 0 in a frame of a length other
    /// than [`Response::WIRE_LEN`], and for an [`ErrorCode`] in a frame of a
    /// length other than [`IPC_STATUS_LEN`]. For a status that
    /// [`StatusPayload::decode`] refuses, `decode` returns
    /// [`MalformedFrame::UndefinedValue`].
    pub fn decode(bytes: &[u8]) -> Result<Self, MalformedFrame> {
        let length = MalformedFrame::Length(bytes.len());
        let Some((status, payload)) = bytes.split_first_chunk::<IPC_STATUS_LEN>() else {
            return Err(length);
        };
        match ErrorCode::check_status(u32::from_le_bytes(*status)) {
            Err(code) if payload.is_empty() => Ok(Self::Refused(code)),
            // `StatusPayload::decode` would report the length of the payload
            // and not the length of the frame.
            Ok(()) if payload.len() == StatusPayload::WIRE_LEN => {
                Ok(Self::Applied(StatusPayload::decode(payload)?))
            }
            _ => Err(length),
        }
    }
}

#[cfg(test)]
mod tests {
    use util_error as error;

    use super::*;
    use crate::{ActivatedImages, AgentStatus};

    const RUNNING: StatusPayload = StatusPayload {
        activated: ActivatedImages::new(0),
        status: AgentStatus::Running,
    };

    #[test]
    fn each_response_decodes_to_the_response_it_encodes() {
        for sent in [
            Response::Applied(RUNNING),
            Response::Refused(error::IPC_ERROR_UNKNOWN_OP),
        ] {
            let mut frame = [0; Response::WIRE_LEN];
            let len = sent.encode(&mut frame);
            let encoded = frame.get(..len).expect("encode returns at most WIRE_LEN");
            assert_eq!(Response::decode(encoded), Ok(sent));
        }
    }

    #[test]
    fn an_applied_response_encodes_status_word_0_and_the_payload() {
        let mut frame = [0; Response::WIRE_LEN];
        assert_eq!(
            Response::Applied(RUNNING).encode(&mut frame),
            Response::WIRE_LEN
        );
        assert_eq!(frame[..IPC_STATUS_LEN], [0; IPC_STATUS_LEN]);
        assert_eq!(frame[IPC_STATUS_LEN..], RUNNING.encode());
    }

    #[test]
    fn a_refused_response_encodes_the_error_code_alone() {
        let mut frame = [0; Response::WIRE_LEN];
        let code = error::IPC_ERROR_BAD_REQ_LEN;
        assert_eq!(Response::Refused(code).encode(&mut frame), IPC_STATUS_LEN);
        assert_eq!(frame[..IPC_STATUS_LEN], u32::from(code).to_le_bytes());
    }

    #[test]
    fn decode_refuses_another_length_with_length() {
        let mut applied = [0; Response::WIRE_LEN];
        let len = Response::Applied(RUNNING).encode(&mut applied);
        assert_eq!(
            len,
            Response::WIRE_LEN,
            "an applied response fills the frame"
        );
        let short = &applied[..Response::WIRE_LEN - 1];
        assert_eq!(
            Response::decode(short),
            Err(MalformedFrame::Length(Response::WIRE_LEN - 1))
        );
        let long = [applied.as_slice(), &[0]].concat();
        assert_eq!(
            Response::decode(&long),
            Err(MalformedFrame::Length(Response::WIRE_LEN + 1))
        );
        // An error code followed by a payload.
        let mut refused_with_payload = applied;
        refused_with_payload[..IPC_STATUS_LEN]
            .copy_from_slice(&u32::from(error::IPC_ERROR_UNKNOWN_OP).to_le_bytes());
        assert_eq!(
            Response::decode(&refused_with_payload),
            Err(MalformedFrame::Length(Response::WIRE_LEN))
        );
        assert_eq!(
            Response::decode(&applied[..IPC_STATUS_LEN - 1]),
            Err(MalformedFrame::Length(IPC_STATUS_LEN - 1))
        );
    }

    #[test]
    fn decode_refuses_a_status_that_the_status_decode_refuses_with_undefined_value() {
        // A zeroed frame carries status word 0 and the undefined status tag 0.
        let bytes = [0; Response::WIRE_LEN];
        assert_eq!(
            StatusPayload::decode(&bytes[IPC_STATUS_LEN..]),
            Err(MalformedFrame::UndefinedValue)
        );
        assert_eq!(
            Response::decode(&bytes),
            Err(MalformedFrame::UndefinedValue)
        );
    }
}
