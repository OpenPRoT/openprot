// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The dispatch functions that answer 1 read or 1 write of the Recovery
//! Agent.

use openprot_ocp_recovery_api::command::{RecoveryCommand, Scope, Transport};
use openprot_ocp_recovery_api::error::WireError;
use openprot_ocp_recovery_api::regs::{
    Capabilities, ComponentMemorySpace, DeviceReset, DeviceResetControl, DeviceState,
    ForcedRecovery, IndirectFifoCtrl, InterfaceControl, ProtocolError, RecoveryCtrl,
    RecoveryImageSelection,
};
use zerocopy::IntoBytes;

use crate::registers::RecoveryInterface;
use crate::staging::{FifoSink, StagingError};

/// Why [`dispatch_read`] or [`dispatch_write`] refuses an access, and the
/// [`ProtocolError`] that `serve` sets for each refusal.
///
/// The api crate refuses what the command table and the field types decide
/// ([`WireError`]). The other variants cover the refusals that depend on the
/// state of the eRoT or on the sink.
enum Refusal {
    /// The command table or a field type refuses the access. The api crate
    /// converts the error with `From<WireError> for ProtocolError`.
    Wire(WireError),
    /// A field holds a value that the eRoT does not support, so `serve`
    /// sets the unsupported parameter error: an image size above the capacity
    /// of the sink, a reset or forced recovery value whose `PROT_CAP` bit
    /// reads 0, `EnableInterfaceMastering` while the interface isolation bit
    /// of `PROT_CAP` reads 0, the image selection
    /// `UseRecoveryImageStoredOnDevice`, and a CMS at or above the CMS count
    /// of `PROT_CAP`.
    UnsupportedValue,
    /// A FIFO command arrived while `DEVICE_STATUS` reads a state other than
    /// `RecoveryMode` or `RecoveryPending`.
    FifoCommandOutsideRecovery,
    /// A `DEVICE_RESET` write with a supported reset value arrived while
    /// `DEVICE_STATUS` reads `DeviceHealthy` or `RunningRecoveryImage`.
    ResetWhileRunning,
    /// An `INDIRECT_FIFO_DATA` write would run past the announced image size.
    PastAnnouncedSize,
    /// An `INDIRECT_FIFO_DATA` write is larger than the FIFO Space Remaining
    /// that `INDIRECT_FIFO_STATUS` reports.
    AboveFifoSpaceRemaining,
    /// An `INDIRECT_FIFO_DATA` write is larger than the max transfer size
    /// that `INDIRECT_FIFO_STATUS` reports.
    AboveMaxTransferSize,
    /// An `INDIRECT_FIFO_DATA` write arrived before an `INDIRECT_FIFO_CTRL`
    /// write announced an image size.
    NoImageAnnounced,
    /// The sink could not discard the staged image for an
    /// `INDIRECT_FIFO_CTRL` write that starts a new image.
    SinkCannotRestart,
    /// The `resp` buffer of the transport server is shorter than the
    /// register the Recovery Agent reads.
    ResponseBufferTooSmall,
}

impl From<WireError> for Refusal {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

impl From<StagingError> for Refusal {
    fn from(error: StagingError) -> Self {
        match error {
            StagingError::ImageTooLarge => Self::UnsupportedValue,
            StagingError::PastAnnouncedSize => Self::PastAnnouncedSize,
            StagingError::NoImageAnnounced => Self::NoImageAnnounced,
            StagingError::CannotRestart => Self::SinkCannotRestart,
        }
    }
}

impl From<Refusal> for ProtocolError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Wire(error) => error.into(),
            Refusal::UnsupportedValue => Self::UnsupportedParameter,
            // The max transfer size is the byte limit of an
            // `INDIRECT_FIFO_DATA` write, so a larger write sets the length
            // write error, as a write larger than the transport cap does.
            Refusal::AboveMaxTransferSize => Self::LengthWriteError,
            Refusal::FifoCommandOutsideRecovery
            | Refusal::ResetWhileRunning
            | Refusal::PastAnnouncedSize
            | Refusal::AboveFifoSpaceRemaining
            | Refusal::NoImageAnnounced
            | Refusal::SinkCannotRestart
            | Refusal::ResponseBufferTooSmall => Self::GeneralProtocolError,
        }
    }
}

/// Serves 1 read of the Recovery Agent.
///
/// `command_byte` is the command of the transaction. `dispatch_read` copies the
/// register into `resp` and returns the number of bytes it copied, or `None`
/// for a refused read.
///
/// `dispatch_read` and [`dispatch_write`] serve a command only when `PROT_CAP`
/// advertises the capability behind the command. The spec marks a command that
/// needs an active recovery interface with scope R. Both functions treat the
/// recovery interface as active while byte 0 of `DEVICE_STATUS` holds a state
/// other than status pending, and serve a command with
/// [`Scope::InterfaceActive`] only in such a state.
///
/// Both functions serve the FIFO commands only in the states `RecoveryMode` and
/// `RecoveryPending`, although the spec gives the FIFO commands scope R, like
/// `HW_STATUS` and the indirect memory window. In every other state the FIFO
/// registers keep the image size, the indices and the staged bytes of an
/// earlier push, so a read would return stale values, and a write would change
/// the staged image.
///
/// A refused read or write changes no register except the protocol error byte,
/// which is byte 1 of `DEVICE_STATUS`. `dispatch_read` and `dispatch_write` set
/// the [`ProtocolError`] of the refusal in byte 1, and a second refusal before
/// the next `DEVICE_STATUS` read replaces the error. The `DEVICE_STATUS` read
/// serves the stored protocol error, then clears the protocol error byte. For a
/// `DEVICE_STATUS` read into a `resp` shorter than the register,
/// `dispatch_read` copies no byte and sets the general protocol error, which
/// replaces the earlier error, so the next full read serves the general
/// protocol error.
#[must_use]
pub fn dispatch_read(
    iface: &mut RecoveryInterface,
    command_byte: u8,
    resp: &mut [u8],
) -> Option<usize> {
    serve(iface, command_byte, |iface, command| {
        serve_read(iface, command, resp)
    })
}

/// Serves 1 write of the Recovery Agent.
///
/// `command_byte` is the command of the transaction, and `bytes` is the
/// payload. `transport` sets the largest payload of `INDIRECT_FIFO_DATA`.
/// `dispatch_write` runs the capability and scope checks and sets the
/// protocol error of a refused write as [`dispatch_read`] describes.
///
/// An accepted `RECOVERY_CTRL` or `DEVICE_RESET` write sets the register, and
/// the recovery flow reads the command with
/// [`RecoveryInterface::pending_activation`] and
/// [`RecoveryInterface::pending_reset_request`]. `dispatch_write` stores an
/// accepted `RECOVERY_CTRL` write in every state, `DeviceHealthy` included,
/// because `RECOVERY_CTRL` has no scope limit. The activation byte of an
/// `Activate` write stays set until the recovery flow calls
/// `acknowledge_activation`.
///
/// An `INDIRECT_FIFO_CTRL` write without the reset bit stores the new component
/// memory space and image size, and the sink keeps the size of the earlier
/// `begin_image`. `dispatch_write` sets the length write error for an
/// `INDIRECT_FIFO_DATA` write larger than the max transfer size that
/// `INDIRECT_FIFO_STATUS` reports, and the general protocol error for a write
/// larger than the FIFO Space Remaining. The max transfer size comparison runs
/// before the FIFO Space Remaining comparison, so a write larger than both
/// limits sets the length write error. An `INDIRECT_FIFO_DATA` write whose
/// length is not a multiple of [`FIFO_ENTRY_BYTES`] stages every byte, and the
/// indices advance by the length rounded up to the next entry.
///
/// [`FIFO_ENTRY_BYTES`]: openprot_ocp_recovery_api::regs::FIFO_ENTRY_BYTES
pub fn dispatch_write<S: FifoSink>(
    iface: &mut RecoveryInterface,
    sink: &mut S,
    command_byte: u8,
    bytes: &[u8],
    transport: Transport,
) {
    serve(iface, command_byte, |iface, command| {
        serve_write(iface, sink, command, bytes, transport)
    });
}

/// Looks up the command, runs the capability and scope checks, then runs
/// `serve_command`. For a refusal, `serve` sets the protocol error byte of
/// `DEVICE_STATUS` and returns `None`, so a read and a write record a refusal
/// the same way.
fn serve<T>(
    iface: &mut RecoveryInterface,
    command_byte: u8,
    serve_command: impl FnOnce(&mut RecoveryInterface, RecoveryCommand) -> Result<T, Refusal>,
) -> Option<T> {
    match checked_command(iface, command_byte).and_then(|command| serve_command(iface, command)) {
        Ok(served) => Some(served),
        Err(refusal) => {
            iface.device_status_mut().set_protocol_error(refusal.into());
            None
        }
    }
}

/// Decodes `command_byte` and runs [`check_served`] on the command.
/// `checked_command` returns each refusal to [`serve`], which sets the
/// protocol error of every refusal in 1 place.
fn checked_command(
    iface: &RecoveryInterface,
    command_byte: u8,
) -> Result<RecoveryCommand, Refusal> {
    let command = RecoveryCommand::try_from(command_byte)?;
    check_served(iface, command)?;
    Ok(command)
}

