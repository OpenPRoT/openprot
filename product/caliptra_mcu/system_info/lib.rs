// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The system info service of the Caliptra MCU. It tells userspace what the
//! caliptra-mcu-sw ROM recorded in its handoff table: the version of the
//! table, where the ROM got the runtime image, and what the ROM image
//! supports.
//!
//! The server process (`server_main.rs`) maps the ROM table and answers
//! each request with a [`Server`]. A process with a channel to it asks
//! through a [`Client`].
//!
//! # Wire format
//!
//! A request is one little-endian `u32`, an [`Opcode`]. A response is two
//! little-endian `u32`s, a [`Status`] and a value, so a client's receive
//! buffer has to hold [`RESPONSE_SIZE`] bytes. The server process answers a
//! client whose buffer is smaller with an empty response. The status of each
//! response is one of these:
//!
//! | Status | When | Value |
//! |---|---|---|
//! | [`Status::Ok`] | The table has the field. | The field. |
//! | [`Status::NoTable`] | The ROM did not write a table. | 0 |
//! | [`Status::UnsupportedVersion`] | The table's major version is not [`veer_handoff::MAJOR_VERSION`]. | The major version. |
//! | [`Status::Unsupported`] | The table's minor version does not have the field. | 0 |
//! | [`Status::Invalid`] | The field holds a value that the server does not know. | The field. |
//! | [`Status::BadRequest`] | The request is not 4 bytes or not an [`Opcode`]. | 0 |
//!
//! The fields are:
//!
//! - [`Opcode::HandoffVersion`]: the major version in the upper 16 bits and
//!   the minor version in the lower 16 bits.
//! - [`Opcode::FirmwareBootType`]: a [`FirmwareBootType`] value.
//! - [`Opcode::RomCapabilities`]: the [`RomCapabilities`] bits, including
//!   bits that this crate does not name.

#![cfg_attr(not(test), no_std)]

use util_transport::{Dispatch, DispatchError, Transport, TransportError};
use veer_handoff::{BootTypeError, Error as HandoffError, Handoff};

pub use veer_handoff::{FirmwareBootType, RomCapabilities};

/// Size of a request.
pub const REQUEST_SIZE: usize = 4;

/// Size of a response.
pub const RESPONSE_SIZE: usize = 8;

/// What a request asks for.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opcode {
    /// The version of the handoff table.
    HandoffVersion = 1,
    /// Where the ROM got the runtime image.
    FirmwareBootType = 2,
    /// What the ROM image supports.
    RomCapabilities = 3,
}

impl TryFrom<u32> for Opcode {
    type Error = Status;

    /// Decodes an opcode. Fails with [`Status::BadRequest`], the status the
    /// server answers with, if `value` is not one.
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::HandoffVersion),
            2 => Ok(Self::FirmwareBootType),
            3 => Ok(Self::RomCapabilities),
            _ => Err(Status::BadRequest),
        }
    }
}

impl From<Opcode> for u32 {
    fn from(opcode: Opcode) -> Self {
        opcode as u32
    }
}

/// The outcome of a request. The crate documentation lists when the server
/// sends each one.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok = 0,
    NoTable = 1,
    UnsupportedVersion = 2,
    Unsupported = 3,
    Invalid = 4,
    BadRequest = 5,
}

impl TryFrom<u32> for Status {
    type Error = Error;

    /// Decodes a status. Fails with [`Error::Protocol`] if `value` is not
    /// one.
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Ok),
            1 => Ok(Self::NoTable),
            2 => Ok(Self::UnsupportedVersion),
            3 => Ok(Self::Unsupported),
            4 => Ok(Self::Invalid),
            5 => Ok(Self::BadRequest),
            _ => Err(Error::Protocol),
        }
    }
}

impl From<Status> for u32 {
    fn from(status: Status) -> Self {
        status as u32
    }
}

/// The version of the handoff table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandoffVersion {
    pub major: u16,
    pub minor: u16,
}

/// Answers requests from a handoff table. It holds no state between
/// requests.
pub struct Server<'a> {
    handoff: Result<Handoff<'a>, HandoffError>,
}

