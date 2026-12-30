// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! FMC-specialized wrapper around the generic SMC controller.
//!
//! # FMC vs SPI1/SPI2
//!
//! This module provides an abstraction **exclusively for the FMC (Firmware Memory Controller)**
//! block. The FMC connects directly to flash without SPI-monitor interception.
//!
//! **SPI1 and SPI2** (application SPI controllers that route through SPIPF monitor) are
//! handled by the separate [`crate::smc::spi`] module, not here.
//!
//! - **FMC**: Single dedicated flash controller, no SPI-monitor support, boot-time device
//! - **SPI1/SPI2**: Multi-instance application controllers with optional SPIPF monitoring
//!
//! See [`crate::smc`] module-level documentation for the full taxonomy.

use crate::smc::controller::{Cs, ReadySmc, SmcToken, UninitSmc};
use crate::smc::types::{SmcController, SmcError, SmcInstance};
use crate::tokens::Owned;

/// FMC handle before hardware initialization.
pub struct FmcUninit<I: SmcInstance> {
    inner: UninitSmc<I>,
}

/// FMC handle after hardware initialization.
///
/// Per-chip operations (read, transfer, DMA) are reached through a [`Cs`] handle
/// vended by [`FmcReady::cs0`] / [`FmcReady::cs1`]; the chip select is baked into
/// that handle rather than passed on every call.
pub struct FmcReady<I: SmcInstance> {
    inner: ReadySmc<I>,
}

impl<I: SmcInstance> FmcUninit<I> {
    /// Take ownership of the FMC, proven by its token (`Peripherals::fmc`).
    #[must_use]
    pub fn new<T>(token: T) -> Self
    where
        T: SmcToken + Owned<Pac = I::Block>,
    {
        const {
            assert!(
                matches!(I::CONTROLLER, SmcController::Fmc),
                "FmcUninit requires an SmcInstance whose CONTROLLER is Fmc"
            );
        }
        Self {
            inner: UninitSmc::<I>::new(token),
        }
    }

    /// Build the FMC over register blocks that are not reached through a token, such as
    /// the userspace flash server's memory-mapped grant. Kernel code should use
    /// [`new`](Self::new).
    #[must_use]
    pub fn from_block(block: I::Block) -> Self {
        const {
            assert!(
                matches!(I::CONTROLLER, SmcController::Fmc),
                "FmcUninit requires an SmcInstance whose CONTROLLER is Fmc"
            );
        }
        Self {
            inner: UninitSmc::<I>::from_block(block),
        }
    }

    /// Initialize FMC hardware and transition to ready state.
    pub fn init(self) -> Result<FmcReady<I>, SmcError> {
        Ok(FmcReady {
            inner: self.inner.init()?,
        })
    }
}

impl<I: SmcInstance> FmcReady<I> {
    /// Build a handle for CS0 from its init-resolved geometry.
    pub fn cs0(&mut self) -> Result<Cs<'_>, SmcError> {
        self.inner.cs0()
    }

    /// Build a handle for CS1 from its init-resolved geometry.
    pub fn cs1(&mut self) -> Result<Cs<'_>, SmcError> {
        self.inner.cs1()
    }

    /// Check if FMC is ready for operations.
    pub fn is_ready(&self) -> bool {
        self.inner.is_ready()
    }

    /// Get the controller identifier.
    pub fn controller_id(&self) -> SmcController {
        self.inner.controller_id()
    }

    #[doc(hidden)]
    pub fn test_force_dma_in_flight(&mut self) {
        self.inner.test_force_dma_in_flight();
    }
}
