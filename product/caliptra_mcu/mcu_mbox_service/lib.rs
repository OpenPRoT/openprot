// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The commands of the MCU mailbox service of the Caliptra MCU, and the
//! adapter from the `veer_mcu_mbox` driver to `openprot_mcu_mbox_server`.
//!
//! [`Commands`] carries out the commands that the service supports:
//!
//! - `MC_FIRMWARE_VERSION`: index 0 is the version of the Caliptra runtime,
//!   which the Caliptra core reports, and index 1 is the version of the MCU
//!   runtime. Index 2, the version of the SoC firmware, is not supported.
//! - `MC_DEVICE_CAPABILITIES`: the capabilities of the Caliptra core, which
//!   the Caliptra core reports, then those of the MCU ROM and the MCU
//!   runtime.
//!
//! The requests and responses are the structures of
//! `caliptra_mcu_mbox_common::messages`, and their contents are those of
//! caliptra-mcu-sw's MCU mailbox service
//! (`platforms/emulator/runtime/userspace/apps/user/src/caliptra_cmd_handler`).
//!
//! [`serve_pending`] answers the commands that are waiting in a mailbox. The
//! crate does not wait for commands: the process of each image does.

#![cfg_attr(not(test), no_std)]

use caliptra_mcu_config::capabilities::McuRuntimeCapabilities;
use caliptra_mcu_mbox_common::messages::{
    CommandId, DeviceCapsReq, FirmwareVersionReq, FwIndex, McuResponseVarSize,
};
use openprot_mcu_mbox_api::{firmware_version, DeviceCapabilities, CALIPTRA_CAPABILITIES_LEN};
use openprot_mcu_mbox_server::{
    CommandError, Error, Handler, MailboxId, Request, Server, TransportError,
};
use veer_caliptra_mailbox::{CaliptraMailbox, ResponsePart};
use veer_mcu_mbox::{MboxMmio, McuMailbox, Status};
use zerocopy::{FromBytes, IntoBytes};

/// The Caliptra core, which reports its version and capabilities.
pub trait CaliptraCore {
    /// The version of the Caliptra runtime, packed as `firmware_version`
    /// expects (the third revision word of the response to Caliptra's
    /// `VERSION` command).
    fn runtime_version(&self) -> Result<u32, CommandError>;
    /// The capabilities that Caliptra's `CAPABILITIES` command returns.
    fn capabilities(&self) -> Result<[u8; CALIPTRA_CAPABILITIES_LEN], CommandError>;
}

/// The Caliptra core through its mailbox.
pub struct Caliptra<'a>(pub &'a dyn CaliptraMailbox);

/// Size in words of the response to Caliptra's `VERSION` command
/// (`FipsVersionResp`): the checksum, the FIPS status, the mode, three
/// revision words and a 12-byte name.
const VERSION_RESPONSE_WORDS: usize = 9;

/// Index of the word of the `VERSION` response that holds the version of
/// the Caliptra runtime (`fips_rev[2]`).
const RUNTIME_REVISION_WORD: usize = 5;

/// Size in words of the header of a Caliptra response: the checksum and the
/// FIPS status.
const CALIPTRA_HEADER_WORDS: usize = 2;

/// Size in words of the response to Caliptra's `CAPABILITIES` command.
const CAPABILITIES_RESPONSE_WORDS: usize = CALIPTRA_HEADER_WORDS + CALIPTRA_CAPABILITIES_LEN / 4;

impl Caliptra<'_> {
    /// Runs `command`, which has no request body, and returns its response.
    /// Fails unless the response is exactly `N` words long.
    fn execute<const N: usize>(&self, command: u32) -> Result<[u32; N], CommandError> {
        let mut response = [0u32; N];
        let len = self
            .0
            .execute(command, &[], &mut [ResponsePart::Words(&mut response)])
            .map_err(|_| CommandError::Failed)?;
        if Some(len) != N.checked_mul(4) {
            return Err(CommandError::Failed);
        }
        Ok(response)
    }
}

impl CaliptraCore for Caliptra<'_> {
    fn runtime_version(&self) -> Result<u32, CommandError> {
        let response: [u32; VERSION_RESPONSE_WORDS] =
            self.execute(caliptra_api::mailbox::CommandId::VERSION.0)?;
        response
            .get(RUNTIME_REVISION_WORD)
            .copied()
            .ok_or(CommandError::Failed)
    }

    fn capabilities(&self) -> Result<[u8; CALIPTRA_CAPABILITIES_LEN], CommandError> {
        let response: [u32; CAPABILITIES_RESPONSE_WORDS] =
            self.execute(caliptra_api::mailbox::CommandId::CAPABILITIES.0)?;
        let (_, capabilities) = response.split_at(CALIPTRA_HEADER_WORDS);
        let mut bytes = [0u8; CALIPTRA_CAPABILITIES_LEN];
        bytes
            .as_mut_bytes()
            .copy_from_slice(capabilities.as_bytes());
        Ok(bytes)
    }
}

