// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Authorization and activation of SoC images by the Caliptra core.
//!
//! Caliptra keeps the image metadata of its SoC manifest. It has the SoC
//! manifest of the boot when the MCU runtime starts, and
//! [`veer_caliptra_mailbox::CaliptraMailbox::auth_manifest`] replaces it. An entry of the
//! metadata has the identifier of an image, its SHA-384 digest, its load
//! address and staging address on Caliptra's AXI bus, and the bit of
//! Caliptra's `SS_GENERIC_FW_EXEC_CTRL` register that lets the image run.
//!
//! This driver sends these mailbox commands, which are defined in the
//! caliptra-sw `caliptra-api` crate (`api/src/mailbox.rs`):
//!
//! - `GET_IMAGE_INFO` returns the metadata entry of an image.
//! - `AUTHORIZE_AND_STASH` compares an image with its metadata entry.
//!   Caliptra takes the digest of the image from the request, or computes it
//!   from the memory at the load address or the staging address. On request
//!   it also adds the digest to its DPE as a measurement.
//! - `ACTIVATE_FIRMWARE` sets the `SS_GENERIC_FW_EXEC_CTRL` bits of images.
//!
//! The driver implements the traits of [`openprot_hal_blocking::image_auth`]
//! with these commands. It uses the metadata of the SoC manifest only, and
//! not the metadata of an owner manifest (`SET_OWNER_AUTH_MANIFEST`).
//!
//! # Activation
//!
//! Caliptra does not check that an image is authorized when it activates
//! the image. For each image of the request it clears the
//! `SS_GENERIC_FW_EXEC_CTRL` bit and then sets it. The SoC decides what the
//! bit does. Activating an image whose bit is already set clears the bit
//! for a moment, which can restart the component that runs the image.
//!
//! The driver does not activate the MCU image ([`MCU_IMAGE`]): Caliptra
//! resets the MCU to do that and completes the command after the reset. Use
//! [`veer_caliptra_mailbox::CaliptraMailbox::start_mcu_activation`] for it.
//!
//! # Time
//!
//! The driver waits for the response of each command, up to the poll limit
//! of the mailbox driver, and then returns `MailboxError::Timeout`. With
//! [`Evidence::AtLoadAddress`] and [`Evidence::AtStagingAddress`] Caliptra
//! hashes the image before it responds, so the time of the command grows
//! with the size of the image.
//!
//! # Privilege
//!
//! Caliptra accepts `ACTIVATE_FIRMWARE`, and `AUTHORIZE_AND_STASH` with a
//! measurement, only from a caller of its privilege level 0 (PL0). For
//! another caller it fails the command, and the kind of the error is
//! `NotPermitted`.

#![no_std]

use caliptra_api::mailbox::{
    ActivateFirmwareReq, ActivateFirmwareResp, AuthAndStashFlags, AuthorizeAndStashReq,
    AuthorizeAndStashResp, CommandId, GetImageInfoReq, GetImageInfoResp, ImageHashSource,
    MailboxReqHeader,
};
use caliptra_error::CaliptraError;
use openprot_hal_blocking::digest::{Digest, Sha2_384};
use openprot_hal_blocking::image_auth::{
    ActivateImages, AuthorizeImage, Error, ErrorKind, ErrorType, Evidence, GetImageInfo, ImageId,
    ImageInfo,
};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};
use zerocopy::IntoBytes;

/// The MCU runtime image.
pub const MCU_IMAGE: ImageId = ImageId(ActivateFirmwareReq::MCU_IMAGE_ID);

/// The largest number of images that one [`ActivateImages::activate`]
/// activates.
pub const MAX_ACTIVATE_IMAGES: usize = ActivateFirmwareReq::MAX_FW_ID_COUNT;

/// Size in words of a SHA-384 digest.
const DIGEST_WORDS: usize = 12;

/// Size in words of the `context` field of an `AUTHORIZE_AND_STASH`
/// request, which Caliptra does not use.
const CONTEXT_WORDS: usize = 12;

/// Size in words of the response of `GET_IMAGE_INFO`.
const IMAGE_INFO_WORDS: usize = size_of::<GetImageInfoResp>() / 4;

/// Size in words of the response of `AUTHORIZE_AND_STASH`.
const AUTHORIZE_WORDS: usize = size_of::<AuthorizeAndStashResp>() / 4;

// The response of `GET_IMAGE_INFO` is its header (2 words), the component
// identifier, the flags, the two addresses (2 words each) and the digest.
const _: () = assert!(size_of::<GetImageInfoResp>() == (8 + DIGEST_WORDS) * 4);

// The body of a `GET_IMAGE_INFO` request is the identifier and the flags.
const _: () = assert!(size_of::<GetImageInfoReq>() == size_of::<MailboxReqHeader>() + 8);

// The body of an `AUTHORIZE_AND_STASH` request is the identifier, the
// digest, the context, the SVN, the flags, the source and the image size.
const _: () = assert!(
    size_of::<AuthorizeAndStashReq>()
        == size_of::<MailboxReqHeader>() + (5 + DIGEST_WORDS + CONTEXT_WORDS) * 4
);

