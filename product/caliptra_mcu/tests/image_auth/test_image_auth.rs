// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the driver for the authorization and activation of SoC images by
//! the Caliptra core.
//!
//! The SoC manifest of the test lists two SoC images after the MCU image.
//! `BUILD.bazel` gives their bytes, identifiers and addresses, and [`FIRST`]
//! and [`SECOND`] repeat them. The addresses are in the staging memory,
//! which the MCU reads and writes as memory and Caliptra reads over AXI. The
//! staging memory is the FPGA's staging SRAM and the emulator's external test
//! SRAM.
//!
//! The test checks:
//!
//! - The image information of the MCU image and of both SoC images, and the
//!   error for an image that the manifest does not list.
//! - Authorization with a digest from the caller: the right digest, the
//!   digest of the other image, and an image that the manifest does not
//!   list.
//! - Authorization with a digest that Caliptra computes at the load address
//!   and at the staging address, before and after the test writes the image
//!   there, and with a wrong size.
//! - That authorization leaves Caliptra's PCR 31 as it is, and that
//!   authorization with a measurement changes it only when the image is
//!   authorized.
//! - Activation: the lists that the driver rejects, an image that the
//!   manifest does not list, one image and two images. The test reads the
//!   bits of the images in `SS_GENERIC_FW_EXEC_CTRL`.
//!
//! The test is a userspace app because the stack of the kernel's bootstrap
//! thread is too small for it.

#![no_std]
#![no_main]

use core::mem::offset_of;
use core::ptr::with_exposed_provenance_mut;

use caliptra_ss_registers::soc;
use kernel_config::{MBOX_BASE, SOC_IFC_BASE};
use openprot_hal_blocking::digest::owned::{DigestInit, DigestOp};
use openprot_hal_blocking::digest::{Digest, Sha2_384};
use openprot_hal_blocking::image_auth::{
    ActivateImages, AuthorizeImage, Error as _, ErrorKind, Evidence, GetImageInfo, ImageId,
};
use pw_status::Error;
use userspace::{entry, syscall};
use veer_caliptra_mailbox::{Mailbox, MailboxError};
use veer_image_auth::{CaliptraImageAuth, CaliptraImageAuthError, MAX_ACTIVATE_IMAGES, MCU_IMAGE};
use veer_mmio::{Mmio, MmioBlock, Register};
use veer_pcr_quote::{CaliptraPcrQuote, PcrQuoteEcdsaP384, NONCE_SIZE};
use veer_sha::CaliptraSha;

/// Offset in the staging memory of the part that the test uses. On the
/// emulator, the MCU ROM hides the first 64 KiB of the staging memory from
/// the MCU.
const TEST_OFFSET: usize = 0x2_0000;

/// Size in bytes of the part of the staging memory that the test uses.
const TEST_SIZE: usize = 0x4000;

/// Address on Caliptra's AXI bus of the part of the staging memory that the
/// test uses.
const STAGING_AXI: u64 = 0xb00c_0000 + TEST_OFFSET as u64;

/// The MCU's address of the same memory, which `system.json5.tmpl` maps as
/// "staging".
#[cfg(feature = "fpga")]
const STAGING: usize = 0xb00c_0000 + TEST_OFFSET;
#[cfg(not(feature = "fpga"))]
const STAGING: usize = 0x8000_0000 + TEST_OFFSET;

/// The largest SoC image of the test.
const MAX_IMAGE_SIZE: usize = 512;

/// The PCR that Caliptra extends with a stashed measurement.
const STASH_PCR: usize = 31;

/// A SoC image of the SoC manifest.
struct SocImage {
    id: ImageId,
    component_id: u32,
    /// Bit of the image in `SS_GENERIC_FW_EXEC_CTRL`.
    exec_bit: u32,
    /// Load address on Caliptra's AXI bus.
    load_address: u64,
    /// Staging address on Caliptra's AXI bus.
    staging_address: u64,
    /// Every byte of the image has this value.
    fill: u8,
    /// Size of the image in bytes.
    size: usize,
}

const FIRST: SocImage = SocImage {
    id: ImageId(3),
    component_id: 7,
    exec_bit: 5,
    load_address: 0xb00e_0000,
    staging_address: 0xb00e_1000,
    fill: 0x55,
    size: 512,
};

