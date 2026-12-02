// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use openprot_hal_blocking::gpio_port::GpioErrorKind;

use super::hal_impl::SgpiomBankPort;
use super::SgpiomRegisterBlock;
use crate::block::Block;

/// Concrete SGPIOM controller owning up to `N` child bank ports (US-01, US-05).
///
/// Each slot is `Option<SgpiomBankPort>` so that absent banks (disabled in
/// Devicetree) are represented safely without crashing callers (US-07).
/// Operations on one bank do not affect any other bank.
pub struct SgpiomController<const N: usize, B> {
    banks: [Option<SgpiomBankPort<B>>; N],
}

impl<const N: usize, B: Block<SgpiomRegisterBlock>> SgpiomController<N, B> {
    /// Construct from an array of optional bank instances.
    pub fn new(banks: [Option<SgpiomBankPort<B>>; N]) -> Self {
        Self { banks }
    }

    /// Return the total number of bank slots (present or absent).
    pub fn num_banks(&self) -> usize {
        N
    }

    /// Obtain a mutable reference to the bank at `index`.
    ///
    /// Returns `Err(GpioErrorKind::InvalidPort)` when the index is out of range
    /// or the bank slot is absent.
    pub fn bank(&mut self, index: usize) -> Result<&mut SgpiomBankPort<B>, GpioErrorKind> {
        self.banks
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or(GpioErrorKind::InvalidPort)
    }

    /// Return `None` when the bank is absent; never errors.
    /// Prefer this for optional-bank patterns (US-07).
    pub fn bank_opt(&mut self, index: usize) -> Option<&mut SgpiomBankPort<B>> {
        self.banks.get_mut(index)?.as_mut()
    }
}
