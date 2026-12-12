// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use util_error::{self as error, ErrorCode};
use util_types::Opcode;
use zerocopy::{Immutable, KnownLayout, TryFromBytes};

/// The opcode of the `Start` request.
pub const IPC_OP_RECOVERY_AGENT_START: Opcode = Op::Start.opcode();
/// The opcode of the `Stop` request.
pub const IPC_OP_RECOVERY_AGENT_STOP: Opcode = Op::Stop.opcode();
/// The opcode of the `QueryStatus` request.
pub const IPC_OP_RECOVERY_AGENT_QUERY_STATUS: Opcode = Op::QueryStatus.opcode();

/// The operation of a request. The discriminant of each variant is the
/// opcode, and [`Request::decode`] converts an opcode with the derived
/// `TryFromBytes`, so a new variant needs no second list or `match`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, Immutable, KnownLayout)]
pub enum Op {
    /// The Recovery Agent process drops any earlier sequence and starts a new
    /// sequence, whose first step reads `PROT_CAP`.
    Start = u32::from_le_bytes(*b"RAST"),
    /// The Recovery Agent process drops the sequence and makes no register
    /// access until the next `Start` request.
    Stop = u32::from_le_bytes(*b"RASP"),
    /// The Recovery Agent process starts and drops no sequence, and responds
    /// with the status.
    QueryStatus = u32::from_le_bytes(*b"RAQS"),
}

impl Op {
    /// The opcode that [`Request::encode`] writes for `self`.
    pub const fn opcode(self) -> Opcode {
        Opcode::new((self as u32).to_le_bytes())
    }
}

/// A request from the orchestrator to the Recovery Agent process. No
/// operation has a payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    /// The operation that the opcode of the request frame names.
    pub op: Op,
}

impl Request {
    /// The length of the request layout in the [crate docs](crate).
    /// [`Request::decode`] refuses a frame of any other length.
    pub const WIRE_LEN: usize = size_of::<Opcode>();

    /// Writes the opcode of the operation.
    #[must_use]
    pub fn encode(&self) -> [u8; Self::WIRE_LEN] {
        u32::from(self.op.opcode()).to_le_bytes()
    }

    /// Decodes `bytes`.
    ///
    /// # Errors
    ///
    /// `decode` returns [`IPC_ERROR_BAD_REQ_LEN`](error::IPC_ERROR_BAD_REQ_LEN)
    /// when `bytes` has a length other than [`Request::WIRE_LEN`], and
    /// [`IPC_ERROR_UNKNOWN_OP`](error::IPC_ERROR_UNKNOWN_OP) for an opcode that
    /// names no [`Op`].
    pub fn decode(bytes: &[u8]) -> Result<Self, ErrorCode> {
        let bytes: [u8; Self::WIRE_LEN] =
            bytes.try_into().map_err(|_| error::IPC_ERROR_BAD_REQ_LEN)?;
        // The wire carries the opcode in little-endian order, and the derived
        // `TryFromBytes` reads the discriminant in native order.
        let opcode = u32::from_le_bytes(bytes).to_ne_bytes();
        let Ok(op) = Op::try_read_from_bytes(&opcode) else {
            return Err(error::IPC_ERROR_UNKNOWN_OP);
        };
        Ok(Self { op })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_returns_the_op_of_each_ascii_opcode() {
        for (opcode, op) in [
            (*b"RAST", Op::Start),
            (*b"RASP", Op::Stop),
            (*b"RAQS", Op::QueryStatus),
        ] {
            assert_eq!(
                Request::decode(&opcode),
                Ok(Request { op }),
                "opcode {opcode:?}"
            );
        }
    }

    #[test]
    fn a_request_encodes_the_ascii_opcode() {
        assert_eq!(Request { op: Op::Start }.encode(), *b"RAST");
        assert_eq!(Request { op: Op::Stop }.encode(), *b"RASP");
        assert_eq!(
            Request {
                op: Op::QueryStatus
            }
            .encode(),
            *b"RAQS"
        );
    }

    #[test]
    fn decode_refuses_an_unknown_opcode_with_ipc_error_unknown_op() {
        for opcode in [[0; Request::WIRE_LEN], *b"FLIN"] {
            assert_eq!(
                Request::decode(&opcode),
                Err(error::IPC_ERROR_UNKNOWN_OP),
                "opcode {opcode:?}"
            );
        }
    }

    #[test]
    fn decode_refuses_a_short_or_a_long_frame_with_ipc_error_bad_req_len() {
        let bytes = Request { op: Op::Start }.encode();
        assert_eq!(
            Request::decode(&bytes[1..]),
            Err(error::IPC_ERROR_BAD_REQ_LEN)
        );
        let long = [bytes.as_slice(), &[0]].concat();
        assert_eq!(Request::decode(&long), Err(error::IPC_ERROR_BAD_REQ_LEN));
    }
}
