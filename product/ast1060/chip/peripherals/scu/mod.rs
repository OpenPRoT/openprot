// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! AST10x0 System Control Unit (SCU) module.

pub mod cache;
pub mod clock;
pub mod device;
pub mod hace;
pub mod i3c;
pub mod pinctrl;
pub mod pinmux;
pub mod pins;
pub mod reset;
pub mod routing;
pub mod status;
pub mod types;

pub use device::Scu;
pub use pinctrl::PinctrlPin;
pub use pinmux::route;
pub use routing::SpimGpioOriVal;
pub use types::{
    ClockRegisterHalf, ScuError, ScuExtMuxSelect, ScuRegisterHalf, SpiMonitorInstance,
    SpiMonitorPassthrough, SpiMonitorSource,
};
