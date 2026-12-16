// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! [`RecoveryImageSource`], which hands
//! [`RecoverySequence`](crate::RecoverySequence) the image for each image index
//! the Device requests.

use openprot_ocp_recovery_api::regs::RecoveryImageIndex;
use util_io::ByteSource;

/// What a [`RecoveryImageSource`] answers for an image index.
pub enum ImageLookup<'a> {
    /// The image for the index. The sequence checks the size and pushes the
    /// image, which stays the same until the push ends, as
    /// [`RecoveryImageSource`] describes.
    Ready(&'a dyn ByteSource),
    /// The source knows the index but cannot serve reads yet, for example
    /// while a fetch from another component runs. The step returns
    /// [`SequenceProgress::Waiting`](crate::SequenceProgress::Waiting), and
    /// the next step reads `RECOVERY_STATUS` again and looks up the image the
    /// Device then requests, as [`RecoveryImageSource::image`] describes. The
    /// sequence sets no limit on the wait, as
    /// [`SequenceWait::ImageNotReady`](crate::SequenceWait::ImageNotReady)
    /// describes.
    NotReady,
    /// The source does not know the index. The step ends the sequence with
    /// [`NoImageForIndex`](crate::SequenceError::NoImageForIndex), so a source
    /// that still fetches the image returns `NotReady`.
    UnknownIndex,
}

/// The images a Recovery Agent can push, by the image index the Device
/// requests in `RECOVERY_STATUS` bits 4 to 7.
///
/// The implementation decides where an image comes from (flash, a fetch from
/// another component, a buffer in a test), so the sequence needs only the
/// lookup.
///
/// The sequence reads the image of [`ImageLookup::Ready`] over many steps, so
/// the implementation keeps the bytes and the length of the image the same
/// until the push ends. A repeated request for an index makes the sequence call
/// `image` again, and the implementation may return another image for the
/// second push.
///
/// `RecoveryImageSource` has no `Send` or `Sync` bound, and the task that
/// steps the sequence calls `image`. `image` takes `&self` and returns
/// [`ImageLookup::NotReady`] instead of blocking.
///
/// An implementation that another task fills needs `Sync`, because that task
/// and the task that steps the sequence share the implementation. An
/// implementation that starts the fetch in `image` needs interior mutability
/// to record the fetch, because `image` takes `&self`.
pub trait RecoveryImageSource {
    /// Looks up the image for `index`.
    ///
    /// When the sequence waits for a request and the Device requests an image
    /// in `RECOVERY_STATUS`, the sequence calls `image` if the activation count
    /// is below the [`MaxActivationCount`](crate::MaxActivationCount) limit.
    /// After [`ImageLookup::NotReady`], the next step reads `RECOVERY_STATUS`
    /// again and, when the Device requests an image, calls `image` with the
    /// index that read returns, which the Device may have changed.
    fn image(&self, index: RecoveryImageIndex) -> ImageLookup<'_>;
}