/// The commands of the service.
pub struct Commands<C> {
    caliptra: C,
    mcu_rom_capabilities: u32,
    mcu_runtime_version: u32,
    mcu_runtime_capabilities: McuRuntimeCapabilities,
}

/// [`FwIndex::CaliptraCore`] as the index of a request.
const CALIPTRA_CORE: u32 = FwIndex::CaliptraCore as u32;
/// [`FwIndex::McuRuntime`] as the index of a request.
const MCU_RUNTIME: u32 = FwIndex::McuRuntime as u32;
/// [`FwIndex::SoC`] as the index of a request.
const SOC: u32 = FwIndex::SoC as u32;

/// Copies `bytes` to the start of `response` and returns their length.
fn write(response: &mut [u8], bytes: &[u8]) -> Result<usize, CommandError> {
    response
        .get_mut(..bytes.len())
        .ok_or(CommandError::Failed)?
        .copy_from_slice(bytes);
    Ok(bytes.len())
}

impl<C: CaliptraCore> Commands<C> {
    /// The commands with these values for the MCU:
    ///
    /// - `mcu_rom_capabilities`: what the MCU ROM recorded in its handoff
    ///   table, or 0.
    /// - `mcu_runtime_version`: the version of the MCU runtime, packed as
    ///   `firmware_version` expects.
    /// - `mcu_runtime_capabilities`: the capabilities of the MCU runtime.
    pub const fn new(
        caliptra: C,
        mcu_rom_capabilities: u32,
        mcu_runtime_version: u32,
        mcu_runtime_capabilities: McuRuntimeCapabilities,
    ) -> Self {
        Self {
            caliptra,
            mcu_rom_capabilities,
            mcu_runtime_version,
            mcu_runtime_capabilities,
        }
    }

    fn firmware_version(&self, request: &[u8], response: &mut [u8]) -> Result<usize, CommandError> {
        let request = FirmwareVersionReq::read_from_bytes(request)
            .map_err(|_| CommandError::InvalidRequest)?;
        let packed = match request.index {
            CALIPTRA_CORE => self.caliptra.runtime_version()?,
            MCU_RUNTIME => self.mcu_runtime_version,
            SOC => return Err(CommandError::Unsupported),
            _ => return Err(CommandError::InvalidRequest),
        };
        let version = firmware_version(packed);
        let bytes = version
            .as_bytes_partial()
            .map_err(|_| CommandError::Failed)?;
        write(response, bytes)
    }

    fn device_capabilities(
        &self,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, CommandError> {
        DeviceCapsReq::read_from_bytes(request).map_err(|_| CommandError::InvalidRequest)?;
        let caps = DeviceCapabilities::new(
            &self.caliptra.capabilities()?,
            self.mcu_rom_capabilities,
            self.mcu_runtime_capabilities.bits(),
            0,
            0,
        );
        write(response, caps.response().as_bytes())
    }
}

impl<C: CaliptraCore> Handler for Commands<C> {
    fn handle(
        &mut self,
        command: CommandId,
        request: &[u8],
        response: &mut [u8],
    ) -> Result<usize, CommandError> {
        match command {
            CommandId::MC_FIRMWARE_VERSION => self.firmware_version(request, response),
            CommandId::MC_DEVICE_CAPABILITIES => self.device_capabilities(request, response),
            _ => Err(CommandError::Unsupported),
        }
    }
}

/// A command in an MCU mailbox, for the server.
struct MboxRequest<'a, M: MboxMmio>(veer_mcu_mbox::Request<'a, M>);

impl<M: MboxMmio> Request for MboxRequest<'_, M> {
    fn command(&self) -> u32 {
        self.0.command()
    }

    fn user(&self) -> u32 {
        self.0.user()
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn read(&self, offset: usize, buf: &mut [u8]) -> Result<(), TransportError> {
        self.0.read(offset, buf).map_err(|_| TransportError)
    }

    fn complete(self, response: &[u8]) -> Result<(), TransportError> {
        self.0
            .respond(Status::Complete, response)
            .map_err(|_| TransportError)
    }

    fn fail(self) {
        let _ = self.0.finish(Status::Failure, 0);
    }
}

/// Answers the commands that are waiting in `mbox`, which is `mailbox`, with
/// `server`. Calls `failed` with the command and the error for each command
/// that fails.
pub fn serve_pending<H: Handler, M: MboxMmio, const N: usize>(
    server: &mut Server<'_, H, N>,
    mailbox: MailboxId,
    mbox: &mut McuMailbox<M>,
    mut failed: impl FnMut(u32, Error),
) {
    while let Some(request) = mbox.request() {
        let command = request.command();
        if let Err(error) = server.serve(mailbox, MboxRequest(request)) {
            failed(command, error);
        }
    }
}