impl<'a> Server<'a> {
    /// Serves `handoff`, the result of [`Handoff::at`] or [`Handoff::new`].
    /// With an error, the server answers every well-formed request with the
    /// matching status.
    pub const fn new(handoff: Result<Handoff<'a>, HandoffError>) -> Self {
        Self { handoff }
    }

    fn answer(&self, request: &[u8]) -> (Status, u32) {
        let Ok(request) = <[u8; REQUEST_SIZE]>::try_from(request) else {
            return (Status::BadRequest, 0);
        };
        let opcode = match Opcode::try_from(u32::from_le_bytes(request)) {
            Ok(opcode) => opcode,
            Err(status) => return (status, 0),
        };
        let handoff = match self.handoff {
            Ok(handoff) => handoff,
            Err(HandoffError::NoTable) => return (Status::NoTable, 0),
            Err(HandoffError::UnsupportedVersion(major)) => {
                return (Status::UnsupportedVersion, u32::from(major));
            }
        };
        match opcode {
            Opcode::HandoffVersion => (
                Status::Ok,
                (u32::from(handoff.major_version()) << 16) | u32::from(handoff.minor_version()),
            ),
            Opcode::FirmwareBootType => match handoff.firmware_boot_type() {
                Ok(boot_type) => (Status::Ok, u32::from(u8::from(boot_type))),
                Err(BootTypeError::Unsupported) => (Status::Unsupported, 0),
                Err(BootTypeError::Invalid(value)) => (Status::Invalid, u32::from(value)),
            },
            Opcode::RomCapabilities => match handoff.rom_capabilities() {
                Some(capabilities) => (Status::Ok, capabilities.bits()),
                None => (Status::Unsupported, 0),
            },
        }
    }
}

impl Dispatch for Server<'_> {
    /// Writes a response of [`RESPONSE_SIZE`] bytes to the start of
    /// `response`. Fails only if `response` is shorter than that, and then
    /// writes nothing.
    fn dispatch(&mut self, request: &[u8], response: &mut [u8]) -> Result<usize, DispatchError> {
        let Some(out) = response.first_chunk_mut::<RESPONSE_SIZE>() else {
            return Err(DispatchError::ResponseTooSmall);
        };
        let (status, value) = self.answer(request);
        let [s0, s1, s2, s3] = u32::from(status).to_le_bytes();
        let [v0, v1, v2, v3] = value.to_le_bytes();
        *out = [s0, s1, s2, s3, v0, v1, v2, v3];
        Ok(RESPONSE_SIZE)
    }
}

/// Why a [`Client`] request failed.
///
/// The handoff table does not change during a boot, so a request that fails
/// with an error other than [`Error::Transport`] fails the same way when it
/// is sent again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The round-trip to the server failed.
    Transport(TransportError),
    /// The ROM did not write a handoff table.
    NoTable,
    /// The table has a major version that the server does not know.
    UnsupportedVersion(u16),
    /// The ROM's handoff version does not have the field.
    Unsupported,
    /// The field holds a value that the server does not know.
    Invalid(u32),
    /// The response does not follow the wire format, or the server says
    /// that the request does not.
    Protocol,
}

/// Asks the system info server for the fields of the handoff table, one
/// request for each call.
///
/// Each call blocks as long as the transport's `transact` does. The server
/// answers from memory, without waiting on hardware or other processes.
pub struct Client<T> {
    transport: T,
}

impl<T: Transport> Client<T> {
    /// A client that sends its requests over `transport`.
    pub const fn new(transport: T) -> Self {
        Self { transport }
    }

    /// The version of the handoff table.
    pub fn handoff_version(&mut self) -> Result<HandoffVersion, Error> {
        let value = self.request(Opcode::HandoffVersion)?;
        Ok(HandoffVersion {
            major: (value >> 16) as u16,
            minor: value as u16,
        })
    }

