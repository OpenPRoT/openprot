// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The type that the firmware of a Device builds from 1 config and drives.

use openprot_ocp_recovery_api::command::Transport;
use openprot_ocp_recovery_api::regs::{
    DeviceRecoveryStatus, DeviceResetControl, DeviceState, ForcedRecovery, HwStatus,
    RecoveryImageIndex, ReportedState,
};

use crate::dispatch::{dispatch_read, dispatch_write};
use crate::registers::{ActivationRequest, RecoveryDeviceConfig, RecoveryInterface};
use crate::staging::FifoSink;

/// The recovery interface of the Device and the FIFO sink that stages each
/// image.
///
/// The transport server hands each register access of the Recovery Agent to
/// [`RecoveryDeviceServer::dispatch_write`] or
/// [`RecoveryDeviceServer::dispatch_read`]. The firmware reports the recovery
/// state with [`RecoveryDeviceServer::set_device_state`] and
/// [`RecoveryDeviceServer::set_recovery_status`] and polls
/// [`RecoveryDeviceServer::take_activation`] after each access.
pub struct RecoveryDeviceServer<S: FifoSink> {
    iface: RecoveryInterface,
    sink: S,
}

impl<S: FifoSink> RecoveryDeviceServer<S> {
    /// Builds the interface from `config` and stages each image in `sink`.
    /// The interface starts as [`RecoveryInterface::new`] describes.
    pub fn new<const N: usize>(config: RecoveryDeviceConfig<N>, sink: S) -> Self {
        Self {
            iface: RecoveryInterface::new(config),
            sink,
        }
    }

    /// Serves 1 write of the Recovery Agent, as [`dispatch_write`] describes.
    pub fn dispatch_write(&mut self, command_byte: u8, bytes: &[u8], transport: Transport) {
        dispatch_write(
            &mut self.iface,
            &mut self.sink,
            command_byte,
            bytes,
            transport,
        );
    }

    /// Serves 1 read of the Recovery Agent into `resp`, as [`dispatch_read`]
    /// describes.
    #[must_use]
    pub fn dispatch_read(&mut self, command_byte: u8, resp: &mut [u8]) -> Option<usize> {
        dispatch_read(&mut self.iface, command_byte, resp)
    }

    /// The FIFO sink, which holds the staged image.
    pub fn sink(&self) -> &S {
        &self.sink
    }

    /// See [`RecoveryInterface::set_device_state`].
    pub fn set_device_state(&mut self, reported: ReportedState) {
        self.iface.set_device_state(reported);
    }

    /// See [`RecoveryInterface::set_recovery_status`].
    pub fn set_recovery_status(
        &mut self,
        device_recovery_status: DeviceRecoveryStatus,
        recovery_image_index: RecoveryImageIndex,
    ) {
        self.iface
            .set_recovery_status(device_recovery_status, recovery_image_index);
    }

    /// See [`RecoveryInterface::tick_heartbeat`].
    pub fn tick_heartbeat(&mut self) {
        self.iface.tick_heartbeat();
    }

    /// See [`RecoveryInterface::hw_status_mut`].
    pub fn hw_status_mut(&mut self) -> &mut HwStatus {
        self.iface.hw_status_mut()
    }

    /// See [`RecoveryInterface::take_activation`].
    pub fn take_activation(&mut self) -> Option<ActivationRequest> {
        self.iface.take_activation()
    }

    /// See [`RecoveryInterface::take_reset_request`].
    pub fn take_reset_request(&mut self) -> Option<DeviceResetControl> {
        self.iface.take_reset_request()
    }

    /// See [`RecoveryInterface::forced_recovery`].
    pub fn forced_recovery(&self) -> ForcedRecovery {
        self.iface.forced_recovery()
    }

    /// See [`RecoveryInterface::set_crc_error`].
    pub fn set_crc_error(&mut self) {
        self.iface.set_crc_error();
    }

