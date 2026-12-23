// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Driver for the Caliptra mailbox, which the MCU uses to send commands to
//! the Caliptra core.
//!
//! This is a port of the mailbox code in caliptra-mcu-sw
//! `romtime/src/soc_manager.rs` (`CaliptraSoC::start_mailbox_req` and
//! `finish_mailbox_resp`). Like that code, it handles requests and responses
//! as 32-bit words and polls for the response. It does not support
//! interrupts.
//!
//! A request is the checksum word followed by the request body. A response is
//! a checksum word, a FIPS status word and the response body. Both are
//! described in the Caliptra runtime README and defined in caliptra-sw
//! `api/src/mailbox.rs`.
//!
//! A caller gives the body of a request as a list of [`RequestPart`]s and
//! the buffers for a response as a list of [`ResponsePart`]s. The driver
//! moves the words between those buffers and the mailbox registers, so it
//! needs no buffer of its own. [`Mailbox::send`] and [`Mailbox::receive`]
//! have no type parameters, so the firmware has one copy of each.
//!
//! A request that does not fit in the mailbox goes through the external
//! mailbox command ([`CaliptraMailbox::execute_external`]): the request is
//! in memory that Caliptra reads over AXI, and the mailbox carries its
//! address.
//!
//! The driver also has the commands that replace the running MCU image. A
//! SoC manifest does not fit in the mailbox, so
//! [`CaliptraMailbox::auth_manifest`] takes the address of the request, and
//! [`auth_manifest_header`] returns the header that the caller stores in
//! front of the manifest. [`CaliptraMailbox::start_mcu_activation`] sends
//! `ACTIVATE_FIRMWARE` for the MCU image.
//!
//! [`CaliptraMailbox::verify_caliptra_firmware`] and
//! [`CaliptraMailbox::load_caliptra_firmware`] send `FIRMWARE_VERIFY` and
//! `FIRMWARE_LOAD` for a Caliptra firmware bundle, which Caliptra also reads
//! over AXI. Caliptra accepts the external mailbox command only from a
//! caller of its privilege level 0 (PL0).
//!
//! The drivers of the commands take a [`CaliptraMailbox`], which a process
//! that has the mailbox registers implements with [`Mailbox`] and a client
//! of the mailbox service implements over IPC.

#![no_std]

use core::ptr::with_exposed_provenance;

use caliptra_api::mailbox::{
    ActivateFirmwareReq, CommandId, FirmwareVerifyResp, FirmwareVerifyResult, SetAuthManifestReq,
    MAX_CMB_DATA_SIZE,
};
use caliptra_ss_registers::mbox::bits::{MboxExecute, MboxLock, MboxStatus};
use caliptra_ss_registers::mbox::regs::Mbox;
use caliptra_ss_registers::soc::regs::Soc;
use tock_registers::interfaces::{Readable, Writeable};

/// Size of the mailbox in bytes when Caliptra is part of a subsystem
/// (`MBOX_SIZE_SUBSYSTEM` in caliptra-sw).
pub const MAILBOX_SIZE: usize = 16 * 1024;

/// Size in bytes of the header of a `VERIFY_AUTH_MANIFEST` or
/// `SET_AUTH_MANIFEST` request: the checksum and the size of the manifest.
/// The manifest follows the header.
pub const AUTH_MANIFEST_HEADER_SIZE: usize = 8;

/// The largest SoC manifest that Caliptra accepts.
pub const MAX_AUTH_MANIFEST_SIZE: usize = SetAuthManifestReq::MAX_MAN_SIZE;

/// Number of manifest bytes that [`auth_manifest_header`] reads at once.
const CHECKSUM_PART: usize = 64;

/// Maximum number of status polls for one command. caliptra-mcu-sw uses the
/// same limit (`CaliptraSoC::MAX_WAIT_CYCLES`).
const POLL_LIMIT: u32 = 400_000;

/// Maximum number of status polls for `FIRMWARE_LOAD`. Caliptra resets its
/// core for this command, and its ROM checks and copies the bundle before it
/// completes the command.
const FIRMWARE_LOAD_POLL_LIMIT: u32 = 8 * POLL_LIMIT;