    /// Where the ROM got the runtime image.
    pub fn firmware_boot_type(&mut self) -> Result<FirmwareBootType, Error> {
        let value = self.request(Opcode::FirmwareBootType)?;
        FirmwareBootType::try_from(value as u8).map_err(|_| Error::Protocol)
    }

    /// What the ROM image supports, including bits that [`RomCapabilities`]
    /// does not name. A set bit does not mean that this boot used the
    /// feature.
    pub fn rom_capabilities(&mut self) -> Result<RomCapabilities, Error> {
        let value = self.request(Opcode::RomCapabilities)?;
        Ok(RomCapabilities::from_bits_retain(value))
    }

    /// Sends `opcode` and returns the value of a response with
    /// [`Status::Ok`].
    fn request(&mut self, opcode: Opcode) -> Result<u32, Error> {
        let mut response = [0; RESPONSE_SIZE];
        let len = self
            .transport
            .transact(&u32::from(opcode).to_le_bytes(), &mut response)
            .map_err(Error::Transport)?;
        if len != RESPONSE_SIZE {
            return Err(Error::Protocol);
        }
        let [s0, s1, s2, s3, v0, v1, v2, v3] = response;
        let value = u32::from_le_bytes([v0, v1, v2, v3]);
        match Status::try_from(u32::from_le_bytes([s0, s1, s2, s3]))? {
            Status::Ok => Ok(value),
            Status::NoTable => Err(Error::NoTable),
            Status::UnsupportedVersion => Err(Error::UnsupportedVersion(value as u16)),
            Status::Unsupported => Err(Error::Unsupported),
            Status::Invalid => Err(Error::Invalid(value)),
            Status::BadRequest => Err(Error::Protocol),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veer_handoff::{RomTable, MARKER};

    /// A ROM table as the ROM writes it at handoff version 1.3 for a
    /// streaming boot, changed by `edit`.
    fn table(edit: impl FnOnce(&mut RomTable)) -> RomTable {
        let mut table = RomTable {
            marker: MARKER,
            major_version: 1,
            minor_version: 3,
            ocp_lock: [0; 3],
            firmware_boot_type: FirmwareBootType::Streaming.into(),
            reserved: [0; 3],
            rom_capabilities: 0x81,
            padding: [0; 36],
        };
        edit(&mut table);
        table
    }

    /// Carries each request to a server in the same process.
    struct Loopback<'a>(Server<'a>);

    impl Transport for Loopback<'_> {
        fn transact(&mut self, req: &[u8], resp: &mut [u8]) -> Result<usize, TransportError> {
            Ok(self.0.dispatch(req, resp)?)
        }
    }