/// The doc comment of [`dispatch_read`] names the states in which both
/// functions serve the FIFO commands, and the reason.
const fn fifo_served(state: DeviceState) -> bool {
    // The match names every state and has no `_` arm, so a patch that adds a
    // state does not build until the match names the state.
    match state {
        DeviceState::RecoveryMode | DeviceState::RecoveryPending => true,
        DeviceState::StatusPending
        | DeviceState::DeviceHealthy
        | DeviceState::DeviceError
        | DeviceState::RunningRecoveryImage
        | DeviceState::BootFailure
        | DeviceState::FatalError => false,
    }
}

/// Refuses `command` when `PROT_CAP` does not advertise the capability of the
/// command, or when `DEVICE_STATUS` holds a state in which the eRoT does not
/// serve the command.
///
/// The capability check runs before the state checks, so `serve` sets the
/// unsupported command error in every state for a command that `PROT_CAP` does
/// not advertise. The FIFO state check runs before the scope check, so in
/// `StatusPending` a FIFO command sets the general protocol error, as in every
/// other state outside `RecoveryMode` and `RecoveryPending`, while `HW_STATUS`
/// sets the unsupported command error.
fn check_served(iface: &RecoveryInterface, command: RecoveryCommand) -> Result<(), Refusal> {
    let capability = command.required_capability();
    if let Some(bit) = capability
        && !iface.prot_cap().advertises(bit)
    {
        return Err(WireError::UnknownCommand(command as u8).into());
    }
    let state = iface.device_state();
    let is_fifo_command = capability == Some(Capabilities::FIFO_CMS_SUPPORT);
    if is_fifo_command && !fifo_served(state) {
        return Err(Refusal::FifoCommandOutsideRecovery);
    }
    match command.scope() {
        Scope::Always => Ok(()),
        Scope::InterfaceActive if state.interface_active() => Ok(()),
        Scope::InterfaceActive => Err(WireError::NotServedInState(command).into()),
    }
}

fn serve_read(
    iface: &mut RecoveryInterface,
    command: RecoveryCommand,
    resp: &mut [u8],
) -> Result<usize, Refusal> {
    match command {
        RecoveryCommand::ProtCap => copy(iface.prot_cap().as_bytes(), resp),
        RecoveryCommand::DeviceId => copy(iface.device_id(), resp),
        RecoveryCommand::DeviceStatus => {
            // The read serves the stored protocol error, then clears it.
            let status = iface.device_status_mut();
            let len = copy(status.as_bytes(), resp)?;
            status.take_protocol_error();
            Ok(len)
        }
        RecoveryCommand::DeviceReset => copy(iface.device_reset().as_bytes(), resp),
        RecoveryCommand::RecoveryCtrl => copy(iface.recovery_ctrl().as_bytes(), resp),
        RecoveryCommand::RecoveryStatus => copy(iface.recovery_status().as_bytes(), resp),
        RecoveryCommand::HwStatus => copy(iface.hw_status().as_bytes(), resp),
        RecoveryCommand::IndirectFifoCtrl => copy(iface.indirect_fifo_ctrl().as_bytes(), resp),
        RecoveryCommand::IndirectFifoStatus => copy(iface.indirect_fifo_status().as_bytes(), resp),
        // The eRoT serves no indirect memory window and no vendor command.
        // `INDIRECT_FIFO_DATA` is the write aperture of the FIFO code region.
        // The sink takes each payload that the Recovery Agent writes, so no
        // register holds bytes for a read, although the command table of the
        // api crate marks the command `ReadWrite`. `PROT_CAP` advertises what
        // exists, and a Recovery Agent that sends the read anyway reads the
        // unsupported command error from `DEVICE_STATUS`.
        RecoveryCommand::IndirectCtrl
        | RecoveryCommand::IndirectStatus
        | RecoveryCommand::IndirectData
        | RecoveryCommand::Vendor
        | RecoveryCommand::IndirectFifoData => Err(WireError::UnknownCommand(command as u8).into()),
    }
}

/// A refused write changes no register.
fn serve_write<S: FifoSink>(
    iface: &mut RecoveryInterface,
    sink: &mut S,
    command: RecoveryCommand,
    bytes: &[u8],
    transport: Transport,
) -> Result<(), Refusal> {
    match command {
        RecoveryCommand::DeviceReset => {
            let sized = DeviceReset::from_wire(bytes)?;
            let mut reset = *iface.device_reset();
            reset.apply_agent_write(sized)?;
            check_device_reset(iface, &reset)?;
            *iface.device_reset_mut() = reset;
            Ok(())
        }
        RecoveryCommand::RecoveryCtrl => {
            let sized = RecoveryCtrl::from_wire(bytes)?;
            let mut ctrl = *iface.recovery_ctrl();
            ctrl.apply_agent_write(sized)?;
            check_cms(iface, ctrl.cms())?;
            if ctrl.recovery_image_selection()
                == RecoveryImageSelection::UseRecoveryImageStoredOnDevice
            {
                return Err(Refusal::UnsupportedValue);
            }
            *iface.recovery_ctrl_mut() = ctrl;
            Ok(())
        }
        RecoveryCommand::IndirectFifoCtrl => {
            let sized = IndirectFifoCtrl::from_wire(bytes)?;
            // `serve_write` applies the write to a copy, because `begin_image`
            // can refuse the image size, and the registers keep their values
            // after a refused write.
            let mut ctrl = *iface.indirect_fifo_ctrl();
            ctrl.apply_agent_write(sized)?;
            check_cms(iface, ctrl.cms())?;
            if ctrl.reset_requested() {
                sink.begin_image(ctrl.image_size().size_in_bytes())?;
                // OCP Recovery 1.2 marks the reset byte Write 1, Device
                // Clears, so the eRoT clears the reset byte after the reset
                // ran. The eRoT also zeroes the indices, so
                // `INDIRECT_FIFO_STATUS` reports an empty FIFO.
                ctrl.clear_reset();
                iface.indirect_fifo_status_mut().reset_indices();
            }
            *iface.indirect_fifo_ctrl_mut() = ctrl;
            Ok(())
        }
        RecoveryCommand::IndirectFifoData => {
            command.check_write(bytes.len(), transport)?;
            let len = bytes.len() as u64;
            let indirect_fifo_status = iface.indirect_fifo_status();
            if len
                > indirect_fifo_status
                    .max_transfer_size()
                    .entry_count
                    .size_in_bytes()
            {
                return Err(Refusal::AboveMaxTransferSize);
            }
            // `IndirectFifoStatus::code_region` keeps the max transfer size at
            // or below the usable capacity, and the sink takes each chunk
            // inside `append`, so the FIFO Space Remaining comparison refuses
            // a write only when a `FifoSink` that takes chunks later leaves
            // entries in the FIFO.
            if len > indirect_fifo_status.space_remaining_bytes() {
                return Err(Refusal::AboveFifoSpaceRemaining);
            }
            sink.append(bytes)?;
            iface.indirect_fifo_status_mut().advance_indices(len);
            Ok(())
        }
        // The spec lets the Recovery Agent write these commands. The eRoT
        // serves no indirect memory window and no vendor command.
        RecoveryCommand::IndirectCtrl | RecoveryCommand::IndirectData | RecoveryCommand::Vendor => {
            Err(WireError::UnknownCommand(command as u8).into())
        }
        RecoveryCommand::ProtCap
        | RecoveryCommand::DeviceId
        | RecoveryCommand::DeviceStatus
        | RecoveryCommand::RecoveryStatus
        | RecoveryCommand::HwStatus
        | RecoveryCommand::IndirectStatus
        | RecoveryCommand::IndirectFifoStatus => Err(WireError::WriteToReadOnly(command).into()),
    }
}

/// Refuses a `DEVICE_RESET` write that the eRoT does not support, or that
/// requests a reset while `DEVICE_STATUS` reads `DeviceHealthy` or
/// `RunningRecoveryImage`.
///
/// The check of the values comes first and holds in every state: a reset value
/// or a forced recovery value whose `PROT_CAP` bit reads 0 is an unsupported
/// parameter, and so is `EnableInterfaceMastering` while `PROT_CAP` bit 8,
/// interface isolation, reads 0. `DisableInterfaceMastering` needs no
/// `PROT_CAP` bit. The state comes second. While `DEVICE_STATUS` reads
/// `DeviceHealthy` or `RunningRecoveryImage`, the eRoT refuses a supported
/// reset value, because the transport does not authenticate the Recovery Agent,
/// so any sender on the transport could reset an eRoT that runs an image.
/// `dispatch_write` stores a write with `DeviceResetControl::NoReset` in these
/// states, because the write requests no reset.
fn check_device_reset(iface: &RecoveryInterface, reset: &DeviceReset) -> Result<(), Refusal> {
    let reset_bit = match reset.reset_control() {
        DeviceResetControl::NoReset => None,
        DeviceResetControl::ResetDevice => Some(Capabilities::DEVICE_RESET),
        DeviceResetControl::ResetManagement => Some(Capabilities::MGMT_RESET),
    };
    let forced_bit = match reset.forced_recovery() {
        ForcedRecovery::NoForcedRecovery => None,
        ForcedRecovery::EnterFlashlessBootMode => Some(Capabilities::FLASHLESS_BOOT),
        ForcedRecovery::EnterRecoveryMode => Some(Capabilities::FORCED_RECOVERY),
    };
    let mastering_bit = match reset.interface_control() {
        InterfaceControl::DisableInterfaceMastering => None,
        InterfaceControl::EnableInterfaceMastering => Some(Capabilities::INTERFACE_ISOLATION),
    };
    let unsupported = [reset_bit, forced_bit, mastering_bit]
        .into_iter()
        .flatten()
        .any(|bit| !iface.prot_cap().advertises(bit));
    if unsupported {
        return Err(Refusal::UnsupportedValue);
    }
    let runs_image = matches!(
        iface.device_state(),
        DeviceState::DeviceHealthy | DeviceState::RunningRecoveryImage
    );
    if reset_bit.is_some() && runs_image {
        return Err(Refusal::ResetWhileRunning);
    }
    Ok(())
}

