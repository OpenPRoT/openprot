// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! HAL-backed [`FlashGuard`]: arm one SPI filter from the orchestrator's
//! rules.
//!
//! This is the only code that knows a filter has opcode slots, privilege
//! tables and lock bits. The reducer says "arm" and "tampered"; the board
//! table says which filter, which opcodes, what to lock and how to react;
//! this adapter turns the one into the other through the `hal_spi_filter`
//! traits. Design: `docs/src/design/orchestrator/orchestrator-platform.md`,
//! section "Flash guarding".

use hal_spi_filter::{
    Action, BusIsolation, Error as FilterError, ErrorKind, FlashAddress, FlashOp, Lockable, Opcode,
    OpcodeRules, RegionRules, Span, ViolationReport,
};
use orchestrator_capabilities::{FlashGuard, GuardRules, Owner, Violation};

/// Everything chip- and board-specific the adapter needs, declared by the
/// board's composition code from its device table.
///
/// The four fields the generic adapter cannot name itself: which `Mode` means
/// "filtering" on this chip, which bus `Connection` means the root of trust
/// and which the device, which lock `Target`s the board's lock policy maps
/// to, and how this chip's violation record reads as the capability's
/// [`Violation`].
pub struct GuardWiring<F>
where
    F: OpcodeRules + BusIsolation + ViolationReport + Lockable,
    F::Target: 'static,
{
    /// Opcodes the device may issue. A property of the flash part.
    pub opcodes: &'static [Opcode],
    /// The mode in which the chip enforces the programmed rules.
    pub filtering: F::Mode,
    /// The connection on which the root of trust's own controller drives
    /// the flash.
    pub rot: F::Connection,
    /// The connection on which the guarded device drives the flash.
    pub device: F::Connection,
    /// What to freeze after the rules are in force. The board maps its
    /// `FilterLockPolicy` onto this chip's targets.
    pub locks: &'static [F::Target],
    /// Whether `locks` freezes the region tables too. If so, the first arm
    /// is final: later arms must present the same rules or fail.
    pub locks_freeze_regions: bool,
    /// Reads one chip-specific violation record as a [`Violation`]; `None`
    /// drops a record the orchestrator has no use for (a decode error, a
    /// chip housekeeping flag).
    pub map_violation: fn(F::Violation) -> Option<Violation>,
}

/// Why the adapter could not arm, connect or read the filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardError<E> {
    /// The filter reported an error; `kind()` says which.
    Filter(E),
    /// A span ends before it starts.
    BadSpan,
    /// The chip cannot express this span (alignment, size or reach).
    UnsupportedRegion,
    /// The chip has no rules for this kind of access.
    UnsupportedOp,
    /// The region tables are frozen and the new rules differ from the ones
    /// they hold.
    RulesLocked,
    /// A rule or lock did not read back as written.
    ReadBackMismatch,
    /// The flash was to be handed to the device before the guard was armed, or
    /// after an arm that failed once programming had begun.
    NotArmed,
}

impl<E: FilterError> GuardError<E> {
    /// The filter's failure category, where the filter was the cause.
    pub fn kind(&self) -> Option<ErrorKind> {
        match self {
            GuardError::Filter(e) => Some(e.kind()),
            _ => None,
        }
    }
}

impl<E: FilterError> core::fmt::Display for GuardError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            GuardError::Filter(e) => write!(f, "flash guard: filter error: {:?}", e.kind()),
            GuardError::BadSpan => f.write_str("flash guard: span ends before it starts"),
            GuardError::UnsupportedRegion => {
                f.write_str("flash guard: the filter cannot express this span")
            }
            GuardError::UnsupportedOp => {
                f.write_str("flash guard: the filter has no rules for this access")
            }
            GuardError::RulesLocked => {
                f.write_str("flash guard: rules differ from the locked tables")
            }
            GuardError::ReadBackMismatch => {
                f.write_str("flash guard: a rule or lock did not read back as written")
            }
            GuardError::NotArmed => f.write_str(
                "flash guard: the device cannot own the flash before the guard is armed",
            ),
        }
    }
}

impl<E: FilterError> core::error::Error for GuardError<E> {}

impl<E> From<E> for GuardError<E> {
    fn from(err: E) -> Self {
        GuardError::Filter(err)
    }
}

/// Binds one SPI filter to one managed device's flash.
pub struct HalFlashGuard<F>
where
    F: OpcodeRules + RegionRules + BusIsolation + ViolationReport + Lockable,
    F::Target: 'static,
{
    filter: F,
    wiring: GuardWiring<F>,
    /// Fingerprint of the rules in force, once armed. With
    /// `locks_freeze_regions` it is what a later arm is compared against.
    armed: Option<u64>,
    /// Whether this guard has programmed the opcode allow list. A first arm
    /// that fails after the list is locked must not try to rewrite it on the
    /// retry, so this, and not `armed`, decides whether to skip it.
    opcodes_programmed: bool,
}

