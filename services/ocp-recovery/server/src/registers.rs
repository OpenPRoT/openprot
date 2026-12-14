// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The register values the eRoT serves to the Recovery Agent.
//!
//! The module defines no byte layout, because the layouts live in
//! `openprot_ocp_recovery_api::regs`.

use openprot_ocp_recovery_api::command::{RecoveryCommand, Transport};
use openprot_ocp_recovery_api::regs::{
    ComponentMemorySpace, DeviceRecoveryStatus, DeviceReset, DeviceResetControl, DeviceState,
    DeviceStatus, ForcedRecovery, HwStatus, IndirectFifoCtrl, IndirectFifoStatus, ProtCap,
    ProtocolError, RecoveryCtrl, RecoveryImageActivation, RecoveryImageIndex,
    RecoveryImageSelection, RecoveryReasonCode, RecoveryStatus, ReportedState,
};

// ============================================================================
// ActivationRequest
// ============================================================================

/// An activation the Recovery Agent requested through `RECOVERY_CTRL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationRequest {
    /// The component memory space the Recovery Agent selected.
    pub cms: ComponentMemorySpace,
    /// Where the Recovery Agent pointed the eRoT for the image.
    pub selection: RecoveryImageSelection,
}

// ============================================================================
// RecoveryReport
// ============================================================================

/// A state of `DEVICE_STATUS` and a status of `RECOVERY_STATUS` that the
/// recovery flow reports together through
/// [`RecoveryInterface::set_recovery_report`].
///
/// The Recovery Agent reads both registers to choose the next request, so
/// each variant is a pair the Recovery Agent can act on. A pair such as
/// `DeviceHealthy` with `AwaitingRecoveryImage` has no variant, so the
/// compiler refuses the pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryReport {
    /// `DEVICE_STATUS` reports `RecoveryMode` (0x3) with
    /// `recovery_reason_code`, and `RECOVERY_STATUS` reports
    /// `AwaitingRecoveryImage` (0x1) for `recovery_image_index`. The eRoT
    /// waits for the Recovery Agent to push the image.
    RecoveryMode {
        /// Why the eRoT entered recovery mode.
        recovery_reason_code: RecoveryReasonCode,
        /// The image the eRoT waits for.
        recovery_image_index: RecoveryImageIndex,
    },
    /// `DEVICE_STATUS` reports `RecoveryPending` (0x4) with
    /// `recovery_reason_code`, and `RECOVERY_STATUS` reports
    /// `AwaitingRecoveryImage` (0x1) for `recovery_image_index`. The eRoT
    /// holds the image and waits for the Recovery Agent to activate the image.
    RecoveryPending {
        /// Why the eRoT entered recovery mode.
        recovery_reason_code: RecoveryReasonCode,
        /// The image the eRoT holds.
        recovery_image_index: RecoveryImageIndex,
    },
    /// `DEVICE_STATUS` reports `RunningRecoveryImage` (0x5) with the
    /// recovery reason code `NoBootFailureDetected` (0x0), and
    /// `RECOVERY_STATUS` reports `RecoverySuccessful` (0x3) for
    /// `recovery_image_index`. The eRoT runs the image it recovered.
    RunningRecoveryImage {
        /// The image the eRoT runs.
        recovery_image_index: RecoveryImageIndex,
    },
}

// ============================================================================
// RecoveryInterface
// ============================================================================

/// Every register of the recovery interface the eRoT serves.
///
/// The recovery flow moves the state in `DEVICE_STATUS` and the status in
/// `RECOVERY_STATUS` together with [`Self::set_recovery_report`], and reads
/// the commands of the Recovery Agent with [`Self::take_activation`] and
/// [`Self::take_reset_request`]. Both methods clear the field they
/// return. The spec marks the activation field of `RECOVERY_CTRL` and the
/// reset control field of `DEVICE_RESET` "Write 1, Device Clears", so the
/// Recovery Agent reads the command value only until the eRoT has acted.
pub struct RecoveryInterface {
    /// Preformatted `DEVICE_ID` response, laid out by the board.
    device_id: &'static [u8],
    prot_cap: ProtCap,
    device_status: DeviceStatus,
    device_reset: DeviceReset,
    recovery_ctrl: RecoveryCtrl,
    recovery_status: RecoveryStatus,
    hw_status: HwStatus,
    indirect_fifo_ctrl: IndirectFifoCtrl,
    indirect_fifo_status: IndirectFifoStatus,
}

