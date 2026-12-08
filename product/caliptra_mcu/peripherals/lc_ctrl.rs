// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Driver for the Caliptra-SS lifecycle controller (`lc_ctrl`).
//!
//! The controller reads the lifecycle state of the device and the number of
//! transitions that were tried from the OTP memory when it comes out of
//! reset. [`LcCtrl::state`] and [`LcCtrl::transition_count`] return them.
//!
//! [`LcCtrl::transition`] asks the controller to move the device to another
//! state. The driver claims the transition interface, which the controller
//! shares with its JTAG TAP, writes the target state and a token, and starts
//! the transition. The controller then works in this order (`lc_ctrl_fsm.sv`):
//!
//! 1. It writes the transition count, incremented by one, to the OTP memory.
//!    It does not go on if the count is at its largest value, 24.
//! 2. It checks that the device can go from its state to the target state
//!    (`TransTokenIdxMatrix` in `lc_ctrl_pkg.sv`).
//! 3. It hashes the token and compares the hash with the one that this
//!    transition needs. The hash is in the OTP memory, or it is a constant of
//!    the RTL.
//! 4. It writes the target state to the OTP memory.
//!
//! A transition that fails in step 2 or 3 has used up one count. After a
//! transition that the controller started, whether it failed or not, the
//! controller takes no other transition until it is reset. [`LcCtrl::state`]
//! returns [`Reported::PostTransition`], and [`LcCtrl::transition_count`]
//! returns `None`. The controller reads the target state from the OTP memory
//! at its next reset.
//!
//! A transition to [`State::Scrap`] or [`State::Rma`] needs the physical
//! presence input of the controller (`Allow_RMA_or_SCRAP_on_PPD`). Without
//! it, a transition to `Scrap` ends with [`Status::state_error`] and a
//! transition to `Rma` with [`Status::flash_rma_error`].
//!
//! The TAP can read the token registers while it holds the claim, and it can
//! take the claim when software does not hold it. The controller clears the
//! token registers only on reset, and it does not let software write them
//! after a transition has started. The driver keeps the claim after it has
//! started a transition, so the TAP cannot read the token before the reset.
//!
//! The driver writes 0 to `TRANSITION_CTRL` before a transition, so the
//! transition is not a volatile raw unlock, which would leave the OTP memory
//! as it is. A request for the external clock stays set until reset once the
//! TAP has made one, and the driver cannot clear it.
//!
//! The driver does not use the OTP vendor test registers or
//! `CLAIM_TRANSITION_IF_REGWEN`. It does not read the hardware revision, the
//! device ID, the manufacturing state or `LC_ID_STATE`.
//!
//! The emulator's model differs from the controller:
//!
//! - After a transition it reports the incremented transition count, and
//!   after one that succeeded it keeps the `READY` bit of the status register
//!   set.
//! - It takes fewer transitions than `TransTokenIdxMatrix` allows. From
//!   `Raw`, for example, it goes to `TestUnlocked0` and not to
//!   `TestUnlocked1`.

#![cfg_attr(not(test), no_std)]

use core::fmt;
use core::marker::PhantomData;
use core::mem::offset_of;

use caliptra_ss_registers::lc_ctrl;
use lc_ctrl::bits::Status as StatusReg;
use tock_registers::LocalRegisterCopy;
use veer_mmio::Register;
pub use veer_mmio::{Mmio, MmioBlock};

/// Status reads that one transition may take.
pub const TRANSITION_POLLS: u32 = 1_000_000;

/// The value of `CLAIM_TRANSITION_IF` that claims the transition interface
/// (`MuBi8True`).
const CLAIMED: u32 = 0x96;

/// The low bit of `TRANSITION_CMD`, which starts a transition.
const START: u32 = 1;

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
    /// `CLAIM_TRANSITION_IF`. A write of `MuBi8True` claims the transition
    /// interface for software unless the TAP holds it.
    ClaimTransitionIf,
    /// `TRANSITION_CMD`. A write of 1 starts a transition.
    TransitionCmd,
    /// `TRANSITION_CTRL`: the requests for the external clock and for a
    /// volatile raw unlock.
    TransitionCtrl,
    /// `TRANSITION_TOKEN_0`: bits 31 to 0 of the token.
    TransitionToken0,
    /// `TRANSITION_TOKEN_1`: bits 63 to 32 of the token.
    TransitionToken1,
    /// `TRANSITION_TOKEN_2`: bits 95 to 64 of the token.
    TransitionToken2,
    /// `TRANSITION_TOKEN_3`: bits 127 to 96 of the token.
    TransitionToken3,
    /// `TRANSITION_TARGET`: six copies of the target state.
    TransitionTarget,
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
            Reg::ClaimTransitionIf => offset_of!(LcCtrl, claim_transition_if),
            Reg::TransitionCmd => offset_of!(LcCtrl, transition_cmd),
            Reg::TransitionCtrl => offset_of!(LcCtrl, transition_ctrl),
            Reg::TransitionToken0 => offset_of!(LcCtrl, transition_token_0),
            Reg::TransitionToken1 => offset_of!(LcCtrl, transition_token_1),
            Reg::TransitionToken2 => offset_of!(LcCtrl, transition_token_2),
            Reg::TransitionToken3 => offset_of!(LcCtrl, transition_token_3),
            Reg::TransitionTarget => offset_of!(LcCtrl, transition_target),
            Reg::LcState => offset_of!(LcCtrl, lc_state),
            Reg::LcTransitionCnt => offset_of!(LcCtrl, lc_transition_cnt),
        }
    }
}

