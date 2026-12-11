// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Image metadata of the Caliptra core.
//!
//! Caliptra keeps the image metadata of its SoC manifest. It has the SoC
//! manifest of the boot when the MCU runtime starts, and
//! [`veer_mailbox::Mailbox::auth_manifest`] replaces it. An entry of the
//! metadata has the identifier of an image, its SHA-384 digest, its load
//! address and staging address on Caliptra's AXI bus, and the bit of
//! Caliptra's `SS_GENERIC_FW_EXEC_CTRL` register that lets the image run.
//!
//! This driver sends the `GET_IMAGE_INFO` mailbox command, which returns the
//! metadata entry of an image. The command is defined in the caliptra-sw
//! `caliptra-api` crate (`api/src/mailbox.rs`).
//!
//! The driver implements [`GetImageInfo`] with the command. It uses the
//! metadata of the SoC manifest only, and not the metadata of an owner
//! manifest (`SET_OWNER_AUTH_MANIFEST`).
//!
//! # Time
//!
//! The driver waits for the response of the command, up to the poll limit
//! of the mailbox driver, and then returns `MailboxError::Timeout`.

#![no_std]

use caliptra_api::mailbox::{
    ActivateFirmwareReq, CommandId, GetImageInfoReq, GetImageInfoResp, MailboxReqHeader,
};
use caliptra_error::CaliptraError;
use openprot_hal_blocking::digest::{Digest, Sha2_384};
use openprot_hal_blocking::image_auth::{
    Error, ErrorKind, ErrorType, GetImageInfo, ImageId, ImageInfo,
};
use veer_mailbox::{Mailbox, MailboxError, RequestPart, ResponsePart};

/// The MCU runtime image.
pub const MCU_IMAGE: ImageId = ImageId(ActivateFirmwareReq::MCU_IMAGE_ID);

/// Size in words of a SHA-384 digest.
const DIGEST_WORDS: usize = 12;

/// Size in words of the response of `GET_IMAGE_INFO`.
const IMAGE_INFO_WORDS: usize = size_of::<GetImageInfoResp>() / 4;

// The response of `GET_IMAGE_INFO` is its header (2 words), the component
// identifier, the flags, the two addresses (2 words each) and the digest.
const _: () = assert!(size_of::<GetImageInfoResp>() == (8 + DIGEST_WORDS) * 4);

// The body of a `GET_IMAGE_INFO` request is the identifier and the flags.
const _: () = assert!(size_of::<GetImageInfoReq>() == size_of::<MailboxReqHeader>() + 8);

/// Caliptra's error for a request that it rejects before it executes it.
const INVALID_PARAMS: u32 = CaliptraError::RUNTIME_MAILBOX_INVALID_PARAMS.0.get();

/// Caliptra's error for `GET_IMAGE_INFO` of an image without metadata.
const IMAGE_METADATA_NOT_FOUND: u32 = CaliptraError::RUNTIME_IMAGE_METADATA_NOT_FOUND.0.get();

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CaliptraImageAuthError {
    /// The mailbox command failed.
    Mailbox(MailboxError),
    /// Caliptra's image metadata has no entry for the image.
    UnknownImage,
    /// The response has the wrong size.
    InvalidResponse,
}

impl From<MailboxError> for CaliptraImageAuthError {
    fn from(error: MailboxError) -> Self {
        Self::Mailbox(error)
    }
}

impl Error for CaliptraImageAuthError {
    fn kind(&self) -> ErrorKind {
        match *self {
            Self::UnknownImage => ErrorKind::UnknownImage,
            Self::InvalidResponse => ErrorKind::InvalidResponse,
            Self::Mailbox(MailboxError::Busy) => ErrorKind::Busy,
            Self::Mailbox(MailboxError::Timeout) => ErrorKind::Timeout,
            Self::Mailbox(MailboxError::RequestTooLarge | MailboxError::Unreadable) => {
                ErrorKind::NotDelivered
            }
            Self::Mailbox(MailboxError::CommandFailed(INVALID_PARAMS)) => {
                ErrorKind::InvalidArgument
            }
            Self::Mailbox(MailboxError::CommandFailed(_)) => ErrorKind::Internal,
            Self::Mailbox(
                MailboxError::NoResponse
                | MailboxError::UnknownStatus(_)
                | MailboxError::InvalidChecksum,
            ) => ErrorKind::ResponseLost,
        }
    }
}

/// Client of the Caliptra core for its image metadata, through the mailbox.
pub struct CaliptraImageAuth<'m> {
    mailbox: &'m Mailbox,
}

impl<'m> CaliptraImageAuth<'m> {
    pub fn new(mailbox: &'m Mailbox) -> Self {
        Self { mailbox }
    }
}

impl ErrorType for CaliptraImageAuth<'_> {
    type Error = CaliptraImageAuthError;
}

impl GetImageInfo<Sha2_384> for CaliptraImageAuth<'_> {
    fn image_info(
        &mut self,
        image: ImageId,
    ) -> Result<ImageInfo<Digest<DIGEST_WORDS>>, Self::Error> {
        let mut response = [0u32; IMAGE_INFO_WORDS];
        let len = self
            .mailbox
            .execute(
                CommandId::GET_IMAGE_INFO.0,
                // The identifier and the flags.
                &[RequestPart::Words(&[image.0, 0])],
                &mut [ResponsePart::Words(&mut response)],
            )
            .map_err(|error| match error {
                MailboxError::CommandFailed(IMAGE_METADATA_NOT_FOUND) => {
                    CaliptraImageAuthError::UnknownImage
                }
                error => CaliptraImageAuthError::Mailbox(error),
            })?;
        if len != size_of::<GetImageInfoResp>() {
            return Err(CaliptraImageAuthError::InvalidResponse);
        }
        let [_checksum, _fips_status, component_id, _flags, rest @ ..] = response;
        let [load_hi, load_lo, staging_hi, staging_lo, digest @ ..] = rest;
        Ok(ImageInfo {
            component_id,
            load_address: (load_hi as u64) << 32 | load_lo as u64,
            staging_address: (staging_hi as u64) << 32 | staging_lo as u64,
            digest: Digest::new(digest),
        })
    }
}
