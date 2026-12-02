// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The bound every register-block-generic driver uses for its block.

use core::ops::Deref;

/// A peripheral's register block of type `RB`: the PAC peripheral from its token (for example
/// `ast1060_pac::Uart`), or any other type that derefs to the block, such as
/// [`Mmio`](crate::mmio::Mmio) for a userspace owner or a leaked fake in a host test.
///
/// Implemented for every such type, so a driver written `Usart<U: Block<RegisterBlock>>` accepts
/// all of them.
pub trait Block<RB: ?Sized>: Deref<Target = RB> {}

impl<RB: ?Sized, T: Deref<Target = RB>> Block<RB> for T {}