// The response of `AUTHORIZE_AND_STASH` is its header (2 words) and the
// result.
const _: () = assert!(AUTHORIZE_WORDS == 3);

// The body of an `ACTIVATE_FIRMWARE` request is the number of identifiers,
// the identifiers, the size of the MCU image and the flags.
const _: () = assert!(
    size_of::<ActivateFirmwareReq>()
        == size_of::<MailboxReqHeader>() + (3 + MAX_ACTIVATE_IMAGES) * 4
);

// `ActivateImages::activate` sends the identifiers as their bytes, and
// `RequestPart::Bytes` puts the first byte in the low bits of a word.
const _: () = assert!(cfg!(target_endian = "little"));

/// Results of `AUTHORIZE_AND_STASH`. Caliptra uses the values of
/// `FirmwareVerifyResult` for the first two.
mod result {
    use caliptra_api::mailbox::FirmwareVerifyResult;

    /// The digest matches the metadata entry, or the entry has the
    /// `ignore_auth_check` flag.
    pub const IMAGE_AUTHORIZED: u32 = FirmwareVerifyResult::Success as u32;
    /// The metadata has no entry for the image.
    pub const IMAGE_NOT_AUTHORIZED: u32 = FirmwareVerifyResult::Failure as u32;
    /// The digest differs from the metadata entry. The value is from
    /// caliptra-sw `runtime/src/authorize_and_stash.rs`; `caliptra-api`
    /// does not define it.
    pub const IMAGE_HASH_MISMATCH: u32 = 0x8BFB_95CB;
}

/// Caliptra's error for a request that it rejects before it executes it.
const INVALID_PARAMS: u32 = CaliptraError::RUNTIME_MAILBOX_INVALID_PARAMS.0.get();

/// Caliptra's error for a caller that is not of privilege level 0.
const INCORRECT_PRIVILEGE_LEVEL: u32 = CaliptraError::RUNTIME_INCORRECT_PAUSER_PRIVILEGE_LEVEL
    .0
    .get();

/// Caliptra's error for `GET_IMAGE_INFO` of an image without metadata.
const IMAGE_METADATA_NOT_FOUND: u32 = CaliptraError::RUNTIME_IMAGE_METADATA_NOT_FOUND.0.get();

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CaliptraImageAuthError {
    /// The mailbox command failed.
    Mailbox(MailboxError),
    /// Caliptra's image metadata has no entry for the image.
    UnknownImage,
    /// The digest of the image differs from its metadata entry.
    DigestMismatch,
    /// The list of images to activate is empty, has more than
    /// [`MAX_ACTIVATE_IMAGES`] images, or has [`MCU_IMAGE`] in it.
    InvalidImages,
    /// The response has the wrong size, or its result is not one of the
    /// results of the command.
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
            Self::DigestMismatch => ErrorKind::DigestMismatch,
            Self::InvalidImages => ErrorKind::InvalidArgument,
            Self::InvalidResponse => ErrorKind::InvalidResponse,
            Self::Mailbox(MailboxError::Busy) => ErrorKind::Busy,
            Self::Mailbox(MailboxError::Timeout) => ErrorKind::Timeout,
            Self::Mailbox(MailboxError::RequestTooLarge | MailboxError::Unreadable) => {
                ErrorKind::NotDelivered
            }
            Self::Mailbox(MailboxError::CommandFailed(INVALID_PARAMS)) => {
                ErrorKind::InvalidArgument
            }
            Self::Mailbox(
                MailboxError::CommandFailed(INCORRECT_PRIVILEGE_LEVEL) | MailboxError::NotPermitted,
            ) => ErrorKind::NotPermitted,
            Self::Mailbox(MailboxError::CommandFailed(_)) => ErrorKind::Internal,
            Self::Mailbox(
                MailboxError::NoResponse
                | MailboxError::UnknownStatus(_)
                | MailboxError::InvalidChecksum
                | MailboxError::ServiceFailed,
            ) => ErrorKind::ResponseLost,
        }
    }
}

/// Client of the Caliptra core for the authorization and activation of SoC
/// images, through the mailbox.
pub struct CaliptraImageAuth<'m> {
    mailbox: &'m dyn CaliptraMailbox,
}

