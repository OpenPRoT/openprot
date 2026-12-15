// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The type that the firmware of a Device builds from 1 config and drives.

use openprot_ocp_recovery_api::command::Transport;
use openprot_ocp_recovery_api::regs::{DeviceState, HwStatus};

use crate::dispatch::{dispatch_read, dispatch_write};
use crate::flow::{self, MAX_FLOW_RESPONSE_LEN};
#[cfg(doc)]
use crate::flow::{FlowError, FlowLoopback, RecoveryFlow};
#[cfg(doc)]
use crate::ram_staging::RamStaging;
use crate::registers::{RecoveryDeviceConfig, RecoveryInterface};
use crate::staging::FifoSink;

/// The recovery interface of the Device and the FIFO sink that stages each
/// image.
///
/// The transport server hands each register access of the Recovery Agent to
/// [`RecoveryDeviceServer::dispatch_write`] or
/// [`RecoveryDeviceServer::dispatch_read`]. [`RecoveryFlow`] describes how
/// the recovery flow reports the recovery state and polls for the commands of
/// the Recovery Agent through [`RecoveryDeviceServer::serve_flow`].
///
/// # Examples
///
/// The firmware of a Device builds the `RecoveryDeviceServer` from a
/// [`RecoveryDeviceConfig`] and a [`RamStaging`], and the recovery flow
/// reports recovery mode. The serving loop hands the writes of the Recovery
/// Agent to `dispatch_write`: the image size, the image in 1 chunk and the
/// activation. [`FlowLoopback`] stands in for the IPC between the 2 contexts,
/// so the example drives both in 1 thread. The doc test compiles the
/// example, and the unit tests of the module run the same sequence.
///
/// ```
/// # use core::cell::RefCell;
/// # use openprot_ocp_recovery_api::command::{RecoveryCommand, Transport};
/// # use openprot_ocp_recovery_api::regs::{
/// #     ComponentMemorySpace, DeviceRecoveryStatus, FifoEntryCount, FifoReset, IndirectFifoCtrl,
/// #     RecoveryCtrl, RecoveryImageActivation, RecoveryImageIndex, RecoveryImageSelection,
/// #     RecoveryReason, RecoveryReasonCode, ReportedState,
/// # };
/// # use openprot_ocp_recovery_server::{
/// #     ActivationRequest, FlowError, FlowLoopback, RamStaging, RecoveryDeviceConfig,
/// #     RecoveryDeviceServer, RecoveryFlow,
/// # };
/// # fn serve<const N: usize, const CAPACITY: usize>(
/// #     config: RecoveryDeviceConfig<N>,
/// #     staging: RamStaging<CAPACITY>,
/// #     image: &[u8],
/// #     image_size: FifoEntryCount,
/// #     first_image: RecoveryImageIndex,
/// # ) -> Result<(), FlowError> {
/// let device = RefCell::new(RecoveryDeviceServer::new(config, staging));
/// let mut flow = RecoveryFlow::new(FlowLoopback::new(&device));
/// let reason = RecoveryReasonCode::spec(RecoveryReason::FlashlessStreamingBoot);
/// flow.set_device_state(ReportedState::RecoveryMode(reason))?;
/// flow.set_recovery_status(DeviceRecoveryStatus::AwaitingRecoveryImage, first_image)?;
///
/// let cms = ComponentMemorySpace::new(0);
/// let selection = RecoveryImageSelection::UseRecoveryImageFromCms;
/// let size = IndirectFifoCtrl::agent_write(cms, FifoReset::Reset, image_size);
/// let activate =
///     RecoveryCtrl::agent_write(cms, selection, RecoveryImageActivation::ActivateRecoveryImage);
/// let transport = Transport::Smbus;
/// let mut serving = device.borrow_mut();
/// serving.dispatch_write(RecoveryCommand::IndirectFifoCtrl as u8, &size, transport);
/// serving.dispatch_write(RecoveryCommand::IndirectFifoData as u8, image, transport);
/// serving.dispatch_write(RecoveryCommand::RecoveryCtrl as u8, &activate, transport);
/// assert!(serving.sink().is_complete());
/// // `FlowLoopback` fails each flow request while `serving` holds `device`.
/// drop(serving);
///
/// assert_eq!(flow.take_activation()?, Some(ActivationRequest { cms, selection }));
/// # Ok(())
/// # }
/// ```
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

    /// Serves 1 flow request of the recovery flow and writes the response
    /// into `response`. Returns the length of the response.
    ///
    /// The serving loop calls `serve_flow` between 2 register accesses, for
    /// each flow request that the transport of the recovery flow delivers.
    /// For a request with an undefined op byte, length or field, `serve_flow`
    /// changes no register and answers with the malformed request status,
    /// which [`RecoveryFlow`] returns as [`FlowError::MalformedRequest`].
    #[must_use]
    pub fn serve_flow(
        &mut self,
        request: &[u8],
        response: &mut [u8; MAX_FLOW_RESPONSE_LEN],
    ) -> usize {
        flow::serve_flow(&mut self.iface, request, response)
    }

    /// See [`RecoveryInterface::tick_heartbeat`].
    pub fn tick_heartbeat(&mut self) {
        self.iface.tick_heartbeat();
    }

    /// See [`RecoveryInterface::hw_status_mut`].
    pub fn hw_status_mut(&mut self) -> &mut HwStatus {
        self.iface.hw_status_mut()
    }

    /// See [`RecoveryInterface::set_crc_error`].
    pub fn set_crc_error(&mut self) {
        self.iface.set_crc_error();
    }

    /// See [`RecoveryInterface::set_length_write_error`].
    pub fn set_length_write_error(&mut self) {
        self.iface.set_length_write_error();
    }

    /// See [`RecoveryInterface::device_state`].
    pub fn device_state(&self) -> DeviceState {
        self.iface.device_state()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::{FlowLoopback, RecoveryFlow};
    use crate::ram_staging::RamStaging;
    use crate::registers::{ActivationRequest, ResetRequest};
    use core::cell::RefCell;
    use openprot_ocp_recovery_api::command::{RecoveryCommand, MAX_REGISTER_RESPONSE};
    use openprot_ocp_recovery_api::regs::{
        Capabilities, ComponentMemorySpace, DeviceRecoveryStatus, DeviceReset, DeviceResetControl,
        DeviceStatus, FifoEntryCount, FifoReset, FifoSize, ForcedRecovery, Heartbeat,
        HeartbeatPeriod, HwStatusBits, IndirectFifoCtrl, IndirectFifoStatus, InterfaceControl,
        MaxResponseTime, MaxTransferSize, RecoveryCtrl, RecoveryImageActivation,
        RecoveryImageIndex, RecoveryImageSelection, RecoveryReason, RecoveryReasonCode,
        RecoveryRegister, ReportedState,
    };
    use zerocopy::FromBytes;

    /// The length of the fixed fields of `DEVICE_ID`, with no vendor data:
    /// the shortest `DEVICE_ID` that `RecoveryInterface::new` accepts.
    const DEVICE_ID_LEN: usize = 24;

    const DEVICE_ID: &[u8; DEVICE_ID_LEN] = &[0; DEVICE_ID_LEN];

    /// The number of component memory spaces `PROT_CAP` reports.
    const CMS_COUNT: u8 = 1;

    /// The component memory space the image size and the activation select.
    const CMS: ComponentMemorySpace = ComponentMemorySpace::new(0);

    /// The `PROT_CAP` bits that `HW_STATUS` and `DEVICE_RESET` check.
    const CAPABILITIES: Capabilities = Capabilities::IDENTIFICATION
        .union(Capabilities::HARDWARE_STATUS)
        .union(Capabilities::DEVICE_RESET)
        .union(Capabilities::MGMT_RESET)
        .union(Capabilities::FORCED_RECOVERY);

    /// A FIFO size that `IndirectFifoStatus::code_region` accepts with
    /// `MAX_TRANSFER`, and that holds an image of the max transfer size.
    const FIFO_SIZE: FifoSize = FifoSize {
        entry_count: FifoEntryCount::new(64),
    };

    /// A max transfer size below `FIFO_SIZE`.
    const MAX_TRANSFER: MaxTransferSize = MaxTransferSize {
        entry_count: FifoEntryCount::new(8),
    };

    /// Capacity of the staging memory in the test.
    const STAGING_CAPACITY: usize = 0x100;

    type Server = RecoveryDeviceServer<RamStaging<STAGING_CAPACITY>>;

    /// The config of the tests. A test that changes a field writes the field
    /// and takes the remaining fields from `default_config()` with struct
    /// update syntax.
    fn default_config() -> RecoveryDeviceConfig<DEVICE_ID_LEN> {
        let indirect_fifo_status = IndirectFifoStatus::code_region(FIFO_SIZE, MAX_TRANSFER)
            .expect("the sizes are a valid code region");
        RecoveryDeviceConfig {
            capabilities: CAPABILITIES,
            cms_count: CMS_COUNT,
            max_response_time: MaxResponseTime { exponent: 0 },
            heartbeat_period: HeartbeatPeriod::NOT_SUPPORTED,
            device_id: DEVICE_ID,
            indirect_fifo_status,
        }
    }

    /// A server in recovery mode, built from `config`. The recovery flow
    /// reported the mode through a `FlowLoopback`.
    fn recovery_mode_server(config: RecoveryDeviceConfig<DEVICE_ID_LEN>) -> RefCell<Server> {
        let server = RefCell::new(RecoveryDeviceServer::new(config, RamStaging::new()));
        let mut flow = RecoveryFlow::new(FlowLoopback::new(&server));
        flow.set_device_state(ReportedState::RecoveryMode(RecoveryReasonCode::spec(
            RecoveryReason::FlashlessStreamingBoot,
        )))
        .expect("the loopback serves the device state");
        flow.set_recovery_status(
            DeviceRecoveryStatus::AwaitingRecoveryImage,
            RecoveryImageIndex::new(0).expect("the image index 0 fits"),
        )
        .expect("the loopback serves the recovery status");
        server
    }

    /// Reads the register `T` through `RecoveryDeviceServer::dispatch_read`.
    fn read<T: RecoveryRegister>(server: &mut Server) -> T {
        let mut resp = [0u8; MAX_REGISTER_RESPONSE];
        let len = server
            .dispatch_read(T::COMMAND as u8, &mut resp)
            .expect("`CAPABILITIES` cover the register");
        T::parse(&resp[..len]).expect("the response parses as the register")
    }

    #[test]
    fn the_forwards_of_recovery_device_server_change_the_registers_that_dispatch_read_serves_and_the_recovery_flow_takes_the_device_reset_write(
    ) {
        let cell = recovery_mode_server(default_config());
        let mut server = cell.borrow_mut();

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
        let mut resp = [0u8; MAX_REGISTER_RESPONSE];
        let len = server
            .dispatch_read(RecoveryCommand::HwStatus as u8, &mut resp)
            .expect("`PROT_CAP` advertises `HW_STATUS`");
        // `HwStatus` holds the fixed fields, and the vendor-specific hardware
        // status follows them, so the response starts with an `HwStatus`.
        let (hw_status, _) = HwStatus::read_from_prefix(&resp[..len])
            .expect("the response holds the fixed fields of `HW_STATUS`");
        assert_eq!(hw_status.hw_status(), HwStatusBits::HARDWARE_SOFT_ERROR);
        drop(server);

        let mut flow = RecoveryFlow::new(FlowLoopback::new(&cell));
        assert_eq!(
            flow.take_reset_request(),
            Ok(Some(ResetRequest {
                control: DeviceResetControl::ResetManagement,
                forced_recovery: ForcedRecovery::EnterRecoveryMode,
            }))
        );
        assert_eq!(flow.take_reset_request(), Ok(None));
    }

    #[test]
    fn the_image_size_a_single_image_write_and_the_activation_through_dispatch_write_complete_the_staged_image_and_the_recovery_flow_takes_the_activation_once(
    ) {
        /// The length of an image that fills the max transfer size, so the
        /// Recovery Agent pushes the image in 1 `INDIRECT_FIFO_DATA` write.
        const IMAGE_LEN: usize = MAX_TRANSFER.entry_count.size_in_bytes() as usize;
        const IMAGE: [u8; IMAGE_LEN] = [0x5a; IMAGE_LEN];
        let cell = recovery_mode_server(RecoveryDeviceConfig {
            // `INDIRECT_FIFO_CTRL` and `INDIRECT_FIFO_DATA` require
            // `FIFO_CMS_SUPPORT` in `PROT_CAP`.
            capabilities: CAPABILITIES.union(Capabilities::FIFO_CMS_SUPPORT),
            ..default_config()
        });
        let selection = RecoveryImageSelection::UseRecoveryImageFromCms;
        let transport = Transport::Smbus;
        let mut server = cell.borrow_mut();

        server.dispatch_write(
            RecoveryCommand::IndirectFifoCtrl as u8,
            &IndirectFifoCtrl::agent_write(CMS, FifoReset::Reset, MAX_TRANSFER.entry_count),
            transport,
        );
        server.dispatch_write(RecoveryCommand::IndirectFifoData as u8, &IMAGE, transport);
        server.dispatch_write(
            RecoveryCommand::RecoveryCtrl as u8,
            &RecoveryCtrl::agent_write(
                CMS,
                selection,
                RecoveryImageActivation::ActivateRecoveryImage,
            ),
            transport,
        );
        assert!(server.sink().is_complete());
        // `FlowLoopback` fails each flow request while `server` borrows `cell`.
        drop(server);

        let mut flow = RecoveryFlow::new(FlowLoopback::new(&cell));
        assert_eq!(
            flow.take_activation(),
            Ok(Some(ActivationRequest {
                cms: CMS,
                selection
            }))
        );
        assert_eq!(flow.take_activation(), Ok(None));
    }
}
