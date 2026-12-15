// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The clock rates of Earl Grey silicon.
//! `//product/earlgrey:product.bzl` lists what a product crate exports.
#![no_std]

/// Rate of the system clock, which is also the rate of `mtime`.
pub const SYSTEM_CLOCK_HZ: u64 = 100_000_000;

/// Rate of the peripheral clock.
pub const PERIPHERAL_CLOCK_HZ: u64 = 24_000_000;

/// Rate of the high-speed peripheral clock.
pub const HI_SPEED_PERIPHERAL_CLOCK_HZ: u64 = 96_000_000;

/// Rate of the always-on clock.
pub const AON_CLOCK_HZ: u64 = 200_000;