    /// See [`RecoveryInterface::device_state`].
    pub fn device_state(&self) -> DeviceState {
        self.iface.device_state()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ram_staging::RamStaging;
    use openprot_ocp_recovery_api::command::RecoveryCommand;
    use openprot_ocp_recovery_api::regs::{
        Capabilities, DeviceReset, DeviceStatus, FifoEntryCount, FifoSize, Heartbeat,
        HeartbeatPeriod, HwStatusBits, IndirectFifoStatus, InterfaceControl, MaxResponseTime,
        MaxTransferSize, RecoveryImageIndex, RecoveryReason, RecoveryReasonCode, RecoveryRegister,
    };
    use openprot_ocp_recovery_api::SMBUS_MAX_DATA_PAYLOAD;
    use zerocopy::FromBytes;

    /// The length of the fixed fields of `DEVICE_ID`, with no vendor data:
    /// the shortest `DEVICE_ID` that `RecoveryInterface::new` accepts.
    const DEVICE_ID_LEN: usize = 24;

    const DEVICE_ID: &[u8; DEVICE_ID_LEN] = &[0; DEVICE_ID_LEN];

    /// The number of component memory spaces `PROT_CAP` reports.
    const CMS_COUNT: u8 = 1;

    /// The `PROT_CAP` bits that `HW_STATUS` and `DEVICE_RESET` check.
    const CAPABILITIES: Capabilities = Capabilities::IDENTIFICATION
        .union(Capabilities::HARDWARE_STATUS)
        .union(Capabilities::DEVICE_RESET)
        .union(Capabilities::MGMT_RESET)
        .union(Capabilities::FORCED_RECOVERY);

    /// A FIFO size that `IndirectFifoStatus::code_region` accepts with
    /// `MAX_TRANSFER`. The test writes no image, so each pair of sizes that
    /// `code_region` accepts fits the test.
    const FIFO_SIZE: FifoSize = FifoSize {
        entry_count: FifoEntryCount::new(64),
    };

    /// A max transfer size below `FIFO_SIZE`.
    const MAX_TRANSFER: MaxTransferSize = MaxTransferSize {
        entry_count: FifoEntryCount::new(8),
    };

    /// Capacity of the staging memory in the test.
    const STAGING_CAPACITY: usize = 0x100;

    fn recovery_mode_server() -> RecoveryDeviceServer<RamStaging<STAGING_CAPACITY>> {
        let indirect_fifo_status = IndirectFifoStatus::code_region(FIFO_SIZE, MAX_TRANSFER)
            .expect("the sizes are a valid code region");
        let config = RecoveryDeviceConfig {
            capabilities: CAPABILITIES,
            cms_count: CMS_COUNT,
            max_response_time: MaxResponseTime { exponent: 0 },
            heartbeat_period: HeartbeatPeriod::NOT_SUPPORTED,
            device_id: DEVICE_ID,
            indirect_fifo_status,
        };
        let mut server = RecoveryDeviceServer::new(config, RamStaging::new());
        server.set_device_state(ReportedState::RecoveryMode(RecoveryReasonCode::spec(
            RecoveryReason::FlashlessStreamingBoot,
        )));
        server.set_recovery_status(
            DeviceRecoveryStatus::AwaitingRecoveryImage,
            RecoveryImageIndex::new(0).expect("the image index 0 fits"),
        );
        server
    }

    /// Reads the register `T` through `RecoveryDeviceServer::dispatch_read`.
    fn read<T: RecoveryRegister>(
        server: &mut RecoveryDeviceServer<RamStaging<STAGING_CAPACITY>>,
    ) -> T {
        let mut resp = [0u8; SMBUS_MAX_DATA_PAYLOAD];
        let len = server
            .dispatch_read(T::COMMAND as u8, &mut resp)
            .expect("`CAPABILITIES` cover the register");
        T::parse(&resp[..len]).expect("the response parses as the register")
    }

    #[test]
    fn the_forwards_of_recovery_device_server_change_the_registers_that_dispatch_read_serves_and_return_the_device_reset_write(
    ) {
        let mut server = recovery_mode_server();

        server.tick_heartbeat();
        server
            .hw_status_mut()
            .set_hw_status(HwStatusBits::HARDWARE_SOFT_ERROR);
        server.dispatch_write(
            RecoveryCommand::DeviceReset as u8,
            &DeviceReset::agent_write(
                DeviceResetControl::ResetManagement,
                ForcedRecovery::EnterRecoveryMode,
                InterfaceControl::DisableInterfaceMastering,
            ),
            Transport::Smbus,
        );

        let status: DeviceStatus = read(&mut server);
        assert_eq!(status.heartbeat().get(), Heartbeat::ZERO.next().get());
        let mut resp = [0u8; SMBUS_MAX_DATA_PAYLOAD];
        let len = server
            .dispatch_read(RecoveryCommand::HwStatus as u8, &mut resp)
            .expect("`PROT_CAP` advertises `HW_STATUS`");
        // `HwStatus` holds the fixed fields, and the vendor-specific hardware
        // status follows them, so the response starts with an `HwStatus`.
        let (hw_status, _) = HwStatus::read_from_prefix(&resp[..len])
            .expect("the response holds the fixed fields of `HW_STATUS`");
        assert_eq!(hw_status.hw_status(), HwStatusBits::HARDWARE_SOFT_ERROR);
        assert_eq!(
            server.take_reset_request(),
            Some(DeviceResetControl::ResetManagement)
        );
        assert_eq!(server.take_reset_request(), None);
        assert_eq!(server.forced_recovery(), ForcedRecovery::EnterRecoveryMode);
    }
}