impl<F> HalFlashGuard<F>
where
    F: OpcodeRules + RegionRules + BusIsolation + ViolationReport + Lockable,
    F::Target: 'static,
    F::Connection: PartialEq,
    F::Mode: PartialEq,
    F::Rule: PartialEq,
{
    pub fn new(filter: F, wiring: GuardWiring<F>) -> Self {
        Self {
            filter,
            wiring,
            armed: None,
            opcodes_programmed: false,
        }
    }

    pub fn filter(&self) -> &F {
        &self.filter
    }

    /// Whether the rules in the filter are ones a successful `arm` accepted:
    /// false until the first `arm` succeeds, and again after an `arm` that
    /// fails once it has started programming. An `arm` refused before anything
    /// is written (spans out of order, rules that differ from frozen tables)
    /// leaves it as it was.
    pub fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    fn region(span: (u32, u32)) -> Result<F::Region, GuardError<F::Error>> {
        let (first, last) = span;
        let span = Span::new(FlashAddress::new(first), FlashAddress::new(last))
            .ok_or(GuardError::BadSpan)?;
        F::Region::try_from(span).map_err(|_| GuardError::UnsupportedRegion)
    }

    fn op(op: FlashOp) -> Result<F::Op, GuardError<F::Error>> {
        F::Op::try_from(op).map_err(|_| GuardError::UnsupportedOp)
    }

    /// Programs one kind of access: `default` for addresses no span
    /// covers, the opposite for each span.
    fn program_regions(
        &mut self,
        op: FlashOp,
        default: Action,
        spans: &[(u32, u32)],
    ) -> Result<(), GuardError<F::Error>> {
        let op = Self::op(op)?;
        let inside = match default {
            Action::Pass => Action::Block,
            Action::Block => Action::Pass,
        };
        self.filter.set_default(op, default)?;
        for &span in spans {
            let region = Self::region(span)?;
            self.filter.set_region_rule(region, op, inside)?;
        }
        Ok(())
    }

    /// Read back what the HAL lets us read: the chip is in filtering mode,
    /// every opcode in the allow list passes, and every lock target is
    /// locked. The region rules and defaults are written but cannot be read
    /// back, because the HAL has no getter for them.
    fn read_back(&self) -> Result<(), GuardError<F::Error>> {
        if self.filter.mode()? != self.wiring.filtering {
            return Err(GuardError::ReadBackMismatch);
        }
        for &opcode in self.wiring.opcodes {
            if self.filter.rule(opcode)? != F::Rule::from(Action::Pass) {
                return Err(GuardError::ReadBackMismatch);
            }
        }
        for &target in self.wiring.locks {
            if !self.filter.is_locked(target)? {
                return Err(GuardError::ReadBackMismatch);
            }
        }
        Ok(())
    }
}

/// Whether `spans` are well formed, strictly ascending and non-overlapping.
/// A region table has no defined meaning for overlapping entries. Board
/// tables are checked when the config is built; spans read from a manifest
/// reach `arm` unchecked, so the adapter checks them too.
fn spans_are_ordered(spans: &[(u32, u32)]) -> bool {
    let mut previous_last: Option<u32> = None;
    for &(first, last) in spans {
        if first > last {
            return false;
        }
        if let Some(previous) = previous_last
            && previous >= first
        {
            return false;
        }
        previous_last = Some(last);
    }
    true
}

/// FNV-1a over the rule spans, so a re-arm against frozen tables can be
/// judged without storing a copy of the rules. Not a security boundary:
/// the hardware lock is; this only decides whether to report `RulesLocked`
/// or `Ok` for a re-arm.
fn fingerprint(rules: &GuardRules<'_>) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    let mut feed = |word: u32| {
        for byte in word.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
    };
    // The list lengths, not a separator word: `u32::MAX` is a valid span end,
    // so a separator could alias a span and let two rule sets hash alike.
    feed(u32::try_from(rules.writable.len()).unwrap_or(u32::MAX));
    for &(first, last) in rules.writable {
        feed(first);
        feed(last);
    }
    feed(u32::try_from(rules.unreadable.len()).unwrap_or(u32::MAX));
    for &(first, last) in rules.unreadable {
        feed(first);
        feed(last);
    }
    hash
}

