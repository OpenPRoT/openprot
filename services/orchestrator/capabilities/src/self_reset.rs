// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The [`SelfReset`] actuation capability contract.

/// Actuation capability: reset the eRoT itself.
///
/// [`BootControl`](crate::BootControl) splits a reset into `hold_in_reset`
/// and `release`, which needs a caller that survives the first call. The
/// caller of `reset` does not survive a reset that happens. The receiver
/// is `&mut self` like the other capabilities.
///
/// # Preconditions
///
/// The caller does its own preparation before it calls `reset`. `reset`
/// only resets the eRoT.
///
/// # Errors
///
/// `reset` returns only when the reset did not happen.
/// [`Infallible`](core::convert::Infallible) enforces this: the type has
/// no success value, so any return is an error.
///
/// After an `Err` the eRoT keeps running, and the caller's preparation
/// is as the caller left it. The caller decides whether to undo it or to
/// try again.
///
/// The trait does not say whether a later call can succeed. Each
/// implementation documents which of its errors are permanent and which
/// are transient.
pub trait SelfReset {
    /// Why the reset did not happen. Each platform defines its own
    /// failures.
    ///
    /// [`core::error::Error`] so it can be displayed and chained.
    type Error: core::error::Error;

    /// Resets the eRoT. Returns only on failure.
    fn reset(&mut self) -> Result<core::convert::Infallible, Self::Error>;
}

/// The reset for a board that cannot reset itself: it returns
/// [`NoReset`]. A board that can reset itself implements `SelfReset` with
/// that reset. A board that never resets itself can name `()` rather than
/// a type it never calls.
impl SelfReset for () {
    type Error = NoReset;

    fn reset(&mut self) -> Result<core::convert::Infallible, NoReset> {
        Err(NoReset)
    }
}

/// This board cannot reset the eRoT. The failure is permanent: a retry
/// returns the same error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoReset;

impl core::fmt::Display for NoReset {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("this board cannot reset the eRoT")
    }
}

impl core::error::Error for NoReset {}

#[cfg(test)]
mod tests {
    use super::*;

    // `()` is the reset type a board that cannot reset itself names.
    #[test]
    fn a_board_with_no_way_to_reset_says_so() {
        assert_eq!(().reset().unwrap_err(), NoReset);
    }
}
