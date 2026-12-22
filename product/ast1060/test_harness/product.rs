// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The clock rate of the AST1060 test harness board.
//! `//product/ast1060:product.bzl` lists what a product crate exports.
#![no_std]

/// Rate of the clock that drives SysTick.
pub const SYS_TICK_HZ: u32 = 200_000_000;