/// Construction and the setters of the recovery flow.
impl RecoveryInterface {
    /// Builds the interface the eRoT starts with.
    ///
    /// `prot_cap` carries the capabilities the board advertises, `device_id`
    /// the preformatted identity block, and `indirect_fifo_status` describes
    /// the code region the staging memory backs. The state in `DEVICE_STATUS`
    /// starts at [`ReportedState::StatusPending`] and the state in
    /// `RECOVERY_STATUS` at [`DeviceRecoveryStatus::NotInRecoveryMode`].
    /// [`Self::set_recovery_report`] moves both.
    ///
    /// `device_id` has `N` bytes, and `N` has to lie in the length range the
    /// command table of the api crate gives `DEVICE_ID`. The build fails for
    /// an `N` outside the range.
    pub fn new<const N: usize>(
        prot_cap: ProtCap,
        device_id: &'static [u8; N],
        indirect_fifo_status: IndirectFifoStatus,
    ) -> Self {
        const {
            // A `Length::Range` ignores the transport argument.
            assert!(
                RecoveryCommand::DeviceId
                    .length()
                    .accepts(N, Transport::Smbus),
                "DEVICE_ID has a length outside the range of the command table"
            );
        }
        Self {
            device_id,
            prot_cap,
            device_status: DeviceStatus::status_pending(),
            device_reset: DeviceReset::default(),
            recovery_ctrl: RecoveryCtrl::default(),
            recovery_status: RecoveryStatus::default(),
            hw_status: HwStatus::default(),
            indirect_fifo_ctrl: IndirectFifoCtrl::default(),
            indirect_fifo_status,
        }
    }

    /// Writes `report` into `DEVICE_STATUS` and `RECOVERY_STATUS`, as each
    /// variant of [`RecoveryReport`] describes.
    pub fn set_recovery_report(&mut self, report: RecoveryReport) {
        let (reported, device_recovery_status, recovery_image_index) = match report {
            RecoveryReport::RecoveryMode {
                recovery_reason_code,
                recovery_image_index,
            } => (
                ReportedState::RecoveryMode(recovery_reason_code),
                DeviceRecoveryStatus::AwaitingRecoveryImage,
                recovery_image_index,
            ),
            RecoveryReport::RecoveryPending {
                recovery_reason_code,
                recovery_image_index,
            } => (
                ReportedState::RecoveryPending(recovery_reason_code),
                DeviceRecoveryStatus::AwaitingRecoveryImage,
                recovery_image_index,
            ),
            RecoveryReport::RunningRecoveryImage {
                recovery_image_index,
            } => (
                ReportedState::RunningRecoveryImage,
                DeviceRecoveryStatus::RecoverySuccessful,
                recovery_image_index,
            ),
        };
        self.device_status.set_device_status(reported);
        self.recovery_status
            .set(device_recovery_status, recovery_image_index);
    }

    /// Writes `reported` into `DEVICE_STATUS`, and `RECOVERY_STATUS` keeps the
    /// value it holds. The dispatch tests check the commands that
    /// `DEVICE_STATUS` gates, so the tests step through lists of
    /// `ReportedState`, `RecoveryMode` included, and set `DeviceHealthy`, which
    /// `RecoveryReport` has no variant for.
    #[cfg(test)]
    pub(crate) fn set_device_state(&mut self, reported: ReportedState) {
        self.device_status.set_device_status(reported);
    }