/// Errors from the mailbox.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum MailboxError {
    /// The request does not fit in the mailbox, or a manifest is larger
    /// than [`MAX_AUTH_MANIFEST_SIZE`]. From a client of the mailbox service:
    /// the request, or the space that the client has for the response, does
    /// not fit in the buffers of the service.
    RequestTooLarge,
    /// The mailbox lock is held, by another user of the mailbox or by a
    /// command that was sent and whose response was not received.
    Busy,
    /// The lock register read 0 again after the read that takes the lock.
    /// The mailbox registers are probably not readable, for example because
    /// Caliptra does not accept the AXI user of the MCU.
    Unreadable,
    /// Caliptra did not complete the command within the poll limit of the
    /// command.
    Timeout,
    /// Caliptra reported that the command failed. The value is Caliptra's
    /// fatal firmware error register, or its non-fatal one if the fatal one
    /// is zero.
    CommandFailed(u32),
    /// The command completed without a response.
    NoResponse,
    /// The mailbox status was not `DataReady`, `CmdComplete` or
    /// `CmdFailure`. The value is the status register.
    UnknownStatus(u32),
    /// The checksum of the response is wrong.
    InvalidChecksum,
    /// The mailbox service does not let this client send the command. Only
    /// a client of the service returns this error.
    NotPermitted,
    /// The request did not reach the mailbox service, or the answer of the
    /// service does not follow its protocol. Caliptra may have run the
    /// command. Only a client of the service returns this error.
    ServiceFailed,
}

