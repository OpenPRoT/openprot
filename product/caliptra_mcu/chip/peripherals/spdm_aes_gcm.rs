// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! AES-256-GCM for SPDM secured messages that uses the Caliptra core.
//!
//! This driver sends the `CM_AES_GCM_SPDM_ENCRYPT_INIT`,
//! `CM_AES_GCM_ENCRYPT_FINAL`, `CM_AES_GCM_SPDM_DECRYPT_INIT` and
//! `CM_AES_GCM_DECRYPT_FINAL` commands of the Caliptra cryptographic
//! mailbox. The requests and the responses are defined in the caliptra-sw
//! `caliptra-api` crate (`api/src/mailbox.rs`). This driver imports the
//! command codes and the sizes from that crate.
//!
//! The key is a [`Cmk`] of HMAC usage that holds a 48-byte major secret of
//! an SPDM session. Caliptra derives the AES key and the IV from the major
//! secret and the SPDM version, as the key schedule of SPDM does with
//! SHA-384 (`spdm_derive_key_and_iv` in `runtime/src/cryptographic_mailbox.rs`
//! of caliptra-sw), and XORs the sequence number, little-endian, into the
//! first 8 bytes of the IV.
//!
//! An init command returns an encrypted context, which the final command
//! takes. The context holds the whole state of the operation, so an init
//! command whose final command is not sent needs no cleanup. The AES key
//! and the IV cross the mailbox only inside the encrypted context.
//!
//! The driver does not take an empty plaintext or ciphertext, so it does
//! not serve a session that authenticates its messages without encrypting
//! them. On the VCK190 FPGA, after an init command with 14 bytes of
//! additional data, a final command with no data did not complete within
//! the poll limit of the mailbox driver, and later commands found the
//! mailbox busy. With no additional data it completed.

#![no_std]

use caliptra_api::mailbox::{
    CmAesGcmDecryptFinalReq, CmAesGcmDecryptFinalRespHeader, CmAesGcmEncryptFinalReq,
    CmAesGcmEncryptFinalRespHeader, CmAesGcmSpdmDecryptInitResp, CmAesGcmSpdmEncryptInitReq,
    CmAesGcmSpdmEncryptInitResp, CommandId, MailboxReqHeader, MailboxRespHeader,
    CMB_AES_GCM_ENCRYPTED_CONTEXT_SIZE, MAX_CMB_DATA_SIZE,
};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};
use veer_cmk::{Cmk, CMK_WORDS};

const CM_AES_GCM_SPDM_ENCRYPT_INIT: u32 = CommandId::CM_AES_GCM_SPDM_ENCRYPT_INIT.0;
const CM_AES_GCM_SPDM_DECRYPT_INIT: u32 = CommandId::CM_AES_GCM_SPDM_DECRYPT_INIT.0;
const CM_AES_GCM_ENCRYPT_FINAL: u32 = CommandId::CM_AES_GCM_ENCRYPT_FINAL.0;
const CM_AES_GCM_DECRYPT_FINAL: u32 = CommandId::CM_AES_GCM_DECRYPT_FINAL.0;

/// Largest plaintext, and largest additional data, in bytes.
pub const MAX_DATA_SIZE: usize = MAX_CMB_DATA_SIZE;

/// Size in bytes of an authentication tag.
pub const TAG_SIZE: usize = 16;

/// Size in words of the encrypted context of an init command.
const CONTEXT_WORDS: usize = CMB_AES_GCM_ENCRYPTED_CONTEXT_SIZE / 4;

/// Size in words of the header of a response: the checksum and the FIPS
/// status.
const HEADER_WORDS: usize = size_of::<MailboxRespHeader>() / 4;

const _: () = assert!(CMB_AES_GCM_ENCRYPTED_CONTEXT_SIZE.is_multiple_of(4));
// The body of the request of an init command is the flags, the sequence
// number, the key, the size of the additional data and the additional data.
const _: () = assert!(
    size_of::<CmAesGcmSpdmEncryptInitReq>()
        == size_of::<MailboxReqHeader>() + (1 + 2 + CMK_WORDS + 1) * 4 + MAX_DATA_SIZE
);
// The response to an init command is its header and the context.
const _: () =
    assert!(size_of::<CmAesGcmSpdmEncryptInitResp>() == (HEADER_WORDS + CONTEXT_WORDS) * 4);
const _: () =
    assert!(size_of::<CmAesGcmSpdmDecryptInitResp>() == (HEADER_WORDS + CONTEXT_WORDS) * 4);