impl<F> FlashGuard for HalFlashGuard<F>
where
    F: OpcodeRules + RegionRules + BusIsolation + ViolationReport + Lockable,
    F::Target: 'static,
    F::Connection: PartialEq,
    F::Mode: PartialEq,
    F::Rule: PartialEq,
{
    type Error = GuardError<F::Error>;

    /// In order: reject malformed spans, refuse rules that differ from frozen
    /// region tables, take the bus if the device holds it, allow exactly the
    /// board's opcodes (once; the list is fixed and may be locked afterwards),
    /// block writes outside `writable`, block reads inside `unreadable`, switch
    /// the chip to filtering, apply the lock plan, then read back. With frozen
    /// region tables a re-arm with the same rules compares fingerprints instead
    /// of rewriting.
    fn arm(&mut self, rules: &GuardRules<'_>) -> Result<(), Self::Error> {
        // Before anything is written: spans out of order are refused here. A
        // span the chip cannot express is found later, while the regions are
        // programmed; the filter is still in passthrough then, and nothing is
        // locked.
        if !spans_are_ordered(rules.writable) || !spans_are_ordered(rules.unreadable) {
            return Err(GuardError::BadSpan);
        }
        let wanted = fingerprint(rules);
        let frozen = self.armed.filter(|_| self.wiring.locks_freeze_regions);
        // Refused before the bus moves: a device running behind the frozen
        // tables keeps its flash when a different rule set is turned down.
        if frozen.is_some_and(|current| current != wanted) {
            return Err(GuardError::RulesLocked);
        }
        if self.filter.connection()? != self.wiring.rot {
            self.filter.connect(self.wiring.rot)?;
        }
        if frozen.is_some() {
            return Ok(());
        }
        // From here the filter is rewritten. If this arm fails part way, the
        // rules in force are not the ones an earlier arm accepted, so the guard
        // is no longer armed until one succeeds.
        self.armed = None;
        if !self.opcodes_programmed {
            hal_spi_filter::allow_only(&mut self.filter, self.wiring.opcodes)?;
            self.opcodes_programmed = true;
        }
        self.program_regions(FlashOp::Write, Action::Block, rules.writable)?;
        // A chip with no rules for reads has nothing to clear when no span is
        // unreadable. With spans, or on a chip that has read rules, the pass
        // must run: a re-arm resets the spans of the previous image.
        if !rules.unreadable.is_empty() || Self::op(FlashOp::Read).is_ok() {
            self.program_regions(FlashOp::Read, Action::Pass, rules.unreadable)?;
        }
        // Mode and locks are skipped when already in place: on a re-arm the
        // control register may itself be locked, and a locked bit stays set.
        if self.filter.mode()? != self.wiring.filtering {
            self.filter.set_mode(self.wiring.filtering)?;
        }
        for &target in self.wiring.locks {
            if !self.filter.is_locked(target)? {
                self.filter.lock(target)?;
            }
        }
        self.read_back()?;
        self.armed = Some(wanted);
        Ok(())
    }

    /// Handing the flash to the device is refused until the guard is armed, so
    /// a device never sits behind a filter this guard has not programmed. The
    /// root of trust can always take the bus.
    fn connect(&mut self, owner: Owner) -> Result<(), Self::Error> {
        if owner == Owner::Device && self.armed.is_none() {
            return Err(GuardError::NotArmed);
        }
        let connection = match owner {
            Owner::Rot => self.wiring.rot,
            Owner::Device => self.wiring.device,
        };
        self.filter.connect(connection)?;
        Ok(())
    }

    /// Drains chip records the board maps to `None` so a housekeeping entry
    /// never hides a violation queued behind it.
    fn take_violation(&mut self) -> Result<Option<Violation>, Self::Error> {
        while let Some(record) = self.filter.take_violation()? {
            if let Some(violation) = (self.wiring.map_violation)(record) {
                return Ok(Some(violation));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use hal_spi_filter::{ErrorType, SpiFilter};
    use std::vec::Vec;

    const KIB: u32 = 1024;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FakeError {
        TableFull,
        Locked,
        Bus,
    }

    impl FilterError for FakeError {
        fn kind(&self) -> ErrorKind {
            match self {
                FakeError::TableFull => ErrorKind::CapacityExceeded,
                FakeError::Locked => ErrorKind::Locked,
                FakeError::Bus => ErrorKind::Hardware,
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Passthrough,
        Filtering,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Mux {
        Rot,
        Host,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Lock {
        Commands,
        Control,
        Regions,
    }

    /// 4 KiB-granular regions, like a sector-granular chip.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Region(u32, u32);

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Misaligned;

    impl TryFrom<Span> for Region {
        type Error = Misaligned;
        fn try_from(span: Span) -> Result<Self, Misaligned> {
            let (first, last) = (span.first().offset(), span.last().offset());
            if first % (4 * KIB) != 0 || last % (4 * KIB) != 4 * KIB - 1 {
                return Err(Misaligned);
            }
            Ok(Region(first, last))
        }
    }

    /// The chip's own log record: a decoded entry or a word it could not
    /// decode.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Record {
        Write(u32),
        Read(u32),
        Command(u8),
        Garbage,
    }

    fn map_record(record: Record) -> Option<Violation> {
        match record {
            Record::Write(a) => Some(Violation::BlockedWrite(a)),
            Record::Read(a) => Some(Violation::BlockedRead(a)),
            Record::Command(op) => Some(Violation::BlockedOpcode(op)),
            Record::Garbage => None,
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Call {
        Connect(Mux),
        SetAll(Action),
        SetRule(u8, Action),
        SetDefault(FlashOp, Action),
        SetRegion(Region, FlashOp, Action),
        SetMode(Mode),
        Lock(Lock),
    }

    struct Fake {
        calls: Vec<Call>,
        mux: Mux,
        mode: Mode,
        opcodes: [Action; 256],
        regions: Vec<(Region, FlashOp, Action)>,
        locked: [bool; 3],
        log: std::collections::VecDeque<Record>,
        fail_bus: bool,
        /// Makes `rule` report every opcode as blocked, so a read-back fails.
        rule_reads_block: bool,
        /// Makes `set_mode` accept the call and change nothing.
        ignore_set_mode: bool,
        /// Makes `mode` report the last requested mode, as a backend that caches
        /// the written value would, instead of the hardware state.
        mode_reads_request: bool,
        last_requested: Mode,
        /// Makes `set_rule` accept the call and change nothing.
        ignore_set_rule: bool,
        /// Makes `rule` report every opcode as passing, whatever is set.
        rule_reports_pass: bool,
        /// Makes `lock` accept the call and change nothing.
        ignore_lock: bool,
        /// Makes `is_locked` report every target as locked.
        lock_reports_locked: bool,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                calls: Vec::new(),
                mux: Mux::Host,
                mode: Mode::Passthrough,
                opcodes: [Action::Pass; 256],
                regions: Vec::new(),
                locked: [false; 3],
                log: Default::default(),
                fail_bus: false,
                rule_reads_block: false,
                ignore_set_mode: false,
                mode_reads_request: false,
                last_requested: Mode::Passthrough,
                ignore_set_rule: false,
                rule_reports_pass: false,
                ignore_lock: false,
                lock_reports_locked: false,
            }
        }
    }

    impl ErrorType for Fake {
        type Error = FakeError;
    }

    impl SpiFilter for Fake {
        type Mode = Mode;
        type Rule = Action;
        fn set_mode(&mut self, mode: Mode) -> Result<(), FakeError> {
            if self.locked[Lock::Control as usize] {
                return Err(FakeError::Locked);
            }
            self.calls.push(Call::SetMode(mode));
            self.last_requested = mode;
            if !self.ignore_set_mode {
                self.mode = mode;
            }
            Ok(())
        }
        fn mode(&self) -> Result<Mode, FakeError> {
            Ok(if self.mode_reads_request {
                self.last_requested
            } else {
                self.mode
            })
        }
    }

    impl OpcodeRules for Fake {
        const PASS_CAPACITY: Option<usize> = Some(32);
        fn set_all(&mut self, action: Action) -> Result<(), FakeError> {
            if self.locked[Lock::Commands as usize] {
                return Err(FakeError::Locked);
            }
            if action == Action::Pass {
                return Err(FakeError::TableFull);
            }
            self.calls.push(Call::SetAll(action));
            self.opcodes = [action; 256];
            Ok(())
        }
        fn set_rule(&mut self, opcode: Opcode, rule: Action) -> Result<(), FakeError> {
            if self.locked[Lock::Commands as usize] {
                return Err(FakeError::Locked);
            }
            self.calls.push(Call::SetRule(opcode.0, rule));
            if !self.ignore_set_rule {
                self.opcodes[opcode.0 as usize] = rule;
            }
            Ok(())
        }
        fn rule(&self, opcode: Opcode) -> Result<Action, FakeError> {
            if self.rule_reads_block {
                return Ok(Action::Block);
            }
            if self.rule_reports_pass {
                return Ok(Action::Pass);
            }
            Ok(self.opcodes[opcode.0 as usize])
        }
    }

    impl RegionRules for Fake {
        type Op = FlashOp;
        type Region = Region;
        const REGION_CAPACITY: Option<usize> = Some(8);
        fn set_default(&mut self, op: FlashOp, action: Action) -> Result<(), FakeError> {
            if self.locked[Lock::Regions as usize] {
                return Err(FakeError::Locked);
            }
            self.calls.push(Call::SetDefault(op, action));
            self.regions.retain(|(_, o, _)| *o != op);
            Ok(())
        }
        fn set_region_rule(
            &mut self,
            region: Region,
            op: FlashOp,
            action: Action,
        ) -> Result<(), FakeError> {
            if self.locked[Lock::Regions as usize] {
                return Err(FakeError::Locked);
            }
            if self.regions.len() >= 8 {
                return Err(FakeError::TableFull);
            }
            self.calls.push(Call::SetRegion(region, op, action));
            self.regions.push((region, op, action));
            Ok(())
        }
    }

    impl BusIsolation for Fake {
        type Connection = Mux;
        fn connect(&mut self, connection: Mux) -> Result<(), FakeError> {
            if self.fail_bus {
                return Err(FakeError::Bus);
            }
            self.calls.push(Call::Connect(connection));
            self.mux = connection;
            Ok(())
        }
        fn connection(&self) -> Result<Mux, FakeError> {
            Ok(self.mux)
        }
    }

    impl ViolationReport for Fake {
        type Violation = Record;
        fn take_violation(&mut self) -> Result<Option<Record>, FakeError> {
            if self.fail_bus {
                return Err(FakeError::Bus);
            }
            Ok(self.log.pop_front())
        }
    }

    impl Lockable for Fake {
        type Target = Lock;
        fn lock(&mut self, target: Lock) -> Result<(), FakeError> {
            self.calls.push(Call::Lock(target));
            if !self.ignore_lock {
                self.locked[target as usize] = true;
            }
            Ok(())
        }
        fn is_locked(&self, target: Lock) -> Result<bool, FakeError> {
            Ok(self.lock_reports_locked || self.locked[target as usize])
        }
    }

    // Everything below is what a board's composition code declares from its
    // device table.
    const OPCODES: &[Opcode] = &[Opcode(0x03), Opcode(0x9f)];
    const COMMANDS_ONLY: &[Lock] = &[Lock::Commands, Lock::Control];
    const ALL: &[Lock] = &[Lock::Commands, Lock::Control, Lock::Regions];

    fn wiring(locks: &'static [Lock], locks_freeze_regions: bool) -> GuardWiring<Fake> {
        GuardWiring {
            opcodes: OPCODES,
            filtering: Mode::Filtering,
            rot: Mux::Rot,
            device: Mux::Host,
            locks,
            locks_freeze_regions,
            map_violation: map_record,
        }
    }

    const LOG: &[(u32, u32)] = &[(64 * KIB, 128 * KIB - 1)];
    const SECRETS: &[(u32, u32)] = &[(0, 4 * KIB - 1)];

    fn rules() -> GuardRules<'static> {
        GuardRules {
            writable: LOG,
            unreadable: SECRETS,
        }
    }

    #[test]
    fn arm_programs_the_filter_in_order() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));

        guard.arm(&rules()).expect("arm failed");

        assert_eq!(
            guard.filter().calls,
            std::vec![
                Call::Connect(Mux::Rot),
                Call::SetAll(Action::Block),
                Call::SetRule(0x03, Action::Pass),
                Call::SetRule(0x9f, Action::Pass),
                Call::SetDefault(FlashOp::Write, Action::Block),
                Call::SetRegion(
                    Region(64 * KIB, 128 * KIB - 1),
                    FlashOp::Write,
                    Action::Pass
                ),
                Call::SetDefault(FlashOp::Read, Action::Pass),
                Call::SetRegion(Region(0, 4 * KIB - 1), FlashOp::Read, Action::Block),
                Call::SetMode(Mode::Filtering),
                Call::Lock(Lock::Commands),
                Call::Lock(Lock::Control),
            ]
        );
        assert!(guard.is_armed());
    }

    #[test]
    fn rearm_rewrites_regions_but_not_the_locked_allow_list() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));
        guard.arm(&rules()).unwrap();
        guard.filter.calls.clear();

        let new_layout = GuardRules {
            writable: &[(128 * KIB, 256 * KIB - 1)],
            unreadable: &[],
        };
        guard
            .arm(&new_layout)
            .expect("re-arm with a new layout failed");

        // The allow list is locked and was not touched; the regions were.
        assert!(!guard
            .filter()
            .calls
            .iter()
            .any(|c| matches!(c, Call::SetAll(_) | Call::SetRule(..))));
        assert_eq!(
            guard.filter().regions,
            std::vec![(
                Region(128 * KIB, 256 * KIB - 1),
                FlashOp::Write,
                Action::Pass
            )]
        );
    }

    #[test]
    fn a_first_arm_that_fails_read_back_can_be_retried() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));

        // The first arm applies the lock plan and then fails its read-back.
        guard.filter.rule_reads_block = true;
        assert_eq!(guard.arm(&rules()), Err(GuardError::ReadBackMismatch));
        assert!(!guard.is_armed());

        // A transient fault must not leave the guard un-armable until reset:
        // the retry must not try to rewrite the opcode list it already locked.
        guard.filter.rule_reads_block = false;
        guard
            .arm(&rules())
            .expect("retry after a failed first arm failed");
        assert!(guard.is_armed());
    }

    #[test]
    fn a_filter_that_ignores_the_mode_write_is_not_armed() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));
        guard.filter.ignore_set_mode = true;

        // The chip accepted the write and stayed in passthrough: `Ok` here
        // would release a device behind a filter that is not filtering.
        assert_eq!(guard.arm(&rules()), Err(GuardError::ReadBackMismatch));
        assert!(!guard.is_armed());
    }

    #[test]
    fn malformed_spans_are_refused_before_the_filter_is_touched() {
        type Spans = &'static [(u32, u32)];
        let cases: [(Spans, Spans); 4] = [
            // Overlapping writable spans.
            (&[(0, 99), (50, 150)], &[]),
            // Out of order.
            (&[(200, 299), (0, 99)], &[]),
            // Adjacent spans share no byte, so the second starts too early.
            (&[(0, 99), (99, 150)], &[]),
            // The same checks apply to the unreadable list.
            (&[], &[(0, 99), (50, 150)]),
        ];
        for (writable, unreadable) in cases {
            let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));
            let rules = GuardRules {
                writable,
                unreadable,
            };

            assert_eq!(guard.arm(&rules), Err(GuardError::BadSpan));
            assert!(guard.filter().calls.is_empty(), "the filter was touched");
            assert!(!guard.is_armed());
        }
    }

    #[test]
    fn the_fingerprint_tells_the_two_span_lists_apart() {
        // `u32::MAX` is a valid span end, so the old separator word could
        // alias a span: both lists below fed the same words.
        let one_way = GuardRules {
            writable: &[(u32::MAX, u32::MAX)],
            unreadable: &[],
        };
        let other_way = GuardRules {
            writable: &[],
            unreadable: &[(u32::MAX, u32::MAX)],
        };
        assert_ne!(fingerprint(&one_way), fingerprint(&other_way));
    }

    #[test]
    fn frozen_regions_accept_the_same_rules_and_refuse_others() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(ALL, true));
        guard.arm(&rules()).unwrap();
        guard.filter.calls.clear();

        guard
            .arm(&rules())
            .expect("same rules against frozen tables");
        assert!(guard.filter().calls.is_empty(), "nothing rewritten");

        let other = GuardRules {
            writable: &[],
            unreadable: SECRETS,
        };
        assert_eq!(guard.arm(&other), Err(GuardError::RulesLocked));
    }

    #[test]
    fn a_span_the_chip_cannot_express_is_refused_before_filtering_starts() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));
        let misaligned = GuardRules {
            writable: &[(1, 4 * KIB - 1)],
            unreadable: &[],
        };

        assert_eq!(guard.arm(&misaligned), Err(GuardError::UnsupportedRegion));
        assert!(!guard.is_armed());
        assert_eq!(guard.filter().mode, Mode::Passthrough);

        let reversed = GuardRules {
            writable: &[(4 * KIB, 0)],
            unreadable: &[],
        };
        assert_eq!(guard.arm(&reversed), Err(GuardError::BadSpan));
    }

    #[test]
    fn filter_errors_keep_their_kind() {
        let mut fake = Fake::new();
        fake.fail_bus = true;
        let mut guard = HalFlashGuard::new(fake, wiring(COMMANDS_ONLY, false));

        let err = guard.arm(&rules()).expect_err("bus fault");
        assert_eq!(err.kind(), Some(ErrorKind::Hardware));
        assert_eq!(err.to_string(), "flash guard: filter error: Hardware");
    }

    #[test]
    fn connect_maps_the_owner_onto_the_board_wiring() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));
        // The device can only be given the bus once the guard is armed.
        guard.arm(&rules()).expect("arm failed");
        let armed = guard.filter().calls.len();

        guard.connect(Owner::Rot).unwrap();
        guard.connect(Owner::Device).unwrap();

        assert_eq!(
            guard.filter().calls[armed..],
            [Call::Connect(Mux::Rot), Call::Connect(Mux::Host)]
        );
    }

    #[test]
    fn violations_are_mapped_and_housekeeping_records_skipped() {
        let mut fake = Fake::new();
        fake.log.extend([
            Record::Garbage,
            Record::Write(64 * KIB),
            Record::Garbage,
            Record::Command(0xc7),
            Record::Read(0),
        ]);
        let mut guard = HalFlashGuard::new(fake, wiring(COMMANDS_ONLY, false));

        assert_eq!(
            guard.take_violation().unwrap(),
            Some(Violation::BlockedWrite(64 * KIB))
        );
        assert_eq!(
            guard.take_violation().unwrap(),
            Some(Violation::BlockedOpcode(0xc7))
        );
        assert_eq!(
            guard.take_violation().unwrap(),
            Some(Violation::BlockedRead(0))
        );
        assert_eq!(guard.take_violation().unwrap(), None);
    }

    // ---- Pinned behaviour: what `arm` and `connect` do today ----
    //
    // The mode-getter test pins a limit that the adapter cannot close: see the
    // note on that test.

    /// A span the chip cannot express is found while the regions are programmed,
    /// so the opcode list and the write default are already in place. The chip
    /// stays in passthrough with nothing locked, so no filtering starts.
    #[test]
    fn a_span_the_chip_cannot_express_is_refused_after_the_opcodes_and_default_are_programmed() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));
        let misaligned = GuardRules {
            writable: &[(1, 4 * KIB - 1)],
            unreadable: &[],
        };

        assert_eq!(guard.arm(&misaligned), Err(GuardError::UnsupportedRegion));

        let calls = &guard.filter().calls;
        assert!(calls.contains(&Call::SetAll(Action::Block)));
        assert!(calls.contains(&Call::SetDefault(FlashOp::Write, Action::Block)));
        // Filtering never started and nothing was locked.
        assert_eq!(guard.filter().mode, Mode::Passthrough);
        assert_eq!(guard.filter().locked, [false; 3]);
        assert!(!guard.is_armed());
    }

    /// The device is refused the bus until the guard is armed. The root of trust
    /// is not.
    #[test]
    fn connect_refuses_the_device_until_the_guard_is_armed() {
        let mut fake = Fake::new();
        fake.mux = Mux::Rot;
        let mut guard = HalFlashGuard::new(fake, wiring(COMMANDS_ONLY, false));

        assert_eq!(guard.connect(Owner::Device), Err(GuardError::NotArmed));
        assert_eq!(guard.filter().mux, Mux::Rot, "the bus moved");
        assert!(guard.connect(Owner::Rot).is_ok());

        guard.arm(&rules()).expect("arm failed");
        assert!(guard.connect(Owner::Device).is_ok());
        assert_eq!(guard.filter().mux, Mux::Host);
    }

    /// An arm that fails once programming has begun leaves rules in the filter
    /// that no successful arm accepted, so the guard is disarmed and the device
    /// is refused the bus again.
    #[test]
    fn a_failed_rearm_disarms_the_guard() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));
        guard.arm(&rules()).expect("arm failed");
        assert!(guard.is_armed());

        let misaligned = GuardRules {
            writable: &[(1, 4 * KIB - 1)],
            unreadable: &[],
        };
        assert_eq!(guard.arm(&misaligned), Err(GuardError::UnsupportedRegion));

        assert!(!guard.is_armed());
        assert_eq!(guard.connect(Owner::Device), Err(GuardError::NotArmed));

        guard.arm(&rules()).expect("a later arm failed");
        assert!(guard.is_armed());
        assert!(guard.connect(Owner::Device).is_ok());
    }

    /// An arm refused before anything is written changes nothing, so the guard
    /// stays armed.
    #[test]
    fn a_rearm_refused_before_programming_leaves_the_guard_armed() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));
        guard.arm(&rules()).expect("arm failed");
        let calls = guard.filter().calls.len();

        let overlapping = GuardRules {
            writable: &[(0, 99), (50, 150)],
            unreadable: &[],
        };
        assert_eq!(guard.arm(&overlapping), Err(GuardError::BadSpan));

        assert!(guard.is_armed());
        assert_eq!(guard.filter().calls.len(), calls, "the filter was touched");
    }

    /// `arm` takes the bus for the root of trust when the device holds it.
    #[test]
    fn arm_leaves_the_rot_owning_the_bus() {
        let mut fake = Fake::new();
        fake.mux = Mux::Host;
        let mut guard = HalFlashGuard::new(fake, wiring(COMMANDS_ONLY, false));

        guard.arm(&rules()).expect("arm failed");

        assert_eq!(guard.filter().mux, Mux::Rot);
    }

    /// Limit: the read-back in `arm` is only as good as `mode()`. A backend whose
    /// getter reports the requested mode, not the hardware state, passes it, and
    /// the adapter cannot tell. `hal_spi_filter` therefore requires its getters
    /// to read the hardware; this test pins what happens when a backend does not.
    #[test]
    fn arm_trusts_the_mode_getter_to_read_the_hardware() {
        let mut fake = Fake::new();
        fake.ignore_set_mode = true;
        fake.mode_reads_request = true;
        let mut guard = HalFlashGuard::new(fake, wiring(COMMANDS_ONLY, false));

        // The hardware never entered filtering, but the read-back sees the
        // requested mode, so the guard reports armed.
        assert!(guard.arm(&rules()).is_ok());
        assert_eq!(guard.filter().mode, Mode::Passthrough);
        assert!(guard.is_armed());
    }

    /// Calls that write rules, the mode or a lock. Bus moves are not among them.
    fn writes(calls: &[Call]) -> Vec<Call> {
        calls
            .iter()
            .copied()
            .filter(|c| !matches!(c, Call::Connect(_)))
            .collect()
    }

    #[test]
    fn a_rearm_that_fails_its_read_back_disarms_the_guard() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));
        guard.arm(&rules()).expect("arm failed");
        guard.filter.rule_reads_block = true;

        assert_eq!(guard.arm(&rules()), Err(GuardError::ReadBackMismatch));

        assert!(!guard.is_armed());
        assert_eq!(guard.connect(Owner::Device), Err(GuardError::NotArmed));
    }

    #[test]
    fn a_rearm_that_fails_in_the_filter_disarms_the_guard() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(COMMANDS_ONLY, false));
        guard.arm(&rules()).expect("arm failed");
        // The board did not declare the region tables frozen, but they are.
        guard.filter.locked[Lock::Regions as usize] = true;

        let err = guard.arm(&rules()).expect_err("the tables are locked");

        assert_eq!(err, GuardError::Filter(FakeError::Locked));
        assert!(!guard.is_armed());
        assert_eq!(guard.connect(Owner::Device), Err(GuardError::NotArmed));
    }

    /// Different rules against frozen tables are refused before anything
    /// changes, the bus included: a running device keeps its flash.
    #[test]
    fn rules_refused_by_frozen_tables_change_nothing() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(ALL, true));
        guard.arm(&rules()).expect("arm failed");
        guard.connect(Owner::Device).expect("connect failed");
        let before = guard.filter().calls.len();
        let other = GuardRules {
            writable: &[],
            unreadable: SECRETS,
        };

        assert_eq!(guard.arm(&other), Err(GuardError::RulesLocked));

        assert_eq!(guard.filter().calls.len(), before, "the filter was touched");
        assert_eq!(guard.filter().mux, Mux::Host, "the bus moved");
        assert!(guard.is_armed());
    }

    /// After `Ok` the root of trust owns the bus, also when the rules matched
    /// frozen tables and nothing was rewritten.
    #[test]
    fn a_rearm_against_frozen_tables_leaves_the_rot_owning_the_bus() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(ALL, true));
        guard.arm(&rules()).expect("arm failed");
        guard.connect(Owner::Device).expect("connect failed");
        assert_eq!(guard.filter().mux, Mux::Host);

        guard
            .arm(&rules())
            .expect("same rules against frozen tables");

        assert_eq!(guard.filter().mux, Mux::Rot);
        assert!(guard.is_armed());
    }

    #[test]
    fn a_refused_arm_before_programming_writes_no_rule() {
        let mut guard = HalFlashGuard::new(Fake::new(), wiring(ALL, true));
        guard.arm(&rules()).expect("arm failed");
        let before = writes(&guard.filter().calls);
        let other = GuardRules {
            writable: &[],
            unreadable: SECRETS,
        };

        assert_eq!(guard.arm(&other), Err(GuardError::RulesLocked));

        assert_eq!(writes(&guard.filter().calls), before);
    }

    /// Limit: the read-back also trusts `rule`. A getter that reports every
    /// opcode as passing hides a `set_rule` the hardware ignored.
    #[test]
    fn arm_trusts_the_rule_getter_to_read_the_hardware() {
        let mut fake = Fake::new();
        fake.ignore_set_rule = true;
        fake.rule_reports_pass = true;
        let mut guard = HalFlashGuard::new(fake, wiring(COMMANDS_ONLY, false));

        assert!(guard.arm(&rules()).is_ok());

        // `set_all(Block)` ran and the `set_rule(Pass)` calls were ignored, so
        // the allowed opcodes are blocked in the hardware.
        assert_eq!(guard.filter().opcodes[0x03], Action::Block);
        assert!(guard.is_armed());
    }

    /// Limit: the read-back also trusts `is_locked`.
    #[test]
    fn arm_trusts_the_lock_getter_to_read_the_hardware() {
        let mut fake = Fake::new();
        fake.ignore_lock = true;
        fake.lock_reports_locked = true;
        let mut guard = HalFlashGuard::new(fake, wiring(COMMANDS_ONLY, false));

        assert!(guard.arm(&rules()).is_ok());

        assert_eq!(guard.filter().locked, [false; 3]);
        assert!(guard.is_armed());
    }

    #[test]
    fn not_armed_has_a_message_and_no_filter_kind() {
        let err: GuardError<FakeError> = GuardError::NotArmed;

        assert_eq!(
            err.to_string(),
            "flash guard: the device cannot own the flash before the guard is armed"
        );
        assert_eq!(err.kind(), None);
    }

    /// Compile-time fence: the adapter error satisfies `core::error::Error`.
    fn _assert_error_contract<E: core::error::Error>() {}

    #[test]
    fn guard_error_satisfies_the_contract() {
        _assert_error_contract::<GuardError<FakeError>>();
    }
}