    /// Advances the `DEVICE_STATUS` heartbeat counter.
    pub fn tick_heartbeat(&mut self) {
        self.device_status.tick_heartbeat();
    }

    /// The `HW_STATUS` register, which the board fills.
    pub fn hw_status_mut(&mut self) -> &mut HwStatus {
        &mut self.hw_status
    }
}

/// Writers for the register values. Through these writers `dispatch_write`
/// stores the writes of the Recovery Agent, and `dispatch_read` and
/// `dispatch_write` set the protocol error of a refused access. The writers
/// stay inside the crate, so the recovery flow and the transport server
/// change a register only through the public setters.
impl RecoveryInterface {
    pub(crate) fn device_status_mut(&mut self) -> &mut DeviceStatus {
        &mut self.device_status
    }

    pub(crate) fn device_reset_mut(&mut self) -> &mut DeviceReset {
        &mut self.device_reset
    }

    pub(crate) fn recovery_ctrl_mut(&mut self) -> &mut RecoveryCtrl {
        &mut self.recovery_ctrl
    }

    pub(crate) fn indirect_fifo_ctrl_mut(&mut self) -> &mut IndirectFifoCtrl {
        &mut self.indirect_fifo_ctrl
    }

    pub(crate) fn indirect_fifo_status_mut(&mut self) -> &mut IndirectFifoStatus {
        &mut self.indirect_fifo_status
    }
}

/// The commands of the Recovery Agent, which the recovery flow takes.
impl RecoveryInterface {
    /// Takes a pending activation request and clears the activation byte.
    /// The Recovery Agent reads
    /// [`RecoveryImageActivation::DoNotActivateRecoveryImage`] from
    /// `RECOVERY_CTRL` afterwards. The component memory space and the image
    /// selection keep their values.
    ///
    /// Returns `None` while the activation byte holds
    /// [`RecoveryImageActivation::DoNotActivateRecoveryImage`].
    pub fn take_activation(&mut self) -> Option<ActivationRequest> {
        match self.recovery_ctrl.activation() {
            RecoveryImageActivation::DoNotActivateRecoveryImage => None,
            RecoveryImageActivation::ActivateRecoveryImage => {
                self.recovery_ctrl.clear_activation();
                Some(ActivationRequest {
                    cms: self.recovery_ctrl.cms(),
                    selection: self.recovery_ctrl.recovery_image_selection(),
                })
            }
        }
    }

    /// Takes a pending reset command and clears the reset control byte of
    /// `DEVICE_RESET`. The forced-recovery and interface bytes keep their
    /// values, because the spec says the Device clears only the reset
    /// control byte.
    ///
    /// Returns `None` while the reset control byte holds
    /// [`DeviceResetControl::NoReset`].
    pub fn take_reset_request(&mut self) -> Option<DeviceResetControl> {
        match self.device_reset.reset_control() {
            DeviceResetControl::NoReset => None,
            reset @ (DeviceResetControl::ResetDevice | DeviceResetControl::ResetManagement) => {
                self.device_reset.clear_reset_control();
                Some(reset)
            }
        }
    }

    /// The forced-recovery mode the Recovery Agent selected for the next
    /// platform reset. The byte keeps its value after the read, because the
    /// spec says the Device clears only the reset control byte.
    pub fn forced_recovery(&self) -> ForcedRecovery {
        self.device_reset.forced_recovery()
    }
}

/// Methods that the transport server calls.
impl RecoveryInterface {
    /// Sets [`ProtocolError::CrcError`] for the Recovery Agent to read. The
    /// transport server calls `set_crc_error` for a transaction whose
    /// integrity check failed, because the transport server runs the check,
    /// and neither `dispatch_read` nor `dispatch_write` gets the PEC. The CRC
    /// error replaces an error the Recovery Agent has not read, and a later
    /// refusal replaces the CRC error, as
    /// [`dispatch_read`](crate::dispatch_read) describes.
    pub fn set_crc_error(&mut self) {
        self.device_status
            .set_protocol_error(ProtocolError::CrcError);
    }