impl Register for Reg {
    fn offset(self) -> usize {
        Reg::offset(self)
    }
}

/// The token registers, from the low word of the token to the high word.
const TOKEN_REGS: [Reg; 4] = [
    Reg::TransitionToken0,
    Reg::TransitionToken1,
    Reg::TransitionToken2,
    Reg::TransitionToken3,
];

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

/// A token for a transition: 128 bits, with the least significant word
/// first.
///
/// `Debug` does not print the token, and the type has no comparison.
#[derive(Clone)]
pub struct Token([u32; 4]);

impl Token {
    /// The token of a transition that needs no token. The controller checks
    /// that the token registers hold it.
    pub const ZERO: Token = Token([0; 4]);

    /// `words[0]` holds bits 31 to 0 of the token.
    pub const fn new(words: [u32; 4]) -> Self {
        Self(words)
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The controller is not initialized, is in [`State::Scrap`], has
    /// started a transition since its last reset, or reports an error. The
    /// driver wrote no register. The status is the one that the driver read.
    NotReady(Status),
    /// The driver could not claim the transition interface: the TAP holds
    /// it, or `CLAIM_TRANSITION_IF_REGWEN` is clear. No transition started.
    Claim,
    /// The controller started the transition and reported neither success
    /// nor an error in time. The transition may still end either way.
    Timeout,
    /// The controller started the transition and ended it with an error. The
    /// status holds the error bits.
    Failed(Status),
}

/// The lifecycle controller.
pub struct LcCtrl<M: Mmio<Reg> = MmioBlock<Reg>> {
    mmio: M,
    // !Send + !Sync: exclusive ownership of one physical peripheral
    _not_send_sync: PhantomData<*mut ()>,
}

impl LcCtrl<MmioBlock<Reg>> {
    /// `base` is the address of the controller's registers (`lc_offset` in
    /// the caliptra-mcu-sw memory map).
    ///
    /// # Safety
    ///
    /// The `lc_ctrl` register block must be at `base` and stay mapped for
    /// the caller, and no other code on the MCU may use the transition
    /// interface.
    pub const unsafe fn new(base: usize) -> Self {
        // SAFETY: the caller guarantees that the block is mapped and that
        // nothing else on the MCU uses the transition registers. A read of
        // one of the other registers in `Reg` has no effect on the
        // controller.
        Self::with_mmio(unsafe { MmioBlock::new(base) })
    }
}

impl<M: Mmio<Reg>> LcCtrl<M> {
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

