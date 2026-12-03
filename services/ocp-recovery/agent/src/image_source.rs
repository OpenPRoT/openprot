// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`ImageSource`], which hands [`RecoverySequence`](crate::RecoverySequence)
//! the image for each image index the device requests.

use openprot_ocp_recovery_api::regs::ImageIndex;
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

/// The images a Recovery Agent can push, by the image index the device
/// requests in `RECOVERY_STATUS` bits 4 to 7.
///
/// The implementation decides where an image comes from (flash, a fetch from
/// another component, a buffer in a test), so the sequence needs only the
/// lookup.
pub trait ImageSource {
    /// Looks up the image for `index`.
    ///
    /// The sequence calls `image` at each `RECOVERY_STATUS` read that
    /// requests an image while the sequence waits for a request, if the
    /// [`MaxImages`](crate::MaxImages) limit allows another activation.
    /// After [`ImageLookup::NotReady`], the next such read calls `image`
    /// again for the same index. An implementation that is still fetching
    /// returns `NotReady` and does not block.
    fn image(&self, index: ImageIndex) -> ImageLookup<'_>;
}
