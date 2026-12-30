// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Static Memory Controller (SMC) HAL
//!
//! Provides safe abstractions over the FMC (Firmware Memory Controller)
//! and SPI1/SPI2 flash controllers.

pub mod block;
pub mod controller;
pub mod device;
pub mod fmc;
mod helpers;
pub mod interrupts;
pub mod spi;
pub mod types;

/// The PAC register blocks of the three controllers, for an [`SmcInstance`]'s `Block`:
/// FMC, SPI1 and SPI2.
pub use ast1060_pac::{Fmc as FmcBlock, Spi as Spi1Block, Spi1 as Spi2Block};
pub use block::SmcRegs;
pub use controller::{
    Cs, GeometrySource, Pinned, Ready, ReadySmc, Smc, SmcMode, SmcToken, UninitSmc, Uninitialized,
};
pub use device::{
    BlockDeviceInfo, FlashAddressingPolicy, FlashCommandProfile, JedecId, SpiNorBlockDevice,
    SpiNorFlash, SpiNorFlashDevice,
};
pub use fmc::{FmcReady, FmcUninit};
pub use interrupts::{SmcInterrupt, SmcInterruptDecoder};
pub use spi::{SpiReady, SpiTransaction, SpiUninit};
pub use types::{
    AddressWidth, ChipSelect, Discover, FlashConfig, SmcConfig, SmcController, SmcError,
    SmcInstance, SmcRetryable, SmcTopology, TransferMode,
};
pub use util_sfdp::FlashGeometry;

/// Result type for SMC operations
pub type Result<T> = core::result::Result<T, SmcError>;
