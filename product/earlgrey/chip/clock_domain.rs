// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The clock rates of the product a build is for, from its `earlgrey_product`
//! crate.
#![no_std]

pub use earlgrey_product::{
    AON_CLOCK_HZ, HI_SPEED_PERIPHERAL_CLOCK_HZ, PERIPHERAL_CLOCK_HZ, SYSTEM_CLOCK_HZ,
};
