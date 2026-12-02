// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Drivers for the cycle counter and the internal timers of the VeeR EL2
//! core of the Caliptra-SS MCU. Both are control and status registers (CSRs)
//! of the core, which code can access only in machine mode.
//!
//! The cycle counter (`mcycle` and `mcycleh`) is a 64-bit count of clock
//! cycles. It does not count while the core is halted or while bit 0 of
//! `mcountinhibit` is set.
//!
//! The core has two internal timers, timer 0 and timer 1. Each has a 32-bit
//! count (`mitcnt`), a 32-bit bound (`mitb`) and a control register
//! (`mitctl`). The driver depends on this behavior of a timer
//! (`css_mcu0_el2_dec_timer_ctl` in caliptra-ss):
//!
//! - While the timer is enabled and the core is not halted or paused, the
//!   count goes up by one in each clock cycle.
//! - A count that is at or above the bound is 0 in the next cycle, whether
//!   or not the timer is enabled.
//! - After a reset of the core the timer is enabled, its count is 0 and its
//!   bound is `u32::MAX`.
//!
//! In a cycle in which the count is at or above the bound, the timer also
//! requests a local interrupt of the core (bit 29 of `mip` for timer 0, bit
//! 28 for timer 1). The request lasts for that cycle. The core does not keep
//! it if the interrupt is disabled in `mie` or `mstatus` at that time
//! (`css_mcu0_el2_dec_tlu_ctl`). The driver does not enable these interrupts.
//! `pw_kernel` disables them when it starts, and its interrupt controller
//! for the VeeR core does not handle them.

#![cfg_attr(not(test), no_std)]

use core::marker::PhantomData;

