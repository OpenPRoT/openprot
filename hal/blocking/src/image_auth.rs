// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! # Image Authorization HAL Traits
//!
//! This module provides blocking Hardware Abstraction Layer (HAL) traits for
//! a client of an image authority. An image authority holds a signed manifest
//! of the firmware images of a system. For each image the manifest gives an
//! identifier, a digest, and the addresses at which the image is staged and
//! loaded. The authority compares an image with the manifest, and it controls
//! whether the component that runs the image can start.
//!
//! ## Key Components
//!
//! - `ImageId` - Names an image of the manifest
//! - `ImageInfo` - What the manifest says about an image
//! - `Evidence` - What the authority compares with the manifest
//! - `GetImageInfo` - Trait for reading the manifest entry of an image
//! - `AuthorizeImage` - Trait for comparing an image with the manifest
//! - `ActivateImages` - Trait for letting images run
//!
//! ## Scope
//!
//! The traits do not give the authority its manifest, and they do not copy an
//! image to its load address. The caller does both by other means.
//!
//! An authority can activate an image that it has not authorized. The caller
//! authorizes an image, and activates it only if
//! `AuthorizeImage::authorize` returned `Ok`.
//!
//! The digest algorithm of the manifest is a type parameter of the traits. A
//! driver implements a trait once for each algorithm that its authority
//! supports.
//!
//! ## Example Usage
//!
//! ```rust
//! use openprot_hal_blocking::digest::Sha2_384;
//! use openprot_hal_blocking::image_auth::{
//!     ActivateImages, AuthorizeImage, Evidence, GetImageInfo, ImageId,
//! };
//!
//! /// Loads, authorizes and activates `image`, which has `size` bytes.
//! /// `load` copies the image to an address of the authority.
//! fn start_image<D>(
//!     authority: &mut D,
//!     image: ImageId,
//!     size: u32,
//!     load: impl FnOnce(u64),
//! ) -> Result<(), D::Error>
//! where
//!     D: GetImageInfo<Sha2_384> + AuthorizeImage<Sha2_384> + ActivateImages,
//! {
//!     let info = authority.image_info(image)?;
//!     load(info.load_address);
//!     // An image that the manifest does not list, or whose digest differs,
//!     // is an error, so the image is activated only if it is authorized.
//!     authority.authorize(image, Evidence::AtLoadAddress { size })?;
//!     authority.activate(&[image])
//! }
//! # use openprot_hal_blocking::digest::Digest;
//! # use openprot_hal_blocking::image_auth::{ErrorType, ImageInfo};
//! # struct Fake(bool);
//! # impl ErrorType for Fake { type Error = core::convert::Infallible; }
//! # impl GetImageInfo<Sha2_384> for Fake {
//! #     fn image_info(&mut self, _image: ImageId) -> Result<ImageInfo<Digest<12>>, Self::Error> {
//! #         Ok(ImageInfo {
//! #             component_id: 0,
//! #             load_address: 0x1000,
//! #             staging_address: 0x2000,
//! #             digest: Digest::new([0; 12]),
//! #         })
//! #     }
//! # }
//! # impl AuthorizeImage<Sha2_384> for Fake {
//! #     fn authorize(
//! #         &mut self,
//! #         _image: ImageId,
//! #         _evidence: Evidence<'_, Digest<12>>,
//! #     ) -> Result<(), Self::Error> {
//! #         Ok(())
//! #     }
//! # }
//! # impl ActivateImages for Fake {
//! #     fn activate(&mut self, _images: &[ImageId]) -> Result<(), Self::Error> {
//! #         self.0 = true;
//! #         Ok(())
//! #     }
//! # }
//! # let mut fake = Fake(false);
//! # let mut loaded_at = 0;
//! # assert!(start_image(&mut fake, ImageId(3), 512, |address| loaded_at = address).is_ok());
//! # assert_eq!(loaded_at, 0x1000);
//! # assert!(fake.0);
//! ```

use core::fmt;

use zerocopy::{Immutable, IntoBytes};

use crate::digest::DigestAlgorithm;

/// Error kind.
///
/// A common set of errors of an image authority. Generic code can act on
/// these kinds without knowing the error type of an implementation.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The manifest of the authority has no entry for the image, or the
    /// authority has no manifest.
    UnknownImage,

    /// The digest of the image is not the digest that the manifest gives for
    /// it.
    DigestMismatch,

    /// The authority rejected an argument of the command.
    InvalidArgument,

    /// The authority does not support the command or an argument.
    NotSupported,

    /// The authority does not accept the command from this caller.
    NotPermitted,

    /// The authority is in use and cannot serve the command.
    Busy,

    /// The command did not reach the authority.
    NotDelivered,

    /// The authority did not respond in time.
    Timeout,

    /// The command was sent. Its response did not arrive or could not be
    /// read.
    ResponseLost,

    /// The response of the authority is malformed.
    InvalidResponse,

    /// The authority failed to execute the command.
    Internal,
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownImage => write!(f, "image is not in the manifest"),
            Self::DigestMismatch => write!(f, "image digest differs from the manifest"),
            Self::InvalidArgument => write!(f, "invalid image authority command argument"),
            Self::NotSupported => write!(f, "image authority command not supported"),
            Self::NotPermitted => write!(f, "image authority command not permitted"),
            Self::Busy => write!(f, "image authority is busy"),
            Self::NotDelivered => write!(f, "image authority command not delivered"),
            Self::Timeout => write!(f, "image authority timed out"),
            Self::ResponseLost => write!(f, "image authority response lost"),
            Self::InvalidResponse => write!(f, "malformed image authority response"),
            Self::Internal => write!(f, "image authority internal error"),
        }
    }
}