const SECOND: SocImage = SocImage {
    id: ImageId(4),
    component_id: 8,
    exec_bit: 6,
    load_address: 0xb00e_2000,
    staging_address: 0xb00e_3000,
    fill: 0xaa,
    size: 256,
};

/// An image that the SoC manifest does not list.
const UNKNOWN: ImageId = ImageId(9);

/// The first word of `SS_GENERIC_FW_EXEC_CTRL`, which has the bits of both
/// SoC images.
#[derive(Copy, Clone)]
struct FwExecCtrl0;

impl Register for FwExecCtrl0 {
    fn offset(self) -> usize {
        offset_of!(soc::regs::Soc, ss_generic_fw_exec_ctrl)
    }
}

/// Writes `len` bytes of `fill` to the memory at `address` on Caliptra's
/// AXI bus.
fn fill_memory(address: u64, fill: u8, len: usize) -> Result<(), &'static str> {
    let offset = address
        .checked_sub(STAGING_AXI)
        .and_then(|offset| usize::try_from(offset).ok())
        .ok_or("address is before the test memory")?;
    let end = offset.checked_add(len).ok_or("range is too large")?;
    if end > TEST_SIZE {
        return Err("range is after the test memory");
    }
    let base = with_exposed_provenance_mut::<u8>(STAGING);
    for index in offset..end {
        // SAFETY: the system config maps the memory for this process, and
        // the range was checked against its size.
        unsafe { base.add(index).write_volatile(fill) };
    }
    Ok(())
}

/// Returns the SHA-384 digest of `image`, which Caliptra's SHA commands
/// compute.
fn image_digest(mailbox: &Mailbox, image: &SocImage) -> Result<Digest<12>, &'static str> {
    let bytes = [image.fill; MAX_IMAGE_SIZE];
    let bytes = bytes.get(..image.size).ok_or("image is too large")?;
    let op = CaliptraSha::new(mailbox)
        .init(Sha2_384)
        .map_err(|_| "SHA init failed")?;
    let op = op.update(bytes).map_err(|_| "SHA update failed")?;
    let (digest, _) = op.finalize().map_err(|_| "SHA final failed")?;
    Ok(digest)
}

/// Returns Caliptra's PCR 31.
fn stash_pcr(mailbox: &Mailbox) -> Result<[u8; 48], &'static str> {
    let mut quote = PcrQuoteEcdsaP384::new();
    CaliptraPcrQuote::new(mailbox)
        .quote_ecdsa_p384(&[0; NONCE_SIZE], &mut quote)
        .map_err(|_| "PCR quote failed")?;
    quote.pcrs.get(STASH_PCR).copied().ok_or("no PCR 31")
}

/// Checks that `result` is an error of kind `kind`.
fn expect_kind<T>(
    result: Result<T, CaliptraImageAuthError>,
    kind: ErrorKind,
    reason: &'static str,
) -> Result<(), &'static str> {
    match result {
        Err(error) if error.kind() == kind => Ok(()),
        Err(CaliptraImageAuthError::Mailbox(MailboxError::CommandFailed(code))) => {
            pw_log::error!("Caliptra error {:#x}", code as u32);
            Err(reason)
        }
        _ => Err(reason),
    }
}

/// Checks that `result` is `Ok`, and logs Caliptra's error if it has one.
fn expect_ok<T>(
    result: Result<T, CaliptraImageAuthError>,
    reason: &'static str,
) -> Result<T, &'static str> {
    result.map_err(|error| {
        if let CaliptraImageAuthError::Mailbox(MailboxError::CommandFailed(code)) = error {
            pw_log::error!("Caliptra error {:#x}", code as u32);
        }
        reason
    })
}

/// Checks the image information of `image` and returns its digest.
fn check_info(
    auth: &mut CaliptraImageAuth<'_>,
    mailbox: &Mailbox,
    image: &SocImage,
) -> Result<Digest<12>, &'static str> {
    let info = expect_ok(auth.image_info(image.id), "no image information")?;
    if info.component_id != image.component_id {
        return Err("wrong component identifier");
    }
    if info.load_address != image.load_address {
        return Err("wrong load address");
    }
    if info.staging_address != image.staging_address {
        return Err("wrong staging address");
    }
    if info.digest != image_digest(mailbox, image)? {
        return Err("digest is not the SHA-384 digest of the image");
    }
    Ok(info.digest)
}