/// A short name of `error` for a log.
pub fn error_name(error: Error) -> &'static str {
    match error {
        Error::RequestTooLarge => "request too large",
        Error::RequestTooShort => "request too short",
        Error::Checksum => "wrong checksum",
        Error::NotRouted => "not routed to this mailbox",
        Error::Denied => "requester not allowed",
        Error::Command(CommandError::Unsupported) => "unsupported",
        Error::Command(CommandError::InvalidRequest) => "invalid request",
        Error::Command(CommandError::Failed) => "failed",
        Error::ResponseLength => "wrong response length",
        Error::Transport => "mailbox released",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeCaliptra {
        version: Result<u32, CommandError>,
        capabilities: Result<[u8; 16], CommandError>,
    }

    impl CaliptraCore for FakeCaliptra {
        fn runtime_version(&self) -> Result<u32, CommandError> {
            self.version
        }

        fn capabilities(&self) -> Result<[u8; 16], CommandError> {
            self.capabilities
        }
    }

    fn commands() -> Commands<FakeCaliptra> {
        Commands::new(
            FakeCaliptra {
                version: Ok(0x0203_0004),
                capabilities: Ok(core::array::from_fn(|i| i as u8 + 1)),
            },
            0x0000_0003,
            0x0000_0001,
            McuRuntimeCapabilities::MCI_MAILBOX_SERVICE,
        )
    }

    /// Has `commands` handle `command` with `payload` after a request
    /// header, and returns the response.
    fn handle(
        commands: &mut Commands<FakeCaliptra>,
        command: CommandId,
        payload: &[u8],
    ) -> Result<Vec<u8>, CommandError> {
        let mut request = vec![0; 4];
        request.extend_from_slice(payload);
        let mut response = [0u8; 128];
        let len = commands.handle(command, &request, &mut response)?;
        Ok(response[..len].to_vec())
    }

    /// A version response: a header of zeros, the length and `text`.
    fn version(text: &[u8]) -> Vec<u8> {
        let mut response = vec![0; 8];
        response.extend_from_slice(&(text.len() as u32).to_le_bytes());
        response.extend_from_slice(text);
        response
    }

    fn index(index: u32) -> [u8; 4] {
        index.to_le_bytes()
    }

    #[test]
    fn firmware_versions() {
        let mut commands = commands();
        let command = CommandId::MC_FIRMWARE_VERSION;
        assert_eq!(
            handle(&mut commands, command, &index(0)),
            Ok(version(b"2.3.4"))
        );
        assert_eq!(
            handle(&mut commands, command, &index(1)),
            Ok(version(b"0.0.1"))
        );
        assert_eq!(
            handle(&mut commands, command, &index(2)),
            Err(CommandError::Unsupported)
        );
        assert_eq!(
            handle(&mut commands, command, &index(3)),
            Err(CommandError::InvalidRequest)
        );
    }

    #[test]
    fn a_firmware_version_request_is_one_word() {
        let mut commands = commands();
        for payload in [&[][..], &[1, 0, 0], &[1, 0, 0, 0, 0]] {
            assert_eq!(
                handle(&mut commands, CommandId::MC_FIRMWARE_VERSION, payload),
                Err(CommandError::InvalidRequest),
                "{payload:?}"
            );
        }
    }

    #[test]
    fn caliptra_errors_fail_the_command() {
        let mut commands = Commands::new(
            FakeCaliptra {
                version: Err(CommandError::Failed),
                capabilities: Err(CommandError::Failed),
            },
            0,
            0,
            McuRuntimeCapabilities::empty(),
        );
        assert_eq!(
            handle(&mut commands, CommandId::MC_FIRMWARE_VERSION, &index(0)),
            Err(CommandError::Failed)
        );
        assert_eq!(
            handle(&mut commands, CommandId::MC_DEVICE_CAPABILITIES, &[]),
            Err(CommandError::Failed)
        );
        // The MCU runtime version does not ask Caliptra.
        assert!(handle(&mut commands, CommandId::MC_FIRMWARE_VERSION, &index(1)).is_ok());
    }

    #[test]
    fn device_capabilities() {
        let mut commands = commands();
        let response = handle(&mut commands, CommandId::MC_DEVICE_CAPABILITIES, &[]).unwrap();
        let mut expected = vec![0; 8];
        expected.extend(1..=16);
        expected.extend_from_slice(&[0, 0, 0, 3, 0, 0, 0, 0x40]);
        expected.extend_from_slice(&[0; 40]);
        assert_eq!(response, expected);
        assert_eq!(
            handle(&mut commands, CommandId::MC_DEVICE_CAPABILITIES, &[0]),
            Err(CommandError::InvalidRequest)
        );
    }

    #[test]
    fn other_commands_are_unsupported() {
        let mut commands = commands();
        assert_eq!(
            handle(&mut commands, CommandId::MC_GET_LOG, &[]),
            Err(CommandError::Unsupported)
        );
    }
}
