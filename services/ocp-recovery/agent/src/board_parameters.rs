// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The board configuration of the Recovery Agent role, and the defaults.

use openprot_ocp_recovery_api::regs::ComponentMemorySpace;

use crate::{FifoChunkCap, ImageSizeAlignment, MaxActivationCount};

/// The values of the board that [`RecoveryAgent`] passes to
/// [`RecoverySequence::new`] for each sequence.
///
/// [`RecoveryAgent`]: crate::RecoveryAgent
/// [`RecoverySequence::new`]: crate::RecoverySequence::new
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardParameters {
    /// The component memory space that receives each image.
    pub cms: ComponentMemorySpace,
    /// The alignment that the Device requires: each image size is a multiple
    /// of the alignment.
    pub alignment: ImageSizeAlignment,
    /// Whether a chunk of the push stops 1 entry below the FIFO size or fills
    /// the FIFO. The [`FifoChunkCap`] doc says which Device needs
    /// [`FifoChunkCap::FifoSize`].
    pub chunk_cap: FifoChunkCap,
    /// The count of activations after which a request for a further image
    /// ends the sequence.
    pub max_activation_count: MaxActivationCount,
}

impl BoardParameters {
    /// The board parameters with `cms` and the default of each other value:
    /// [`ImageSizeAlignment::ENTRY`], [`FifoChunkCap::UsableCapacity`] and
    /// [`MaxActivationCount::DEFAULT`].
    pub const fn with_defaults(cms: ComponentMemorySpace) -> Self {
        Self {
            cms,
            alignment: ImageSizeAlignment::ENTRY,
            chunk_cap: FifoChunkCap::UsableCapacity,
            max_activation_count: MaxActivationCount::DEFAULT,
        }
    }
}