    fn client(table: &RomTable) -> Client<Loopback<'_>> {
        Client::new(Loopback(Server::new(Handoff::new(table))))
    }

    /// Answers every request with `response`.
    struct Fixed(&'static [u8]);

    impl Transport for Fixed {
        fn transact(&mut self, _req: &[u8], resp: &mut [u8]) -> Result<usize, TransportError> {
            let out = resp
                .get_mut(..self.0.len())
                .ok_or(TransportError::TooLarge)?;
            out.copy_from_slice(self.0);
            Ok(self.0.len())
        }
    }

    fn dispatch(server: &mut Server<'_>, request: &[u8]) -> [u8; RESPONSE_SIZE] {
        let mut response = [0xff; RESPONSE_SIZE];
        assert_eq!(server.dispatch(request, &mut response), Ok(RESPONSE_SIZE));
        response
    }

    #[test]
    fn reads_each_field() {
        let table = table(|_| {});
        let mut client = client(&table);
        assert_eq!(
            client.handoff_version(),
            Ok(HandoffVersion { major: 1, minor: 3 })
        );
        assert_eq!(client.firmware_boot_type(), Ok(FirmwareBootType::Streaming));
        assert_eq!(
            client.rom_capabilities(),
            Ok(RomCapabilities::STREAMING_BOOT_I3C | RomCapabilities::DOT_BOOT)
        );
    }

    #[test]
    fn keeps_unnamed_capability_bits() {
        let table = table(|t| t.rom_capabilities = 0x8000_0001);
        let capabilities = client(&table).rom_capabilities().unwrap();
        assert_eq!(capabilities.bits(), 0x8000_0001);
    }

    #[test]
    fn reports_a_missing_table() {
        let table = table(|t| t.marker = 0);
        let mut client = client(&table);
        assert_eq!(client.handoff_version(), Err(Error::NoTable));
        assert_eq!(client.firmware_boot_type(), Err(Error::NoTable));
        assert_eq!(client.rom_capabilities(), Err(Error::NoTable));
    }

    #[test]
    fn reports_an_unknown_major_version() {
        let table = table(|t| t.major_version = 2);
        let mut client = client(&table);
        assert_eq!(client.handoff_version(), Err(Error::UnsupportedVersion(2)));
        assert_eq!(client.rom_capabilities(), Err(Error::UnsupportedVersion(2)));
    }

    #[test]
    fn reports_fields_that_the_minor_version_does_not_have() {
        let table = table(|t| t.minor_version = 1);
        let mut client = client(&table);
        assert_eq!(
            client.handoff_version(),
            Ok(HandoffVersion { major: 1, minor: 1 })
        );
        assert_eq!(client.firmware_boot_type(), Err(Error::Unsupported));
        assert_eq!(client.rom_capabilities(), Err(Error::Unsupported));
    }

    #[test]
    fn reports_an_unknown_boot_type() {
        let table = table(|t| t.firmware_boot_type = 9);
        assert_eq!(client(&table).firmware_boot_type(), Err(Error::Invalid(9)));
    }

    #[test]
    fn rejects_a_malformed_request() {
        let table = table(|_| {});
        let mut server = Server::new(Handoff::new(&table));
        let bad_request = [5, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(dispatch(&mut server, &[]), bad_request);
        assert_eq!(dispatch(&mut server, &[1, 0, 0]), bad_request);
        assert_eq!(dispatch(&mut server, &[1, 0, 0, 0, 0]), bad_request);
        assert_eq!(dispatch(&mut server, &[0, 0, 0, 0]), bad_request);
        assert_eq!(dispatch(&mut server, &[4, 0, 0, 0]), bad_request);
        assert_eq!(dispatch(&mut server, &[1, 0, 0, 1]), bad_request);
    }

    #[test]
    fn encodes_the_response_in_little_endian() {
        let table = table(|t| t.rom_capabilities = 0x0403_0201);
        let mut server = Server::new(Handoff::new(&table));
        assert_eq!(
            dispatch(&mut server, &[3, 0, 0, 0]),
            [0, 0, 0, 0, 1, 2, 3, 4]
        );
        assert_eq!(
            dispatch(&mut server, &[1, 0, 0, 0]),
            [0, 0, 0, 0, 3, 0, 1, 0]
        );
    }

    #[test]
    fn needs_room_for_the_response() {
        let table = table(|_| {});
        let mut server = Server::new(Handoff::new(&table));
        let mut response = [0xaa; RESPONSE_SIZE - 1];
        assert_eq!(
            server.dispatch(&[1, 0, 0, 0], &mut response),
            Err(DispatchError::ResponseTooSmall)
        );
        assert_eq!(response, [0xaa; RESPONSE_SIZE - 1]);
    }

    #[test]
    fn rejects_a_malformed_response() {
        // Too short, an unknown status, and the status of a bad request.
        let cases: [(&'static [u8], Error); 3] = [
            (&[0, 0, 0, 0, 2, 0, 0], Error::Protocol),
            (&[6, 0, 0, 0, 0, 0, 0, 0], Error::Protocol),
            (&[5, 0, 0, 0, 0, 0, 0, 0], Error::Protocol),
        ];
        for (response, expected) in cases {
            assert_eq!(
                Client::new(Fixed(response)).handoff_version(),
                Err(expected)
            );
        }
        // A boot type that is not one.
        let mut client = Client::new(Fixed(&[0, 0, 0, 0, 4, 0, 0, 0]));
        assert_eq!(client.firmware_boot_type(), Err(Error::Protocol));
    }
}
