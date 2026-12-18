// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The register values the eRoT serves to the Recovery Agent.
//!
//! The byte layouts live in `openprot_ocp_recovery_api::regs`, so the module
//! defines none.

use openprot_ocp_recovery_api::command::{RecoveryCommand, Transport};
use openprot_ocp_recovery_api::regs::{
    Capabilities, ComponentMemorySpace, DeviceRecoveryStatus, DeviceReset, DeviceResetControl,
    DeviceState, DeviceStatus, ForcedRecovery, HeartbeatPeriod, HwStatus, IndirectFifoCtrl,
    IndirectFifoStatus, MaxResponseTime, ProtCap, ProtocolError, RecoveryCtrl,
    RecoveryImageActivation, RecoveryImageIndex, RecoveryImageSelection, RecoveryStatus,
    ReportedState,
};
use zerocopy::{Immutable, IntoBytes, KnownLayout, TryFromBytes};

// ============================================================================
// ActivationRequest
// ============================================================================

/// An activation the Recovery Agent requested through `RECOVERY_CTRL`.
///
/// A flow response carries the bytes of `ActivationRequest`, so the struct
/// has a fixed layout.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct ActivationRequest {
    /// The component memory space the Recovery Agent selected.
    pub cms: ComponentMemorySpace,
    /// The image selection the Recovery Agent wrote in `RECOVERY_CTRL`.
    pub selection: RecoveryImageSelection,
}

/// A reset the Recovery Agent requested through `DEVICE_RESET`, with the
/// forced recovery field of the same write.
///
/// A flow response carries the bytes of `ResetRequest`, so the struct has a
/// fixed layout.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFromBytes, IntoBytes, Immutable, KnownLayout)]
pub struct ResetRequest {
    /// The reset the Recovery Agent requested.
    pub control: DeviceResetControl,
    /// Whether the Device enters recovery mode after the reset.
    pub forced_recovery: ForcedRecovery,
}

// ============================================================================
// RecoveryDeviceConfig
// ============================================================================

/// Every setting of the recovery interface that the board picks.
/// [`RecoveryInterface::new`] builds the interface from the config. The config
/// holds no [`Transport`], because the length range of `DEVICE_ID` is the same
/// on every transport.
///
/// `device_id` has `N` bytes, and `N` has to lie in the length range the
/// command table of the api crate gives `DEVICE_ID`. The build fails for an
/// `N` outside the range.
///
/// The [example on `RecoveryDeviceServer`][example] builds the server from a
/// config.
///
/// [example]: crate::RecoveryDeviceServer#examples
#[derive(Debug, Clone, Copy)]
pub struct RecoveryDeviceConfig<const N: usize> {
    /// The capabilities the board advertises in `PROT_CAP`.
    pub capabilities: Capabilities,
    /// The count of component memory spaces the board advertises in
    /// `PROT_CAP`.
    pub cms_count: u8,
    /// The maximum response time the board advertises in `PROT_CAP`.
    pub max_response_time: MaxResponseTime,
    /// The heartbeat period the board advertises in `PROT_CAP`.
    pub heartbeat_period: HeartbeatPeriod,
    /// The preformatted `DEVICE_ID` response that the board lays out.
    pub device_id: &'static [u8; N],
    /// The `INDIRECT_FIFO_STATUS` of the code region the staging memory backs,
    /// from [`IndirectFifoStatus::code_region`].
    pub indirect_fifo_status: IndirectFifoStatus,
}

// ============================================================================
// RecoveryInterface
// ============================================================================

