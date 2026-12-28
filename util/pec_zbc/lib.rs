// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! A [`Pec`] engine for RISC-V cores with the `Zbc` carryless multiply.
//!
//! `util_pec` computes the PEC with a lookup table by default. On a core with
//! `Zbc` and `Zbb`, [`ZbcPec`] folds a byte into the CRC with an xor and two
//! carryless multiplies, with no table. Pass it to a transport's `with_pec`.
//!
//! The `fast_pec` feature adds a loop that folds a 32-bit word with a byte swap
//! and the same three operations. The byte loop then takes only the bytes around
//! the aligned words, and data under 8 bytes. The Bazel flag
//! `//util/pec_zbc:fast_pec` sets the feature and is on by default.
//!
//! This is its own crate so the transports stay free of `unsafe`. [`ZbcPec`]
//! exists only when the crate is built with `-C target-feature=+zbb,+zbc` for
//! RISC-V; elsewhere the crate is empty and `util_pec::SoftwarePec` is used.

#![cfg_attr(not(test), no_std)]

#[cfg(all(
    target_arch = "riscv32",
    target_feature = "zbb",
    target_feature = "zbc"
))]
pub use zbc::ZbcPec;

/// The CRC arithmetic, which the tests also run on the host.
#[cfg(any(
    test,
    all(
        target_arch = "riscv32",
        target_feature = "zbb",
        target_feature = "zbc"
    )
))]
mod arithmetic {
    /// The polynomial `P = x^8 + x^2 + x + 1` without its top bit, in the top byte
    /// of a word.
    const POLY: u32 = 0x07 << 24;

    /// Bits 1 to 32 of `x^40 / P`, the Barrett constant for a 32-bit dividend.
    const QUOTIENT: u32 = 0x838a_b50b;

    /// Returns `x * x^8 mod P` in the top byte, with the other bits zero.
    ///
    /// This is a Barrett reduction. The quotient is bits 32 to 63 of `x` times
    /// `x^40 / P`. Bit 0 of that constant only reaches bits 0 to 31 of the product,
    /// so it is left out, and `clmulr`, which returns bits 31 to 62, gives the
    /// quotient. The remainder is the low byte of the quotient times `P`. `P` has
    /// its low byte in the top byte of [`POLY`], so `clmul` drops the rest.
    ///
    /// The multiplies are parameters so the tests can run the same arithmetic on
    /// the host.
    #[inline(always)]
    fn reduce(clmul: impl Fn(u32, u32) -> u32, clmulr: impl Fn(u32, u32) -> u32, x: u32) -> u32 {
        clmul(clmulr(x, QUOTIENT), POLY)
    }

    /// Folds `data` into `crc`, two words at a time where it can if `fast_pec` is
    /// on.
    ///
    /// The running CRC is in the top byte of `state`, where it lines up with the
    /// first byte of the next big-endian word.
    #[inline(always)]
    pub fn crc8(
        clmul: impl Fn(u32, u32) -> u32,
        clmulr: impl Fn(u32, u32) -> u32,
        crc: u8,
        data: &[u8],
    ) -> u8 {
        let fold_word = |state: u32, word: u32| reduce(&clmul, &clmulr, state ^ u32::from_be(word));
        let fold_byte =
            |state: u32, &byte: &u8| reduce(&clmul, &clmulr, (state >> 24) ^ u32::from(byte));

        let mut state = u32::from(crc) << 24;
        let mut bytes = data;
        // Finding the aligned words costs more than it saves on a few bytes, such as
        // the address byte that starts every PEC.
        if cfg!(feature = "fast_pec") && data.len() >= 8 {
            // SAFETY: every bit pattern is a valid `u32`.
            // nosemgrep
            let (head, words, tail) = unsafe { data.align_to::<u32>() };
            let (pairs, last) = words.as_chunks::<2>();

            state = head.iter().fold(state, fold_byte);
            for &[first, second] in pairs {
                state = fold_word(fold_word(state, first), second);
            }
            if let Some(&word) = last.first() {
                state = fold_word(state, word);
            }
            bytes = tail;
        }
        (bytes.iter().fold(state, fold_byte) >> 24) as u8
    }
}

/// The engine, which runs the arithmetic with the `Zbc` instructions.
#[cfg(all(
    target_arch = "riscv32",
    target_feature = "zbb",
    target_feature = "zbc"
))]
mod zbc {
    use util_pec::Pec;

    use crate::arithmetic::crc8;

