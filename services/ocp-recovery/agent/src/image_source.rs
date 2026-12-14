// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`ImageSource`], which hands [`RecoverySequence`](crate::RecoverySequence)
//! the image for each image index the Device requests.

use openprot_ocp_recovery_api::regs::RecoveryImageIndex;
use util_io::ByteSource;

/// What an [`ImageSource`] answers for an image index.
pub enum ImageLookup<'a> {
    /// The image for the index. The sequence checks the size and pushes the
    /// image.
    Ready(&'a dyn ByteSource),
    /// The source holds the image but cannot serve reads yet, for example
    /// while a fetch from another component runs. The step returns
    /// [`SequenceProgress::Waiting`](crate::SequenceProgress::Waiting), and
    /// the next step reads `RECOVERY_STATUS` and looks the image up again.
    NotReady,
    /// The source holds no image for the index.
    NotHeld,
}

/// The images a Recovery Agent can push, by the image index the Device
/// requests in `RECOVERY_STATUS` bits 4 to 7.
///
/// The implementation decides where an image comes from (flash, a fetch from
/// another component, a buffer in a test), so the sequence needs only the
/// lookup.
pub trait ImageSource {
    /// Looks up the image for `index`.
    ///
    /// When the sequence waits for a request and a `RECOVERY_STATUS` read
    /// requests an image, the sequence calls `image` if the activation count
    /// is below the [`MaxImages`](crate::MaxImages) limit.
    /// After [`ImageLookup::NotReady`], the next such read calls `image`
    /// again for the same index. An implementation that is still fetching
    /// returns `NotReady` and does not block.
    fn image(&self, index: RecoveryImageIndex) -> ImageLookup<'_>;
}