/// Every register of the recovery interface the eRoT serves.
///
/// The recovery flow moves the state in `DEVICE_STATUS` with
/// [`Self::set_device_state`] and the status in `RECOVERY_STATUS` with
/// [`Self::set_recovery_status`]. The recovery flow reads the commands of
/// the Recovery Agent with [`Self::pending_activation`] and
/// [`Self::pending_reset_request`], and clears each command with
/// [`Self::acknowledge_activation`] and [`Self::acknowledge_reset_request`].
/// The spec marks the activation field of `RECOVERY_CTRL` and the reset
/// control field of `DEVICE_RESET` "Write 1, Device Clears", so the Recovery
/// Agent reads the command value only until an acknowledge clears the byte.
pub struct RecoveryInterface {
    /// The preformatted `DEVICE_ID` response that the board lays out.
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
    /// Builds the interface the eRoT starts with, from the values of the board
    /// in `config`. The state in `DEVICE_STATUS` starts at
    /// [`ReportedState::StatusPending`] and the status in `RECOVERY_STATUS` at
    /// [`DeviceRecoveryStatus::NotInRecoveryMode`].
    /// [`Self::set_device_state`] and [`Self::set_recovery_status`] move the
    /// state and the status.
    ///
    /// The build fails for a `DEVICE_ID` length `N` outside the range that
    /// [`RecoveryDeviceConfig`] names.
    pub fn new<const N: usize>(config: RecoveryDeviceConfig<N>) -> Self {
        const {
            // A `Length::Range` ignores the transport argument.
            assert!(
                RecoveryCommand::DeviceId
                    .length()
                    .accepts(N, Transport::Smbus),
                "DEVICE_ID has a length outside the range of the command table"
            );
        }
        let RecoveryDeviceConfig {
            capabilities,
            cms_count,
            max_response_time,
            heartbeat_period,
            device_id,
            indirect_fifo_status,
        } = config;
        Self {
            device_id,
            prot_cap: ProtCap::new(capabilities, cms_count, max_response_time, heartbeat_period),
            device_status: DeviceStatus::status_pending(),
            device_reset: DeviceReset::default(),
            recovery_ctrl: RecoveryCtrl::default(),
            recovery_status: RecoveryStatus::default(),
            hw_status: HwStatus::default(),
            indirect_fifo_ctrl: IndirectFifoCtrl::default(),
            indirect_fifo_status,
        }
    }

    /// Writes `reported` into `DEVICE_STATUS`. `RECOVERY_STATUS` keeps the
    /// value it holds. The recovery flow writes a state and a status with 2
    /// separate calls, `set_device_state` and [`Self::set_recovery_status`].
    /// The Recovery Agent can read between the 2 calls, so it can see the new
    /// `DEVICE_STATUS` with the old `RECOVERY_STATUS`, or the reverse, depending
    /// on which call ran first.
    pub fn set_device_state(&mut self, reported: ReportedState) {
        self.device_status.set_device_status(reported);
    }