    /// Wraps a `Zbc` instruction that reads two registers and writes one.
    ///
    /// `target_feature` makes the assembler accept the instruction in whichever
    /// crate this ends up in. The function is `#[inline]` into [`update_zbc`], which
    /// has the same feature; without the attribute, inlining `ZbcPec::update` into a
    /// crate built without `+zbc` fails to assemble.
    macro_rules! zbc_instruction {
        ($name:ident) => {
            #[target_feature(enable = "zbc")]
            #[inline]
            fn $name(a: u32, b: u32) -> u32 {
                let r: u32;
                // SAFETY: the instruction reads two registers and writes one. It
                // touches no memory, has no side effects and cannot trap, and this
                // function is compiled with `zbc` enabled.
                // nosemgrep
                unsafe {
                    core::arch::asm!(
                        concat!(stringify!($name), " {r}, {r}, {b}"),
                        r = inlateout(reg) a => r,
                        b = in(reg) b,
                        options(pure, nomem, nostack),
                    );
                }
                r
            }
        };
    }

    zbc_instruction!(clmul);
    zbc_instruction!(clmulr);

    /// The whole CRC loop with `zbb` and `zbc` enabled, so the instructions inline
    /// into it.
    #[target_feature(enable = "zbb,zbc")]
    fn update_zbc(crc: u8, data: &[u8]) -> u8 {
        crc8(|a, b| clmul(a, b), |a, b| clmulr(a, b), crc, data)
    }

    /// Computes the PEC with the `Zbc` carryless multiplies.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct ZbcPec;

    impl Pec for ZbcPec {
        fn update(&self, crc: u8, data: &[u8]) -> u8 {
            // SAFETY: this impl only exists when the build enables `zbb` and `zbc`, so
            // the core is known to implement what `update_zbc` requires.
            // nosemgrep
            unsafe { update_zbc(crc, data) }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::arithmetic::crc8;

    /// The full 63-bit carryless product.
    fn product(a: u32, b: u32) -> u64 {
        (0..32)
            .filter(|i| b >> i & 1 != 0)
            .fold(0, |r, i| r ^ u64::from(a) << i)
    }

    /// The engine with software multiplies in place of the instructions.
    fn crc8_model(crc: u8, data: &[u8]) -> u8 {
        crc8(
            |a, b| product(a, b) as u32,
            |a, b| (product(a, b) >> 31) as u32,
            crc,
            data,
        )
    }

    /// The definition: eight shift-and-xor rounds a byte.
    fn crc8_bitwise(crc: u8, data: &[u8]) -> u8 {
        data.iter().fold(crc, |crc, &byte| {
            (0..8).fold(crc ^ byte, |crc, _| {
                (crc << 1) ^ if crc & 0x80 != 0 { 0x07 } else { 0 }
            })
        })
    }

    #[repr(align(4))]
    struct Aligned([u8; 80]);

    #[test]
    fn matches_the_definition_for_all_crcs_and_bytes() {
        for crc in 0..=255 {
            for byte in 0..=255 {
                assert_eq!(
                    crc8_model(crc, &[byte]),
                    crc8_bitwise(crc, &[byte]),
                    "crc {crc:#04x} byte {byte:#04x}"
                );
            }
        }
    }

    #[test]
    fn matches_the_definition_for_every_bit_of_a_word() {
        // The CRC is linear, so the single-bit words determine all the others.
        for bit in 0..32 {
            let word = Aligned(core::array::from_fn(|i| match i {
                0..4 => (1u32 << bit).to_be_bytes()[i],
                _ => 0,
            }));
            assert_eq!(
                crc8_model(0, &word.0[..4]),
                crc8_bitwise(0, &word.0[..4]),
                "bit {bit}"
            );
        }
    }

    #[test]
    fn matches_the_definition_at_every_alignment_and_length() {
        let data = Aligned(core::array::from_fn(|i| {
            (i as u8).wrapping_mul(0x9d) ^ 0x5a
        }));
        for start in 0..4 {
            for end in start..=data.0.len() {
                let data = &data.0[start..end];
                for crc in [0, 0x01, 0x80, 0xff] {
                    assert_eq!(
                        crc8_model(crc, data),
                        crc8_bitwise(crc, data),
                        "crc {crc:#04x} bytes {start}..{end}"
                    );
                }
            }
        }
    }

    #[test]
    fn check_value() {
        // CRC-8/SMBUS check value for "123456789".
        assert_eq!(crc8_model(0, b"123456789"), 0xF4);
    }
}
