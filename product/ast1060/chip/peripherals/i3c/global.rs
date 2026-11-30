// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The AST1060 I3C global block, owned.
//!
//! One block serves all four buses: it packs a reg0/reg1 pair for each. It is shared the way
//! the SCU is, so build one [`I3cGlobal`] from its token and lend it as `&I3cGlobal` to every
//! [`I3c`](super::device::I3c) driver.

use crate::tokens::I3cglobal as I3cglobalToken;
use ast1060_pac::i3cglobal::RegisterBlock;

/// The I3C global register block. Lend it to each bus driver as `&I3cGlobal`.
pub struct I3cGlobal {
    regs: ast1060_pac::I3cglobal,
}

impl I3cGlobal {
    /// Take ownership of the I3C global block, proven by its token.
    #[must_use]
    pub fn new(token: I3cglobalToken) -> Self {
        Self {
            regs: token.into_pac(),
        }
    }

    /// The register block, through the PAC peripheral's safe `Deref`.
    #[inline]
    pub(crate) fn regs(&self) -> &RegisterBlock {
        &self.regs
    }
}