    /// Sets [`ProtocolError::LengthWriteError`] for the Recovery Agent to
    /// read. The transport server calls `set_length_write_error` when the
    /// frame length or the length field does not match the payload, because
    /// `dispatch_write` sees only the payload. The length write error replaces
    /// a protocol error that `dispatch_read`, `dispatch_write` or
    /// [`Self::set_crc_error`] set earlier and the Recovery Agent has not read
    /// yet. The next `DEVICE_STATUS` read serves and clears the protocol error
    /// byte, as [`dispatch_read`](crate::dispatch_read) describes.
    pub fn set_length_write_error(&mut self) {
        self.device_status
            .set_protocol_error(ProtocolError::LengthWriteError);
    }
}

/// Readers of the register values.
impl RecoveryInterface {
    /// The capabilities `new` stored from the board values. No setter changes
    /// the capabilities.
    pub fn prot_cap(&self) -> &ProtCap {
        &self.prot_cap
    }

    /// The identity block `new` stored from the board. No setter changes the
    /// identity block.
    pub fn device_id(&self) -> &'static [u8] {
        self.device_id
    }

    /// Byte 0 of `DEVICE_STATUS`. `new` sets `StatusPending` and
    /// `set_recovery_report` changes the byte.
    pub fn device_state(&self) -> DeviceState {
        self.device_status.reported().device_status()
    }

    /// `RECOVERY_STATUS`, which holds `NotInRecoveryMode` until
    /// `set_recovery_report` writes a report.
    pub fn recovery_status(&self) -> &RecoveryStatus {
        &self.recovery_status
    }

    /// `HW_STATUS`, which the board fills through `hw_status_mut`.
    pub fn hw_status(&self) -> &HwStatus {
        &self.hw_status
    }

    /// `RECOVERY_CTRL`, which holds the value `new` sets until `dispatch_write`
    /// applies a write of the Recovery Agent. `take_activation` clears the
    /// activation byte of the register.
    pub fn recovery_ctrl(&self) -> &RecoveryCtrl {
        &self.recovery_ctrl
    }

    /// `DEVICE_RESET`, which holds the value `new` sets until `dispatch_write`
    /// applies a write of the Recovery Agent. `take_reset_request` clears the
    /// reset control byte of the register.
    pub fn device_reset(&self) -> &DeviceReset {
        &self.device_reset
    }

    /// `INDIRECT_FIFO_CTRL`, which holds the value `new` sets until
    /// `dispatch_write` applies a write of the Recovery Agent.
    pub fn indirect_fifo_ctrl(&self) -> &IndirectFifoCtrl {
        &self.indirect_fifo_ctrl
    }

    /// The code region `new` stored from the board values. `dispatch_write`
    /// changes only the indices, on each reset that the Recovery Agent writes
    /// to `INDIRECT_FIFO_CTRL` and on each `INDIRECT_FIFO_DATA` write.
    pub fn indirect_fifo_status(&self) -> &IndirectFifoStatus {
        &self.indirect_fifo_status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openprot_ocp_recovery_api::regs::{
        Capabilities, FifoEntryCount, FifoSize, Heartbeat, HeartbeatPeriod, InterfaceControl,
        MaxResponseTime, MaxTransferSize, RecoveryReason,
    };

    /// The shortest `DEVICE_ID` that `RecoveryInterface::new` accepts: the
    /// fixed fields with no vendor data.
    const DEVICE_ID: &[u8; 24] = &[0; 24];

    /// The number of component memory spaces `PROT_CAP` reports.
    const CMS_COUNT: u8 = 1;

    /// An arbitrary component memory space, to tell it from the default.
    const IMAGE_CMS: ComponentMemorySpace = ComponentMemorySpace::new(0x5a);

    /// The image selection every `RECOVERY_CTRL` write of the tests carries.
    const IMAGE_SELECTION: RecoveryImageSelection = RecoveryImageSelection::UseRecoveryImageFromCms;

    /// A pair of sizes `IndirectFifoStatus::code_region` accepts.
    const FIFO_SIZE: FifoSize = FifoSize {
        entry_count: FifoEntryCount::new(64),
    };
    const MAX_TRANSFER: MaxTransferSize = MaxTransferSize {
        entry_count: FifoEntryCount::new(8),
    };

    /// The recovery reason code of each report in the tests.
    const REASON: RecoveryReasonCode =
        RecoveryReasonCode::spec(RecoveryReason::FlashlessStreamingBoot);

    /// The highest image index, to tell the index from the default 0.
    const LAST_IMAGE: RecoveryImageIndex = match RecoveryImageIndex::new(RecoveryImageIndex::MAX) {
        Some(index) => index,
        None => panic!("`RecoveryImageIndex::MAX` fits the field"),
    };

    fn iface() -> RecoveryInterface {
        let prot_cap = ProtCap::new(
            Capabilities::IDENTIFICATION,
            CMS_COUNT,
            MaxResponseTime { exponent: 0 },
            HeartbeatPeriod::NOT_SUPPORTED,
        );
        let indirect_fifo_status = IndirectFifoStatus::code_region(FIFO_SIZE, MAX_TRANSFER)
            .expect("the sizes are a valid code region");
        RecoveryInterface::new(prot_cap, DEVICE_ID, indirect_fifo_status)
    }

    /// Stores a write of the Recovery Agent in `RECOVERY_CTRL`.
    fn write_recovery_ctrl(iface: &mut RecoveryInterface, activation: RecoveryImageActivation) {
        let bytes = RecoveryCtrl::agent_write(IMAGE_CMS, IMAGE_SELECTION, activation);
        iface.recovery_ctrl.apply_agent_write(&bytes).unwrap();
    }

    /// Stores a write of the Recovery Agent in `DEVICE_RESET`.
    fn write_device_reset(
        iface: &mut RecoveryInterface,
        reset: DeviceResetControl,
        forced: ForcedRecovery,
    ) {
        let bytes =
            DeviceReset::agent_write(reset, forced, InterfaceControl::EnableInterfaceMastering);
        iface.device_reset.apply_agent_write(&bytes).unwrap();
    }

    /// The values the Recovery Agent reads: byte 0 of `DEVICE_STATUS` and
    /// bits 0 to 3 of `RECOVERY_STATUS`.
    fn status_bytes(iface: &RecoveryInterface) -> (u8, u8) {
        let device_recovery_status = iface.recovery_status().device_recovery_status().unwrap();
        (iface.device_state() as u8, device_recovery_status as u8)
    }

    /// Sets `report` on a new interface and checks the bytes the Recovery
    /// Agent reads, the state with the reason code, and the image index.
    #[track_caller]
    fn assert_report(report: RecoveryReport, bytes: (u8, u8), reported: ReportedState) {
        let mut iface = iface();
        iface.set_recovery_report(report);
        assert_eq!(status_bytes(&iface), bytes);
        assert_eq!(iface.device_status.reported(), reported);
        assert_eq!(iface.recovery_status().recovery_image_index(), LAST_IMAGE);
    }

    #[test]
    fn a_new_interface_reports_status_pending_and_not_in_recovery() {
        let iface = iface();
        assert_eq!(iface.device_state(), DeviceState::StatusPending);
        assert_eq!(
            iface.recovery_status().device_recovery_status(),
            Ok(DeviceRecoveryStatus::NotInRecoveryMode)
        );
    }

    #[test]
    fn recovery_mode_report_sets_recovery_mode_and_awaiting_recovery_image() {
        assert_report(
            RecoveryReport::RecoveryMode {
                recovery_reason_code: REASON,
                recovery_image_index: LAST_IMAGE,
            },
            (0x3, 0x1),
            ReportedState::RecoveryMode(REASON),
        );
    }

    #[test]
    fn recovery_pending_report_sets_recovery_pending_and_awaiting_recovery_image() {
        assert_report(
            RecoveryReport::RecoveryPending {
                recovery_reason_code: REASON,
                recovery_image_index: LAST_IMAGE,
            },
            (0x4, 0x1),
            ReportedState::RecoveryPending(REASON),
        );
    }

    #[test]
    fn running_recovery_image_report_sets_running_recovery_image_and_recovery_successful() {
        assert_report(
            RecoveryReport::RunningRecoveryImage {
                recovery_image_index: LAST_IMAGE,
            },
            (0x5, 0x3),
            ReportedState::RunningRecoveryImage,
        );
    }

    #[test]
    fn tick_heartbeat_advances_the_counter() {
        let mut iface = iface();
        assert_eq!(iface.device_status.heartbeat(), Heartbeat::ZERO);
        iface.tick_heartbeat();
        assert_eq!(iface.device_status.heartbeat(), Heartbeat::ZERO.next());
    }

    #[test]
    fn take_activation_returns_the_request_once_and_clears_the_activation_byte() {
        let mut iface = iface();
        write_recovery_ctrl(&mut iface, RecoveryImageActivation::ActivateRecoveryImage);

        assert_eq!(
            iface.take_activation(),
            Some(ActivationRequest {
                cms: IMAGE_CMS,
                selection: IMAGE_SELECTION,
            })
        );
        assert_eq!(iface.take_activation(), None);
        let ctrl = iface.recovery_ctrl();
        assert_eq!(
            ctrl.activation(),
            RecoveryImageActivation::DoNotActivateRecoveryImage
        );
        assert_eq!(ctrl.cms(), IMAGE_CMS);
        assert_eq!(ctrl.recovery_image_selection(), IMAGE_SELECTION);
    }

    #[test]
    fn take_activation_returns_none_while_the_activation_byte_holds_do_not_activate() {
        let mut iface = iface();
        write_recovery_ctrl(
            &mut iface,
            RecoveryImageActivation::DoNotActivateRecoveryImage,
        );
        assert_eq!(iface.take_activation(), None);
    }

    #[test]
    fn take_reset_request_returns_each_reset_and_clears_only_the_reset_control() {
        for reset in [
            DeviceResetControl::ResetDevice,
            DeviceResetControl::ResetManagement,
        ] {
            let mut iface = iface();
            write_device_reset(&mut iface, reset, ForcedRecovery::EnterRecoveryMode);

            assert_eq!(iface.take_reset_request(), Some(reset));
            assert_eq!(iface.take_reset_request(), None);
            assert_eq!(
                iface.device_reset().reset_control(),
                DeviceResetControl::NoReset
            );
            assert_eq!(iface.forced_recovery(), ForcedRecovery::EnterRecoveryMode);
            assert_eq!(
                iface.device_reset().interface_control(),
                InterfaceControl::EnableInterfaceMastering
            );
        }
    }

    #[test]
    fn take_reset_request_returns_none_while_the_reset_control_holds_no_reset() {
        let mut iface = iface();
        write_device_reset(
            &mut iface,
            DeviceResetControl::NoReset,
            ForcedRecovery::EnterFlashlessBootMode,
        );
        assert_eq!(iface.take_reset_request(), None);
    }

    #[test]
    fn forced_recovery_keeps_its_value_across_reads() {
        let mut iface = iface();
        write_device_reset(
            &mut iface,
            DeviceResetControl::NoReset,
            ForcedRecovery::EnterFlashlessBootMode,
        );
        assert_eq!(
            iface.forced_recovery(),
            ForcedRecovery::EnterFlashlessBootMode
        );
        assert_eq!(
            iface.forced_recovery(),
            ForcedRecovery::EnterFlashlessBootMode
        );
    }
}