/// Refuses a component memory space that `PROT_CAP` does not advertise.
fn check_cms(iface: &RecoveryInterface, cms: ComponentMemorySpace) -> Result<(), Refusal> {
    if iface.prot_cap().advertises_cms(cms) {
        Ok(())
    } else {
        Err(Refusal::UnsupportedValue)
    }
}

/// Copies `src` into the start of `resp` and returns the length.
///
/// `copy` returns [`Refusal::ResponseBufferTooSmall`] for a `resp` shorter
/// than `src`, because the api crate has no error for a response buffer that
/// is too small, and the transport server sized the buffer.
fn copy(src: &[u8], resp: &mut [u8]) -> Result<usize, Refusal> {
    let dst = resp
        .get_mut(..src.len())
        .ok_or(Refusal::ResponseBufferTooSmall)?;
    dst.copy_from_slice(src);
    Ok(src.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ram_staging::RamStaging;
    use crate::registers::{ActivationRequest, RecoveryDeviceConfig, ResetRequest};
    use core::ops::Range;
    use openprot_ocp_recovery_api::regs::{
        ComponentMemorySpace, DeviceRecoveryStatus, DeviceStatus, FifoEntryCount, FifoReset,
        FifoSize, FifoStatusBits, HeartbeatPeriod, HwStatus, IndirectFifoStatus, InterfaceControl,
        MaxResponseTime, MaxTransferSize, ProtCap, RecoveryImageActivation, RecoveryImageIndex,
        RecoveryReason, RecoveryReasonCode, RecoveryRegister, ReportedState, FIFO_ENTRY_BYTES,
    };
    use openprot_ocp_recovery_api::SMBUS_MAX_DATA_PAYLOAD;
    use zerocopy::TryFromBytes;

    /// A `DEVICE_ID` of distinct non-zero bytes, so a missing or shifted copy
    /// in the response differs from the zeroed `resp`.
    const DEVICE_ID: &[u8; 24] = b"ABCDEFGHIJKLMNOPQRSTUVWX";

    /// Capacity of the staging memory in the tests.
    const STAGING_CAPACITY: usize = 0x100;

    /// The largest `INDIRECT_FIFO_DATA` payload of 1 SMBus access, in
    /// entries.
    const MAX_TRANSFER: FifoEntryCount =
        FifoEntryCount::new((SMBUS_MAX_DATA_PAYLOAD as u64 / FIFO_ENTRY_BYTES) as u32);

    /// The number of component memory spaces `PROT_CAP` reports.
    const CMS_COUNT: u8 = 3;

    /// A component memory space below `CMS_COUNT` other than the default
    /// index 0, so a stored write changes the CMS byte.
    const IMAGE_CMS: ComponentMemorySpace = ComponentMemorySpace::new(1);

    /// The first component memory space that `PROT_CAP` does not advertise.
    const UNADVERTISED_CMS: ComponentMemorySpace = ComponentMemorySpace::new(CMS_COUNT);

    /// A component memory space below `CMS_COUNT` that differs from
    /// `IMAGE_CMS`.
    const OTHER_CMS: ComponentMemorySpace = ComponentMemorySpace::new(2);

    /// The command byte just below `PROT_CAP`, the first command of the
    /// command set, so the byte names no command.
    const BYTE_BELOW_FIRST_COMMAND: u8 = RecoveryCommand::ProtCap as u8 - 1;

    /// The command byte just above `INDIRECT_FIFO_DATA`, the last command of
    /// the command set, so the byte names no command.
    const BYTE_ABOVE_LAST_COMMAND: u8 = RecoveryCommand::IndirectFifoData as u8 + 1;

    /// The `PROT_CAP` bits of the default test interface.
    const FIFO_CAPABILITIES: Capabilities = Capabilities::IDENTIFICATION
        .union(Capabilities::PUSH_C_IMAGE_SUPPORT)
        .union(Capabilities::FIFO_CMS_SUPPORT);

    /// The `PROT_CAP` bits that `DEVICE_RESET` checks, all advertised.
    const RESET_CAPABILITIES: Capabilities = Capabilities::IDENTIFICATION
        .union(Capabilities::DEVICE_RESET)
        .union(Capabilities::MGMT_RESET)
        .union(Capabilities::FORCED_RECOVERY)
        .union(Capabilities::FLASHLESS_BOOT)
        .union(Capabilities::INTERFACE_ISOLATION);

    /// The first image, which `RecoveryImageIndex` has no name for.
    fn first_image() -> RecoveryImageIndex {
        RecoveryImageIndex::new(0).expect("the image index 0 fits the field")
    }

    const REASON: RecoveryReasonCode =
        RecoveryReasonCode::spec(RecoveryReason::FlashlessStreamingBoot);

    type Staging = RamStaging<STAGING_CAPACITY>;

    /// A sink that cannot discard the staged image, so `begin_image` always
    /// returns [`StagingError::CannotRestart`].
    struct StuckSink;

    impl FifoSink for StuckSink {
        fn begin_image(&mut self, _size_bytes: u64) -> Result<(), StagingError> {
            Err(StagingError::CannotRestart)
        }

        fn append(&mut self, _bytes: &[u8]) -> Result<(), StagingError> {
            Ok(())
        }
    }

    /// An interface whose code region reports `fifo_size` and
    /// `max_transfer_size` in `INDIRECT_FIFO_STATUS`.
    fn iface_with_code_region(
        capabilities: Capabilities,
        fifo_size: FifoSize,
        max_transfer_size: MaxTransferSize,
    ) -> RecoveryInterface {
        let indirect_fifo_status = IndirectFifoStatus::code_region(fifo_size, max_transfer_size)
            .expect("the sizes are a valid code region");
        RecoveryInterface::new(RecoveryDeviceConfig {
            capabilities,
            cms_count: CMS_COUNT,
            max_response_time: MaxResponseTime { exponent: 0 },
            heartbeat_period: HeartbeatPeriod::NOT_SUPPORTED,
            device_id: DEVICE_ID,
            indirect_fifo_status,
        })
    }

    /// The FIFO size whose usable capacity is `capacity`.
    fn fifo_size_with_capacity(capacity: FifoEntryCount) -> FifoSize {
        FifoSize {
            entry_count: FifoEntryCount::new(
                capacity.get() + IndirectFifoStatus::RESERVED_ENTRY_COUNT,
            ),
        }
    }

    /// An interface whose FIFO holds `max_transfer_size` entries plus the
    /// `RESERVED_ENTRY_COUNT` the FIFO keeps free.
    fn iface_with_fifo(
        capabilities: Capabilities,
        max_transfer_size: FifoEntryCount,
    ) -> RecoveryInterface {
        iface_with_code_region(
            capabilities,
            fifo_size_with_capacity(max_transfer_size),
            MaxTransferSize {
                entry_count: max_transfer_size,
            },
        )
    }

    fn iface_with(capabilities: Capabilities) -> RecoveryInterface {
        iface_with_fifo(capabilities, MAX_TRANSFER)
    }

    fn iface() -> RecoveryInterface {
        iface_with(FIFO_CAPABILITIES)
    }

    /// An interface the board has put into recovery mode, with `capabilities`
    /// in `PROT_CAP`.
    fn recovery_mode_iface_with(capabilities: Capabilities) -> RecoveryInterface {
        let mut iface = iface_with(capabilities);
        report_recovery_mode(&mut iface);
        iface
    }

    /// An interface the board has put into recovery mode.
    fn recovery_mode_iface() -> RecoveryInterface {
        recovery_mode_iface_with(FIFO_CAPABILITIES)
    }

    /// Writes the recovery mode report, as the board does before a push.
    fn report_recovery_mode(iface: &mut RecoveryInterface) {
        iface.set_device_state(ReportedState::RecoveryMode(REASON));
        iface.set_recovery_status(DeviceRecoveryStatus::AwaitingRecoveryImage, first_image());
    }

    /// The usable capacity of the FIFO that `iface_with` builds, which equals
    /// the SMBus cap.
    const FIFO_CAPACITY: FifoEntryCount = MAX_TRANSFER;

    /// The max transfer size of `recovery_mode_iface_reduced_max_transfer`,
    /// below `FIFO_CAPACITY`, so that a write can be larger than the max
    /// transfer size and still fit the SMBus cap.
    const REDUCED_MAX_TRANSFER: FifoEntryCount = FifoEntryCount::new(FIFO_CAPACITY.get() - 1);

    const REDUCED_MAX_TRANSFER_BYTES: usize = REDUCED_MAX_TRANSFER.size_in_bytes() as usize;

    const ONE_BYTE_ABOVE_REDUCED_MAX_TRANSFER: usize = REDUCED_MAX_TRANSFER_BYTES + 1;

    const _: () = assert!(ONE_BYTE_ABOVE_REDUCED_MAX_TRANSFER <= SMBUS_MAX_DATA_PAYLOAD);

    /// An interface in recovery mode whose FIFO has a usable capacity of
    /// `FIFO_CAPACITY` and whose max transfer size is `REDUCED_MAX_TRANSFER`.
    fn recovery_mode_iface_reduced_max_transfer() -> RecoveryInterface {
        let mut iface = iface_with_code_region(
            FIFO_CAPABILITIES,
            fifo_size_with_capacity(FIFO_CAPACITY),
            MaxTransferSize {
                entry_count: REDUCED_MAX_TRANSFER,
            },
        );
        report_recovery_mode(&mut iface);
        iface
    }

    /// An `INDIRECT_FIFO_CTRL` write that resets the FIFO and announces an
    /// image of `entries` entries.
    fn announce(entries: u32) -> [u8; IndirectFifoCtrl::SIZE] {
        IndirectFifoCtrl::agent_write(IMAGE_CMS, FifoReset::Reset, FifoEntryCount::new(entries))
    }

    /// The `INDIRECT_FIFO_CTRL` register as the Recovery Agent reads it.
    fn indirect_fifo_ctrl_bytes(iface: &RecoveryInterface) -> [u8; IndirectFifoCtrl::SIZE] {
        iface
            .indirect_fifo_ctrl()
            .as_bytes()
            .try_into()
            .expect("`INDIRECT_FIFO_CTRL` holds `IndirectFifoCtrl::SIZE` bytes")
    }

    /// The `INDIRECT_FIFO_STATUS` register as the Recovery Agent reads it.
    fn indirect_fifo_status_bytes(iface: &RecoveryInterface) -> [u8; IndirectFifoStatus::SIZE] {
        iface
            .indirect_fifo_status()
            .as_bytes()
            .try_into()
            .expect("`INDIRECT_FIFO_STATUS` holds `IndirectFifoStatus::SIZE` bytes")
    }

    /// Byte 0 of `INDIRECT_FIFO_STATUS` in OCP Recovery 1.2: the status bits.
    const FIFO_STATUS_BITS_BYTE: usize = 0;

    /// Bytes 4 to 7 of `INDIRECT_FIFO_STATUS` in OCP Recovery 1.2: the write
    /// index.
    const FIFO_WRITE_INDEX_BYTES: Range<usize> = 4..8;

    /// Writes `filled` as the write index, as if the sink had not yet taken
    /// `filled` entries that the Recovery Agent wrote. The caller announces an
    /// image first, so the `INDIRECT_FIFO_CTRL` reset sets the read index to
    /// 0 and the FIFO then holds `filled` entries. `filled` lies between 1
    /// entry and 1 entry below the usable capacity, so the status bits read
    /// neither `EMPTY` nor `FULL`. `advance_indices` sets the read index to
    /// the write index after each `INDIRECT_FIFO_DATA` write, so
    /// `dispatch_write` leaves no entry in the FIFO and `fill_fifo` has to
    /// write the `INDIRECT_FIFO_STATUS` bytes itself.
    fn fill_fifo(iface: &mut RecoveryInterface, filled: FifoEntryCount) {
        assert_eq!(
            iface.indirect_fifo_status().read_index(),
            0,
            "announce before fill_fifo, so the read index is 0"
        );
        assert!(
            filled.get() > 0
                && filled.size_in_bytes() < iface.indirect_fifo_status().usable_capacity_bytes(),
            "a FIFO with `filled` entries is neither empty nor full"
        );
        let neither_empty_nor_full = FifoStatusBits::empty();
        let mut bytes = indirect_fifo_status_bytes(iface);
        bytes[FIFO_STATUS_BITS_BYTE] = neither_empty_nor_full.bits();
        bytes[FIFO_WRITE_INDEX_BYTES].copy_from_slice(&filled.get().to_le_bytes());
        *iface.indirect_fifo_status_mut() = IndirectFifoStatus::try_read_from_bytes(&bytes)
            .expect("the bytes hold a valid INDIRECT_FIFO_STATUS");
        assert_eq!(
            iface.indirect_fifo_status().occupancy_bytes(),
            filled.size_in_bytes()
        );
    }

    fn read(
        iface: &mut RecoveryInterface,
        command: RecoveryCommand,
        resp: &mut [u8],
    ) -> Option<usize> {
        dispatch_read(iface, command as u8, resp)
    }

    fn write_on<S: FifoSink>(
        iface: &mut RecoveryInterface,
        sink: &mut S,
        command: RecoveryCommand,
        bytes: &[u8],
        transport: Transport,
    ) {
        dispatch_write(iface, sink, command as u8, bytes, transport);
    }

    fn write<S: FifoSink>(
        iface: &mut RecoveryInterface,
        sink: &mut S,
        command: RecoveryCommand,
        bytes: &[u8],
    ) {
        write_on(iface, sink, command, bytes, Transport::Smbus);
    }

    /// Writes `DEVICE_RESET` with interface mastering enabled, so a stored
    /// write shows in `interface_control`.
    fn write_device_reset(
        iface: &mut RecoveryInterface,
        reset_control: DeviceResetControl,
        forced_recovery: ForcedRecovery,
    ) {
        let payload = DeviceReset::agent_write(
            reset_control,
            forced_recovery,
            InterfaceControl::EnableInterfaceMastering,
        );
        write(
            iface,
            &mut Staging::new(),
            RecoveryCommand::DeviceReset,
            &payload,
        );
    }

    /// Reads `DEVICE_STATUS`, which clears the protocol error byte, and
    /// returns the error the read served.
    fn protocol_error(iface: &mut RecoveryInterface) -> ProtocolError {
        let mut resp = [0u8; DeviceStatus::SIZE];
        let len = read(iface, RecoveryCommand::DeviceStatus, &mut resp)
            .expect("`DEVICE_STATUS` needs no capability and has scope A");
        let mut status = DeviceStatus::parse(&resp[..len])
            .expect("the `DEVICE_STATUS` read returns a `DEVICE_STATUS` of the spec length");
        status.take_protocol_error()
    }

    #[test]
    fn a_command_byte_below_prot_cap_sets_unsupported_command_and_the_device_status_read_clears_it()
    {
        let mut iface = iface();
        // The refused read fills no byte, so `resp` can be empty.
        let mut resp = [];
        let len = dispatch_read(&mut iface, BYTE_BELOW_FIRST_COMMAND, &mut resp);
        assert_eq!(len, None);
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedCommand
        );
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::NoProtocolError,
            "the first `DEVICE_STATUS` read clears the protocol error byte"
        );
    }

    #[test]
    fn a_write_with_a_command_byte_below_prot_cap_sets_unsupported_command_and_stages_no_byte() {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        dispatch_write(
            &mut iface,
            &mut sink,
            BYTE_BELOW_FIRST_COMMAND,
            &[0u8; FIFO_ENTRY_BYTES as usize],
            Transport::Smbus,
        );
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedCommand
        );
        assert!(sink.staged_is_empty());
    }

    #[test]
    fn a_command_byte_above_the_last_command_sets_unsupported_command_on_a_read_and_a_write() {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        let mut resp = [0u8; SMBUS_MAX_DATA_PAYLOAD];
        assert_eq!(
            dispatch_read(&mut iface, BYTE_ABOVE_LAST_COMMAND, &mut resp),
            None
        );
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedCommand
        );

        dispatch_write(
            &mut iface,
            &mut sink,
            BYTE_ABOVE_LAST_COMMAND,
            &[0u8; FIFO_ENTRY_BYTES as usize],
            Transport::Smbus,
        );
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedCommand
        );
        assert!(sink.staged_is_empty());
    }

    #[test]
    fn a_write_longer_than_an_smbus_block_to_an_unserved_command_sets_unsupported_command() {
        // The length byte of an SMBus block holds at most `u8::MAX`.
        const ABOVE_SMBUS_BLOCK: usize = u8::MAX as usize + 1;
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        let payload = [0u8; ABOVE_SMBUS_BLOCK];
        for command in [
            RecoveryCommand::IndirectCtrl,
            RecoveryCommand::IndirectData,
            RecoveryCommand::Vendor,
        ] {
            // `check_write` refuses the payload length. The eRoT serves none
            // of the commands, so `dispatch_write` sets the unsupported
            // command error and not the length write error.
            assert!(
                matches!(
                    command.check_write(payload.len(), Transport::Smbus),
                    Err(WireError::LengthMismatch { .. })
                ),
                "{command:?} accepts a write longer than an SMBus block"
            );
            dispatch_write(
                &mut iface,
                &mut sink,
                command as u8,
                &payload,
                Transport::Smbus,
            );
            assert_eq!(
                protocol_error(&mut iface),
                ProtocolError::UnsupportedCommand,
                "{command:?}"
            );
        }
        assert!(sink.staged_is_empty());
    }

    #[test]
    fn a_second_refused_access_before_the_device_status_read_replaces_the_first_error_so_the_read_serves_the_second(
    ) {
        let (mut iface, mut sink) = (iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::ProtCap,
            &[0u8; ProtCap::SIZE],
        );
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::DeviceReset,
            &[0u8; DeviceReset::SIZE + 1],
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::LengthWriteError);
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
    }

    #[test]
    fn a_write_to_a_read_only_command_sets_unsupported_command() {
        let (mut iface, mut sink) = (iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::ProtCap,
            &[0u8; ProtCap::SIZE],
        );
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedCommand
        );
    }

    #[test]
    fn a_write_of_the_wrong_length_sets_length_write_error() {
        let (mut iface, mut sink) = (iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::DeviceReset,
            &[0u8; DeviceReset::SIZE + 1],
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::LengthWriteError);
    }

    #[test]
    fn a_resp_shorter_than_prot_cap_fills_no_byte_and_the_next_device_status_read_serves_the_general_protocol_error(
    ) {
        let mut iface = iface();
        let mut resp = [0u8; ProtCap::SIZE - 1];
        let len = read(&mut iface, RecoveryCommand::ProtCap, &mut resp);
        assert_eq!(len, None);
        assert_eq!(resp, [0u8; ProtCap::SIZE - 1]);
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::GeneralProtocolError
        );
    }

    #[test]
    fn the_recovery_agent_announces_the_image_pushes_it_and_writes_the_activation_to_recovery_ctrl()
    {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());

        // The Recovery Agent reads PROT_CAP and finds the push capability.
        let mut resp = [0u8; SMBUS_MAX_DATA_PAYLOAD];
        let len = read(&mut iface, RecoveryCommand::ProtCap, &mut resp)
            .expect("`PROT_CAP` needs no capability and has scope A");
        let prot_cap =
            ProtCap::parse(&resp[..len]).expect("the eRoT serves a `PROT_CAP` that parses");
        assert!(prot_cap.advertises(Capabilities::PUSH_C_IMAGE_SUPPORT));

        // The Recovery Agent resets the FIFO and announces an image of
        // `IMAGE_ENTRIES` entries.
        const IMAGE_ENTRIES: u32 = 2;
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(IMAGE_ENTRIES),
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);

        // The reset ran, so the eRoT cleared the reset byte.
        let len = read(&mut iface, RecoveryCommand::IndirectFifoCtrl, &mut resp)
            .expect("the eRoT serves `INDIRECT_FIFO_CTRL` in recovery mode");
        let ctrl = IndirectFifoCtrl::parse(&resp[..len])
            .expect("the eRoT serves an `INDIRECT_FIFO_CTRL` that parses");
        assert!(!ctrl.reset_requested());
        assert_eq!(ctrl.image_size(), FifoEntryCount::new(IMAGE_ENTRIES));

        // The image arrives in `IMAGE_ENTRIES` chunks and the indices follow.
        let chunk = [0u8; FIFO_ENTRY_BYTES as usize];
        for _ in 0..IMAGE_ENTRIES {
            write(
                &mut iface,
                &mut sink,
                RecoveryCommand::IndirectFifoData,
                &chunk,
            );
        }
        assert!(sink.is_complete());
        assert_eq!(iface.indirect_fifo_status().write_index(), IMAGE_ENTRIES);
        assert_eq!(iface.indirect_fifo_status().read_index(), IMAGE_ENTRIES);

        // The Recovery Agent writes the activation to RECOVERY_CTRL. The
        // recovery flow takes the request once, and the activation byte
        // reads back cleared.
        let activate = RecoveryCtrl::agent_write(
            IMAGE_CMS,
            RecoveryImageSelection::UseRecoveryImageFromCms,
            RecoveryImageActivation::ActivateRecoveryImage,
        );
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::RecoveryCtrl,
            &activate,
        );
        let request = iface.pending_activation().expect("activation pending");
        assert_eq!(request.cms, IMAGE_CMS);
        assert_eq!(
            request.selection,
            RecoveryImageSelection::UseRecoveryImageFromCms
        );
        iface.acknowledge_activation(request);
        assert!(iface.pending_activation().is_none());
        let len = read(&mut iface, RecoveryCommand::RecoveryCtrl, &mut resp)
            .expect("`RECOVERY_CTRL` has scope A");
        let cleared = RecoveryCtrl::agent_write(
            IMAGE_CMS,
            RecoveryImageSelection::UseRecoveryImageFromCms,
            RecoveryImageActivation::DoNotActivateRecoveryImage,
        );
        assert_eq!(resp[..len], cleared);
    }

    #[test]
    fn an_indirect_fifo_data_write_past_the_announced_size_sets_the_general_protocol_error_and_stages_no_byte(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(1),
        );

        let too_long = [0u8; FIFO_ENTRY_BYTES as usize + 1];
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &too_long,
        );
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::GeneralProtocolError
        );
        assert!(sink.staged_is_empty());
    }

    #[test]
    fn an_indirect_fifo_data_write_before_any_indirect_fifo_ctrl_announce_sets_the_general_protocol_error_and_stages_no_byte(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        let status_before = indirect_fifo_status_bytes(&iface);

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &[0u8; FIFO_ENTRY_BYTES as usize],
        );
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::GeneralProtocolError
        );
        assert!(sink.staged_is_empty());
        assert_eq!(indirect_fifo_status_bytes(&iface), status_before);
    }

    #[test]
    fn an_empty_indirect_fifo_data_write_sets_the_length_write_error_stages_no_byte_and_keeps_indirect_fifo_status(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(1),
        );
        let status_before = indirect_fifo_status_bytes(&iface);

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &[],
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::LengthWriteError);
        assert!(sink.staged_is_empty());
        assert_eq!(indirect_fifo_status_bytes(&iface), status_before);
    }

    #[test]
    fn an_indirect_fifo_ctrl_announce_of_an_empty_image_completes_the_sink_and_the_next_indirect_fifo_data_write_sets_the_general_protocol_error(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(0),
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert!(sink.is_complete());

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &[0u8; FIFO_ENTRY_BYTES as usize],
        );
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::GeneralProtocolError
        );
        assert!(sink.staged_is_empty());
    }

    #[test]
    fn a_recovery_ctrl_activate_write_before_the_image_is_complete_sets_no_protocol_error_and_a_later_indirect_fifo_data_write_completes_the_image(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        // An image of `IMAGE_ENTRIES` entries, so the first chunk leaves the
        // image incomplete.
        const IMAGE_ENTRIES: u32 = 2;
        let chunk = [0u8; FIFO_ENTRY_BYTES as usize];
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(IMAGE_ENTRIES),
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &chunk,
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert!(!sink.is_complete());

        // `dispatch_write` stores the `Activate` write without a check of the
        // sink. The recovery flow refuses a short image when the recovery flow
        // verifies the image after `take_activation`, as
        // docs/src/design/ocp-recovery-device.md describes.
        let activate = RecoveryCtrl::agent_write(
            IMAGE_CMS,
            RecoveryImageSelection::UseRecoveryImageFromCms,
            RecoveryImageActivation::ActivateRecoveryImage,
        );
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::RecoveryCtrl,
            &activate,
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &chunk,
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert!(sink.is_complete());
        assert_eq!(sink.staged_len(), IMAGE_ENTRIES as usize * chunk.len());
        assert_eq!(
            iface.pending_activation(),
            Some(ActivationRequest {
                cms: IMAGE_CMS,
                selection: RecoveryImageSelection::UseRecoveryImageFromCms,
            })
        );
    }

    #[test]
    fn an_indirect_fifo_ctrl_announce_above_the_staging_capacity_sets_unsupported_parameter_and_stores_no_byte(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        let ctrl_before = indirect_fifo_ctrl_bytes(&iface);
        let above_capacity = (STAGING_CAPACITY as u64 / FIFO_ENTRY_BYTES) as u32 + 1;

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(above_capacity),
        );
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedParameter
        );
        assert_eq!(indirect_fifo_ctrl_bytes(&iface), ctrl_before);
    }

    #[test]
    fn an_indirect_fifo_ctrl_announce_above_the_staging_capacity_after_a_push_sets_unsupported_parameter_and_keeps_indirect_fifo_ctrl_indirect_fifo_status_and_the_sink(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(2),
        );
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &[0u8; FIFO_ENTRY_BYTES as usize],
        );
        let (ctrl_before, status_before) = (
            indirect_fifo_ctrl_bytes(&iface),
            indirect_fifo_status_bytes(&iface),
        );
        let staged_before = sink.staged_len();
        // The write index moved to 1, so a zeroed index would show.
        assert_eq!(iface.indirect_fifo_status().write_index(), 1);

        let above_capacity = (STAGING_CAPACITY as u64 / FIFO_ENTRY_BYTES) as u32 + 1;
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(above_capacity),
        );

        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedParameter
        );
        assert_eq!(indirect_fifo_ctrl_bytes(&iface), ctrl_before);
        assert_eq!(indirect_fifo_status_bytes(&iface), status_before);
        assert_eq!(sink.staged_len(), staged_before);
    }

    #[test]
    fn an_indirect_fifo_ctrl_write_without_the_reset_bit_stores_the_write_and_keeps_the_sink_and_indirect_fifo_status_as_they_were(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(2),
        );
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &[0u8; FIFO_ENTRY_BYTES as usize],
        );
        let status_before = indirect_fifo_status_bytes(&iface);

        const NEW_SIZE: FifoEntryCount = FifoEntryCount::new(3);
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &IndirectFifoCtrl::agent_write(OTHER_CMS, FifoReset::Idle, NEW_SIZE),
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        // INDIRECT_FIFO_CTRL holds the write, and no reset ran, so the sink
        // keeps the pushed chunk and INDIRECT_FIFO_STATUS keeps the indices.
        assert_eq!(iface.indirect_fifo_ctrl().cms(), OTHER_CMS);
        assert!(!iface.indirect_fifo_ctrl().reset_requested());
        assert_eq!(iface.indirect_fifo_ctrl().image_size(), NEW_SIZE);
        assert_eq!(sink.staged_len(), FIFO_ENTRY_BYTES as usize);
        assert_eq!(indirect_fifo_status_bytes(&iface), status_before);
    }

    #[test]
    fn an_indirect_fifo_ctrl_write_sets_the_general_protocol_error_and_changes_no_register_when_the_sink_cannot_restart(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), StuckSink);
        let (ctrl_before, status_before) = (
            indirect_fifo_ctrl_bytes(&iface),
            indirect_fifo_status_bytes(&iface),
        );

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(1),
        );

        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::GeneralProtocolError
        );
        assert_eq!(indirect_fifo_ctrl_bytes(&iface), ctrl_before);
        assert_eq!(indirect_fifo_status_bytes(&iface), status_before);
    }

    #[test]
    fn an_indirect_fifo_data_write_above_the_smbus_cap_is_refused_on_smbus_and_staged_on_a_negotiated_transport(
    ) {
        const ABOVE_SMBUS_CAP: usize = SMBUS_MAX_DATA_PAYLOAD + 1;
        let announced = FifoEntryCount::from_bytes_rounded_up(ABOVE_SMBUS_CAP as u64)
            .expect("`ABOVE_SMBUS_CAP` bytes fit a `FifoEntryCount`");
        // The FIFO and the max transfer size hold the payload, so only the
        // transport cap decides.
        let mut iface = iface_with_fifo(FIFO_CAPABILITIES, announced);
        report_recovery_mode(&mut iface);
        let mut sink = Staging::new();
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &IndirectFifoCtrl::agent_write(IMAGE_CMS, FifoReset::Reset, announced),
        );
        let payload = [0u8; ABOVE_SMBUS_CAP];

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &payload,
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::LengthWriteError);
        assert!(sink.staged_is_empty());

        write_on(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &payload,
            Transport::Negotiated(ABOVE_SMBUS_CAP),
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert_eq!(sink.staged_len(), ABOVE_SMBUS_CAP);
    }

    #[test]
    fn the_fifo_commands_set_the_general_protocol_error_in_every_state_other_than_recovery_mode_and_recovery_pending(
    ) {
        let outside = [
            ReportedState::StatusPending,
            ReportedState::DeviceHealthy,
            ReportedState::DeviceError,
            ReportedState::RunningRecoveryImage,
            ReportedState::BootFailure(REASON),
            ReportedState::FatalError,
        ];
        let chunk = [0u8; FIFO_ENTRY_BYTES as usize];
        for reported in outside {
            let (mut iface, mut sink) = (iface(), Staging::new());
            iface.set_device_state(reported);

            write(
                &mut iface,
                &mut sink,
                RecoveryCommand::IndirectFifoCtrl,
                &announce(1),
            );
            assert_eq!(
                protocol_error(&mut iface),
                ProtocolError::GeneralProtocolError,
                "{reported:?}"
            );

            write(
                &mut iface,
                &mut sink,
                RecoveryCommand::IndirectFifoData,
                &chunk,
            );
            assert_eq!(
                protocol_error(&mut iface),
                ProtocolError::GeneralProtocolError,
                "{reported:?}"
            );
            assert!(sink.staged_is_empty(), "{reported:?}");

            let mut resp = [0u8; IndirectFifoStatus::SIZE];
            let len = read(&mut iface, RecoveryCommand::IndirectFifoStatus, &mut resp);
            assert_eq!(len, None, "{reported:?}");
            assert_eq!(
                protocol_error(&mut iface),
                ProtocolError::GeneralProtocolError,
                "{reported:?}"
            );

            // The refused INDIRECT_FIFO_CTRL write announced no image: in
            // recovery mode the sink still refuses an INDIRECT_FIFO_DATA
            // write.
            report_recovery_mode(&mut iface);
            write(
                &mut iface,
                &mut sink,
                RecoveryCommand::IndirectFifoData,
                &chunk,
            );
            assert_eq!(
                protocol_error(&mut iface),
                ProtocolError::GeneralProtocolError,
                "{reported:?}"
            );
        }
    }

    #[test]
    fn an_indirect_fifo_status_read_returns_the_register_and_sets_no_protocol_error_while_the_activation_is_pending(
    ) {
        let mut iface = iface();
        iface.set_device_state(ReportedState::RecoveryPending(REASON));
        iface.set_recovery_status(DeviceRecoveryStatus::AwaitingRecoveryImage, first_image());

        let mut resp = [0u8; IndirectFifoStatus::SIZE];
        let len = read(&mut iface, RecoveryCommand::IndirectFifoStatus, &mut resp);
        assert_eq!(len, Some(IndirectFifoStatus::SIZE));
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
    }

    #[test]
    fn a_device_reset_write_with_a_supported_reset_value_is_refused_in_device_healthy_and_running_recovery_image_with_the_general_protocol_error(
    ) {
        for reported in [
            ReportedState::DeviceHealthy,
            ReportedState::RunningRecoveryImage,
        ] {
            let mut iface = iface_with(RESET_CAPABILITIES);
            iface.set_device_state(reported);

            write_device_reset(
                &mut iface,
                DeviceResetControl::ResetDevice,
                ForcedRecovery::NoForcedRecovery,
            );

            assert_eq!(
                protocol_error(&mut iface),
                ProtocolError::GeneralProtocolError,
                "{reported:?}"
            );
            assert_eq!(iface.pending_reset_request(), None, "{reported:?}");
            assert_eq!(
                iface.device_reset().interface_control(),
                InterfaceControl::DisableInterfaceMastering,
                "{reported:?}"
            );
        }
    }

    #[test]
    fn a_device_reset_write_with_no_reset_is_stored_in_device_healthy() {
        let mut iface = iface_with(RESET_CAPABILITIES);
        iface.set_device_state(ReportedState::DeviceHealthy);

        write_device_reset(
            &mut iface,
            DeviceResetControl::NoReset,
            ForcedRecovery::NoForcedRecovery,
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert_eq!(iface.pending_reset_request(), None);
        assert_eq!(
            iface.device_reset().interface_control(),
            InterfaceControl::EnableInterfaceMastering
        );
    }

    #[test]
    fn a_device_reset_write_with_a_supported_reset_value_is_stored_in_recovery_mode() {
        let mut iface = recovery_mode_iface_with(RESET_CAPABILITIES);

        write_device_reset(
            &mut iface,
            DeviceResetControl::ResetManagement,
            ForcedRecovery::NoForcedRecovery,
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert_eq!(
            iface.device_reset().interface_control(),
            InterfaceControl::EnableInterfaceMastering
        );
        assert_eq!(
            iface.pending_reset_request(),
            Some(ResetRequest {
                control: DeviceResetControl::ResetManagement,
                forced_recovery: ForcedRecovery::NoForcedRecovery,
            })
        );
    }

    #[test]
    fn a_device_reset_write_with_a_reset_value_whose_prot_cap_bit_reads_0_sets_unsupported_parameter_in_every_state(
    ) {
        let states = [
            ReportedState::DeviceHealthy,
            ReportedState::RecoveryMode(REASON),
        ];
        let unsupported_resets = [
            (DeviceResetControl::ResetDevice, Capabilities::MGMT_RESET),
            (
                DeviceResetControl::ResetManagement,
                Capabilities::DEVICE_RESET,
            ),
        ];
        for reported in states {
            for (reset, advertised) in unsupported_resets {
                let mut iface = iface_with(
                    Capabilities::IDENTIFICATION | Capabilities::INTERFACE_ISOLATION | advertised,
                );
                iface.set_device_state(reported);

                write_device_reset(&mut iface, reset, ForcedRecovery::NoForcedRecovery);

                assert_eq!(
                    protocol_error(&mut iface),
                    ProtocolError::UnsupportedParameter,
                    "{reported:?} {reset:?}"
                );
                assert_eq!(iface.pending_reset_request(), None);
                assert_eq!(
                    iface.device_reset().interface_control(),
                    InterfaceControl::DisableInterfaceMastering
                );
            }
        }
    }

    #[test]
    fn a_device_reset_write_of_forced_recovery_sets_unsupported_parameter_while_prot_cap_lacks_forced_recovery(
    ) {
        let mut iface = recovery_mode_iface_with(
            Capabilities::IDENTIFICATION
                | Capabilities::DEVICE_RESET
                | Capabilities::INTERFACE_ISOLATION,
        );

        write_device_reset(
            &mut iface,
            DeviceResetControl::NoReset,
            ForcedRecovery::EnterRecoveryMode,
        );

        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedParameter
        );
        assert_eq!(iface.forced_recovery(), ForcedRecovery::NoForcedRecovery);
    }

    #[test]
    fn a_device_reset_write_enabling_interface_mastering_sets_unsupported_parameter_while_prot_cap_lacks_interface_isolation(
    ) {
        let mut iface = recovery_mode_iface_with(
            RESET_CAPABILITIES.difference(Capabilities::INTERFACE_ISOLATION),
        );

        write(
            &mut iface,
            &mut Staging::new(),
            RecoveryCommand::DeviceReset,
            &DeviceReset::agent_write(
                DeviceResetControl::NoReset,
                ForcedRecovery::NoForcedRecovery,
                InterfaceControl::EnableInterfaceMastering,
            ),
        );

        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedParameter
        );
        assert_eq!(
            iface.device_reset().interface_control(),
            InterfaceControl::DisableInterfaceMastering
        );
    }

    #[test]
    fn a_device_reset_write_enabling_interface_mastering_sets_unsupported_parameter_in_device_healthy_and_running_recovery_image_while_prot_cap_lacks_interface_isolation(
    ) {
        for reported in [
            ReportedState::DeviceHealthy,
            ReportedState::RunningRecoveryImage,
        ] {
            let mut iface =
                iface_with(RESET_CAPABILITIES.difference(Capabilities::INTERFACE_ISOLATION));
            iface.set_device_state(reported);

            write(
                &mut iface,
                &mut Staging::new(),
                RecoveryCommand::DeviceReset,
                &DeviceReset::agent_write(
                    DeviceResetControl::NoReset,
                    ForcedRecovery::NoForcedRecovery,
                    InterfaceControl::EnableInterfaceMastering,
                ),
            );

            assert_eq!(
                protocol_error(&mut iface),
                ProtocolError::UnsupportedParameter,
                "{reported:?}"
            );
            assert_eq!(
                iface.device_reset().interface_control(),
                InterfaceControl::DisableInterfaceMastering,
                "{reported:?}"
            );
        }
    }

    #[test]
    fn a_device_reset_write_disabling_interface_mastering_sets_no_protocol_error_and_requests_the_reset_while_prot_cap_lacks_interface_isolation(
    ) {
        let mut iface = recovery_mode_iface_with(
            RESET_CAPABILITIES.difference(Capabilities::INTERFACE_ISOLATION),
        );

        write(
            &mut iface,
            &mut Staging::new(),
            RecoveryCommand::DeviceReset,
            &DeviceReset::agent_write(
                DeviceResetControl::ResetDevice,
                ForcedRecovery::NoForcedRecovery,
                InterfaceControl::DisableInterfaceMastering,
            ),
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert_eq!(
            iface.pending_reset_request(),
            Some(ResetRequest {
                control: DeviceResetControl::ResetDevice,
                forced_recovery: ForcedRecovery::NoForcedRecovery,
            })
        );
    }

    #[test]
    fn a_recovery_ctrl_write_with_a_cms_at_the_cms_count_sets_unsupported_parameter_and_stores_no_byte(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::RecoveryCtrl,
            &RecoveryCtrl::agent_write(
                UNADVERTISED_CMS,
                RecoveryImageSelection::UseRecoveryImageFromCms,
                RecoveryImageActivation::ActivateRecoveryImage,
            ),
        );

        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedParameter
        );
        assert_eq!(iface.pending_activation(), None);
        assert_eq!(iface.recovery_ctrl().cms(), ComponentMemorySpace::default());
    }

    #[test]
    fn an_indirect_fifo_ctrl_write_with_a_cms_at_the_cms_count_sets_unsupported_parameter_and_stores_no_byte(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        let ctrl_before = indirect_fifo_ctrl_bytes(&iface);
        let status_before = indirect_fifo_status_bytes(&iface);

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &IndirectFifoCtrl::agent_write(UNADVERTISED_CMS, FifoReset::Reset, MAX_TRANSFER),
        );

        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedParameter
        );
        assert_eq!(indirect_fifo_ctrl_bytes(&iface), ctrl_before);
        assert_eq!(indirect_fifo_status_bytes(&iface), status_before);
        // `begin_image` did not run, so the sink refuses a byte with no size
        // announced.
        assert_eq!(sink.append(&[0]), Err(StagingError::NoImageAnnounced));
    }

    #[test]
    fn a_recovery_ctrl_write_selecting_the_image_the_device_holds_sets_unsupported_parameter_and_stores_no_byte(
    ) {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::RecoveryCtrl,
            &RecoveryCtrl::agent_write(
                IMAGE_CMS,
                RecoveryImageSelection::UseRecoveryImageStoredOnDevice,
                RecoveryImageActivation::ActivateRecoveryImage,
            ),
        );

        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedParameter
        );
        assert_eq!(iface.pending_activation(), None);
        assert_eq!(iface.recovery_ctrl().cms(), ComponentMemorySpace::default());
    }

    #[test]
    fn hw_status_is_served_outside_recovery_mode() {
        let mut iface = iface_with(Capabilities::IDENTIFICATION | Capabilities::HARDWARE_STATUS);
        iface.set_device_state(ReportedState::DeviceHealthy);

        let mut resp = [0u8; HwStatus::SIZE];
        let len = read(&mut iface, RecoveryCommand::HwStatus, &mut resp);
        assert_eq!(len, Some(HwStatus::SIZE));
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
    }

    #[test]
    fn hw_status_is_refused_while_the_state_is_status_pending() {
        let mut iface = iface_with(Capabilities::IDENTIFICATION | Capabilities::HARDWARE_STATUS);

        let mut resp = [0u8; HwStatus::SIZE];
        let len = read(&mut iface, RecoveryCommand::HwStatus, &mut resp);
        assert_eq!(len, None);
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedCommand
        );
    }

    #[test]
    fn prot_cap_is_served_while_the_state_is_status_pending() {
        let mut iface = iface();

        let mut resp = [0u8; ProtCap::SIZE];
        let len = read(&mut iface, RecoveryCommand::ProtCap, &mut resp);
        assert_eq!(len, Some(ProtCap::SIZE));
    }

    #[test]
    fn an_erot_that_does_not_advertise_hw_status_refuses_the_read() {
        let mut iface = iface();
        iface.set_device_state(ReportedState::DeviceHealthy);

        let mut resp = [0u8; HwStatus::SIZE];
        let len = read(&mut iface, RecoveryCommand::HwStatus, &mut resp);
        assert_eq!(len, None);
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedCommand
        );
    }

    #[test]
    fn an_erot_without_the_fifo_capability_refuses_the_fifo_commands_in_recovery_mode() {
        let mut iface = recovery_mode_iface_with(
            Capabilities::IDENTIFICATION | Capabilities::PUSH_C_IMAGE_SUPPORT,
        );
        let mut sink = Staging::new();

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(1),
        );
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedCommand
        );
    }

    #[test]
    fn an_indirect_fifo_data_write_larger_than_the_fifo_space_remaining_sets_the_general_protocol_error_stages_no_byte_and_keeps_indirect_fifo_status(
    ) {
        // 1 entry that the sink has not taken.
        const FILLED: FifoEntryCount = FifoEntryCount::new(1);
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(FIFO_CAPACITY.get()),
        );
        fill_fifo(&mut iface, FILLED);
        // The filled entry makes the FIFO Space Remaining smaller than the
        // max transfer size. The payload is 1 byte larger than the FIFO Space
        // Remaining and not larger than the max transfer size, the SMBus cap
        // or the announced image size, so only the comparison of the payload
        // length with the FIFO Space Remaining refuses the write.
        let status = iface.indirect_fifo_status();
        let one_byte_above_fifo_space = status.space_remaining_bytes() + 1;
        assert!(
            one_byte_above_fifo_space <= status.max_transfer_size().entry_count.size_in_bytes()
        );
        assert!(one_byte_above_fifo_space <= SMBUS_MAX_DATA_PAYLOAD as u64);
        assert!(
            one_byte_above_fifo_space <= iface.indirect_fifo_ctrl().image_size().size_in_bytes()
        );
        let status_before = indirect_fifo_status_bytes(&iface);
        let payload = [0u8; SMBUS_MAX_DATA_PAYLOAD];

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &payload[..one_byte_above_fifo_space as usize],
        );

        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::GeneralProtocolError
        );
        assert!(sink.staged_is_empty());
        assert_eq!(indirect_fifo_status_bytes(&iface), status_before);
    }

    #[test]
    fn an_indirect_fifo_data_write_that_fills_the_fifo_space_remaining_is_staged() {
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        let space = iface.indirect_fifo_status().space_remaining_bytes() as usize;
        assert_eq!(space, SMBUS_MAX_DATA_PAYLOAD);
        let announced = FifoEntryCount::from_bytes_rounded_up(space as u64)
            .expect("the FIFO Space Remaining fits a `FifoEntryCount`");
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &IndirectFifoCtrl::agent_write(IMAGE_CMS, FifoReset::Reset, announced),
        );

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &[0u8; SMBUS_MAX_DATA_PAYLOAD],
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert_eq!(sink.staged_len(), space);
    }

    #[test]
    fn an_indirect_fifo_data_write_larger_than_the_max_transfer_size_sets_the_length_write_error_and_stages_no_byte_and_a_write_of_the_max_transfer_size_is_staged(
    ) {
        let mut iface = recovery_mode_iface_reduced_max_transfer();
        let mut sink = Staging::new();
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(FIFO_CAPACITY.get()),
        );
        // The FIFO Space Remaining of the empty FIFO, the SMBus cap and the
        // announced image size are each at least `FIFO_CAPACITY.size_in_bytes()`
        // bytes, 1 entry more than the max transfer size. The payload of the
        // first write is 1 byte larger than the max transfer size and not
        // larger than the other limits, so only the comparison of the payload
        // length with the max transfer size refuses the first write.
        let payload = [0u8; ONE_BYTE_ABOVE_REDUCED_MAX_TRANSFER];
        assert!(payload.len() as u64 <= iface.indirect_fifo_status().space_remaining_bytes());
        assert!(payload.len() as u64 <= iface.indirect_fifo_ctrl().image_size().size_in_bytes());
        let status_before = indirect_fifo_status_bytes(&iface);

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &payload,
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::LengthWriteError);
        assert!(sink.staged_is_empty());
        assert_eq!(indirect_fifo_status_bytes(&iface), status_before);

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &payload[..REDUCED_MAX_TRANSFER_BYTES],
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert_eq!(sink.staged_len(), REDUCED_MAX_TRANSFER_BYTES);
    }

    #[test]
    fn an_indirect_fifo_data_write_larger_than_the_max_transfer_size_and_the_fifo_space_remaining_sets_the_length_write_error_stages_no_byte_and_keeps_indirect_fifo_status(
    ) {
        // 1 entry that the sink has not taken.
        const FILLED: FifoEntryCount = FifoEntryCount::new(1);
        let mut iface = recovery_mode_iface_reduced_max_transfer();
        let mut sink = Staging::new();
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(FIFO_CAPACITY.get()),
        );
        fill_fifo(&mut iface, FILLED);
        // The payload is 1 byte larger than the max transfer size and larger
        // than the FIFO Space Remaining, and not larger than the SMBus cap or
        // the announced image size. The max transfer size refusal sets the
        // length write error and the FIFO Space Remaining refusal the general
        // error, so the protocol error shows which comparison ran first.
        let payload = [0u8; ONE_BYTE_ABOVE_REDUCED_MAX_TRANSFER];
        let status = iface.indirect_fifo_status();
        assert!(payload.len() as u64 > status.max_transfer_size().entry_count.size_in_bytes());
        assert!(payload.len() as u64 > status.space_remaining_bytes());
        assert!(payload.len() as u64 <= iface.indirect_fifo_ctrl().image_size().size_in_bytes());
        let status_before = indirect_fifo_status_bytes(&iface);

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &payload,
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::LengthWriteError);
        assert!(sink.staged_is_empty());
        assert_eq!(indirect_fifo_status_bytes(&iface), status_before);
    }

    #[test]
    fn an_indirect_fifo_data_write_that_is_not_a_multiple_of_the_entry_size_stages_every_byte_and_advances_the_indices_by_the_rounded_up_entries(
    ) {
        const ODD_BYTES: usize = FIFO_ENTRY_BYTES as usize + 1;
        let (mut iface, mut sink) = (recovery_mode_iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoCtrl,
            &announce(2),
        );

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::IndirectFifoData,
            &[0u8; ODD_BYTES],
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert_eq!(sink.staged_len(), ODD_BYTES);
        assert_eq!(iface.indirect_fifo_status().write_index(), 2);
        assert_eq!(iface.indirect_fifo_status().read_index(), 2);
    }

    #[test]
    fn an_indirect_fifo_data_read_sets_unsupported_command_and_fills_no_byte() {
        let mut iface = recovery_mode_iface();
        let mut resp = [0u8; SMBUS_MAX_DATA_PAYLOAD];

        let len = read(&mut iface, RecoveryCommand::IndirectFifoData, &mut resp);

        assert_eq!(len, None);
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::UnsupportedCommand
        );
    }

    #[test]
    fn a_device_id_read_returns_the_bytes_the_board_passed() {
        let mut iface = iface();
        let mut resp = [0u8; DEVICE_ID.len()];

        let len = read(&mut iface, RecoveryCommand::DeviceId, &mut resp);

        assert_eq!(len, Some(DEVICE_ID.len()));
        assert_eq!(&resp, DEVICE_ID);
    }

    #[test]
    fn a_resp_shorter_than_device_status_fills_no_byte_and_the_next_full_read_serves_the_general_protocol_error_in_place_of_the_earlier_error(
    ) {
        let (mut iface, mut sink) = (iface(), Staging::new());
        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::ProtCap,
            &[0u8; ProtCap::SIZE],
        );
        let mut short = [0u8; DeviceStatus::SIZE - 1];

        let len = read(&mut iface, RecoveryCommand::DeviceStatus, &mut short);

        assert_eq!(len, None);
        assert_eq!(short, [0u8; DeviceStatus::SIZE - 1]);
        assert_eq!(
            protocol_error(&mut iface),
            ProtocolError::GeneralProtocolError
        );
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
    }

    #[test]
    fn set_crc_error_makes_the_next_device_status_read_serve_the_crc_error_and_clear_it() {
        let mut iface = iface();

        iface.set_crc_error();

        assert_eq!(protocol_error(&mut iface), ProtocolError::CrcError);
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
    }

    #[test]
    fn set_length_write_error_makes_the_next_device_status_read_serve_the_length_write_error_and_clear_it(
    ) {
        let mut iface = iface();

        iface.set_length_write_error();

        assert_eq!(protocol_error(&mut iface), ProtocolError::LengthWriteError);
        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
    }

    #[test]
    fn a_recovery_ctrl_activate_write_is_stored_while_device_status_reads_device_healthy() {
        let (mut iface, mut sink) = (iface(), Staging::new());
        iface.set_device_state(ReportedState::DeviceHealthy);

        write(
            &mut iface,
            &mut sink,
            RecoveryCommand::RecoveryCtrl,
            &RecoveryCtrl::agent_write(
                IMAGE_CMS,
                RecoveryImageSelection::UseRecoveryImageFromCms,
                RecoveryImageActivation::ActivateRecoveryImage,
            ),
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert_eq!(
            iface.pending_activation(),
            Some(ActivationRequest {
                cms: IMAGE_CMS,
                selection: RecoveryImageSelection::UseRecoveryImageFromCms,
            })
        );
    }

    #[test]
    fn a_device_reset_write_of_forced_recovery_flashless_boot_is_stored_while_prot_cap_advertises_flashless_boot_and_refused_while_the_bit_reads_0(
    ) {
        let write_flashless = |capabilities: Capabilities| {
            let mut iface = recovery_mode_iface_with(capabilities);
            write_device_reset(
                &mut iface,
                DeviceResetControl::NoReset,
                ForcedRecovery::EnterFlashlessBootMode,
            );
            let error = protocol_error(&mut iface);
            (error, iface.forced_recovery())
        };

        assert_eq!(
            write_flashless(RESET_CAPABILITIES),
            (
                ProtocolError::NoProtocolError,
                ForcedRecovery::EnterFlashlessBootMode
            )
        );
        assert_eq!(
            write_flashless(RESET_CAPABILITIES.difference(Capabilities::FLASHLESS_BOOT)),
            (
                ProtocolError::UnsupportedParameter,
                ForcedRecovery::NoForcedRecovery
            )
        );
    }

    #[test]
    fn a_device_reset_write_of_forced_recovery_recovery_mode_is_stored_while_prot_cap_advertises_forced_recovery(
    ) {
        let mut iface = recovery_mode_iface_with(RESET_CAPABILITIES);

        write_device_reset(
            &mut iface,
            DeviceResetControl::NoReset,
            ForcedRecovery::EnterRecoveryMode,
        );

        assert_eq!(protocol_error(&mut iface), ProtocolError::NoProtocolError);
        assert_eq!(iface.forced_recovery(), ForcedRecovery::EnterRecoveryMode);
    }
}