/// Trait for errors of an image authority.
///
/// Implementations define their own error types and map them to an
/// [`ErrorKind`], on which generic code can act.
pub trait Error: fmt::Debug {
    /// Converts the error to a generic error kind.
    fn kind(&self) -> ErrorKind;
}

impl Error for core::convert::Infallible {
    fn kind(&self) -> ErrorKind {
        match *self {}
    }
}

/// Trait for types that have an associated error type.
pub trait ErrorType {
    /// Error type.
    type Error: Error;
}

impl<T: ErrorType + ?Sized> ErrorType for &mut T {
    type Error = T::Error;
}

/// Names an image of the manifest of an image authority.
///
/// It has the layout of a `u32`, so the bytes of a slice of identifiers are
/// the bytes of their values, in order.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, IntoBytes, Immutable)]
#[repr(transparent)]
pub struct ImageId(pub u32);

/// What the manifest of an image authority says about an image. `D` is the
/// type of a digest.
///
/// The addresses are addresses of the authority. The caller can have another
/// address for the same memory, or none.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct ImageInfo<D> {
    /// Identifier of the image in the package or the storage that the image
    /// comes from.
    pub component_id: u32,

    /// Address at which the image runs or is used.
    pub load_address: u64,

    /// Address at which an update of the image is kept before it replaces
    /// the image at the load address.
    pub staging_address: u64,

    /// Digest of the image.
    pub digest: D,
}

/// What an image authority compares with the digest that its manifest gives
/// for an image. `D` is the type of a digest.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Evidence<'a, D> {
    /// A digest of the image, which the caller computed. The authority
    /// compares this digest and does not read the image.
    Digest(&'a D),

    /// The digest of `size` bytes at the load address of the image, which
    /// the authority computes.
    AtLoadAddress {
        /// Size of the image in bytes.
        size: u32,
    },

    /// The digest of `size` bytes at the staging address of the image,
    /// which the authority computes.
    AtStagingAddress {
        /// Size of the image in bytes.
        size: u32,
    },
}

/// Reads the manifest entry of an image, with digests of algorithm `A`.
pub trait GetImageInfo<A: DigestAlgorithm>: ErrorType {
    /// Returns what the manifest says about `image`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::UnknownImage`] if the manifest has no entry for `image`.
    ///
    /// The caller can send the command again after any error.
    fn image_info(&mut self, image: ImageId) -> Result<ImageInfo<A::Digest>, Self::Error>;
}

impl<A: DigestAlgorithm, T: GetImageInfo<A> + ?Sized> GetImageInfo<A> for &mut T {
    fn image_info(&mut self, image: ImageId) -> Result<ImageInfo<A::Digest>, Self::Error> {
        T::image_info(self, image)
    }
}

/// Compares an image with the manifest, with digests of algorithm `A`.
pub trait AuthorizeImage<A: DigestAlgorithm>: ErrorType {
    /// Checks that `evidence` matches the digest that the manifest gives for
    /// `image`.
    ///
    /// Returns `Ok` only if the authority authorizes the image. A manifest
    /// can exempt an image from the comparison, and the authority then
    /// authorizes the image with any evidence.
    ///
    /// With [`Evidence::AtLoadAddress`] or [`Evidence::AtStagingAddress`],
    /// the authority reads the memory while it executes the command. The
    /// result says nothing about a later content of that memory, so the
    /// caller keeps the image unchanged for as long as it relies on the
    /// result. The authority can hash `size` bytes without comparing `size`
    /// with the manifest.
    ///
    /// Authorization does not activate the image.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::UnknownImage`] if the manifest has no entry for `image`,
    /// and [`ErrorKind::DigestMismatch`] if it has one with another digest.
    ///
    /// The caller can send the command again after any error.
    fn authorize(
        &mut self,
        image: ImageId,
        evidence: Evidence<'_, A::Digest>,
    ) -> Result<(), Self::Error>;
}

impl<A: DigestAlgorithm, T: AuthorizeImage<A> + ?Sized> AuthorizeImage<A> for &mut T {
    fn authorize(
        &mut self,
        image: ImageId,
        evidence: Evidence<'_, A::Digest>,
    ) -> Result<(), Self::Error> {
        T::authorize(self, image, evidence)
    }
}

/// Lets images run.
pub trait ActivateImages: ErrorType {
    /// Activates `images`: the authority lets the component that runs each
    /// image start.
    ///
    /// The authority can activate an image that it has not authorized, so
    /// the caller authorizes each image first.
    ///
    /// Activating an image that is already active can restart the component
    /// that runs it.
    ///
    /// An implementation can limit the number of images of one call.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidArgument`] for a list of images that the
    /// implementation or the authority does not accept.
    ///
    /// After [`ErrorKind::Timeout`], [`ErrorKind::ResponseLost`],
    /// [`ErrorKind::InvalidResponse`] or [`ErrorKind::Internal`], the
    /// authority may have activated some or all of the images. A caller that
    /// sends the command again can restart the ones that it activated.
    ///
    /// After any other error, the authority has activated none of them. An
    /// implementation returns another kind only when it knows this.
    fn activate(&mut self, images: &[ImageId]) -> Result<(), Self::Error>;
}

impl<T: ActivateImages + ?Sized> ActivateImages for &mut T {
    fn activate(&mut self, images: &[ImageId]) -> Result<(), Self::Error> {
        T::activate(self, images)
    }
}
