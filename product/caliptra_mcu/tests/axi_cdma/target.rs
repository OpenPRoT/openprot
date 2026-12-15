// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Copies memory with the AXI CDMA driver on the emulator or the FPGA.
//!
//! The test copies within the staging memory, and from the MCU SRAM to the
//! staging memory.
//!
//! On the FPGA, the MCI serves the MCU SRAM only to a transfer with the
//! AxUSER value of the MCU. The test skips that copy on a bitstream without
//! the `cdma_axi_user` register.
//!
//! The test starts no transfer that ends with an error. The emulator does not
//! report one.

#![no_std]
#![no_main]

use core::ptr::{with_exposed_provenance, with_exposed_provenance_mut};

use entry::exit;
use target_common::{declare_target, TargetInterface};
use veer_axi_cdma::{AxiCdma, Destination, Error, Source, AXI_CDMA_ADDR};
use {codegen as _, console_backend as _};

/// Offset in the staging memory of the part that the test uses. On the
/// emulator, the MCU ROM hides the first 64 KiB of the staging memory from
/// the MCU.
const TEST_OFFSET: u32 = 0x2_0000;

/// Size in bytes of the part of the staging memory that the test uses.
const TEST_SIZE: usize = 0x4000;

/// AXI address of the part of the staging memory that the test uses. The
/// staging memory is the FPGA's staging SRAM and the emulator's external test
/// SRAM.
const STAGING_AXI: u32 = 0xb00c_0000 + TEST_OFFSET;

/// The MCU's address of the same memory.
#[cfg(feature = "fpga")]
const STAGING: usize = STAGING_AXI as usize;
#[cfg(not(feature = "fpga"))]
const STAGING: usize = 0x8000_0000 + TEST_OFFSET as usize;

/// Offsets in the test's memory of the source and the destinations.
const SOURCE: usize = 0;
const WHOLE_WORDS: usize = 0x1000;
const PARTIAL_WORD: usize = 0x2000;
const FROM_MCU_SRAM: usize = 0x3000;

/// Words that the test copies within the staging memory.
const WORDS: usize = 256;

/// The test's memory, which the copies write.
// SAFETY: the staging memory answers the CDMA's transfers, and nothing else in
// the image uses it.
static TEST_MEMORY: Destination = unsafe { Destination::new(STAGING_AXI, TEST_SIZE) };

/// The part of the test's memory that the copies within it read.
// SAFETY: as for `TEST_MEMORY`.
static STAGING_SOURCE: Source = unsafe { Source::new(STAGING_AXI, 4 * WORDS) };

/// The value of the destination words before a copy.
const BEFORE: u32 = 0xdead_beef;

/// Words in the MCU SRAM that the test copies to the staging memory. The
/// image runs from the MCU SRAM.
static MCU_SRAM_WORDS: [u32; 64] = {
    let mut words = [0; 64];
    let mut i = 0;
    while i < words.len() {
        words[i] = !pattern(i);
        i += 1;
    }
    words
};

const fn pattern(i: usize) -> u32 {
    0x5eed_0000 ^ (i as u32).wrapping_mul(0x0101_0101)
}

/// The MCU's address of the word at `offset` in the test's memory.
const fn word_addr(offset: usize) -> usize {
    STAGING + ((offset % TEST_SIZE) & !3)
}

fn read_word(offset: usize) -> u32 {
    // SAFETY: the address is a multiple of 4 inside the staging memory. The
    // kernel can access that memory, and nothing else on the MCU uses it.
    unsafe { with_exposed_provenance::<u32>(word_addr(offset)).read_volatile() }
}

fn write_word(offset: usize, value: u32) {
    // SAFETY: as for `read_word`.
    unsafe { with_exposed_provenance_mut::<u32>(word_addr(offset)).write_volatile(value) }
}

fn name(error: Error) -> &'static str {
    match error {
        Error::InvalidArgument => "invalid argument",
        Error::McuMemoryNotReadable => "MCU memory not readable",
        Error::Busy => "busy",
        Error::Halted => "halted",
        Error::Timeout => "timeout",
        Error::ResetTimeout => "reset timeout",
        Error::Internal => "internal error",
        Error::Subordinate => "subordinate error",
        Error::Decode => "decode error",
    }
}

/// Logs the error of the copy to `to` in the test's memory.
fn report(result: Result<(), Error>, to: usize, failure: &'static str) -> Result<(), &'static str> {
    result.map_err(|error| {
        pw_log::info!("copy to offset {:#x}: {}", to as u32, name(error) as &str);
        failure
    })
}

/// Copies `len` bytes from `from` in `src` to `to` in the test's memory.
fn copy(
    cdma: &mut AxiCdma,
    src: &Source,
    from: usize,
    to: usize,
    len: usize,
    failure: &'static str,
) -> Result<(), &'static str> {
    report(
        cdma.copy_between(src, from, &TEST_MEMORY, to, len),
        to,
        failure,
    )
}

