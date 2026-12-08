// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Driver for the Caliptra-SS lifecycle controller (`lc_ctrl`).
//!
//! The controller reads the lifecycle state of the device and the number of
//! transitions that were tried from the OTP memory when it comes out of
//! reset. [`LcCtrl::state`] and [`LcCtrl::transition_count`] return them.
//!
//! The driver does not start a transition. It does not read the hardware
//! revision, the device ID, the manufacturing state or `LC_ID_STATE`.

#![cfg_attr(not(test), no_std)]

use core::marker::PhantomData;
use core::mem::offset_of;
use core::ptr::with_exposed_provenance;

use caliptra_ss_registers::lc_ctrl;
use lc_ctrl::bits::Status as StatusReg;
use tock_registers::LocalRegisterCopy;

/// Bits of one copy of a state in `LC_STATE` and `TRANSITION_TARGET`.
const STATE_BITS: u32 = 5;

/// Copies of the state in `LC_STATE` and `TRANSITION_TARGET`.
const STATE_COPIES: u32 = 6;

/// The largest transition count.
const MAX_COUNT: u32 = 24;

/// The error bits of the status register.
const STATUS_ERRORS: u32 = 0xff0;

/// The `lc_ctrl` registers this driver uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reg {
    /// `STATUS`.
    Status,
    /// `LC_STATE`: six copies of the state.
    LcState,
    /// `LC_TRANSITION_CNT`.
    LcTransitionCnt,
}

impl Reg {
    /// Byte offset of the register from the base of the controller's
    /// registers.
    pub const fn offset(self) -> usize {
        use lc_ctrl::regs::LcCtrl;
        match self {
            Reg::Status => offset_of!(LcCtrl, status),
            Reg::LcState => offset_of!(LcCtrl, lc_state),
            Reg::LcTransitionCnt => offset_of!(LcCtrl, lc_transition_cnt),
        }
    }
}

/// Access to the `lc_ctrl` registers. The driver is generic over this trait
/// so that host tests can use a model in place of the hardware.
pub trait Mmio {
    fn read(&self, reg: Reg) -> u32;
}

/// The controller's memory-mapped registers.
pub struct MmioBlock {
    base: usize,
}

impl MmioBlock {
    /// # Safety
    ///
    /// `base` must be the address of the `lc_ctrl` register block. The block
    /// must be mapped for the caller.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }
}

impl Mmio for MmioBlock {
    fn read(&self, reg: Reg) -> u32 {
        let addr = self.base.wrapping_add(reg.offset());
        // SAFETY: every `Reg` is the offset of a register inside the block that
        // the caller of `new` guaranteed is mapped.
        unsafe { with_exposed_provenance::<u32>(addr).read_volatile() }
    }
}

/// A lifecycle state that the OTP memory can hold. The discriminant is the
/// number of the state in `LC_STATE` and `TRANSITION_TARGET`
/// (`dec_lc_state_e` in `lc_ctrl_state_pkg.sv`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum State {
    Raw = 0,
    TestUnlocked0 = 1,
    TestLocked0 = 2,
    TestUnlocked1 = 3,
    TestLocked1 = 4,
    TestUnlocked2 = 5,
    TestLocked2 = 6,
    TestUnlocked3 = 7,
    TestLocked3 = 8,
    TestUnlocked4 = 9,
    TestLocked4 = 10,
    TestUnlocked5 = 11,
    TestLocked5 = 12,
    TestUnlocked6 = 13,
    TestLocked6 = 14,
    TestUnlocked7 = 15,
    Dev = 16,
    Prod = 17,
    ProdEnd = 18,
    Rma = 19,
    Scrap = 20,
}

impl State {
    /// The states in the order of their numbers.
    const ALL: [State; 21] = [
        State::Raw,
        State::TestUnlocked0,
        State::TestLocked0,
        State::TestUnlocked1,
        State::TestLocked1,
        State::TestUnlocked2,
        State::TestLocked2,
        State::TestUnlocked3,
        State::TestLocked3,
        State::TestUnlocked4,
        State::TestLocked4,
        State::TestUnlocked5,
        State::TestLocked5,
        State::TestUnlocked6,
        State::TestLocked6,
        State::TestUnlocked7,
        State::Dev,
        State::Prod,
        State::ProdEnd,
        State::Rma,
        State::Scrap,
    ];