// The body of the request of `CM_AES_GCM_ENCRYPT_FINAL` is the context, the
// size of the plaintext and the plaintext.
const _: () = assert!(
    size_of::<CmAesGcmEncryptFinalReq>()
        == size_of::<MailboxReqHeader>() + (CONTEXT_WORDS + 1) * 4 + MAX_DATA_SIZE
);
// The response to `CM_AES_GCM_ENCRYPT_FINAL` is its header, the tag, the
// size of the ciphertext and the ciphertext.
const _: () =
    assert!(size_of::<CmAesGcmEncryptFinalRespHeader>() == (HEADER_WORDS + 1) * 4 + TAG_SIZE);
// The body of the request of `CM_AES_GCM_DECRYPT_FINAL` is the context, the
// size of the tag, the tag, the size of the ciphertext and the ciphertext.
const _: () = assert!(
    size_of::<CmAesGcmDecryptFinalReq>()
        == size_of::<MailboxReqHeader>() + (CONTEXT_WORDS + 2) * 4 + TAG_SIZE + MAX_DATA_SIZE
);
// The response to `CM_AES_GCM_DECRYPT_FINAL` is its header, the result of
// the tag check, the size of the plaintext and the plaintext.
const _: () = assert!(size_of::<CmAesGcmDecryptFinalRespHeader>() == (HEADER_WORDS + 2) * 4);

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CaliptraSpdmAesGcmError {
    /// The mailbox command failed. Caliptra fails the command for a key
    /// that it did not make or that is not of HMAC usage, and for an SPDM
    /// version that it does not know.
    Mailbox(MailboxError),
    /// The plaintext, the ciphertext or the additional data is longer than
    /// [`MAX_DATA_SIZE`] bytes.
    DataTooLarge,
    /// The plaintext or the ciphertext is empty.
    EmptyData,
    /// The output buffer does not have the length of the input.
    InvalidLength,
    /// The response does not have the size that the command returns.
    InvalidResponse,
    /// The tag does not match the ciphertext and the additional data.
    InvalidTag,
}

impl From<MailboxError> for CaliptraSpdmAesGcmError {
    fn from(error: MailboxError) -> Self {
        Self::Mailbox(error)
    }
}

/// The inputs from which Caliptra derives the AES key and the IV of one
/// secured message.
#[derive(Clone, Copy)]
pub struct MessageKey<'a> {
    /// A major secret of the session.
    pub key: &'a Cmk,
    /// The SPDM version of the session: the major version in the high 4
    /// bits and the minor version in the low 4 bits, so 0x13 for SPDM 1.3.
    pub spdm_version: u8,
    /// The sequence number of the message.
    pub sequence_number: u64,
}

/// AES-256-GCM for SPDM secured messages that uses the Caliptra core through
/// its mailbox.
pub struct CaliptraSpdmAesGcm<'m> {
    mailbox: &'m dyn CaliptraMailbox,
}

