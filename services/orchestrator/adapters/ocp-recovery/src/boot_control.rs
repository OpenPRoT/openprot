// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use orchestrator_capabilities::BootControl;

use crate::RecoveryAgentLink;

/// The [`BootControl`] of a downstream device that the Recovery Agent process
/// recovers. Each `release` queues a `Start` request, and each
/// `hold_in_reset` queues a `Stop` request. [`RecoveryAgentClient`] sends the
/// queued request at the first [`RecoveryAgentClient::poll`] with no response
/// outstanding.
///
/// [`RecoveryAgentClient`]: crate::RecoveryAgentClient
/// [`RecoveryAgentClient::poll`]: crate::RecoveryAgentClient::poll
#[derive(Debug)]
pub struct RecoveryAgentBootControl<'link, B> {
    inner: B,
    link: &'link RecoveryAgentLink,
}

impl<'link, B: BootControl> RecoveryAgentBootControl<'link, B> {
    /// Wraps `inner`, which drives the reset line of the downstream device.
    #[must_use]
    pub const fn new(inner: B, link: &'link RecoveryAgentLink) -> Self {
        Self { inner, link }
    }
}

impl<B: BootControl> BootControl for RecoveryAgentBootControl<'_, B> {
    type Error = B::Error;

    /// Queues the `Stop` request before the inner `hold_in_reset`, so the
    /// Recovery Agent process stops the sequence even when the inner
    /// `hold_in_reset` returns an error.
    fn hold_in_reset(&mut self) -> Result<(), B::Error> {
        self.link.request_stop();
        self.inner.hold_in_reset()
    }

    /// Queues the `Start` request only after the release returns `Ok`, so a
    /// failed release starts no sequence for a downstream device that stays
    /// in reset.
    fn release(&mut self) -> Result<(), B::Error> {
        self.inner.release()?;
        self.link.request_start();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_agent_ipc_api::Op;

    use super::*;

    #[derive(Debug)]
    struct LineFault;

    impl core::fmt::Display for LineFault {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("reset line fault")
        }
    }

    impl core::error::Error for LineFault {}

    /// A reset line whose `release` and `hold_in_reset` return `LineFault`
    /// when `broken`.
    struct ResetLine {
        broken: bool,
    }

    const WORKING: ResetLine = ResetLine { broken: false };
    const BROKEN: ResetLine = ResetLine { broken: true };

    impl ResetLine {
        /// The result of each `release` and each `hold_in_reset`.
        fn outcome(&self) -> Result<(), LineFault> {
            if self.broken {
                Err(LineFault)
            } else {
                Ok(())
            }
        }
    }

    impl BootControl for ResetLine {
        type Error = LineFault;

        fn hold_in_reset(&mut self) -> Result<(), LineFault> {
            self.outcome()
        }

        fn release(&mut self) -> Result<(), LineFault> {
            self.outcome()
        }
    }

    #[test]
    fn release_queues_start() {
        let link = RecoveryAgentLink::new();
        let mut control = RecoveryAgentBootControl::new(WORKING, &link);
        control
            .release()
            .expect("the WORKING reset line releases the downstream device");
        assert_eq!(link.take_request(), Some(Op::Start));
    }

    #[test]
    fn a_failed_release_queues_nothing() {
        let link = RecoveryAgentLink::new();
        let mut control = RecoveryAgentBootControl::new(BROKEN, &link);
        assert!(control.release().is_err());
        assert_eq!(link.take_request(), None);
    }

    #[test]
    fn hold_in_reset_queues_stop() {
        let link = RecoveryAgentLink::new();
        let mut control = RecoveryAgentBootControl::new(WORKING, &link);
        control
            .hold_in_reset()
            .expect("the WORKING reset line puts the downstream device in reset");
        assert_eq!(link.take_request(), Some(Op::Stop));
    }

    #[test]
    fn a_failed_hold_in_reset_still_queues_stop() {
        let link = RecoveryAgentLink::new();
        let mut control = RecoveryAgentBootControl::new(BROKEN, &link);
        assert!(control.hold_in_reset().is_err());
        assert_eq!(link.take_request(), Some(Op::Stop));
    }
}