    /// The number of the state in the registers.
    pub const fn index(self) -> u8 {
        self as u8
    }

    fn from_index(index: u32) -> Option<Self> {
        let index = usize::try_from(index).ok()?;
        Self::ALL.get(index).copied()
    }
}

/// What the controller reports as the lifecycle state.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reported {
    /// The state that the controller read from the OTP memory.
    State(State),
    /// The controller has started a transition since its last reset.
    PostTransition,
    /// The controller has received an escalation.
    Escalate,
    /// The controller found its state invalid, or the copies of the state in
    /// `LC_STATE` differ or hold a number that is no state.
    Invalid,
}

/// The value of `LC_STATE` or `TRANSITION_TARGET` for the state with the
/// number `index`.
fn replicate(index: u32) -> u32 {
    let mut value = 0;
    for copy in 0..STATE_COPIES {
        value |= index << (copy * STATE_BITS);
    }
    value
}

/// A copy of the status register.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Status(u32);

impl Status {
    /// The register value.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether the controller has read the state from the OTP memory.
    pub fn initialized(self) -> bool {
        self.reg().is_set(StatusReg::Initialized)
    }

    /// Whether the controller takes a transition. It does not in
    /// [`State::Scrap`] or after it has started one.
    pub fn ready(self) -> bool {
        self.reg().is_set(StatusReg::Ready)
    }

    /// Whether a transition since the last reset succeeded.
    pub fn transition_successful(self) -> bool {
        self.reg().is_set(StatusReg::TransitionSuccessful)
    }

    /// The error bits. 0 if the controller reports no error. The controller
    /// keeps an error bit until it is reset.
    pub const fn errors(self) -> u32 {
        self.0 & STATUS_ERRORS
    }

    /// The transition count is at its largest value, so the controller takes
    /// no transition other than one to [`State::Scrap`].
    pub fn transition_count_error(self) -> bool {
        self.reg().is_set(StatusReg::TransitionCountError)
    }

    /// The device cannot go from its state to the target state.
    pub fn transition_error(self) -> bool {
        self.reg().is_set(StatusReg::TransitionError)
    }

    /// The token is not the one that the transition needs.
    pub fn token_error(self) -> bool {
        self.reg().is_set(StatusReg::TokenError)
    }

    /// The handshake for a transition to [`State::Rma`] failed.
    pub fn flash_rma_error(self) -> bool {
        self.reg().is_set(StatusReg::FlashRmaError)
    }

    /// A write to the OTP memory failed.
    pub fn otp_error(self) -> bool {
        self.reg().is_set(StatusReg::OtpError)
    }

    /// The controller found its state invalid.
    pub fn state_error(self) -> bool {
        self.reg().is_set(StatusReg::StateError)
    }

    /// The controller found a bus integrity error.
    pub fn bus_integrity_error(self) -> bool {
        self.reg().is_set(StatusReg::BusIntegError)
    }

    /// The OTP controller reports an error in the lifecycle partition.
    pub fn otp_partition_error(self) -> bool {
        self.reg().is_set(StatusReg::OtpPartitionError)
    }

    fn reg(self) -> LocalRegisterCopy<u32, StatusReg::Register> {
        LocalRegisterCopy::new(self.0)
    }
}

/// The lifecycle controller.
pub struct LcCtrl<M: Mmio = MmioBlock> {
    mmio: M,
    // !Send + !Sync: exclusive ownership of one physical peripheral
    _not_send_sync: PhantomData<*mut ()>,
}