fn check_image_info(
    auth: &mut CaliptraImageAuth<'_>,
    mailbox: &Mailbox,
) -> Result<(Digest<12>, Digest<12>), &'static str> {
    let mcu = expect_ok(
        auth.image_info(MCU_IMAGE),
        "no information for the MCU image",
    )?;
    if mcu.component_id != MCU_IMAGE.0 {
        return Err("wrong component identifier of the MCU image");
    }
    let first = check_info(auth, mailbox, &FIRST)?;
    let second = check_info(auth, mailbox, &SECOND)?;
    if !matches!(
        auth.image_info(UNKNOWN),
        Err(CaliptraImageAuthError::UnknownImage)
    ) {
        return Err("information for an image that the manifest does not list");
    }
    expect_kind(
        auth.image_info(UNKNOWN),
        ErrorKind::UnknownImage,
        "wrong error kind for an unknown image",
    )?;
    pw_log::info!("image information: ok");
    Ok((first, second))
}

fn check_authorize_digest(
    auth: &mut CaliptraImageAuth<'_>,
    first: &Digest<12>,
    second: &Digest<12>,
) -> Result<(), &'static str> {
    expect_ok(
        auth.authorize(FIRST.id, Evidence::Digest(first)),
        "first image not authorized by its digest",
    )?;
    expect_ok(
        auth.authorize(SECOND.id, Evidence::Digest(second)),
        "second image not authorized by its digest",
    )?;
    if !matches!(
        auth.authorize(FIRST.id, Evidence::Digest(second)),
        Err(CaliptraImageAuthError::DigestMismatch)
    ) {
        return Err("first image authorized by the digest of the second");
    }
    if !matches!(
        auth.authorize(UNKNOWN, Evidence::Digest(first)),
        Err(CaliptraImageAuthError::UnknownImage)
    ) {
        return Err("unknown image authorized");
    }
    pw_log::info!("authorization by digest: ok");
    Ok(())
}

/// Checks the authorization of `FIRST` with a digest that Caliptra computes
/// at `address`. `evidence` returns the evidence for a size.
fn check_authorize_address(
    auth: &mut CaliptraImageAuth<'_>,
    address: u64,
    evidence: fn(u32) -> Evidence<'static, Digest<12>>,
) -> Result<(), &'static str> {
    let size = FIRST.size as u32;
    fill_memory(address, !FIRST.fill, FIRST.size)?;
    expect_kind(
        auth.authorize(FIRST.id, evidence(size)),
        ErrorKind::DigestMismatch,
        "authorized with other bytes in memory",
    )?;
    fill_memory(address, FIRST.fill, FIRST.size)?;
    expect_ok(
        auth.authorize(FIRST.id, evidence(size)),
        "not authorized with the image in memory",
    )?;
    expect_kind(
        auth.authorize(FIRST.id, evidence(size - 4)),
        ErrorKind::DigestMismatch,
        "authorized with a wrong size",
    )?;
    expect_kind(
        auth.authorize(UNKNOWN, evidence(size)),
        ErrorKind::UnknownImage,
        "unknown image authorized",
    )
}

