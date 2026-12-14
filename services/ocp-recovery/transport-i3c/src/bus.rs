// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! What `serve_private_write` needs from the process that owns the I3C
//! target.

/// The smallest max write length that OCP Recovery 1.2 allows for GETMWL, in
/// bytes of 1 private write. The build fails for an
/// [`I3cTargetBus::MAX_WRITE_LENGTH`] below the minimum.
pub const MIN_MAX_WRITE_LENGTH: usize = 68;

/// The I3C target the Device answers on, as `serve_private_write` sees it.
///
/// The process that owns the target implements the trait over its driver.
/// The Recovery Agent follows each read select with a private read, so
/// `serve_private_write` requests no in-band interrupt (IBI). The private read
/// returns the staged frame and consumes it, and a private read with no frame
/// staged gets a NACK. `serve_private_write` cannot see a private read, so
/// [`Self::discard_staged_private_read`] removes a frame that no private read
/// consumed.
pub trait I3cTargetBus {
    /// The error of the driver, for example a full transmit queue.
    type Error;

    /// The max write length that the target reports for GETMWL, in bytes of 1
    /// private write: the command, the length field, the payload and the PEC.
    /// OCP Recovery 1.2 sets the minimum at [`MIN_MAX_WRITE_LENGTH`].
    ///
    /// `serve_private_write` derives the payload limit from the value and
    /// passes the limit to `dispatch_write`. `MAX_WRITE_LENGTH` applies to
    /// private writes only, so the value does not limit a response frame.
    /// `dispatch_write` refuses an `INDIRECT_FIFO_DATA` write above the
    /// limit, and above the `MaxTransferSize` that the register file
    /// announces, so the smaller of the 2 limits applies.
    const MAX_WRITE_LENGTH: usize;

    /// Stages `frame` as the bytes that the next private read returns.
    /// `serve_private_write` discards the earlier frame before each staging.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the driver cannot take the frame, so the
    /// next private read gets a NACK. The driver also returns the error for a
    /// frame above the max read length of the target.
    fn stage_private_read(&mut self, frame: &[u8]) -> Result<(), Self::Error>;

    /// Discards a staged frame that no private read has consumed, so a
    /// private read gets a NACK until the next staging. The call succeeds
    /// when no frame is staged.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the driver cannot clear the frame.
    fn discard_staged_private_read(&mut self) -> Result<(), Self::Error>;
}
