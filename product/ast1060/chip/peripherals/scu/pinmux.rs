// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SCU routing: `route` flushes the boot pin-mux (each pin's authored route) in one panic-free pass.
//!
//! `route` is not gated by a `Region` or recorded as a claim: `ScuBlock`/`ScuMmio` are a
//! silicon-fixed singleton (see `ScuMmio`'s `RegisterAccess` impl), not something a process is
//! granted through `system.json5`. It is meant to run once, from privileged boot code, same as
//! the other boot-time SCU users. Closing that gap — so two processes racing to mux the SCU
//! is as visible as two processes racing to drive the same GPIO pin — is tracked as follow-up
//! work, not done here.

use super::device::Scu;
use super::pins::{ScuBlock, ScuMmio};
use crate::hal::field_mux::MuxRoutes;

/// Route the whole board in one call: hand *every* pin handle as a single tuple so all routes fold to one RMW per register at compile time — call this exactly once per board.
///
/// The write-protect unlock goes through `scu`, so it nests with any other [`Scu::unlock_and_lock_after`] caller instead of re-locking the SCU under it.
pub fn route<H: MuxRoutes<ScuBlock>>(scu: &Scu, handle: H) {
    scu.unlock_and_lock_after(|_| {
        // HACK: full MAX_REGS-wide COALESCED lands in rodata; exact-N trim dropped to shed generic_const_exprs.
        crate::hal::field_mux::apply(&ScuMmio, &handle);
    });
}