impl LcCtrl<MmioBlock> {
    /// `base` is the address of the controller's registers (`lc_offset` in
    /// the caliptra-mcu-sw memory map).
    ///
    /// # Safety
    ///
    /// The `lc_ctrl` register block must be at `base` and stay mapped for
    /// the caller.
    pub const unsafe fn new(base: usize) -> Self {
        // SAFETY: the caller guarantees that the block is mapped.
        Self::with_mmio(unsafe { MmioBlock::new(base) })
    }
}

impl<M: Mmio> LcCtrl<M> {
    /// Constructs the driver over `mmio`.
    pub const fn with_mmio(mmio: M) -> Self {
        Self {
            mmio,
            _not_send_sync: PhantomData,
        }
    }

    /// Reads the status register.
    pub fn status(&self) -> Status {
        Status(self.mmio.read(Reg::Status))
    }

    /// Reads the lifecycle state.
    ///
    /// The value is valid once [`Status::initialized`] is set. Before that
    /// the controller reports [`Reported::Invalid`].
    pub fn state(&self) -> Reported {
        let value = self.mmio.read(Reg::LcState) & replicate((1 << STATE_BITS) - 1);
        let index = value & ((1 << STATE_BITS) - 1);
        if replicate(index) != value {
            return Reported::Invalid;
        }
        match (State::from_index(index), index) {
            (Some(state), _) => Reported::State(state),
            (None, 21) => Reported::PostTransition,
            (None, 22) => Reported::Escalate,
            (None, _) => Reported::Invalid,
        }
    }

