// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The values of the board that each sequence of [`SequenceRunner`] starts
//! with.
//!
//! [`SequenceRunner`]: crate::SequenceRunner

use openprot_ocp_recovery_api::regs::ComponentMemorySpace;

use crate::{FifoChunkCap, ImageSizeAlignment, MaxImages};

/// The values of the board that [`SequenceRunner`] passes to the
/// `with_source` and `with_image_limit` builders of [`RecoverySequence`] for
/// each sequence.
///
/// [`SequenceRunner`]: crate::SequenceRunner
/// [`RecoverySequence`]: crate::RecoverySequence
#[derive(Debug, Clone, Copy)]
pub struct BoardParameters {
    /// The component memory space that receives each image.
    pub cms: ComponentMemorySpace,
    /// The alignment that the downstream device requires: each image size is
    /// a multiple of the alignment.
    pub alignment: ImageSizeAlignment,
    /// The bound on each chunk of the push.
    pub chunk_cap: FifoChunkCap,
    /// The count of activations after which a request for a further image
    /// ends the sequence.
    pub max_images: MaxImages,
}