    /// Writes `device_recovery_status` for the image at `recovery_image_index`
    /// into `RECOVERY_STATUS`, as [`RecoveryStatus::set`] describes.
    /// `DEVICE_STATUS` keeps the value it holds.
    pub fn set_recovery_status(
        &mut self,
        device_recovery_status: DeviceRecoveryStatus,
        recovery_image_index: RecoveryImageIndex,
    ) {
        self.recovery_status
            .set(device_recovery_status, recovery_image_index);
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

/// The commands of the Recovery Agent, which the recovery flow reads and
/// acknowledges.
///
/// A read keeps the command, and only the acknowledge clears the field. A
/// recovery flow that lost the response to a read then reads the same command
/// again.
impl RecoveryInterface {
    /// The activation the Recovery Agent requested in `RECOVERY_CTRL`. The
    /// activation byte keeps its value, so each call returns the same request
    /// until [`Self::acknowledge_activation`] clears the byte.
    ///
    /// Returns `None` while the activation byte holds
    /// [`RecoveryImageActivation::DoNotActivateRecoveryImage`].
    pub fn pending_activation(&self) -> Option<ActivationRequest> {
        match self.recovery_ctrl.activation() {
            RecoveryImageActivation::DoNotActivateRecoveryImage => None,
            RecoveryImageActivation::ActivateRecoveryImage => Some(ActivationRequest {
                cms: self.recovery_ctrl.cms(),
                selection: self.recovery_ctrl.recovery_image_selection(),
            }),
        }
    }

    /// Clears the activation byte while [`Self::pending_activation`] returns
    /// `request`. The Recovery Agent reads
    /// [`RecoveryImageActivation::DoNotActivateRecoveryImage`] from
    /// `RECOVERY_CTRL` afterwards. The component memory space and the image
    /// selection keep their values.
    ///
    /// A repeated acknowledge finds the byte cleared and writes no byte. After
    /// a Recovery Agent write with another component memory space or image
    /// selection, the activation byte stays set, so the recovery flow reads the
    /// new request next. A Recovery Agent write of the same request before the
    /// acknowledge stores the same bytes, so the recovery flow gets 1 request
    /// for the 2 writes. The same holds for a Recovery Agent write of the same
    /// request after the acknowledge when the recovery flow lost the response
    /// and sends the acknowledge again: the second acknowledge clears the byte
    /// that the second write set.
    pub fn acknowledge_activation(&mut self, request: ActivationRequest) {
        if self.pending_activation() == Some(request) {
            self.recovery_ctrl.clear_activation();
        }
    }

    /// The reset the Recovery Agent requested in `DEVICE_RESET`, with the
    /// forced recovery field of the register. The reset control byte keeps its
    /// value, so each call returns the same request until
    /// [`Self::acknowledge_reset_request`] clears the byte.
    ///
    /// Returns `None` while the reset control byte holds
    /// [`DeviceResetControl::NoReset`].
    pub fn pending_reset_request(&self) -> Option<ResetRequest> {
        match self.device_reset.reset_control() {
            DeviceResetControl::NoReset => None,
            control @ (DeviceResetControl::ResetDevice | DeviceResetControl::ResetManagement) => {
                Some(ResetRequest {
                    control,
                    forced_recovery: self.device_reset.forced_recovery(),
                })
            }
        }
    }

    /// Clears the reset control byte of `DEVICE_RESET` while
    /// [`Self::pending_reset_request`] returns `request`. The forced recovery
    /// byte and the interface control byte keep their values, because the
    /// spec says the Device clears only the reset control byte.
    ///
    /// A repeated acknowledge and a Recovery Agent write before the
    /// acknowledge work as [`Self::acknowledge_activation`] describes, with
    /// the reset and the forced recovery value in place of the component
    /// memory space and the image selection.
    pub fn acknowledge_reset_request(&mut self, request: ResetRequest) {
        if self.pending_reset_request() == Some(request) {
            self.device_reset.clear_reset_control();
        }
    }

    /// The forced recovery mode the Recovery Agent selected for the next
    /// platform reset. The byte keeps its value after the read, because
    /// [`Self::acknowledge_reset_request`] clears only the reset control byte.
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
    /// The capabilities `new` stored from the board values.
    pub fn prot_cap(&self) -> &ProtCap {
        &self.prot_cap
    }

    /// The `DEVICE_ID` response `new` stored from the board.
    pub fn device_id(&self) -> &'static [u8] {
        self.device_id
    }

    /// Byte 0 of `DEVICE_STATUS`. `new` sets `StatusPending` and
    /// `set_device_state` changes the byte.
    pub fn device_state(&self) -> DeviceState {
        self.device_status.reported().device_status()
    }

    /// `RECOVERY_STATUS`, which holds `NotInRecoveryMode` until
    /// `set_recovery_status` writes a status.
    pub fn recovery_status(&self) -> &RecoveryStatus {
        &self.recovery_status
    }

    /// `HW_STATUS`, which the board fills through `hw_status_mut`.
    pub fn hw_status(&self) -> &HwStatus {
        &self.hw_status
    }

    /// `RECOVERY_CTRL` as the Recovery Agent last wrote the register, or the
    /// value `new` sets before the first write. `acknowledge_activation`
    /// clears the activation byte of the register.
    pub fn recovery_ctrl(&self) -> &RecoveryCtrl {
        &self.recovery_ctrl
    }

    /// `DEVICE_RESET` as the Recovery Agent last wrote the register, or the
    /// value `new` sets before the first write.
    /// `acknowledge_reset_request` clears the reset control byte of the
    /// register.
    pub fn device_reset(&self) -> &DeviceReset {
        &self.device_reset
    }

    /// `INDIRECT_FIFO_CTRL` as the Recovery Agent last wrote the register, or
    /// the value `new` sets before the first write. `dispatch_write` clears the
    /// reset byte after the reset runs, because OCP Recovery 1.2 marks the byte
    /// Write 1, Device Clears.
    pub fn indirect_fifo_ctrl(&self) -> &IndirectFifoCtrl {
        &self.indirect_fifo_ctrl
    }

    /// The code region `new` stored from the board values. The write and read
    /// indices start at 0. A reset of `INDIRECT_FIFO_CTRL` that `dispatch_write`
    /// accepts sets both indices to 0. A write to `INDIRECT_FIFO_DATA` that
    /// `dispatch_write` accepts advances both indices.
    pub fn indirect_fifo_status(&self) -> &IndirectFifoStatus {
        &self.indirect_fifo_status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openprot_ocp_recovery_api::regs::{
        FifoEntryCount, FifoSize, Heartbeat, InterfaceControl, MaxTransferSize, RecoveryReason,
        RecoveryReasonCode,
    };

    /// The shortest `DEVICE_ID` that `RecoveryInterface::new` accepts: the
    /// fixed fields with no vendor data.
    const DEVICE_ID: &[u8; 24] = &[0; 24];

    /// The count of component memory spaces `PROT_CAP` reports.
    const CMS_COUNT: u8 = 2;

    /// The highest component memory space below `CMS_COUNT`, to tell the space
    /// from the default 0.
    const IMAGE_CMS: ComponentMemorySpace = ComponentMemorySpace::new(CMS_COUNT - 1);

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
    const LAST_IMAGE: RecoveryImageIndex = RecoveryImageIndex::new(RecoveryImageIndex::MAX)
        .expect("`RecoveryImageIndex::MAX` fits the field");

    fn iface() -> RecoveryInterface {
        let indirect_fifo_status = IndirectFifoStatus::code_region(FIFO_SIZE, MAX_TRANSFER)
            .expect("the sizes are a valid code region");
        RecoveryInterface::new(RecoveryDeviceConfig {
            capabilities: Capabilities::IDENTIFICATION,
            cms_count: CMS_COUNT,
            max_response_time: MaxResponseTime { exponent: 0 },
            heartbeat_period: HeartbeatPeriod::NOT_SUPPORTED,
            device_id: DEVICE_ID,
            indirect_fifo_status,
        })
    }

    /// Stores a write of the Recovery Agent in `RECOVERY_CTRL`.
    fn write_recovery_ctrl(iface: &mut RecoveryInterface, activation: RecoveryImageActivation) {
        let bytes = RecoveryCtrl::agent_write(IMAGE_CMS, IMAGE_SELECTION, activation);
        iface
            .recovery_ctrl
            .apply_agent_write(&bytes)
            .expect("`RECOVERY_CTRL` accepts the bytes `agent_write` built");
    }

    /// Stores a write of the Recovery Agent in `DEVICE_RESET`.
    fn write_device_reset(
        iface: &mut RecoveryInterface,
        reset: DeviceResetControl,
        forced: ForcedRecovery,
    ) {
        let bytes =
            DeviceReset::agent_write(reset, forced, InterfaceControl::EnableInterfaceMastering);
        iface
            .device_reset
            .apply_agent_write(&bytes)
            .expect("`DEVICE_RESET` accepts the bytes `agent_write` built");
    }

    /// The values the Recovery Agent reads: byte 0 of `DEVICE_STATUS` and
    /// bits 0 to 3 of `RECOVERY_STATUS`.
    fn status_bytes(iface: &RecoveryInterface) -> (u8, u8) {
        let device_recovery_status = iface
            .recovery_status()
            .device_recovery_status()
            .expect("`set_recovery_status` writes a recovery status the spec defines");
        (iface.device_state() as u8, device_recovery_status as u8)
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
    fn set_device_state_writes_the_state_and_reason_code_and_keeps_the_recovery_status() {
        let mut iface = iface();
        iface.set_device_state(ReportedState::RecoveryMode(REASON));
        assert_eq!(status_bytes(&iface), (0x3, 0x0));
        assert_eq!(
            iface.device_status.reported(),
            ReportedState::RecoveryMode(REASON)
        );
    }

    #[test]
    fn set_recovery_status_writes_the_status_and_image_index_and_keeps_the_device_state() {
        let mut iface = iface();
        iface.set_recovery_status(DeviceRecoveryStatus::AwaitingRecoveryImage, LAST_IMAGE);
        assert_eq!(status_bytes(&iface), (0x0, 0x1));
        assert_eq!(iface.recovery_status().recovery_image_index(), LAST_IMAGE);
    }

    #[test]
    fn set_device_state_and_set_recovery_status_write_recovery_pending_with_booting_recovery_image()
    {
        let mut iface = iface();
        iface.set_device_state(ReportedState::RecoveryPending(REASON));
        iface.set_recovery_status(DeviceRecoveryStatus::BootingRecoveryImage, LAST_IMAGE);
        assert_eq!(status_bytes(&iface), (0x4, 0x2));
    }

    #[test]
    fn tick_heartbeat_advances_the_counter() {
        let mut iface = iface();
        assert_eq!(iface.device_status.heartbeat(), Heartbeat::ZERO);
        iface.tick_heartbeat();
        assert_eq!(iface.device_status.heartbeat(), Heartbeat::ZERO.next());
    }

    #[test]
    fn pending_activation_returns_the_request_until_acknowledge_activation_clears_the_activation_byte(
    ) {
        let mut iface = iface();
        write_recovery_ctrl(&mut iface, RecoveryImageActivation::ActivateRecoveryImage);
        let request = ActivationRequest {
            cms: IMAGE_CMS,
            selection: IMAGE_SELECTION,
        };

        assert_eq!(iface.pending_activation(), Some(request));
        assert_eq!(iface.pending_activation(), Some(request));
        iface.acknowledge_activation(request);

        assert_eq!(iface.pending_activation(), None);
        let ctrl = iface.recovery_ctrl();
        assert_eq!(
            ctrl.activation(),
            RecoveryImageActivation::DoNotActivateRecoveryImage
        );
        assert_eq!(ctrl.cms(), IMAGE_CMS);
        assert_eq!(ctrl.recovery_image_selection(), IMAGE_SELECTION);
    }

    #[test]
    fn pending_activation_returns_none_while_the_activation_byte_holds_do_not_activate() {
        let mut iface = iface();
        write_recovery_ctrl(
            &mut iface,
            RecoveryImageActivation::DoNotActivateRecoveryImage,
        );
        assert_eq!(iface.pending_activation(), None);
    }

    #[test]
    fn pending_reset_request_returns_each_reset_until_acknowledge_reset_request_clears_only_the_reset_control(
    ) {
        for control in [
            DeviceResetControl::ResetDevice,
            DeviceResetControl::ResetManagement,
        ] {
            let mut iface = iface();
            write_device_reset(&mut iface, control, ForcedRecovery::EnterRecoveryMode);
            let request = ResetRequest {
                control,
                forced_recovery: ForcedRecovery::EnterRecoveryMode,
            };

            assert_eq!(iface.pending_reset_request(), Some(request));
            assert_eq!(iface.pending_reset_request(), Some(request));
            iface.acknowledge_reset_request(request);

            assert_eq!(iface.pending_reset_request(), None);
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
    fn pending_reset_request_returns_none_while_the_reset_control_holds_no_reset() {
        let mut iface = iface();
        write_device_reset(
            &mut iface,
            DeviceResetControl::NoReset,
            ForcedRecovery::EnterFlashlessBootMode,
        );
        assert_eq!(iface.pending_reset_request(), None);
    }
}