    /// Reads the number of transitions that were tried, 0 to 24.
    ///
    /// Returns `None` if the controller reports no count. It reports one
    /// while [`state`](Self::state) returns a [`Reported::State`] other than
    /// [`State::Scrap`].
    pub fn transition_count(&self) -> Option<u8> {
        let count = self.mmio.read(Reg::LcTransitionCnt) & ((1 << STATE_BITS) - 1);
        if count > MAX_COUNT {
            return None;
        }
        u8::try_from(count).ok()
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;

    use super::*;

    const POST_TRANSITION: u32 = 21;
    const ESCALATE: u32 = 22;
    const INVALID: u32 = 23;

    const INITIALIZED: u32 = 1 << 0;
    const READY: u32 = 1 << 1;
    const SUCCESSFUL: u32 = 1 << 3;
    const COUNT_ERROR: u32 = 1 << 4;
    const TRANSITION_ERROR: u32 = 1 << 5;
    const TOKEN_ERROR: u32 = 1 << 6;
    const FLASH_RMA_ERROR: u32 = 1 << 7;
    const OTP_ERROR: u32 = 1 << 8;
    const STATE_ERROR: u32 = 1 << 9;
    const BUS_INTEGRITY_ERROR: u32 = 1 << 10;
    const OTP_PARTITION_ERROR: u32 = 1 << 11;

    /// The registers of `lc_ctrl.sv` that the driver reads.
    struct Model {
        /// The state and the count that the controller read from the OTP
        /// memory.
        state: u32,
        count: u32,
        initialized: bool,
        /// A value for `LC_STATE` in place of the one of the controller.
        lc_state: Option<u32>,
    }

    struct FakeLc(RefCell<Model>);

    impl FakeLc {
        /// A device in `state` with `count` transitions tried.
        fn new(state: State, count: u32) -> Self {
            Self(RefCell::new(Model {
                state: u32::from(state.index()),
                count,
                initialized: true,
                lc_state: None,
            }))
        }

        /// A device in `Dev`.
        fn dev() -> Self {
            Self::new(State::Dev, 5)
        }
    }

    impl Mmio for FakeLc {
        fn read(&self, reg: Reg) -> u32 {
            let m = self.0.borrow();
            match reg {
                Reg::Status if m.initialized => INITIALIZED | READY,
                Reg::Status => 0,
                Reg::LcState => match m.lc_state {
                    Some(value) => value,
                    None if !m.initialized => replicate(INVALID),
                    None => replicate(m.state),
                },
                Reg::LcTransitionCnt if m.initialized => m.count,
                Reg::LcTransitionCnt => 31,
            }
        }
    }

    fn driver(fake: FakeLc) -> LcCtrl<FakeLc> {
        LcCtrl::with_mmio(fake)
    }

    fn with_lc_state(value: u32) -> LcCtrl<FakeLc> {
        let fake = FakeLc::dev();
        fake.0.borrow_mut().lc_state = Some(value);
        driver(fake)
    }

    #[test]
    fn register_offsets_match_the_generated_block() {
        assert_eq!(Reg::Status.offset(), 0x4);
        assert_eq!(Reg::LcState.offset(), 0x38);
        assert_eq!(Reg::LcTransitionCnt.offset(), 0x3c);
    }

    #[test]
    fn replicates_a_state_six_times() {
        assert_eq!(replicate(0), 0);
        assert_eq!(replicate(1), 0x0210_8421);
        assert_eq!(replicate(20), 0x294a_5294);
        assert_eq!(replicate(31), 0x3fff_ffff);
    }

    #[test]
    fn reads_each_state() {
        for (index, state) in State::ALL.into_iter().enumerate() {
            assert_eq!(usize::from(state.index()), index);
            let lc = with_lc_state(replicate(index as u32));
            assert_eq!(lc.state(), Reported::State(state));
        }
        assert_eq!(
            with_lc_state(replicate(POST_TRANSITION)).state(),
            Reported::PostTransition
        );
        assert_eq!(
            with_lc_state(replicate(ESCALATE)).state(),
            Reported::Escalate
        );
        for index in INVALID..32 {
            assert_eq!(with_lc_state(replicate(index)).state(), Reported::Invalid);
        }
        // The two bits above the copies are not part of the state.
        assert_eq!(
            with_lc_state(replicate(17) | 0xc000_0000).state(),
            Reported::State(State::Prod)
        );
    }

    #[test]
    fn a_state_whose_copies_differ_is_invalid() {
        for copy in 0..STATE_COPIES {
            let value = replicate(17) ^ (1 << (copy * STATE_BITS));
            assert_eq!(with_lc_state(value).state(), Reported::Invalid);
        }
    }

    #[test]
    fn reads_the_state_and_the_count_of_the_device() {
        let lc = driver(FakeLc::dev());
        assert_eq!(lc.state(), Reported::State(State::Dev));
        assert_eq!(lc.transition_count(), Some(5));

        let lc = driver(FakeLc::new(State::Raw, 0));
        assert_eq!(lc.state(), Reported::State(State::Raw));
        assert_eq!(lc.transition_count(), Some(0));

        let lc = driver(FakeLc::new(State::Prod, 24));
        assert_eq!(lc.transition_count(), Some(24));
    }

    #[test]
    fn reports_no_state_and_no_count_before_initialization() {
        let fake = FakeLc::dev();
        fake.0.borrow_mut().initialized = false;
        let lc = driver(fake);
        assert!(!lc.status().initialized());
        assert_eq!(lc.state(), Reported::Invalid);
        assert_eq!(lc.transition_count(), None);
    }

    #[test]
    fn status_reports_each_bit() {
        let status = |bits| Status(bits);
        assert!(status(INITIALIZED).initialized());
        assert!(status(READY).ready());
        assert!(status(SUCCESSFUL).transition_successful());
        assert_eq!(status(INITIALIZED | READY | SUCCESSFUL).errors(), 0);
        assert!(status(COUNT_ERROR).transition_count_error());
        assert!(status(TRANSITION_ERROR).transition_error());
        assert!(status(TOKEN_ERROR).token_error());
        assert!(status(FLASH_RMA_ERROR).flash_rma_error());
        assert!(status(OTP_ERROR).otp_error());
        assert!(status(STATE_ERROR).state_error());
        assert!(status(BUS_INTEGRITY_ERROR).bus_integrity_error());
        assert!(status(OTP_PARTITION_ERROR).otp_partition_error());
        for bit in 4..12 {
            assert_eq!(status(1 << bit).errors(), 1 << bit);
        }
        assert_eq!(status(0x1234).bits(), 0x1234);
    }
}