fn check_stash(
    auth: &mut CaliptraImageAuth<'_>,
    mailbox: &Mailbox,
    first: &Digest<12>,
    second: &Digest<12>,
) -> Result<(), &'static str> {
    // The authorizations so far added no measurement.
    let size = FIRST.size as u32;
    let before = stash_pcr(mailbox)?;
    expect_ok(
        auth.authorize(FIRST.id, Evidence::AtLoadAddress { size }),
        "not authorized before the measurement",
    )?;
    if stash_pcr(mailbox)? != before {
        return Err("authorization changed PCR 31");
    }

    expect_kind(
        auth.authorize_and_stash(FIRST.id, Evidence::Digest(second), 1),
        ErrorKind::DigestMismatch,
        "measurement of a wrong digest",
    )?;
    expect_kind(
        auth.authorize_and_stash(UNKNOWN, Evidence::Digest(first), 1),
        ErrorKind::UnknownImage,
        "measurement of an unknown image",
    )?;
    if stash_pcr(mailbox)? != before {
        return Err("rejected image changed PCR 31");
    }

    expect_ok(
        auth.authorize_and_stash(FIRST.id, Evidence::AtLoadAddress { size }, 1),
        "no measurement of the image at its load address",
    )?;
    let after_first = stash_pcr(mailbox)?;
    if after_first == before {
        return Err("measurement did not change PCR 31");
    }
    expect_ok(
        auth.authorize_and_stash(SECOND.id, Evidence::Digest(second), 1),
        "no measurement of the image by its digest",
    )?;
    if [before, after_first].contains(&stash_pcr(mailbox)?) {
        return Err("second measurement repeated a PCR 31 value");
    }
    pw_log::info!("authorization with a measurement: ok");
    Ok(())
}

fn check_activate(
    auth: &mut CaliptraImageAuth<'_>,
    exec_ctrl: &MmioBlock<FwExecCtrl0>,
) -> Result<(), &'static str> {
    let first_bit = 1u32 << FIRST.exec_bit;
    let second_bit = 1u32 << SECOND.exec_bit;
    let image_bits = || exec_ctrl.read(FwExecCtrl0) & (first_bit | second_bit);
    if image_bits() != 0 {
        return Err("SoC image active before its activation");
    }

    let too_many = [FIRST.id; MAX_ACTIVATE_IMAGES + 1];
    let rejected: [&[ImageId]; 4] = [&[], &[MCU_IMAGE], &[FIRST.id, MCU_IMAGE], &too_many];
    for images in rejected {
        if !matches!(
            auth.activate(images),
            Err(CaliptraImageAuthError::InvalidImages)
        ) {
            return Err("driver accepted an invalid list of images");
        }
    }
    expect_kind(
        auth.activate(&[FIRST.id, UNKNOWN]),
        ErrorKind::InvalidArgument,
        "unknown image activated",
    )?;
    if image_bits() != 0 {
        return Err("rejected activation set a bit");
    }

    expect_ok(auth.activate(&[FIRST.id]), "first image not activated")?;
    if image_bits() != first_bit {
        return Err("wrong bits after the activation of the first image");
    }
    expect_ok(
        auth.activate(&[SECOND.id, FIRST.id]),
        "both images not activated",
    )?;
    if image_bits() != first_bit | second_bit {
        return Err("wrong bits after the activation of both images");
    }
    pw_log::info!("activation: ok");
    Ok(())
}

fn run(mailbox: &Mailbox, exec_ctrl: &MmioBlock<FwExecCtrl0>) -> Result<(), &'static str> {
    let mut auth = CaliptraImageAuth::new(mailbox);
    let (first, second) = check_image_info(&mut auth, mailbox)?;
    check_authorize_digest(&mut auth, &first, &second)?;
    check_authorize_address(&mut auth, FIRST.load_address, |size| {
        Evidence::AtLoadAddress { size }
    })?;
    pw_log::info!("authorization at the load address: ok");
    check_authorize_address(&mut auth, FIRST.staging_address, |size| {
        Evidence::AtStagingAddress { size }
    })?;
    pw_log::info!("authorization at the staging address: ok");
    check_stash(&mut auth, mailbox, &first, &second)?;
    check_activate(&mut auth, exec_ctrl)
}

#[entry]
fn entry() -> pw_status::Result<()> {
    // SAFETY: the system config maps the registers for this process, and
    // this image has no other user of the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };
    // SAFETY: the system config maps the SoC interface registers for this
    // process. The test only reads the register, and reading it has no side
    // effect, so the mailbox driver's use of the block does not matter.
    let exec_ctrl = unsafe { MmioBlock::<FwExecCtrl0>::new(SOC_IFC_BASE) };
    let result = run(&mailbox, &exec_ctrl).map_err(|reason| {
        pw_log::error!("image authorization test failed: {}", reason as &str);
        Error::Internal
    });
    // The kernel logs PASS or FAIL, which the test runner looks for.
    let _ = syscall::debug_shutdown(result);
    result
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("FAIL: panic in image authorization test");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