fn check_staging(cdma: &mut AxiCdma) -> Result<(), &'static str> {
    for i in 0..WORDS {
        write_word(SOURCE + 4 * i, pattern(i));
    }
    // One word more than the copy writes.
    for i in 0..=WORDS {
        write_word(WHOLE_WORDS + 4 * i, BEFORE);
    }
    copy(
        cdma,
        &STAGING_SOURCE,
        SOURCE,
        WHOLE_WORDS,
        4 * WORDS,
        "the copy within the staging memory failed",
    )?;
    for i in 0..WORDS {
        if read_word(WHOLE_WORDS + 4 * i) != pattern(i) {
            return Err("the copy within the staging memory has the wrong data");
        }
    }
    if read_word(WHOLE_WORDS + 4 * WORDS) != BEFORE {
        return Err("the copy wrote past the end of its destination");
    }

    // Six bytes: the copy writes the low half of the second word.
    write_word(PARTIAL_WORD, BEFORE);
    write_word(PARTIAL_WORD + 4, BEFORE);
    copy(
        cdma,
        &STAGING_SOURCE,
        SOURCE,
        PARTIAL_WORD,
        6,
        "the copy of six bytes failed",
    )?;
    if read_word(PARTIAL_WORD) != pattern(0)
        || read_word(PARTIAL_WORD + 4) != (BEFORE & 0xffff_0000) | (pattern(1) & 0xffff)
    {
        return Err("the copy of six bytes has the wrong data");
    }
    Ok(())
}

/// Sets the AxUSER value of the CDMA's transfers to the MCU's. Returns
/// whether the bitstream can set the value.
#[cfg(feature = "fpga")]
fn use_mcu_user() -> bool {
    // SAFETY: the image runs on the FPGA, in the kernel, which can access
    // the wrapper registers. Nothing else in the image uses these registers.
    let mut user = unsafe { caliptra_mcu_fpga_axi_cdma_user::FpgaCdmaUser::new() };
    if !user.is_present() {
        return false;
    }
    let mcu_user = user.mcu_user();
    pw_log::info!("AxUSER of the MCU: {:#x}", mcu_user as u32);
    user.set(mcu_user);
    true
}

/// The emulator's CDMA reads the MCU SRAM without an AxUSER value.
#[cfg(not(feature = "fpga"))]
fn use_mcu_user() -> bool {
    true
}

fn check_mcu_sram(cdma: &mut AxiCdma) -> Result<(), &'static str> {
    if !use_mcu_user() {
        pw_log::info!("No cdma_axi_user register: skipping the copy from the MCU SRAM");
        return Ok(());
    }
    // SAFETY: the image's data is in the MCU SRAM, which has the same address
    // for the MCU and on the AXI bus. `use_mcu_user` set the AxUSER value
    // that the FPGA's MCI serves the MCU SRAM to, and the emulator's CDMA
    // reads the MCU SRAM.
    unsafe { cdma.assume_reads_mcu_memory() };
    for i in 0..MCU_SRAM_WORDS.len() {
        write_word(FROM_MCU_SRAM + 4 * i, BEFORE);
    }
    report(
        cdma.copy_from(
            &MCU_SRAM_WORDS,
            &TEST_MEMORY,
            FROM_MCU_SRAM,
            size_of_val(&MCU_SRAM_WORDS),
        ),
        FROM_MCU_SRAM,
        "the copy from the MCU SRAM failed",
    )?;
    for (i, word) in MCU_SRAM_WORDS.iter().enumerate() {
        if read_word(FROM_MCU_SRAM + 4 * i) != *word {
            return Err("the copy from the MCU SRAM has the wrong data");
        }
    }
    Ok(())
}

fn run() -> Result<(), &'static str> {
    // SAFETY: this code runs in the kernel, which can access the CDMA's
    // registers. Nothing else in the image uses the CDMA.
    let mut cdma = unsafe { AxiCdma::new(AXI_CDMA_ADDR) };
    cdma.reset().map_err(|_| "the reset did not end")?;
    check_staging(&mut cdma)?;
    pw_log::info!("Copies within the staging memory passed");
    check_mcu_sram(&mut cdma)?;
    Ok(())
}

pub struct Target {}

impl TargetInterface for Target {
    const NAME: &'static str = "Caliptra-MCU AXI CDMA";

    fn main() -> ! {
        match run() {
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
