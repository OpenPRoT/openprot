// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the Caliptra PCR quote driver. The driver asks the Caliptra core
//! over its mailbox for a signed quote of its PCRs.
//!
//! The nonces of the quotes come from Caliptra's random number generator.
//! The test asks for a quote and checks that at least one PCR is not zero,
//! that the digest of the quote is the hash of the PCRs and the nonce, and
//! that the signature of the digest verifies with the public key of
//! Caliptra's FMC alias certificate. It checks that the signature does not
//! verify for another digest. It then asks for a quote with another nonce
//! and checks that the PCRs are the same and that the digest and the
//! signature are for the new nonce.
//!
//! The test is a userspace app because the stack of the kernel's bootstrap
//! thread is too small for it.

#![no_std]
#![no_main]

use caliptra_api::mailbox::CommandId;
use kernel_config::{MBOX_BASE, SOC_IFC_BASE};
use openprot_hal_blocking::digest::scoped::{DigestInit, DigestOp};
use openprot_hal_blocking::digest::{Digest, Sha2_512};
use openprot_hal_blocking::ecdsa::{
    EcdsaVerify, Error as _, ErrorKind, P384PublicKey, P384Signature,
};
use openprot_hal_blocking::rng::CryptoRng;
use pw_status::Error;
use userspace::{entry, syscall};
use veer_caliptra_mailbox::{Mailbox, MailboxError, ResponsePart};
use veer_ecdsa::CaliptraEcdsa;
use veer_pcr_quote::{CaliptraPcrQuote, PcrQuoteEcdsaP384, PcrQuoteError, NONCE_SIZE};
use veer_rng::CaliptraRng;
use veer_sha::CaliptraSha;

/// Size in words of the header of the response of
/// `GET_FMC_ALIAS_ECC384_CERT`: the checksum, the FIPS status and the size
/// of the certificate.
const CERT_HEADER_WORDS: usize = 3;

/// Size in words of the buffer for the FMC alias certificate.
const CERT_WORDS: usize = 512;

/// The start of the BIT STRING that holds a P-384 public key in a
/// certificate: the tag, the length (98 bytes), no unused bits, and the byte
/// that starts an uncompressed point. The `x` and `y` coordinates follow.
const PUBLIC_KEY_PREFIX: [u8; 4] = [0x03, 0x62, 0x00, 0x04];

/// Returns the public key of Caliptra's FMC alias certificate.
fn fmc_alias_key(mailbox: &Mailbox) -> Result<P384PublicKey, &'static str> {
    let mut response = [0u32; CERT_HEADER_WORDS + CERT_WORDS];
    mailbox
        .execute(
            CommandId::GET_FMC_ALIAS_ECC384_CERT.0,
            &[],
            &mut [ResponsePart::Words(&mut response)],
        )
        .map_err(|_| "no FMC alias certificate")?;
    let [_checksum, _fips_status, size, words @ ..] = response;
    let bytes: [u8; CERT_WORDS * 4] = zerocopy::transmute!(words);
    let certificate = bytes
        .get(..size as usize)
        .ok_or("FMC alias certificate does not fit")?;

    // The first match is the public key of the subject: the extensions and
    // the signature come after it in a certificate.
    let start = certificate
        .windows(PUBLIC_KEY_PREFIX.len())
        .position(|window| window == PUBLIC_KEY_PREFIX)
        .ok_or("no public key in the FMC alias certificate")?;
    let key = certificate
        .get(start + PUBLIC_KEY_PREFIX.len()..)
        .ok_or("no public key in the FMC alias certificate")?;
    let (x, key) = key
        .split_first_chunk::<48>()
        .ok_or("public key is too short")?;
    let (y, _) = key
        .split_first_chunk::<48>()
        .ok_or("public key is too short")?;
    Ok(P384PublicKey::new(*x, *y))
}

/// Asks the driver for a quote with `nonce`.
fn quote(
    source: &CaliptraPcrQuote<'_>,
    nonce: &[u8; NONCE_SIZE],
    quote: &mut PcrQuoteEcdsaP384,
) -> Result<(), &'static str> {
    source.quote_ecdsa_p384(nonce, quote).map_err(|error| {
        if let PcrQuoteError::Mailbox(MailboxError::CommandFailed(code)) = error {
            pw_log::error!("quote: Caliptra error {:#x}", code as u32);
        }
        "quote failed"
    })
}

/// Returns a nonce from Caliptra's random number generator.
fn random_nonce(mailbox: &Mailbox) -> Result<[u8; NONCE_SIZE], &'static str> {
    let mut nonce = [0; NONCE_SIZE];
    CaliptraRng::new(mailbox)
        .fill(&mut nonce)
        .map_err(|_| "no random nonce")?;
    Ok(nonce)
}