impl<'m> CaliptraSpdmAesGcm<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self { mailbox }
    }

    /// Encrypts `plaintext` into `ciphertext`, which has the same length,
    /// and returns the tag over the ciphertext and the additional data
    /// `aad`.
    ///
    /// After an error, `ciphertext` can hold part or all of a response.
    pub fn encrypt(
        &self,
        key: MessageKey<'_>,
        aad: &[u8],
        plaintext: &[u8],
        ciphertext: &mut [u8],
    ) -> Result<[u8; TAG_SIZE], CaliptraSpdmAesGcmError> {
        check_lengths(aad, plaintext, ciphertext)?;
        let context = self.init(CM_AES_GCM_SPDM_ENCRYPT_INIT, key, aad)?;

        let mut header = [0u32; HEADER_WORDS];
        let mut tag = [0u8; TAG_SIZE];
        let mut ciphertext_size = [0u32; 1];
        let len = self.mailbox.execute(
            CM_AES_GCM_ENCRYPT_FINAL,
            &[
                RequestPart::Words(&context),
                RequestPart::Words(&[plaintext.len() as u32]),
                RequestPart::Bytes(plaintext),
            ],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Bytes(&mut tag),
                ResponsePart::Words(&mut ciphertext_size),
                ResponsePart::Bytes(ciphertext),
            ],
        )?;
        let [ciphertext_size] = ciphertext_size;
        if len != size_of::<CmAesGcmEncryptFinalRespHeader>() + plaintext.len()
            || ciphertext_size as usize != plaintext.len()
        {
            return Err(CaliptraSpdmAesGcmError::InvalidResponse);
        }
        Ok(tag)
    }

    /// Decrypts `ciphertext` into `plaintext`, which has the same length,
    /// and checks `tag` over the ciphertext and the additional data `aad`.
    ///
    /// After an error, `plaintext` is zero.
    pub fn decrypt(
        &self,
        key: MessageKey<'_>,
        aad: &[u8],
        ciphertext: &[u8],
        tag: &[u8; TAG_SIZE],
        plaintext: &mut [u8],
    ) -> Result<(), CaliptraSpdmAesGcmError> {
        let result = self.decrypt_inner(key, aad, ciphertext, tag, plaintext);
        if result.is_err() {
            // Caliptra also returns the plaintext of a message whose tag is
            // wrong.
            plaintext.fill(0);
        }
        result
    }

    /// Like [`decrypt`](Self::decrypt), but after an error `plaintext` can
    /// hold the plaintext of a message whose tag is wrong.
    fn decrypt_inner(
        &self,
        key: MessageKey<'_>,
        aad: &[u8],
        ciphertext: &[u8],
        tag: &[u8; TAG_SIZE],
        plaintext: &mut [u8],
    ) -> Result<(), CaliptraSpdmAesGcmError> {
        check_lengths(aad, ciphertext, plaintext)?;
        let context = self.init(CM_AES_GCM_SPDM_DECRYPT_INIT, key, aad)?;

        let mut header = [0u32; HEADER_WORDS];
        let mut status = [0u32; 2];
        let len = self.mailbox.execute(
            CM_AES_GCM_DECRYPT_FINAL,
            &[
                RequestPart::Words(&context),
                RequestPart::Words(&[TAG_SIZE as u32]),
                RequestPart::Bytes(tag),
                RequestPart::Words(&[ciphertext.len() as u32]),
                RequestPart::Bytes(ciphertext),
            ],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Words(&mut status),
                ResponsePart::Bytes(plaintext),
            ],
        )?;
        let [tag_verified, plaintext_size] = status;
        if len != size_of::<CmAesGcmDecryptFinalRespHeader>() + ciphertext.len()
            || plaintext_size as usize != ciphertext.len()
        {
            return Err(CaliptraSpdmAesGcmError::InvalidResponse);
        }
        if tag_verified != 1 {
            return Err(CaliptraSpdmAesGcmError::InvalidTag);
        }
        Ok(())
    }

    /// Sends the init command `cmd` and returns its encrypted context.
    fn init(
        &self,
        cmd: u32,
        key: MessageKey<'_>,
        aad: &[u8],
    ) -> Result<[u32; CONTEXT_WORDS], CaliptraSpdmAesGcmError> {
        // The flags are the SPDM version. The bit that makes the sequence
        // number big-endian is clear.
        let flags = key.spdm_version as u32;
        // The sequence number is 8 bytes, little-endian.
        let sequence_number = [
            key.sequence_number as u32,
            (key.sequence_number >> 32) as u32,
        ];
        let mut header = [0u32; HEADER_WORDS];
        let mut context = [0u32; CONTEXT_WORDS];
        let len = self.mailbox.execute(
            cmd,
            &[
                RequestPart::Words(&[flags]),
                RequestPart::Words(&sequence_number),
                RequestPart::Words(key.key.as_words()),
                RequestPart::Words(&[aad.len() as u32]),
                RequestPart::Bytes(aad),
            ],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Words(&mut context),
            ],
        )?;
        if len != size_of::<CmAesGcmSpdmEncryptInitResp>() {
            return Err(CaliptraSpdmAesGcmError::InvalidResponse);
        }
        Ok(context)
    }
}

/// Checks the sizes of the additional data `aad`, the `input` and the
/// `output` of a command.
fn check_lengths(aad: &[u8], input: &[u8], output: &[u8]) -> Result<(), CaliptraSpdmAesGcmError> {
    if aad.len() > MAX_DATA_SIZE || input.len() > MAX_DATA_SIZE {
        return Err(CaliptraSpdmAesGcmError::DataTooLarge);
    }
    if input.is_empty() {
        return Err(CaliptraSpdmAesGcmError::EmptyData);
    }
    if output.len() != input.len() {
        return Err(CaliptraSpdmAesGcmError::InvalidLength);
    }
    Ok(())
}