impl<'m> CaliptraImageAuth<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self { mailbox }
    }

    /// Checks that `evidence` matches the metadata entry of `image`, and if
    /// it does, adds the digest of the image to Caliptra's DPE as a
    /// measurement with the security version number `svn`.
    ///
    /// Returns `Ok` only if the image is authorized and the measurement was
    /// added. [`AuthorizeImage::authorize`] is the same check without the
    /// measurement.
    ///
    /// Caliptra derives a new default DPE context for the caller from the
    /// measurement and extends its PCR 31 with it. The keys of the default
    /// context change with each measurement, so sending the command again
    /// for the same image changes them again.
    ///
    /// For an image whose metadata entry has the `ignore_auth_check` flag,
    /// Caliptra accepts any evidence. With [`Evidence::Digest`] the
    /// measurement is then the digest of the caller, which Caliptra has not
    /// checked.
    ///
    /// # Errors
    ///
    /// After [`CaliptraImageAuthError::UnknownImage`],
    /// [`CaliptraImageAuthError::DigestMismatch`], and an error of kind
    /// [`ErrorKind::Busy`], [`ErrorKind::NotDelivered`],
    /// [`ErrorKind::InvalidArgument`] or [`ErrorKind::NotPermitted`],
    /// Caliptra has added no measurement. After any other error it may have
    /// added one.
    pub fn authorize_and_stash(
        &mut self,
        image: ImageId,
        evidence: Evidence<'_, Digest<DIGEST_WORDS>>,
        svn: u32,
    ) -> Result<(), CaliptraImageAuthError> {
        self.authorize_request(image, evidence, svn, AuthAndStashFlags::empty())
    }

    /// Sends `AUTHORIZE_AND_STASH` with `flags` and returns `Ok` only if
    /// Caliptra authorized the image.
    fn authorize_request(
        &self,
        image: ImageId,
        evidence: Evidence<'_, Digest<DIGEST_WORDS>>,
        svn: u32,
        flags: AuthAndStashFlags,
    ) -> Result<(), CaliptraImageAuthError> {
        let (digest, source, size) = match evidence {
            Evidence::Digest(digest) => (
                RequestPart::Words(&digest.value),
                ImageHashSource::InRequest,
                0,
            ),
            Evidence::AtLoadAddress { size } => (
                RequestPart::Zeros(DIGEST_WORDS),
                ImageHashSource::LoadAddress,
                size,
            ),
            Evidence::AtStagingAddress { size } => (
                RequestPart::Zeros(DIGEST_WORDS),
                ImageHashSource::StagingAddress,
                size,
            ),
        };
        let mut response = [0u32; AUTHORIZE_WORDS];
        let len = self.mailbox.execute(
            CommandId::AUTHORIZE_AND_STASH.0,
            &[
                RequestPart::Words(&[image.0]),
                digest,
                RequestPart::Zeros(CONTEXT_WORDS),
                RequestPart::Words(&[svn, flags.bits(), source as u32, size]),
            ],
            &mut [ResponsePart::Words(&mut response)],
        )?;
        if len != size_of::<AuthorizeAndStashResp>() {
            return Err(CaliptraImageAuthError::InvalidResponse);
        }
        let [_checksum, _fips_status, result] = response;
        match result {
            result::IMAGE_AUTHORIZED => Ok(()),
            result::IMAGE_NOT_AUTHORIZED => Err(CaliptraImageAuthError::UnknownImage),
            result::IMAGE_HASH_MISMATCH => Err(CaliptraImageAuthError::DigestMismatch),
            _ => Err(CaliptraImageAuthError::InvalidResponse),
        }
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

impl AuthorizeImage<Sha2_384> for CaliptraImageAuth<'_> {
    /// Sends `AUTHORIZE_AND_STASH` with the `SKIP_STASH` flag.
    ///
    /// For an image whose metadata entry has the `ignore_auth_check` flag,
    /// Caliptra accepts any evidence.
    fn authorize(
        &mut self,
        image: ImageId,
        evidence: Evidence<'_, Digest<DIGEST_WORDS>>,
    ) -> Result<(), Self::Error> {
        self.authorize_request(image, evidence, 0, AuthAndStashFlags::SKIP_STASH)
    }
}

impl ActivateImages for CaliptraImageAuth<'_> {
    /// Sends `ACTIVATE_FIRMWARE` for `images`.
    ///
    /// # Errors
    ///
    /// [`CaliptraImageAuthError::InvalidImages`] if `images` is empty, has
    /// more than [`MAX_ACTIVATE_IMAGES`] images, or has [`MCU_IMAGE`] in it.
    /// The driver then sends no command.
    ///
    /// Caliptra fails the command, with an error of kind
    /// [`ErrorKind::InvalidArgument`], for an image that has no metadata
    /// entry.
    fn activate(&mut self, images: &[ImageId]) -> Result<(), Self::Error> {
        if images.is_empty() || images.len() > MAX_ACTIVATE_IMAGES || images.contains(&MCU_IMAGE) {
            return Err(CaliptraImageAuthError::InvalidImages);
        }
        // The response is its header.
        let mut response = [0u32; 2];
        let len = self.mailbox.execute(
            CommandId::ACTIVATE_FIRMWARE.0,
            &[
                RequestPart::Words(&[images.len() as u32]),
                // The identifiers, then zeros for the rest of the list.
                RequestPart::Bytes(images.as_bytes()),
                RequestPart::Zeros(MAX_ACTIVATE_IMAGES.saturating_sub(images.len())),
                // The size of the MCU image and the flags.
                RequestPart::Words(&[0, 0]),
            ],
            &mut [ResponsePart::Words(&mut response)],
        )?;
        if len != size_of::<ActivateFirmwareResp>() {
            return Err(CaliptraImageAuthError::InvalidResponse);
        }
        Ok(())
    }
}