/// Returns `nonce` as Caliptra hashes it for the digest of a quote. See the
/// driver for the two orders.
fn hashed_nonce(nonce: &[u8; NONCE_SIZE]) -> [u8; NONCE_SIZE] {
    let mut words: [u32; NONCE_SIZE / 4] = zerocopy::transmute!(*nonce);
    if cfg!(feature = "fpga") {
        words.reverse();
    } else {
        words = words.map(u32::swap_bytes);
    }
    zerocopy::transmute!(words)
}

/// Returns the first 48 bytes of the SHA-512 hash of the PCRs of `quote` and
/// then `nonce` as Caliptra hashes it.
fn pcr_digest(
    mailbox: &Mailbox,
    quote: &PcrQuoteEcdsaP384,
    nonce: &[u8; NONCE_SIZE],
) -> Result<[u8; 48], &'static str> {
    let mut sha = CaliptraSha::new(mailbox);
    let mut op = sha.init(Sha2_512).map_err(|_| "SHA init failed")?;
    for pcr in &quote.pcrs {
        op.update(pcr).map_err(|_| "SHA update failed")?;
    }
    op.update(&hashed_nonce(nonce))
        .map_err(|_| "SHA update failed")?;
    let digest = op.finalize().map_err(|_| "SHA finalize failed")?;
    let bytes: [u8; 64] = zerocopy::transmute!(digest.value);
    let (digest, _) = bytes
        .split_first_chunk::<48>()
        .ok_or("digest is too short")?;
    Ok(*digest)
}

/// Returns whether the signature of `quote` is a signature of `digest` by
/// `key`.
fn verifies(
    mailbox: &Mailbox,
    key: &P384PublicKey,
    quote: &PcrQuoteEcdsaP384,
    digest: &[u8; 48],
) -> Result<bool, &'static str> {
    let signature = P384Signature::new(quote.signature_r, quote.signature_s);
    let digest = Digest::new(zerocopy::transmute!(*digest));
    match CaliptraEcdsa::new(mailbox).verify(key, digest, &signature) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::InvalidSignature => Ok(false),
        Err(_) => Err("verify failed"),
    }
}

fn run(mailbox: &Mailbox) -> Result<(), &'static str> {
    let key = fmc_alias_key(mailbox)?;
    let source = CaliptraPcrQuote::new(mailbox);

    let nonce = random_nonce(mailbox)?;
    let mut first = PcrQuoteEcdsaP384::new();
    quote(&source, &nonce, &mut first)?;
    if first.nonce != nonce {
        return Err("quote has another nonce");
    }
    if first.pcrs.iter().all(|pcr| *pcr == [0; 48]) {
        return Err("every PCR is zero");
    }
    pw_log::info!("quote: ok");

    let digest = pcr_digest(mailbox, &first, &nonce)?;
    if first.digest != digest {
        return Err("digest is not the hash of the PCRs and the nonce");
    }
    pw_log::info!("digest: ok");

    if !verifies(mailbox, &key, &first, &first.digest)? {
        return Err("signature does not verify");
    }
    let mut other_digest = first.digest;
    if let Some(last) = other_digest.last_mut() {
        *last ^= 1;
    }
    if verifies(mailbox, &key, &first, &other_digest)? {
        return Err("signature verifies for another digest");
    }
    pw_log::info!("signature: ok");

    let other_nonce = random_nonce(mailbox)?;
    if other_nonce == nonce {
        return Err("random nonces are equal");
    }
    let mut second = PcrQuoteEcdsaP384::new();
    quote(&source, &other_nonce, &mut second)?;
    if second.pcrs != first.pcrs {
        return Err("PCRs changed between quotes");
    }
    if second.digest == first.digest {
        return Err("digest is the same for another nonce");
    }
    if second.digest != pcr_digest(mailbox, &second, &other_nonce)? {
        return Err("second digest is not the hash of the PCRs and the nonce");
    }
    if !verifies(mailbox, &key, &second, &second.digest)? {
        return Err("second signature does not verify");
    }
    pw_log::info!("second quote: ok");
    Ok(())
}

#[entry]
fn entry() -> pw_status::Result<()> {
    // SAFETY: the system config maps the registers for this process, and
    // this image has no other user of the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };
    let result = run(&mailbox).map_err(|reason| {
        pw_log::error!("PCR quote test failed: {}", reason as &str);
        Error::Internal
    });
    // The kernel logs PASS or FAIL, which the test runner looks for.
    let _ = syscall::debug_shutdown(result);
    result
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("FAIL: panic in PCR quote test");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
