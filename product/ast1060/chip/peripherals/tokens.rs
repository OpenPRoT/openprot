// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Ownership tokens for the AST10x0 peripherals.
//!
//! [`Peripherals::take`] hands out one zero-sized token per `ast1060_pac` peripheral, once. A HAL
//! that takes a token by value proves, in the type system, that it is the only owner of that
//! peripheral. [`Peripherals::steal`] is the `unsafe` escape hatch, as in embassy-stm32,
//! embassy-nrf and esp-hal. See `product/ast1060/MMIO.md`.
//!
//! Each token wraps the zero-sized `ast1060_pac` peripheral it stands for, but gives no register
//! access outside this crate. A driver consumes the token and keeps the PAC peripheral, whose
//! safe `Deref` reaches the register block. This file is the MMIO boundary for that path: the
//! only place a PAC peripheral is created (see `product/ast1060/MMIO.md`).

use core::sync::atomic::{AtomicBool, Ordering};

static TAKEN: AtomicBool = AtomicBool::new(false);

/// Lets a driver that is generic over the instance (the 14 I2C controllers) reach the PAC
/// peripheral a token owns. The trait cannot be named outside this crate, so its method cannot
/// be called from outside it either.
mod owned {
    /// A token that owns a PAC peripheral.
    #[cfg_attr(test, allow(dead_code, reason = "only the i2c driver uses it"))]
    pub trait Owned {
        /// The PAC peripheral this token owns.
        type Pac;
        /// Give up the token for the PAC peripheral.
        fn release(self) -> Self::Pac;
    }
}
#[cfg_attr(test, allow(unused_imports, reason = "only the i2c driver uses it"))]
pub(crate) use owned::Owned;

/// Compile-time proof that a type is not `Sync`, for the `const _` assertions in
/// [`peripherals!`]: if `T: Sync`, `<T as AmbiguousIfSync<_>>::some_item` is ambiguous and the
/// build fails.
///
/// Several drivers lend a peripheral as `&` (`&Scu`, `&I3cGlobal`), and `Ast10x0Board::init` is a
/// safe `fn` over `&Scu`. Both rely on the PAC peripheral being `!Sync`, so one cannot be shared
/// between threads. The PAC does not promise that: its `Periph` has an `unsafe impl Send` and is
/// `!Sync` only because the register block it names contains a `VolatileCell`. A PAC update
/// that changed that would fail here, not silently weaken the ownership model.
mod assert_not_sync {
    pub trait AmbiguousIfSync<A> {
        fn some_item() {}
    }
    impl<T: ?Sized> AmbiguousIfSync<()> for T {}
    impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for T {}
}

macro_rules! peripherals {
    ($($field:ident: $Pac:ident => $Token:ident),* $(,)?) => {
        $(
            #[doc = concat!("Ownership token for the `ast1060_pac::", stringify!($Pac), "` peripheral.")]
            ///
            /// Zero-sized. Not `Clone` or `Copy`, and only [`Peripherals`] can create it.
            #[derive(Debug)]
            pub struct $Token(ast1060_pac::$Pac);

            // The ownership model assumes a peripheral cannot be shared between threads.
            const _: fn() = || {
                let _ = <$Token as assert_not_sync::AmbiguousIfSync<_>>::some_item;
            };

            #[allow(dead_code, reason = "used as each peripheral's driver moves to tokens (#756)")]
            impl $Token {
                /// Create the token without going through [`Peripherals`].
                ///
                /// # Safety
                /// Same contract as [`Peripherals::steal`], for this one peripheral.
                pub(crate) unsafe fn steal() -> Self {
                    // SAFETY: the caller upholds the ownership contract above.
                    Self(unsafe { ast1060_pac::$Pac::steal() })
                }

                /// Give up the token for the PAC peripheral it owns. Crate-private: only a
                /// driver that has consumed the token may reach the registers.
                pub(crate) fn into_pac(self) -> ast1060_pac::$Pac {
                    self.0
                }
            }

            impl owned::Owned for $Token {
                type Pac = ast1060_pac::$Pac;

                fn release(self) -> Self::Pac {
                    self.0
                }
            }
        )*

        /// One ownership token per AST10x0 peripheral.
        pub struct Peripherals {
            $(
                #[doc = concat!("Token for `", stringify!($Pac), "`.")]
                pub $field: $Token,
            )*
        }

        impl Peripherals {
            /// Returns all the peripheral tokens, once. Later calls return `None`.
            #[must_use]
            pub fn take() -> Option<Self> {
                if TAKEN.swap(true, Ordering::AcqRel) {
                    None
                } else {
                    // SAFETY: the flag guarantees this is the first and only call.
                    Some(unsafe { Self::steal_tokens() })
                }
            }

            /// Returns all the peripheral tokens without checking whether they were taken.
            ///
            /// # Safety
            /// Every peripheral reached through the returned tokens, or through tokens from an
            /// earlier `take()`/`steal()`, must have a single owner at a time. Use this only
            /// where an owner cannot be passed down (an interrupt handler, a panic path) and say
            /// in a `// SAFETY:` comment who owns each peripheral that is used.
            #[must_use]
            pub unsafe fn steal() -> Self {
                TAKEN.store(true, Ordering::Release);
                // SAFETY: the caller upholds the ownership contract above.
                unsafe { Self::steal_tokens() }
            }

            /// # Safety
            /// Same contract as [`Self::steal`].
            unsafe fn steal_tokens() -> Self {
                Self {
                    // SAFETY: the caller upholds the ownership contract of `Self::steal`.
                    $($field: unsafe { $Token::steal() },)*
                }
            }
        }
    };
}

