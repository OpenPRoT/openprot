// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use core::convert::Infallible;

use openprot_ocp_recovery_agent_ipc_api::{ActivatedImages, AgentStatus, EndState, ErrorCause};
use openprot_ocp_recovery_api::regs::{DeviceRecoveryStatus, DeviceState};
use orchestrator_capabilities::{BootStatus, EvidenceReader};

use crate::link::Reported;
use crate::RecoveryAgentLink;

/// Reports the status that [`RecoveryAgentClient`] stored in the
/// [`RecoveryAgentLink`] as the [`BootStatus`] of the downstream device.
///
/// The reader answers each probe with the same status, because the Recovery
/// Agent process reports 1 status for the whole sequence. Give a downstream
/// device that boots through the Recovery Agent process 1 checkpoint in the
/// board configuration, because no code checks the count. With a second
/// checkpoint, the walk reads the same status at the next poll and passes the
/// second checkpoint on the `Booted` that passed the first.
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

    /// The count of images that the sequence of the current boot activated,
    /// from the last response that the link stored. `activated_images` returns
    /// `None` before the `Start` response of the current boot, and after
    /// [`RecoveryAgentBootControl`] queues a `Stop` request.
    ///
    /// [`RecoveryAgentBootControl`]: crate::RecoveryAgentBootControl
    #[must_use]
    pub fn activated_images(&self) -> Option<ActivatedImages> {
        match self.link.reported() {
            Reported::NoStatus => None,
            Reported::Status(payload) => Some(payload.activated),
        }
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
/// with no `Start` response yet. `NoSequence` after the `Start` response means
/// the Recovery Agent process has no sequence for the boot that the
/// orchestrator released. A new sequence can succeed, so `NoSequence` maps to
/// `FailedRetriable`, and the retry cap of the orchestrator state machine
/// limits the attempts. `RepeatLimit` means the Recovery Agent process stopped
/// a sequence whose steps failed without a register access, and maps as
/// [`error_status`] maps the cause of the failed steps.
fn boot_status(reported: Reported) -> BootStatus {
    match reported {
        Reported::NoStatus => BootStatus::Booting,
        Reported::Status(payload) => match payload.status {
            AgentStatus::Running | AgentStatus::Repeating(_) => BootStatus::Booting,
            AgentStatus::Ended(end) => end_status(end),
            AgentStatus::NoSequence => BootStatus::FailedRetriable,
            AgentStatus::RepeatLimit(cause) => error_status(cause),
        },
    }
}

/// Maps the end state of a sequence to a [`BootStatus`].
///
/// `DeviceHealthy` and `Recovered` end a boot that succeeded, with no image
/// push or after an activation, as [`EndState`] says. An image that failed
/// authentication fails authentication again in the next sequence, and a
/// downstream device that reports `FatalError` has stopped, so both map to
/// `FailedFatal`. Every other failure state maps to `FailedRetriable`.
fn end_status(end: EndState) -> BootStatus {
    match end {
        EndState::DeviceHealthy | EndState::Recovered => BootStatus::Booted,
        EndState::Failed {
            state: DeviceRecoveryStatus::RecoveryImageAuthenticationError,
            ..
        }
        | EndState::DeviceFailed {
            state: DeviceState::FatalError,
            ..
        } => BootStatus::FailedFatal,
        EndState::Failed { .. } | EndState::DeviceFailed { .. } => BootStatus::FailedRetriable,
        EndState::Error(cause) => error_status(cause),
    }
}

/// Maps the error that ended a sequence to a [`BootStatus`].
///
/// The next sequence pushes from the same image source with the same board
/// parameters, so a missing image, a refused image size and the activation
/// limit end the next sequence the same way, and map to `FailedFatal`.
/// `Inconsistent` reports a bug in the sequence code of the Recovery Agent. The
/// next sequence runs the same code, so `Inconsistent` maps to `FailedFatal`
/// too. Every other error comes from a register access, a value that the
/// downstream device reports or an image read, which the next sequence
/// repeats, so these errors map to `FailedRetriable`.
/// `ScratchTooShort` counts as a reported value, because the chunk that the
/// scratch buffer has to fit follows the FIFO size in `INDIRECT_FIFO_STATUS`.
fn error_status(cause: ErrorCause) -> BootStatus {
    match cause {
        ErrorCause::NoImageForIndex
        | ErrorCause::ImageSize
        | ErrorCause::ActivationLimit
        | ErrorCause::Inconsistent => BootStatus::FailedFatal,
        ErrorCause::RegisterAccess
        | ErrorCause::RegisterResponse
        | ErrorCause::Protocol
        | ErrorCause::MissingCapabilities
        | ErrorCause::FifoCtrlReadback
        | ErrorCause::FifoStatus
        | ErrorCause::ScratchTooShort
        | ErrorCause::ImageRead
        | ErrorCause::RegisterAtActivation => BootStatus::FailedRetriable,
    }
}

#[cfg(test)]
mod tests {
    use openprot_ocp_recovery_api::regs::{RecoveryImageIndex, RecoveryReasonCode};

    use super::*;
    use crate::fake_channel::reported;

    fn boot_status_of(status: AgentStatus) -> BootStatus {
        boot_status(reported(status))
    }

    /// The end of a sequence in which `RECOVERY_STATUS` read `state` for the
    /// image at index 0.
    fn recovery_failed(state: DeviceRecoveryStatus) -> AgentStatus {
        let image = RecoveryImageIndex::new(0).expect("index 0 is a valid RecoveryImageIndex");
        AgentStatus::Ended(EndState::Failed { state, image })
    }

    /// The end of a sequence in which `DEVICE_STATUS` read `state`.
    fn device_failed(state: DeviceState) -> AgentStatus {
        AgentStatus::Ended(EndState::DeviceFailed {
            state,
            reason: RecoveryReasonCode::NO_BOOT_FAILURE_DETECTED,
        })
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
    fn recovered_is_booted() {
        let status = AgentStatus::Ended(EndState::Recovered);
        assert_eq!(boot_status_of(status), BootStatus::Booted);
    }

    #[test]
    fn a_repeat_limit_on_the_scratch_buffer_is_retriable() {
        let status = AgentStatus::RepeatLimit(ErrorCause::ScratchTooShort);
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

    #[test]
    fn each_error_of_the_image_source_the_board_or_the_sequence_code_is_fatal() {
        for cause in [
            ErrorCause::NoImageForIndex,
            ErrorCause::ImageSize,
            ErrorCause::ActivationLimit,
            ErrorCause::Inconsistent,
        ] {
            let status = AgentStatus::Ended(EndState::Error(cause));
            assert_eq!(boot_status_of(status), BootStatus::FailedFatal, "{cause:?}");
        }
    }

    #[test]
    fn a_recovery_image_authentication_error_is_fatal() {
        let status = recovery_failed(DeviceRecoveryStatus::RecoveryImageAuthenticationError);
        assert_eq!(boot_status_of(status), BootStatus::FailedFatal);
    }

    #[test]
    fn another_recovery_failure_state_is_retriable() {
        let status = recovery_failed(DeviceRecoveryStatus::RecoveryFailed);
        assert_eq!(boot_status_of(status), BootStatus::FailedRetriable);
    }

    #[test]
    fn a_fatal_error_device_state_is_fatal() {
        let status = device_failed(DeviceState::FatalError);
        assert_eq!(boot_status_of(status), BootStatus::FailedFatal);
    }

    #[test]
    fn a_boot_failure_device_state_is_retriable() {
        let status = device_failed(DeviceState::BootFailure);
        assert_eq!(boot_status_of(status), BootStatus::FailedRetriable);
    }
}