/// Declares [`Reg`], the address of each register, and the CSR instructions
/// that access each register.
macro_rules! csrs {
    ($($(#[$doc:meta])* $name:ident = $address:literal,)*) => {
        /// The CSRs this crate uses.
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum Reg {
            $($(#[$doc])* $name,)*
        }

        impl Reg {
            /// The CSR address.
            pub const fn address(self) -> u16 {
                match self {
                    $(Reg::$name => $address,)*
                }
            }
        }

        #[cfg(target_arch = "riscv32")]
        impl Csrs for MachineCsrs {
            fn read(&self, reg: Reg) -> u32 {
                let value: u32;
                // SAFETY: the caller of `MachineCsrs::new` guaranteed that
                // this code runs in machine mode, where every `Reg` is a
                // readable CSR. A read has no side effects.
                unsafe {
                    match reg {
                        $(Reg::$name => core::arch::asm!(
                            "csrr {value}, {address}",
                            value = out(reg) value,
                            address = const $address,
                            options(nomem, nostack),
                        ),)*
                    }
                }
                value
            }

            fn write(&mut self, reg: Reg, value: u32) {
                // SAFETY: the caller of `MachineCsrs::new` guaranteed that
                // this code runs in machine mode, where every `Reg` is a
                // writable CSR. A write changes only the cycle counter or
                // an internal timer.
                unsafe {
                    match reg {
                        $(Reg::$name => core::arch::asm!(
                            "csrw {address}, {value}",
                            value = in(reg) value,
                            address = const $address,
                            options(nomem, nostack),
                        ),)*
                    }
                }
            }
        }
    };
}

csrs! {
    /// `mcycle`: low word of the cycle counter.
    Mcycle = 0xb00,
    /// `mcycleh`: high word of the cycle counter.
    Mcycleh = 0xb80,
    /// `mitcnt0`: count of timer 0.
    Mitcnt0 = 0x7d2,
    /// `mitb0`: bound of timer 0.
    Mitb0 = 0x7d3,
    /// `mitctl0`: control register of timer 0.
    Mitctl0 = 0x7d4,
    /// `mitcnt1`: count of timer 1.
    Mitcnt1 = 0x7d5,
    /// `mitb1`: bound of timer 1.
    Mitb1 = 0x7d6,
    /// `mitctl1`: control register of timer 1.
    Mitctl1 = 0x7d7,
}

/// Bit 0 of `mitctl`: the timer is enabled.
const MITCTL_ENABLE: u32 = 1 << 0;

/// Access to the CSRs. The drivers are generic over this trait so that host
/// tests can use a model in place of the core.
pub trait Csrs {
    fn read(&self, reg: Reg) -> u32;
    fn write(&mut self, reg: Reg, value: u32);
}

/// The CSRs of the core that runs this code.
#[cfg(target_arch = "riscv32")]
pub struct MachineCsrs {
    _private: (),
}

#[cfg(target_arch = "riscv32")]
impl MachineCsrs {
    /// # Safety
    ///
    /// The code that uses the returned value must run in machine mode on a
    /// VeeR EL2 core. In user mode an access to these CSRs raises an illegal
    /// instruction exception.
    pub const unsafe fn new() -> Self {
        Self { _private: () }
    }
}

/// The cycle counter of the core.
pub struct CycleCounter<C: Csrs> {
    csrs: C,
}

#[cfg(target_arch = "riscv32")]
impl CycleCounter<MachineCsrs> {
    /// # Safety
    ///
    /// The code that uses the returned value must run in machine mode on a
    /// VeeR EL2 core.
    pub const unsafe fn new() -> Self {
        // SAFETY: the caller guarantees machine mode.
        Self::with_csrs(unsafe { MachineCsrs::new() })
    }
}

impl<C: Csrs> CycleCounter<C> {
    /// Constructs the driver over `csrs`.
    pub const fn with_csrs(csrs: C) -> Self {
        Self { csrs }
    }

    /// The number of clock cycles that the counter has counted.
    pub fn now(&self) -> u64 {
        // A carry from the low word into the high word between the two reads
        // would give a value that the counter never had. The high word is
        // read again after the low word, and the reads are repeated if it
        // changed. It changes once in 2^32 cycles.
        loop {
            let high = self.csrs.read(Reg::Mcycleh);
            let low = self.csrs.read(Reg::Mcycle);
            if self.csrs.read(Reg::Mcycleh) == high {
                return (u64::from(high) << 32) | u64::from(low);
            }
        }
    }
}

/// One of the two internal timers of the core.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TimerId {
    Timer0,
    Timer1,
}

impl TimerId {
    const fn count(self) -> Reg {
        match self {
            TimerId::Timer0 => Reg::Mitcnt0,
            TimerId::Timer1 => Reg::Mitcnt1,
        }
    }

    const fn bound(self) -> Reg {
        match self {
            TimerId::Timer0 => Reg::Mitb0,
            TimerId::Timer1 => Reg::Mitb1,
        }
    }

    const fn control(self) -> Reg {
        match self {
            TimerId::Timer0 => Reg::Mitctl0,
            TimerId::Timer1 => Reg::Mitctl1,
        }
    }
}

/// An internal timer of the core.
pub struct InternalTimer<C: Csrs> {
    csrs: C,
    id: TimerId,
    // !Send + !Sync: exclusive ownership of one timer of one core
    _not_send_sync: PhantomData<*mut ()>,
}

#[cfg(target_arch = "riscv32")]
impl InternalTimer<MachineCsrs> {
    /// # Safety
    ///
    /// The code that uses the returned value must run in machine mode on a
    /// VeeR EL2 core, and no other code may use timer `id`.
    pub const unsafe fn new(id: TimerId) -> Self {
        // SAFETY: the caller guarantees machine mode.
        Self::with_csrs(unsafe { MachineCsrs::new() }, id)
    }
}

impl<C: Csrs> InternalTimer<C> {
    /// Constructs the driver for timer `id` over `csrs`.
    pub const fn with_csrs(csrs: C, id: TimerId) -> Self {
        Self {
            csrs,
            id,
            _not_send_sync: PhantomData,
        }
    }

    /// Starts the timer with a count of 0. The count goes up by one per
    /// clock cycle until it is `bound`, and is 0 again in the cycle after
    /// that, so it repeats every `bound + 1` cycles.
    ///
    /// The timer does not count while the core is halted or paused. `start`
    /// clears the cascade bit of timer 1, so timer 1 counts clock cycles as
    /// timer 0 does.
    pub fn start(&mut self, bound: u32) {
        self.stop();
        // The count is written before the bound. A count that the timer held
        // from earlier use can be at or above the new bound, and the timer
        // would request an interrupt for it.
        self.csrs.write(self.id.count(), 0);
        self.csrs.write(self.id.bound(), bound);
        self.csrs.write(self.id.control(), MITCTL_ENABLE);
    }

    /// Stops the timer. It holds its count.
    pub fn stop(&mut self) {
        self.csrs.write(self.id.control(), 0);
    }

    /// Whether the timer is enabled. A timer is enabled after a reset of the
    /// core.
    pub fn is_running(&self) -> bool {
        self.csrs.read(self.id.control()) & MITCTL_ENABLE != 0
    }

    /// The count. After [`start`](Self::start) it is in `0..=bound`.
    pub fn count(&self) -> u32 {
        self.csrs.read(self.id.count())
    }

    /// The bound.
    pub fn bound(&self) -> u32 {
        self.csrs.read(self.id.bound())
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;

    use super::*;

    /// Bit 3 of `mitctl1`: timer 1 counts the cycles in which timer 0 is at
    /// or above its bound.
    const MITCTL1_CASCADE: u32 = 1 << 3;

    /// One internal timer of `css_mcu0_el2_dec_timer_ctl`, for a core that is
    /// not halted, paused or in debug mode.
    struct Timer {
        count: u32,
        bound: u32,
        control: u32,
        /// How many cycles the count was at or above the bound in. The timer
        /// requests its interrupt in these cycles.
        matches: u64,
    }

    impl Timer {
        /// The state after a reset of the core.
        const fn new() -> Self {
            Self {
                count: 0,
                bound: u32::MAX,
                control: MITCTL_ENABLE,
                matches: 0,
            }
        }

        fn matched(&self) -> bool {
            self.count >= self.bound
        }

        /// One clock cycle. `counts` is whether an enabled timer counts it.
        fn tick(&mut self, counts: bool) {
            if self.matched() {
                self.matches += 1;
                self.count = 0;
            } else if counts && self.control & MITCTL_ENABLE != 0 {
                self.count += 1;
            }
        }
    }

    /// The cycle counter of `css_mcu0_el2_dec_tlu_ctl` and the two internal
    /// timers. [`tick`](Self::tick) is one clock cycle.
    struct Core {
        cycle: u64,
        timer0: Timer,
        timer1: Timer,
    }

    impl Core {
        /// The state after a reset of the core.
        fn new() -> Self {
            Self {
                cycle: 0,
                timer0: Timer::new(),
                timer1: Timer::new(),
            }
        }

        /// One clock cycle, in which `write` is the CSR write that takes
        /// effect, if there is one.
        fn tick(&mut self, write: Option<(Reg, u32)>) {
            let cascaded = self.timer1.control & MITCTL1_CASCADE != 0;
            self.timer1.tick(!cascaded || self.timer0.matched());
            self.timer0.tick(true);
            self.cycle = self.cycle.wrapping_add(1);

            match write {
                Some((Reg::Mcycle, value)) => {
                    self.cycle = (self.cycle & !0xffff_ffff) | u64::from(value);
                }
                Some((Reg::Mcycleh, value)) => {
                    self.cycle = (self.cycle & 0xffff_ffff) | (u64::from(value) << 32);
                }
                Some((Reg::Mitcnt0, value)) => self.timer0.count = value,
                Some((Reg::Mitcnt1, value)) => self.timer1.count = value,
                Some((Reg::Mitb0, value)) => self.timer0.bound = value,
                Some((Reg::Mitb1, value)) => self.timer1.bound = value,
                Some((Reg::Mitctl0, value)) => self.timer0.control = value & 0x7,
                Some((Reg::Mitctl1, value)) => self.timer1.control = value & 0xf,
                None => {}
            }
        }

        fn timer(&self, id: TimerId) -> &Timer {
            match id {
                TimerId::Timer0 => &self.timer0,
                TimerId::Timer1 => &self.timer1,
            }
        }
    }

    /// The CSRs in front of [`Core`]. Each CSR access takes one clock cycle.
    struct FakeCsrs {
        core: RefCell<Core>,
    }

    impl FakeCsrs {
        fn new() -> Self {
            Self {
                core: RefCell::new(Core::new()),
            }
        }

        fn run(&self, cycles: u64) {
            for _ in 0..cycles {
                self.core.borrow_mut().tick(None);
            }
        }

        fn matches(&self, id: TimerId) -> u64 {
            self.core.borrow().timer(id).matches
        }
    }

    impl Csrs for FakeCsrs {
        fn read(&self, reg: Reg) -> u32 {
            let mut core = self.core.borrow_mut();
            let value = match reg {
                Reg::Mcycle => core.cycle as u32,
                Reg::Mcycleh => (core.cycle >> 32) as u32,
                Reg::Mitcnt0 => core.timer0.count,
                Reg::Mitcnt1 => core.timer1.count,
                Reg::Mitb0 => core.timer0.bound,
                Reg::Mitb1 => core.timer1.bound,
                Reg::Mitctl0 => core.timer0.control,
                Reg::Mitctl1 => core.timer1.control,
            };
            core.tick(None);
            value
        }

        fn write(&mut self, reg: Reg, value: u32) {
            self.core.get_mut().tick(Some((reg, value)));
        }
    }

    const BOUND: u32 = 1000;
    /// More clock cycles than any driver function takes.
    const SLACK: u32 = 8;

    fn timer(id: TimerId) -> InternalTimer<FakeCsrs> {
        InternalTimer::with_csrs(FakeCsrs::new(), id)
    }

    #[test]
    fn register_addresses_match_the_hardware() {
        assert_eq!(Reg::Mcycle.address(), 0xb00);
        assert_eq!(Reg::Mcycleh.address(), 0xb80);
        assert_eq!(Reg::Mitcnt0.address(), 0x7d2);
        assert_eq!(Reg::Mitb0.address(), 0x7d3);
        assert_eq!(Reg::Mitctl0.address(), 0x7d4);
        assert_eq!(Reg::Mitcnt1.address(), 0x7d5);
        assert_eq!(Reg::Mitb1.address(), 0x7d6);
        assert_eq!(Reg::Mitctl1.address(), 0x7d7);
    }

    #[test]
    fn cycle_counter_counts_cycles() {
        let counter = CycleCounter::with_csrs(FakeCsrs::new());
        let start = counter.now();
        counter.csrs.run(1_000_000);
        let elapsed = counter.now() - start;
        assert!((1_000_000..1_000_000 + u64::from(SLACK)).contains(&elapsed));
    }

    /// Reads the counter with each alignment of the reads to a carry from
    /// the low word into the high word.
    #[test]
    fn cycle_counter_reads_across_a_carry() {
        for before_carry in 0..u64::from(SLACK) {
            let counter = CycleCounter::with_csrs(FakeCsrs::new());
            let start = (1 << 32) - before_carry;
            counter.csrs.core.borrow_mut().cycle = start;
            let now = counter.now();
            let end = counter.csrs.core.borrow().cycle;
            assert!((start..end).contains(&now), "{before_carry}: {now:#x}");
        }
    }

    #[test]
    fn is_running_after_reset() {
        for id in [TimerId::Timer0, TimerId::Timer1] {
            let timer = timer(id);
            assert!(timer.is_running());
            assert_eq!(timer.bound(), u32::MAX);
        }
    }

    #[test]
    fn counts_to_the_bound_and_starts_again() {
        for id in [TimerId::Timer0, TimerId::Timer1] {
            let mut timer = timer(id);
            timer.start(BOUND);
            assert!(timer.is_running());
            assert_eq!(timer.bound(), BOUND);
            let count = timer.count();
            assert!(count < SLACK);

            // Each read of the count takes a cycle.
            timer.csrs.run(u64::from(BOUND - count - 1));
            assert_eq!(timer.count(), BOUND);
            assert_eq!(timer.count(), 0);
            assert_eq!(timer.csrs.matches(id), 1);

            // One period is `BOUND + 1` cycles.
            timer.csrs.run(u64::from(BOUND - 1));
            assert_eq!(timer.count(), BOUND);
            assert_eq!(timer.count(), 0);
            assert_eq!(timer.csrs.matches(id), 2);
        }
    }

    #[test]
    fn stop_holds_the_count() {
        for id in [TimerId::Timer0, TimerId::Timer1] {
            let mut timer = timer(id);
            timer.start(BOUND);
            timer.csrs.run(u64::from(BOUND / 2));
            timer.stop();
            assert!(!timer.is_running());
            let count = timer.count();
            assert!((BOUND / 2..BOUND / 2 + SLACK).contains(&count));

            timer.csrs.run(10 * u64::from(BOUND));
            assert_eq!(timer.count(), count);
            assert_eq!(timer.csrs.matches(id), 0);
        }
    }

    #[test]
    fn start_counts_from_0_again() {
        for id in [TimerId::Timer0, TimerId::Timer1] {
            let mut timer = timer(id);
            timer.start(BOUND);
            timer.csrs.run(u64::from(BOUND / 2));
            timer.start(BOUND);
            assert!(timer.count() < SLACK);
            assert_eq!(timer.csrs.matches(id), 0);
        }
    }

    /// The timer holds a count that is at or above the bound that `start`
    /// then sets. `start` must not let the timer request an interrupt for
    /// that count.
    #[test]
    fn start_with_a_lower_bound_does_not_request_an_interrupt() {
        for id in [TimerId::Timer0, TimerId::Timer1] {
            let mut timer = timer(id);
            timer.start(u32::MAX);
            timer.csrs.run(u64::from(BOUND));
            timer.stop();

            timer.start(BOUND / 2);
            assert!(timer.count() < SLACK);
            assert_eq!(timer.csrs.matches(id), 0);
            timer.csrs.run(u64::from(BOUND / 2));
            assert_eq!(timer.csrs.matches(id), 1);
        }
    }

    #[test]
    fn the_timers_are_independent() {
        let csrs = FakeCsrs::new();
        let mut timer1 = InternalTimer::with_csrs(csrs, TimerId::Timer1);
        timer1.start(BOUND);
        timer1.csrs.run(u64::from(BOUND / 2));
        timer1.stop();

        // Timer 0 is as it was after the reset.
        let timer0 = InternalTimer::with_csrs(timer1.csrs, TimerId::Timer0);
        assert!(timer0.is_running());
        assert_eq!(timer0.bound(), u32::MAX);
        assert!(timer0.count() > BOUND / 2);
    }

    /// Other code can leave timer 1 cascaded with timer 0, in which timer 1
    /// counts only the cycles in which timer 0 is at its bound.
    #[test]
    fn start_ends_a_cascade() {
        let mut timer = timer(TimerId::Timer1);
        timer
            .csrs
            .write(Reg::Mitctl1, MITCTL_ENABLE | MITCTL1_CASCADE);
        let held = timer.count();
        timer.csrs.run(u64::from(BOUND));
        assert_eq!(timer.count(), held);

        timer.start(BOUND);
        timer.csrs.run(u64::from(BOUND / 2));
        assert!((BOUND / 2..BOUND / 2 + SLACK).contains(&timer.count()));
    }
}