peripherals! {
    spi: Spi => SpiToken,
    spi1: Spi1 => Spi1Token,
    i3cglobal: I3cglobal => I3cglobalToken,
    i3c: I3c => I3cToken,
    i3c1: I3c1 => I3c1Token,
    i3c2: I3c2 => I3c2Token,
    i3c3: I3c3 => I3c3Token,
    gpio: Gpio => GpioToken,
    sgpiom: Sgpiom => SgpiomToken,
    scu: Scu => ScuToken,
    uart: Uart => UartToken,
    uartdma: Uartdma => UartdmaToken,
    i2c: I2c => I2cToken,
    i2c1: I2c1 => I2c1Token,
    i2c2: I2c2 => I2c2Token,
    i2c3: I2c3 => I2c3Token,
    i2c4: I2c4 => I2c4Token,
    i2c5: I2c5 => I2c5Token,
    i2c6: I2c6 => I2c6Token,
    i2c7: I2c7 => I2c7Token,
    i2c8: I2c8 => I2c8Token,
    i2c9: I2c9 => I2c9Token,
    i2c10: I2c10 => I2c10Token,
    i2c11: I2c11 => I2c11Token,
    i2c12: I2c12 => I2c12Token,
    i2c13: I2c13 => I2c13Token,
    i2cglobal: I2cglobal => I2cglobalToken,
    i2cbuff: I2cbuff => I2cbuffToken,
    i2cbuff1: I2cbuff1 => I2cbuff1Token,
    i2cbuff2: I2cbuff2 => I2cbuff2Token,
    i2cbuff3: I2cbuff3 => I2cbuff3Token,
    i2cbuff4: I2cbuff4 => I2cbuff4Token,
    i2cbuff5: I2cbuff5 => I2cbuff5Token,
    i2cbuff6: I2cbuff6 => I2cbuff6Token,
    i2cbuff7: I2cbuff7 => I2cbuff7Token,
    i2cbuff8: I2cbuff8 => I2cbuff8Token,
    i2cbuff9: I2cbuff9 => I2cbuff9Token,
    i2cbuff10: I2cbuff10 => I2cbuff10Token,
    i2cbuff11: I2cbuff11 => I2cbuff11Token,
    i2cbuff12: I2cbuff12 => I2cbuff12Token,
    i2cbuff13: I2cbuff13 => I2cbuff13Token,
    hace: Hace => HaceToken,
    secure: Secure => SecureToken,
    i2cfilter: I2cfilter => I2cfilterToken,
    i2c_filter_thr: I2cFilterThr => I2cFilterThrToken,
    i2c_filter_thr1: I2cFilterThr1 => I2cFilterThr1Token,
    i2c_filter_thr2: I2cFilterThr2 => I2cFilterThr2Token,
    i2c_filter_thr3: I2cFilterThr3 => I2cFilterThr3Token,
    spipf: Spipf => SpipfToken,
    spipf1: Spipf1 => Spipf1Token,
    spipf2: Spipf2 => Spipf2Token,
    spipf3: Spipf3 => Spipf3Token,
    wdt: Wdt => WdtToken,
    wdt1: Wdt1 => Wdt1Token,
    wdt2: Wdt2 => Wdt2Token,
    wdt3: Wdt3 => Wdt3Token,
    fmc: Fmc => FmcToken,
    timer: Timer => TimerToken,
    timer1: Timer1 => Timer1Token,
    timer2: Timer2 => Timer2Token,
    timer3: Timer3 => Timer3Token,
    timer4: Timer4 => Timer4Token,
    timer5: Timer5 => Timer5Token,
    timer6: Timer6 => Timer6Token,
    timer7: Timer7 => Timer7Token,
    timerg: Timerg => TimergToken,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_is_once() {
        // One test fn: `TAKEN` is process-global, so a second test would race this one.
        assert!(Peripherals::take().is_some());
        assert!(Peripherals::take().is_none());
        // SAFETY: test only; no peripheral is touched.
        let _ = unsafe { Peripherals::steal() };
        assert!(Peripherals::take().is_none());
    }
}
