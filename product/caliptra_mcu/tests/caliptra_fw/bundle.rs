// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Caliptra firmware bundle that the test image boots with.

#![no_std]

/// The bundle: its manifest, then the FMC and runtime images.
pub static BUNDLE: &[u8] = include_bytes!("caliptra_firmware.bin");
