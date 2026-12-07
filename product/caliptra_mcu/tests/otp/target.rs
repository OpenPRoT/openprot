// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Reads and writes fuses of the emulator or the FPGA with the OTP driver.
//!
//! The test writes a word of the `VENDOR_TEST` fuses. The test runner sets
//! up the OTP memory before each run, so the write does not last.

#![no_std]
#![no_main]

use caliptra_ss_registers::fuses;
use entry::exit;
use kernel_config::OTP_BASE;
use target_common::{declare_target, TargetInterface};
use veer_otp::{Error, ErrorCode, MmioBlock, Otp, Reg};
use {codegen as _, console_backend as _};

/// The last word of the `VENDOR_TEST` fuses.
const TEST_WORD: usize = fuses::OTP_VENDOR_TEST.byte_offset + fuses::OTP_VENDOR_TEST.byte_size - 4;

/// The hash of the vendor public keys that the test runner puts in the fuses
/// (`DEFAULT_VENDOR_PK_HASH` in `//product/caliptra_mcu/tooling:caliptra_runner.bzl`).
const VENDOR_PK_HASH: [u32; 12] = [
    0xb17c_a877,
    0x6666_57cc,
    0xd100_e692,
    0x6c72_06b6,
    0x0c99_5cb6,
    0x8992_c6c9,
    0xbaef_ce72,
    0x8af0_5441,
    0xdee1_ff41,
    0x5adf_c187,
    0xe1e4_edb4,
    0xd3b2_d909,
];

/// The error code of a write that has a 0 for a bit that is 1. The emulator
/// reports the code in another register than the one the driver reads.
#[cfg(feature = "fpga")]
const WRITE_BLANK: ErrorCode = ErrorCode::MacroWriteBlank;
#[cfg(not(feature = "fpga"))]
const WRITE_BLANK: ErrorCode = ErrorCode::None;

/// Sets `DIRECT_ACCESS_REGWEN`, which is 0 after reset in the emulator's
/// model. The driver takes the DAI as locked while the register reads 0.
///
/// TODO: remove this when the emulator implements the register:
/// <https://github.com/chipsalliance/caliptra-mcu-sw/issues/2455>.
#[cfg(not(feature = "fpga"))]
fn enable_dai_writes(mmio: &mut MmioBlock<Reg>) {
    use veer_otp::Mmio;
    mmio.write(Reg::DirectAccessRegwen, 1);
}

/// The controller sets `DIRECT_ACCESS_REGWEN` on reset.
#[cfg(feature = "fpga")]
fn enable_dai_writes(_mmio: &mut MmioBlock<Reg>) {}

fn run(otp: &mut Otp) -> Result<(), &'static str> {
    let status = otp.status();
    if !status.dai_idle() {
        return Err("the DAI is not idle");
    }
    if status.errors() != 0 {
        return Err("the controller reports an error");
    }

    let mut hash = [0u32; 12];
    otp.read(
        fuses::OTP_CPTRA_CORE_VENDOR_PK_HASH_0.byte_offset,
        &mut hash,
    )
    .map_err(|_| "reading the vendor public key hash failed")?;
    if hash != VENDOR_PK_HASH {
        return Err("the vendor public key hash is not the one of the test runner");
    }

    // The digest is an 8-byte place.
    let digest = fuses::VENDOR_HASHES_MANUF_PARTITION
        .digest_offset
        .ok_or("the partition has no digest")?;
    let mut words = [0u32; 2];
    otp.read(digest, &mut words)
        .map_err(|_| "reading a digest failed")?;

    let end = fuses::LIFE_CYCLE_BYTE_OFFSET + fuses::LIFE_CYCLE_BYTE_SIZE;
    if otp.read_word(end) != Err(Error::Address) {
        return Err("read an offset that is in no partition");
    }

    let before = otp
        .read_word(TEST_WORD)
        .map_err(|_| "reading the test word failed")?;
    let value = before | 0x5;
    otp.write(TEST_WORD, &[value])
        .map_err(|_| "writing the test word failed")?;
    if otp.read_word(TEST_WORD) != Ok(value) {
        return Err("the test word does not read as written");
    }
    // A write sets bits. It can repeat the bits that are set.
    otp.write(TEST_WORD, &[value | 0xa0])
        .map_err(|_| "writing more bits failed")?;
    if otp.read_word(TEST_WORD) != Ok(value | 0xa0) {
        return Err("the test word does not have the bits of both writes");
    }

    match otp.write(TEST_WORD, &[value & !1]) {
        Err(Error::Dai(code)) if code == WRITE_BLANK => {}
        Err(Error::Dai(_)) => return Err("a write of 0 to a set bit had another error code"),
        _ => return Err("a write of 0 to a set bit did not fail"),
    }
    // The DAI takes the next command, which clears the error.
    if otp.read_word(TEST_WORD) != Ok(value | 0xa0) {
        return Err("the read after the failed write failed");
    }
    if otp.status().errors() != 0 {
        return Err("the error of the DAI was not cleared");
    }
    Ok(())
}

pub struct Target {}

impl TargetInterface for Target {
    const NAME: &'static str = "Caliptra-MCU OTP";

    fn main() -> ! {
        // SAFETY: this code runs in the kernel, which can access the
        // registers of the OTP fuse controller, and this image has no other
        // user of the DAI.
        let mut mmio = unsafe { MmioBlock::new(OTP_BASE) };
        enable_dai_writes(&mut mmio);
        let mut otp = Otp::with_mmio(mmio);
        match run(&mut otp) {
            Ok(()) => {
                pw_log::info!("PASS");
                exit(0);
            }
            Err(reason) => {
                pw_log::info!("FAIL: {}", reason as &str);
                exit(1);
            }
        }
    }
}

declare_target!(Target);