    /// Moves the device to the state `target`. The new state takes effect
    /// when the controller is reset. The function returns when the
    /// controller has written the state to the OTP memory.
    ///
    /// The change is permanent: the OTP memory cannot go back to an earlier
    /// state or count. See the module documentation for what the controller
    /// checks and in which order.
    ///
    /// `token` is the token that the transition from the current state to
    /// `target` needs, or [`Token::ZERO`] if it needs none.
    ///
    /// The driver holds the claim of the transition interface from the time
    /// it starts a transition until the controller is reset.
    ///
    /// # Errors
    ///
    /// - [`Error::NotReady`] and [`Error::Claim`]: no transition started, and
    ///   the OTP memory is unchanged. After `Claim`, a later call can succeed
    ///   if the TAP has released the transition interface.
    /// - [`Error::Failed`]: the transition did not take place. The controller
    ///   writes the incremented transition count to the OTP memory before it
    ///   checks the target and the token, so a failure with
    ///   [`Status::transition_error`], [`Status::token_error`] or
    ///   [`Status::flash_rma_error`] has used up one count.
    /// - [`Error::Timeout`]: the driver read the status [`TRANSITION_POLLS`]
    ///   times without a result. [`status`](Self::status) shows the result
    ///   when the controller has one.
    ///
    /// After `Failed` and `Timeout`, every call returns `NotReady` until the
    /// controller is reset. In [`State::Scrap`] every call returns
    /// `NotReady`. A `NotReady` from a controller that is not initialized
    /// goes away without a reset. The status in `NotReady` shows the cause.
    pub fn transition(&mut self, target: State, token: &Token) -> Result<(), Error> {
        let status = self.status();
        if !status.initialized()
            || !status.ready()
            || status.transition_successful()
            || status.errors() != 0
        {
            return Err(Error::NotReady(status));
        }
        self.mmio.write(Reg::ClaimTransitionIf, CLAIMED);
        if self.mmio.read(Reg::ClaimTransitionIf) & 0xff != CLAIMED {
            return Err(Error::Claim);
        }
        self.mmio.write(Reg::TransitionCtrl, 0);
        self.mmio
            .write(Reg::TransitionTarget, replicate(u32::from(target.index())));
        for (reg, word) in TOKEN_REGS.into_iter().zip(token.0) {
            self.mmio.write(reg, word);
        }
        self.mmio.write(Reg::TransitionCmd, START);
        for _ in 0..TRANSITION_POLLS {
            let status = self.status();
            if status.transition_successful() {
                return Ok(());
            }
            if status.errors() != 0 {
                return Err(Error::Failed(status));
            }
            core::hint::spin_loop();
        }
        Err(Error::Timeout)
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;

    use super::*;

    const MUBI8_FALSE: u32 = 0x69;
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

    /// Status reads for which the model works on a transition.
    const BUSY_READS: u32 = 3;

    const TOKEN: [u32; 4] = [0x1111_1111, 0x2222_2222, 0x3333_3333, 0x4444_4444];

    /// The registers of `lc_ctrl.sv` and the transition FSM of
    /// `lc_ctrl_fsm.sv`, for a device that can make one transition.
    struct Model {
        /// The state and the count that the controller read from the OTP
        /// memory.
        state: u32,
        count: u32,
        /// The state and the count in the OTP memory.
        otp_state: u32,
        otp_count: u32,
        initialized: bool,
        /// The FSM is in its idle state.
        idle: bool,
        /// The status bits of a transition and of errors.
        result: u32,
        /// The result of the transition that runs, and the status reads
        /// until the status shows it.
        pending: Option<(u32, u32)>,
        /// `CLAIM_TRANSITION_IF` as software reads it.
        claim: u32,
        tap_claimed: bool,
        target: u32,
        token: [u32; 4],
        /// The target and the token of the transition that the device can
        /// make.
        allowed: (u32, [u32; 4]),
        /// The controller does not end a transition.
        hangs: bool,
        /// A value for `LC_STATE` in place of the one of the controller.
        lc_state: Option<u32>,
        writes: Vec<(Reg, u32)>,
    }

    struct FakeLc(RefCell<Model>);

    impl FakeLc {
        /// A device in `state` with `count` transitions tried, which can go
        /// to `target` with `token`.
        fn new(state: State, count: u32, target: State, token: [u32; 4]) -> Self {
            let state = u32::from(state.index());
            Self(RefCell::new(Model {
                state,
                count,
                otp_state: state,
                otp_count: count,
                initialized: true,
                idle: true,
                result: 0,
                pending: None,
                claim: MUBI8_FALSE,
                tap_claimed: false,
                target: 0,
                token: [0; 4],
                allowed: (u32::from(target.index()), token),
                hangs: false,
                lc_state: None,
                writes: Vec::new(),
            }))
        }

        /// A device in `Dev` that can go to `Prod` with [`TOKEN`].
        fn dev() -> Self {
            Self::new(State::Dev, 5, State::Prod, TOKEN)
        }
    }

    impl Model {
        fn start(&mut self) {
            self.idle = false;
            if self.hangs {
                return;
            }
            let scrap = replicate(u32::from(State::Scrap.index()));
            let result = if self.count == MAX_COUNT && self.target != scrap {
                COUNT_ERROR
            } else {
                self.otp_count = (self.count + 1).min(MAX_COUNT);
                if self.target != replicate(self.allowed.0) {
                    TRANSITION_ERROR
                } else if self.token != self.allowed.1 {
                    TOKEN_ERROR
                } else {
                    self.otp_state = self.allowed.0;
                    SUCCESSFUL
                }
            };
            self.pending = Some((result, BUSY_READS));
        }
    }

    impl Mmio<Reg> for FakeLc {
        fn read(&self, reg: Reg) -> u32 {
            let mut m = self.0.borrow_mut();
            match reg {
                Reg::Status => {
                    if let Some((result, reads)) = m.pending {
                        if reads == 0 {
                            m.result |= result;
                            m.pending = None;
                        } else {
                            m.pending = Some((result, reads - 1));
                        }
                    }
                    let mut status = m.result;
                    if m.initialized {
                        status |= INITIALIZED;
                    }
                    if m.idle {
                        status |= READY;
                    }
                    status
                }
                Reg::ClaimTransitionIf => m.claim,
                Reg::LcState => match m.lc_state {
                    Some(value) => value,
                    None if !m.initialized => replicate(INVALID),
                    None if !m.idle => replicate(POST_TRANSITION),
                    None => replicate(m.state),
                },
                Reg::LcTransitionCnt => {
                    if m.initialized && m.idle {
                        m.count
                    } else {
                        31
                    }
                }
                // Software reads these registers only while it holds the
                // claim, and the driver does not read them.
                _ => 0,
            }
        }

        fn write(&mut self, reg: Reg, value: u32) {
            let mut m = self.0.borrow_mut();
            m.writes.push((reg, value));
            if reg == Reg::ClaimTransitionIf {
                if !m.tap_claimed {
                    m.claim = value & 0xff;
                }
                return;
            }
            // `TRANSITION_REGWEN`.
            if m.claim != CLAIMED || !m.idle {
                return;
            }
            match reg {
                Reg::TransitionTarget => m.target = value,
                Reg::TransitionToken0 => m.token[0] = value,
                Reg::TransitionToken1 => m.token[1] = value,
                Reg::TransitionToken2 => m.token[2] = value,
                Reg::TransitionToken3 => m.token[3] = value,
                Reg::TransitionCmd if value & START != 0 => m.start(),
                _ => {}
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
        assert_eq!(Reg::ClaimTransitionIf.offset(), 0xc);
        assert_eq!(Reg::TransitionCmd.offset(), 0x14);
        assert_eq!(Reg::TransitionCtrl.offset(), 0x18);
        for (i, reg) in TOKEN_REGS.into_iter().enumerate() {
            assert_eq!(reg.offset(), 0x1c + 4 * i);
        }
        assert_eq!(Reg::TransitionTarget.offset(), 0x2c);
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

        let lc = driver(FakeLc::new(State::Raw, 0, State::TestUnlocked0, TOKEN));
        assert_eq!(lc.state(), Reported::State(State::Raw));
        assert_eq!(lc.transition_count(), Some(0));

        let lc = driver(FakeLc::new(State::Prod, 24, State::Scrap, [0; 4]));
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

    #[test]
    fn a_transition_writes_the_target_and_the_token_and_starts() {
        let mut lc = driver(FakeLc::dev());
        assert_eq!(lc.transition(State::Prod, &Token::new(TOKEN)), Ok(()));
        assert_eq!(
            lc.mmio.0.borrow().writes,
            [
                (Reg::ClaimTransitionIf, CLAIMED),
                (Reg::TransitionCtrl, 0),
                (Reg::TransitionTarget, replicate(17)),
                (Reg::TransitionToken0, TOKEN[0]),
                (Reg::TransitionToken1, TOKEN[1]),
                (Reg::TransitionToken2, TOKEN[2]),
                (Reg::TransitionToken3, TOKEN[3]),
                (Reg::TransitionCmd, START),
            ]
        );
        let m = lc.mmio.0.borrow();
        assert_eq!((m.otp_state, m.otp_count), (17, 6));
    }

    #[test]
    fn after_a_transition_the_controller_is_in_post_transition() {
        let mut lc = driver(FakeLc::dev());
        assert_eq!(lc.transition(State::Prod, &Token::new(TOKEN)), Ok(()));
        let status = lc.status();
        assert!(status.transition_successful());
        assert!(!status.ready());
        assert_eq!(lc.state(), Reported::PostTransition);
        assert_eq!(lc.transition_count(), None);
        // The driver keeps the claim, so the TAP cannot read the token.
        assert_eq!(lc.mmio.0.borrow().claim, CLAIMED);

        lc.mmio.0.borrow_mut().writes.clear();
        assert_eq!(
            lc.transition(State::ProdEnd, &Token::ZERO),
            Err(Error::NotReady(status))
        );
        assert!(lc.mmio.0.borrow().writes.is_empty());
    }

    #[test]
    fn a_transition_without_a_token_takes_the_zero_token() {
        let mut lc = driver(FakeLc::new(State::Prod, 3, State::Scrap, [0; 4]));
        assert_eq!(lc.transition(State::Scrap, &Token::ZERO), Ok(()));
        assert_eq!(lc.mmio.0.borrow().token, [0; 4]);

        let mut lc = driver(FakeLc::new(State::Prod, 3, State::Scrap, [0; 4]));
        let Err(Error::Failed(status)) = lc.transition(State::Scrap, &Token::new(TOKEN)) else {
            panic!("a transition without a token took a token");
        };
        assert!(status.token_error());
    }

    #[test]
    fn does_not_start_a_transition_when_the_controller_is_not_ready() {
        let not_ready: [fn(&mut Model); 4] = [
            |m| m.initialized = false,
            |m| m.idle = false,
            |m| m.result = SUCCESSFUL,
            |m| m.result = OTP_PARTITION_ERROR,
        ];
        for set in not_ready {
            let fake = FakeLc::dev();
            set(&mut fake.0.borrow_mut());
            let mut lc = driver(fake);
            let status = lc.status();
            assert_eq!(
                lc.transition(State::Prod, &Token::new(TOKEN)),
                Err(Error::NotReady(status))
            );
            let m = lc.mmio.0.borrow();
            assert!(m.writes.is_empty());
            assert_eq!((m.otp_state, m.otp_count), (16, 5));
        }
    }

    #[test]
    fn does_not_start_a_transition_when_the_tap_holds_the_claim() {
        let fake = FakeLc::dev();
        fake.0.borrow_mut().tap_claimed = true;
        let mut lc = driver(fake);
        assert_eq!(
            lc.transition(State::Prod, &Token::new(TOKEN)),
            Err(Error::Claim)
        );
        {
            let m = lc.mmio.0.borrow();
            assert_eq!(m.writes, [(Reg::ClaimTransitionIf, CLAIMED)]);
            assert_eq!((m.otp_state, m.otp_count), (16, 5));
        }

        // The TAP has released the transition interface.
        lc.mmio.0.borrow_mut().tap_claimed = false;
        assert_eq!(lc.transition(State::Prod, &Token::new(TOKEN)), Ok(()));
    }

    #[test]
    fn a_wrong_token_fails_the_transition_and_uses_a_count() {
        let mut lc = driver(FakeLc::dev());
        let mut token = TOKEN;
        token.swap(0, 3);
        let Err(Error::Failed(status)) = lc.transition(State::Prod, &Token::new(token)) else {
            panic!("the transition did not fail");
        };
        assert!(status.token_error());
        assert_eq!(status.errors(), TOKEN_ERROR);
        assert!(!status.transition_successful());
        let m = lc.mmio.0.borrow();
        assert_eq!((m.otp_state, m.otp_count), (16, 6));
        drop(m);
        assert_eq!(lc.state(), Reported::PostTransition);
        let status = lc.status();
        assert!(status.token_error());
        assert_eq!(
            lc.transition(State::Prod, &Token::new(TOKEN)),
            Err(Error::NotReady(status))
        );
    }

    #[test]
    fn a_target_that_the_state_cannot_reach_fails_the_transition() {
        let mut lc = driver(FakeLc::dev());
        let Err(Error::Failed(status)) = lc.transition(State::Raw, &Token::ZERO) else {
            panic!("the transition did not fail");
        };
        assert!(status.transition_error());
        let m = lc.mmio.0.borrow();
        assert_eq!((m.otp_state, m.otp_count), (16, 6));
    }

    #[test]
    fn a_full_count_fails_the_transition() {
        let mut lc = driver(FakeLc::new(State::Dev, 24, State::Prod, TOKEN));
        let Err(Error::Failed(status)) = lc.transition(State::Prod, &Token::new(TOKEN)) else {
            panic!("the transition did not fail");
        };
        assert!(status.transition_count_error());
        let m = lc.mmio.0.borrow();
        assert_eq!((m.otp_state, m.otp_count), (16, 24));
    }

    #[test]
    fn a_transition_that_does_not_end_times_out() {
        let fake = FakeLc::dev();
        fake.0.borrow_mut().hangs = true;
        let mut lc = driver(fake);
        assert_eq!(
            lc.transition(State::Prod, &Token::new(TOKEN)),
            Err(Error::Timeout)
        );
        assert_eq!(lc.mmio.0.borrow().claim, CLAIMED);
        let status = lc.status();
        assert!(!status.ready());
        assert_eq!(
            lc.transition(State::Prod, &Token::new(TOKEN)),
            Err(Error::NotReady(status))
        );
    }

    #[test]
    fn debug_does_not_print_a_token() {
        let text = format!("{:?}", Token::new(TOKEN));
        assert_eq!(text, "Token(..)");
    }
}
