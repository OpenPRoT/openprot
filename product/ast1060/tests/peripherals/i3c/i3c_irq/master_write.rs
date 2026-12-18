// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The private write of the controller to the target. Both images of the test
//! build this file, so the controller sends the bytes the target checks.

/// The length of the write: 68 bytes, the smallest max write length of OCP
/// Secure Firmware Recovery 1.2 and the capture of the target
/// (`IBI_MWR_DATA_MAX`).
pub const LEN: usize = 68;

/// The first bytes of the write.
const HEAD: [u8; 16] = [
    0xde, 0xad, 0xbe, 0xef, 0xca, 0xfe, 0xba, 0xbe, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
];

// The counting bytes below hold their offset in 1 byte.
const _: () = assert!(LEN <= 256);

/// The bytes of the write: [`HEAD`], then each byte counts up from its offset.
/// The table is built at compile time, so no conversion can fail at run time.
pub const DATA: [u8; LEN] = {
    let mut data = [0u8; LEN];
    let mut i = 0;
    while i < LEN {
        data[i] = if i < HEAD.len() {
            HEAD[i]
        } else {
            // `LEN <= 256` keeps `i` below 256.
            #[allow(clippy::cast_possible_truncation)]
            let offset = i as u8;
            offset
        };
        i += 1;
    }
    data
};