/// A part of the body of a request.
#[derive(Debug, Copy, Clone)]
pub enum RequestPart<'a> {
    /// Words, sent in order.
    Words(&'a [u32]),
    /// Bytes, sent four to a word, with the first byte in the low bits of the
    /// word. If the length is not a multiple of 4, the last word is padded
    /// with zeros.
    Bytes(&'a [u8]),
    /// This number of zero words.
    Zeros(usize),
}

/// A buffer for a part of a response.
///
/// The words of a response fill the buffers of a list in order. A response
/// includes its checksum and FIPS status words, so they go to the first
/// buffer.
#[derive(Debug)]
pub enum ResponsePart<'a> {
    /// Takes one word of the response for each element.
    Words(&'a mut [u32]),
    /// Takes one word of the response for each four bytes, with the low bits
    /// of the word in the first byte. If the length is not a multiple of 4,
    /// the last bytes take one more word, and the bytes of that word that do
    /// not fit are discarded.
    Bytes(&'a mut [u8]),
}

/// An address on Caliptra's AXI bus.
///
/// The MCU cannot use it as a pointer: the MCU has another address for the
/// same memory, or none.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct AxiAddr(u64);

impl AxiAddr {
    pub const fn new(address: u64) -> Self {
        Self(address)
    }

    /// The low 32 bits of the address.
    pub const fn lo(self) -> u32 {
        self.0 as u32
    }

    /// The high 32 bits of the address.
    pub const fn hi(self) -> u32 {
        (self.0 >> 32) as u32
    }

    /// The address `bytes` after this one, or `None` if it does not fit in
    /// 64 bits.
    pub const fn checked_add(self, bytes: u64) -> Option<Self> {
        match self.0.checked_add(bytes) {
            Some(address) => Some(Self(address)),
            None => None,
        }
    }
}

/// A command that takes a SoC manifest.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum AuthManifestCommand {
    /// `VERIFY_AUTH_MANIFEST`: Caliptra checks the signatures of the
    /// manifest. The manifest that Caliptra uses stays the same.
    Verify,
    /// `SET_AUTH_MANIFEST`: Caliptra checks the signatures of the manifest
    /// and then authorizes images against it.
    Set,
}

impl AuthManifestCommand {
    const fn id(self) -> u32 {
        match self {
            Self::Verify => CommandId::VERIFY_AUTH_MANIFEST.0,
            Self::Set => CommandId::SET_AUTH_MANIFEST.0,
        }
    }
}

/// Returns the header of the request of `command` for a manifest of
/// `manifest_size` bytes.
///
/// `read(offset, buf)` fills `buf` with the bytes of the manifest at
/// `offset` and returns false if it cannot. The checksum in the header covers
/// the command and the manifest, so the two commands have different headers
/// for one manifest.
///
/// The request that [`CaliptraMailbox::auth_manifest`] sends is this header and then
/// the manifest. Caliptra reads the request as words: if the size of the
/// manifest is not a multiple of 4, the bytes after the manifest up to the
/// next multiple are part of the request and must be 0.
///
/// Returns `None` if the manifest is larger than [`MAX_AUTH_MANIFEST_SIZE`]
/// or `read` fails.
pub fn auth_manifest_header(
    command: AuthManifestCommand,
    manifest_size: usize,
    mut read: impl FnMut(usize, &mut [u8]) -> bool,
) -> Option<[u8; AUTH_MANIFEST_HEADER_SIZE]> {
    if manifest_size > MAX_AUTH_MANIFEST_SIZE {
        return None;
    }
    let size = manifest_size as u32;
    // The checksum is 0 minus the sum of the bytes of the command and of
    // the request after its first word.
    let mut sum = byte_sum(command.id()).wrapping_add(byte_sum(size));
    let mut buf = [0u8; CHECKSUM_PART];
    let mut offset = 0;
    while offset < manifest_size {
        let part = buf.get_mut(..(manifest_size - offset).min(CHECKSUM_PART))?;
        if !read(offset, part) {
            return None;
        }
        sum = part
            .iter()
            .fold(sum, |sum, &byte| sum.wrapping_add(byte as u32));
        offset += part.len();
    }
    let [c0, c1, c2, c3] = 0u32.wrapping_sub(sum).to_le_bytes();
    let [s0, s1, s2, s3] = size.to_le_bytes();
    Some([c0, c1, c2, c3, s0, s1, s2, s3])
}

/// Sends commands to the Caliptra core.
///
/// An implementation has [`execute`](Self::execute) and
/// [`send`](Self::send). The other methods send the commands whose request
/// Caliptra reads over AXI and the command that replaces the running MCU
/// image, through those two.
pub trait CaliptraMailbox {
    /// Sends command `cmd` and waits for its response. The implementation
    /// says what bounds the wait.
    ///
    /// `body` is the request without its first word, the checksum, as for
    /// [`Mailbox::send`]. The words of the response, including its checksum
    /// and FIPS status words, are stored in the buffers of `response`, in
    /// order. Words that do not fit are discarded. A buffer that the
    /// response does not reach is left as it is.
    ///
    /// Returns the length of the response in bytes, which can be more than
    /// `response` holds.
    ///
    /// After an error the buffers of `response` can hold part of a response.
    /// Caliptra has not run the command after
    /// [`MailboxError::RequestTooLarge`], [`MailboxError::Busy`],
    /// [`MailboxError::Unreadable`] and [`MailboxError::NotPermitted`].
    fn execute(
        &self,
        cmd: u32,
        body: &[RequestPart<'_>],
        response: &mut [ResponsePart<'_>],
    ) -> Result<usize, MailboxError>;

    /// Sends command `cmd` without waiting for its response. `body` is as
    /// for [`execute`](Self::execute).
    ///
    /// On success the mailbox stays locked, and every later command fails
    /// with [`MailboxError::Busy`]. The trait has no method that receives the
    /// response, so this is for a command whose response the MCU does not
    /// receive, such as the one of
    /// [`start_mcu_activation`](Self::start_mcu_activation).
    ///
    /// Caliptra has not received the command after
    /// [`MailboxError::RequestTooLarge`], [`MailboxError::Busy`],
    /// [`MailboxError::Unreadable`] and [`MailboxError::NotPermitted`].
    fn send(&self, cmd: u32, body: &[RequestPart<'_>]) -> Result<(), MailboxError>;

    /// The most bytes of data that this mailbox takes in one command of the
    /// cryptographic mailbox: Caliptra's limit of 4096, or less for a
    /// mailbox with smaller buffers.
    ///
    /// A driver that can split its data, such as the SHA driver, sends at
    /// most this much in a command. A command with more data can fail with
    /// [`MailboxError::RequestTooLarge`].
    fn max_cm_data_size(&self) -> usize {
        MAX_CMB_DATA_SIZE
    }

    /// Sends command `cmd`, whose request is in memory that Caliptra reads
    /// over AXI, and waits for its response, as [`execute`](Self::execute)
    /// does.
    ///
    /// `address` is the address of the request, and `size` is its size in
    /// bytes, a multiple of 4. The request starts with
    /// its checksum word, as a request in the mailbox does.
    fn execute_external(
        &self,
        cmd: u32,
        address: AxiAddr,
        size: u32,
        response: &mut [u32],
    ) -> Result<usize, MailboxError> {
        // The body of ExternalMailboxCmdReq: the command, the size of its
        // request and the address of its request.
        let body = [cmd, size, address.lo(), address.hi()];
        self.execute(
            CommandId::EXTERNAL_MAILBOX_CMD.0,
            &[RequestPart::Words(&body)],
            &mut [ResponsePart::Words(response)],
        )
    }

    /// Sends `command`, whose request is at `address`, and waits until
    /// Caliptra has completed it.
    ///
    /// The request is the header that [`auth_manifest_header`] returns for
    /// `command`, then the manifest of `manifest_size` bytes.
    fn auth_manifest(
        &self,
        command: AuthManifestCommand,
        address: AxiAddr,
        manifest_size: usize,
    ) -> Result<(), MailboxError> {
        if manifest_size > MAX_AUTH_MANIFEST_SIZE {
            return Err(MailboxError::RequestTooLarge);
        }
        let size = (AUTH_MANIFEST_HEADER_SIZE + manifest_size).next_multiple_of(4);
        let mut response = [0u32; 2];
        match self.execute_external(command.id(), address, size as u32, &mut response) {
            // The commands return no data.
            Ok(_) | Err(MailboxError::NoResponse) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Sends `FIRMWARE_VERIFY` for a Caliptra firmware bundle and returns
    /// whether Caliptra accepts it.
    ///
    /// The bundle is the `size` bytes at `address`, with no header in front
    /// of it. Caliptra checks the bundle as it does for
    /// [`load_caliptra_firmware`](Self::load_caliptra_firmware) and keeps
    /// running the firmware that it has.
    ///
    /// Returns `Ok(false)` if Caliptra rejects the bundle, and also if the
    /// response is not the response of an accepted bundle.
    fn verify_caliptra_firmware(&self, address: AxiAddr, size: u32) -> Result<bool, MailboxError> {
        // The response is its header (2 words) and the result.
        let mut response = [0u32; 3];
        let len =
            self.execute_external(CommandId::FIRMWARE_VERIFY.0, address, size, &mut response)?;
        let [_checksum, _fips_status, result] = response;
        Ok(
            len == size_of::<FirmwareVerifyResp>()
                && result == FirmwareVerifyResult::Success as u32,
        )
    }

    /// Sends `FIRMWARE_LOAD` for a Caliptra firmware bundle and waits until
    /// Caliptra has completed it.
    ///
    /// The bundle is the `size` bytes at `address`, with no header in front
    /// of it. Its FMC must be the FMC that Caliptra runs.
    ///
    /// Caliptra resets its core for this command. Its ROM checks the bundle,
    /// replaces Caliptra's runtime firmware with the runtime firmware of the
    /// bundle and completes the command. If the ROM rejects the bundle, the
    /// command fails with [`MailboxError::CommandFailed`] and Caliptra keeps
    /// the firmware that it has. In both cases Caliptra's firmware starts
    /// again after the command.
    ///
    /// A command that is sent before that firmware runs waits for it, within
    /// the poll limit of that command.
    ///
    /// The mailbox driver polls 8 times longer for this command than for
    /// other commands. After [`MailboxError::Timeout`] Caliptra can still be
    /// loading the bundle, and the next command can fail.
    fn load_caliptra_firmware(&self, address: AxiAddr, size: u32) -> Result<(), MailboxError> {
        let mut response = [0u32; 2];
        match self.execute_external(CommandId::FIRMWARE_LOAD.0, address, size, &mut response) {
            // The command returns no data.
            Ok(_) | Err(MailboxError::NoResponse) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Sends `ACTIVATE_FIRMWARE` for an MCU image of `image_size` bytes,
    /// without waiting for the response. The image is at the staging
    /// address that Caliptra's SoC manifest gives for the MCU image.
    ///
    /// Caliptra does not complete the command while the MCU runs. It raises
    /// the reset request of the MCI and waits for the MCU to acknowledge it
    /// and to ask the MCI for the MCU reset. It then copies the image to MCU
    /// SRAM, authorizes it against the SoC manifest and releases the MCU.
    /// The mailbox stays locked through the reset, and the caliptra-mcu-sw
    /// ROM receives the response.
    fn start_mcu_activation(&self, image_size: u32) -> Result<(), MailboxError> {
        // The body of ActivateFirmwareReq: the number of image identifiers,
        // the identifiers, the size of the MCU image and the flags.
        self.send(
            CommandId::ACTIVATE_FIRMWARE.0,
            &[
                RequestPart::Words(&[1, ActivateFirmwareReq::MCU_IMAGE_ID]),
                RequestPart::Zeros(ActivateFirmwareReq::MAX_FW_ID_COUNT - 1),
                RequestPart::Words(&[image_size, 0]),
            ],
        )
    }
}

impl CaliptraMailbox for Mailbox {
    fn execute(
        &self,
        cmd: u32,
        body: &[RequestPart<'_>],
        response: &mut [ResponsePart<'_>],
    ) -> Result<usize, MailboxError> {
        Mailbox::execute(self, cmd, body, response)
    }

    fn send(&self, cmd: u32, body: &[RequestPart<'_>]) -> Result<(), MailboxError> {
        Mailbox::send(self, cmd, body)
    }
}

/// The first word that [`Mailbox::send`] writes for `body`, or `None` if
/// `body` has no words.
fn first_word(body: &[RequestPart<'_>]) -> Option<u32> {
    body.iter().find_map(|part| match *part {
        RequestPart::Words(words) => words.first().copied(),
        RequestPart::Bytes(bytes) => {
            let mut word = [0; 4];
            word.iter_mut()
                .zip(bytes.chunks(4).next()?)
                .for_each(|(dst, &src)| *dst = src);
            Some(u32::from_le_bytes(word))
        }
        RequestPart::Zeros(count) => (count > 0).then_some(0),
    })
}

/// Maximum number of status polls for command `cmd` with the body `body`.
fn poll_limit(cmd: u32, body: &[RequestPart<'_>]) -> u32 {
    if cmd == CommandId::EXTERNAL_MAILBOX_CMD.0
        && first_word(body) == Some(CommandId::FIRMWARE_LOAD.0)
    {
        FIRMWARE_LOAD_POLL_LIMIT
    } else {
        POLL_LIMIT
    }
}

/// The Caliptra mailbox.
///
/// The methods take `&self`, so several drivers can hold a reference to one
/// `Mailbox`. Only one command can be in progress: [`send`](Self::send)
/// returns [`MailboxError::Busy`] until the response to the previous command
/// has been received.
pub struct Mailbox {
    mbox: &'static Mbox,
    soc: &'static Soc,
}

impl Mailbox {
    /// `mbox_base` and `soc_ifc_base` are the addresses of the Caliptra
    /// mailbox registers and SoC interface registers (`mbox_offset` and
    /// `soc_offset` in the caliptra-mcu-sw memory map).
    ///
    /// # Safety
    ///
    /// Both register blocks must be at the given addresses and stay mapped
    /// for the caller, and no other code on the MCU may use the mailbox.
    pub unsafe fn new(mbox_base: usize, soc_ifc_base: usize) -> Self {
        // SAFETY: the caller guarantees that the register blocks are at these
        // addresses and stay mapped. Their fields are only accessed with
        // volatile reads and writes.
        unsafe {
            Self {
                mbox: &*with_exposed_provenance(mbox_base),
                soc: &*with_exposed_provenance(soc_ifc_base),
            }
        }
    }

    /// Sends command `cmd` and waits for its response. See [`send`](Self::send)
    /// and [`receive`](Self::receive).
    ///
    /// The driver polls 8 times longer for the external mailbox command that
    /// carries `FIRMWARE_LOAD` than for other commands.
    pub fn execute(
        &self,
        cmd: u32,
        body: &[RequestPart<'_>],
        response: &mut [ResponsePart<'_>],
    ) -> Result<usize, MailboxError> {
        self.send(cmd, body)?;
        self.receive_within(response, poll_limit(cmd, body))
    }

    /// Sends command `cmd` without waiting for its response.
    ///
    /// `body` is the request without its first word. The first word is the
    /// checksum, which this function computes and sends.
    ///
    /// The length of the request is always a multiple of 4 bytes. A request
    /// whose last field has a variable length, such as `CmShaUpdateReq`,
    /// gives that length in an earlier field, so Caliptra does not count the
    /// zeros that pad the last word. A command that takes its data length
    /// from the length of the request cannot be sent with this function
    /// unless that length is a multiple of 4.
    ///
    /// On success the mailbox stays locked until [`receive`](Self::receive)
    /// is called.
    pub fn send(&self, cmd: u32, body: &[RequestPart<'_>]) -> Result<(), MailboxError> {
        // The checksum is 0 minus the sum of the bytes of `cmd` and `body`.
        let mut sum = byte_sum(cmd);
        let mut words: usize = 1;
        for part in body {
            let part_words = match *part {
                RequestPart::Words(part) => {
                    for &word in part {
                        sum = sum.wrapping_add(byte_sum(word));
                    }
                    part.len()
                }
                RequestPart::Bytes(part) => {
                    for &byte in part {
                        sum = sum.wrapping_add(byte as u32);
                    }
                    part.len().div_ceil(4)
                }
                RequestPart::Zeros(count) => count,
            };
            words = words.saturating_add(part_words);
        }
        if words > MAILBOX_SIZE / 4 {
            return Err(MailboxError::RequestTooLarge);
        }

        // Reading 0 from the lock register takes the lock.
        if self.mbox.mbox_lock.is_set(MboxLock::Lock) {
            return Err(MailboxError::Busy);
        }
        // The lock is now held, so the register reads 1.
        if !self.mbox.mbox_lock.is_set(MboxLock::Lock) {
            return Err(MailboxError::Unreadable);
        }
        self.mbox.mbox_cmd.set(cmd);
        self.mbox.mbox_dlen.set((words * 4) as u32);
        self.mbox.mbox_datain.set(0u32.wrapping_sub(sum));
        for part in body {
            match *part {
                RequestPart::Words(part) => {
                    for &word in part {
                        self.mbox.mbox_datain.set(word);
                    }
                }
                RequestPart::Bytes(part) => {
                    for bytes in part.chunks(4) {
                        let mut word = [0; 4];
                        word.iter_mut()
                            .zip(bytes)
                            .for_each(|(dst, &src)| *dst = src);
                        self.mbox.mbox_datain.set(u32::from_le_bytes(word));
                    }
                }
                RequestPart::Zeros(count) => {
                    for _ in 0..count {
                        self.mbox.mbox_datain.set(0);
                    }
                }
            }
        }
        self.mbox.mbox_execute.write(MboxExecute::Execute::SET);
        Ok(())
    }

    /// Waits for the response to the command that was sent, then releases the
    /// mailbox.
    ///
    /// The words of the response, including its checksum and FIPS status
    /// words, are stored in the buffers of `response`, in order. Words that
    /// do not fit are discarded. A buffer that the response does not reach
    /// is left as it is.
    ///
    /// The buffers are filled before the checksum is checked, so they are
    /// also filled for a response that fails with
    /// [`MailboxError::InvalidChecksum`].
    ///
    /// Returns the length of the response in bytes, which can be more than
    /// `response` holds.
    pub fn receive(&self, response: &mut [ResponsePart<'_>]) -> Result<usize, MailboxError> {
        self.receive_within(response, POLL_LIMIT)
    }

    /// Does what [`receive`](Self::receive) does, with at most `polls` status
    /// polls.
    fn receive_within(
        &self,
        response: &mut [ResponsePart<'_>],
        polls: u32,
    ) -> Result<usize, MailboxError> {
        let result = self.read_response(response, polls);
        // Clearing the execute register ends the command and releases the
        // lock. This is also done after an error so that the next command can
        // take the lock.
        self.mbox.mbox_execute.write(MboxExecute::Execute::CLEAR);
        result
    }

    /// Waits for Caliptra to finish the command, for at most `polls` status
    /// polls, then reads the response.
    fn read_response(
        &self,
        response: &mut [ResponsePart<'_>],
        polls: u32,
    ) -> Result<usize, MailboxError> {
        use MboxStatus::Status::Value;
        match self.wait(polls)? {
            Some(Value::DataReady) => {}
            Some(Value::CmdComplete) => return Err(MailboxError::NoResponse),
            Some(Value::CmdFailure) => {
                let fatal = self.soc.cptra_fw_error_fatal.get();
                let code = if fatal != 0 {
                    fatal
                } else {
                    self.soc.cptra_fw_error_non_fatal.get()
                };
                return Err(MailboxError::CommandFailed(code));
            }
            _ => return Err(MailboxError::UnknownStatus(self.mbox.mbox_status.get())),
        }

        let len = self.mbox.mbox_dlen.get() as usize;
        let mut checksum = 0;
        let mut sum: u32 = 0;
        let mut index = 0;
        // Reads the next word of the response, or returns `None` after its
        // last word.
        let mut next = || {
            let i = index;
            if i >= len.div_ceil(4) {
                return None;
            }
            index += 1;
            let mut word = self.mbox.mbox_dataout.get();
            if i == 0 {
                checksum = word;
            } else {
                // Only the first `len` bytes of the response are valid.
                let mut bytes = word.to_le_bytes();
                let valid = len.saturating_sub(i * 4);
                bytes.iter_mut().skip(valid).for_each(|byte| *byte = 0);
                word = u32::from_le_bytes(bytes);
                sum = sum.wrapping_add(byte_sum(word));
            }
            Some(word)
        };
        // Each loop reads a word only when it has a place for it, so every
        // word that fits is stored.
        for part in response {
            match part {
                ResponsePart::Words(part) => {
                    for (slot, word) in part.iter_mut().zip(core::iter::from_fn(&mut next)) {
                        *slot = word;
                    }
                }
                ResponsePart::Bytes(part) => {
                    for (bytes, word) in part.chunks_mut(4).zip(core::iter::from_fn(&mut next)) {
                        bytes
                            .iter_mut()
                            .zip(word.to_le_bytes())
                            .for_each(|(dst, src)| *dst = src);
                    }
                }
            }
        }
        // The words that did not fit are read too, because the checksum
        // covers them.
        while next().is_some() {}
        if checksum != 0u32.wrapping_sub(sum) {
            return Err(MailboxError::InvalidChecksum);
        }
        Ok(len)
    }

    /// Polls until the mailbox status is no longer busy and returns the
    /// status. Polls at most `polls` times.
    fn wait(&self, polls: u32) -> Result<Option<MboxStatus::Status::Value>, MailboxError> {
        use MboxStatus::Status::Value;
        for _ in 0..polls {
            let status = self.mbox.mbox_status.read_as_enum(MboxStatus::Status);
            if status != Some(Value::CmdBusy) {
                return Ok(status);
            }
            core::hint::spin_loop();
        }
        Err(MailboxError::Timeout)
    }
}

/// Returns the sum of the bytes of `word`.
fn byte_sum(word: u32) -> u32 {
    word.to_le_bytes().iter().map(|&byte| byte as u32).sum()
}
