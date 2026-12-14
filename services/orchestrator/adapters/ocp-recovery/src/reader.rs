// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use core::convert::Infallible;

use openprot_ocp_recovery_agent_ipc_api::{AgentStatus, EndState};
use orchestrator_capabilities::{BootStatus, EvidenceReader};

use crate::link::Reported;
use crate::RecoveryAgentLink;

/// Reports the status that [`RecoveryAgentClient`] stored in the
/// [`RecoveryAgentLink`] as the [`BootStatus`] of the downstream device.
///
/// The reader answers each probe with the same status, because the Recovery
/// Agent process reports 1 status for the whole sequence. A device that boots
/// through the Recovery Agent process therefore declares 1 checkpoint.
///
/// [`RecoveryAgentClient`]: crate::RecoveryAgentClient
#[derive(Debug)]
pub struct RecoveryAgentStatusReader<'link> {
    link: &'link RecoveryAgentLink,
}

impl<'link> RecoveryAgentStatusReader<'link> {
    /// The [`RecoveryAgentClient`] of the downstream device stores the status
    /// in the same `link`.
    ///
    /// [`RecoveryAgentClient`]: crate::RecoveryAgentClient
    #[must_use]
    pub const fn new(link: &'link RecoveryAgentLink) -> Self {
        Self { link }
    }
}

impl<P> EvidenceReader<P> for RecoveryAgentStatusReader<'_> {
    type Error = Infallible;

    fn read(&mut self, _probe: &P) -> Result<BootStatus, Infallible> {
        Ok(boot_status(self.link.reported()))
    }
}

/// Maps the stored status to a [`BootStatus`].
///
/// A sequence that runs or repeats a step is still booting, and so is a boot
/// with no `Start` response yet. The boot succeeds when the sequence ends on
/// `DeviceHealthy` or `RunningRecoveryImage` in `DEVICE_STATUS`, with no image
/// push or after an activation, or on `RecoverySuccessful` in
/// `RECOVERY_STATUS` after an activation.
/// `NoSequence` after the `Start` response means the Recovery Agent process
/// holds no sequence for the boot that the orchestrator released.
fn boot_status(reported: Reported) -> BootStatus {
    match reported {
        Reported::NoStatus | Reported::Status(AgentStatus::Running | AgentStatus::Repeating(_)) => {
            BootStatus::Booting
        }
        Reported::Status(AgentStatus::Ended(
            EndState::DeviceHealthy | EndState::RecoverySuccessful | EndState::RunningRecoveryImage,
        )) => BootStatus::Booted,
        // Whether Failed, DeviceFailed, Error, RepeatLimit and NoSequence map
        // to FailedRetriable or FailedFatal is open. Until the maintainers
        // decide which of them map to FailedFatal, each maps to
        // FailedRetriable. FailedRetriable makes the orchestrator
        // state machine start recovery for the component, and the retry cap
        // of the state machine limits the attempts.
        Reported::Status(
            AgentStatus::NoSequence
            | AgentStatus::RepeatLimit(_)
            | AgentStatus::Ended(
                EndState::Failed { .. } | EndState::DeviceFailed { .. } | EndState::Error(_),
            ),
        ) => BootStatus::FailedRetriable,
    }
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_agent_ipc_api::ErrorCause;

    use super::*;

    fn boot_status_of(status: AgentStatus) -> BootStatus {
        boot_status(Reported::Status(status))
    }

    #[test]
    fn no_start_response_is_booting() {
        assert_eq!(boot_status(Reported::NoStatus), BootStatus::Booting);
    }

    #[test]
    fn running_is_booting() {
        assert_eq!(boot_status_of(AgentStatus::Running), BootStatus::Booting);
    }

    #[test]
    fn repeating_is_booting() {
        let status = AgentStatus::Repeating(ErrorCause::RegisterAccess);
        assert_eq!(boot_status_of(status), BootStatus::Booting);
    }

    #[test]
    fn device_healthy_is_booted() {
        let status = AgentStatus::Ended(EndState::DeviceHealthy);
        assert_eq!(boot_status_of(status), BootStatus::Booted);
    }

    #[test]
    fn recovery_successful_is_booted() {
        let status = AgentStatus::Ended(EndState::RecoverySuccessful);
        assert_eq!(boot_status_of(status), BootStatus::Booted);
    }

    #[test]
    fn running_recovery_image_is_booted() {
        let status = AgentStatus::Ended(EndState::RunningRecoveryImage);
        assert_eq!(boot_status_of(status), BootStatus::Booted);
    }

    #[test]
    fn repeat_limit_is_retriable() {
        let status = AgentStatus::RepeatLimit(ErrorCause::RegisterAccess);
        assert_eq!(boot_status_of(status), BootStatus::FailedRetriable);
    }

    #[test]
    fn an_error_end_is_retriable() {
        let status = AgentStatus::Ended(EndState::Error(ErrorCause::ImageRead));
        assert_eq!(boot_status_of(status), BootStatus::FailedRetriable);
    }

    #[test]
    fn no_sequence_after_the_start_response_is_retriable() {
        let status = AgentStatus::NoSequence;
        assert_eq!(boot_status_of(status), BootStatus::FailedRetriable);
    }
}
