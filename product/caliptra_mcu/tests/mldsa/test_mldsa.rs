// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the MLDSA-87 profile of the Caliptra DPE driver and the Caliptra
//! MLDSA driver.
//!
//! The test certifies a key, computes the message representative of a
//! message with the SHAKE256 of the Caliptra SHA driver, signs it with the
//! DPE and checks the signature with the MLDSA driver. It also reads the
//! certificate chain, and checks that `CertifyKey` ends a SHAKE256
//! computation that is in progress.
//!
//! Caliptra's `MLDSA87_SIGNATURE_VERIFY` command verifies with the empty
//! context string, so the signatures that the test expects to verify are
//! the ones that it made with that context string.
//!
//! The test is a userspace app because the stack of the kernel's bootstrap
//! thread is too small for it. A public key is 2592 bytes and a signature is
//! 4627 bytes.

#![no_std]
#![no_main]

use kernel_config::{MBOX_BASE, SOC_IFC_BASE};
use openprot_hal_blocking::certificate::CertificateChain;
use openprot_hal_blocking::digest::scoped::{DigestInit, DigestOp};
use openprot_hal_blocking::digest::Shake256_512;
use openprot_hal_blocking::dpe::{
    CertificateFormat, CertifyKey, ContextHandle, Error as _, ErrorKind, GetCertificateChain, Sign,
};
use openprot_hal_blocking::mldsa::{
    self, message_representative, public_key_hash, Error as _, Mldsa87PublicKey, Mldsa87Signature,
    MldsaVerify, Mu, Tr,
};
use pw_status::Error;
use userspace::{entry, syscall};
use veer_caliptra_mailbox::{Mailbox, MailboxError};
use veer_dpe::{CaliptraDpeChain, CaliptraDpeError, CaliptraDpeMldsa87};
use veer_mldsa::{CaliptraMldsa, CaliptraMldsaError};
use veer_sha::CaliptraSha;

/// Selects the key that signs. caliptra-mcu-sw uses the same label for the
/// key of its SPDM responder (`DPE_LEAF_LABEL`).
const LABEL: [u8; 48] = {
    let mut label = [0; 48];
    let mut i = 0;
    while i < label.len() {
        label[i] = i as u8;
        i += 1;
    }
    label
};

/// Selects another key of the same context.
const OTHER_LABEL: [u8; 48] = [0x5a; 48];

/// The number of certificates in the certificate chain of Caliptra's DPE:
/// LDevID, FMC alias and runtime alias.
const CHAIN_CERTIFICATES: usize = 3;

/// The message that the test signs, in two parts.
const MESSAGE: &[u8] = b"OpenPRoT MLDSA-87 test message";
const MESSAGE_PARTS: [&[u8]; 2] = [b"OpenPRoT MLDSA-87 ", b"test message"];

/// Logs `error` and returns the failure message of the test.
fn failed(command: &'static str, error: CaliptraDpeError) -> &'static str {
    match error {
        CaliptraDpeError::Dpe(status) => {
            pw_log::error!("{}: DPE status {:#x}", command as &str, status as u32);
        }
        CaliptraDpeError::Mailbox(MailboxError::CommandFailed(code)) => {
            pw_log::error!("{}: Caliptra error {:#x}", command as &str, code as u32);
        }
        _ => pw_log::error!("{}: failed", command as &str),
    }
    "DPE command failed"
}

/// Returns the total length, header included, of the DER element at the
/// start of `der`, if it is a SEQUENCE with a two-byte long-form length
/// (`30 82 hh ll`).
fn der_sequence_len(der: &[u8]) -> Option<usize> {
    match der {
        [0x30, 0x82, high, low, ..] => {
            Some(usize::from(u16::from_be_bytes([*high, *low])).saturating_add(4))
        }
        _ => None,
    }
}

/// Certifies the key that the default context derives for `label`, checks
/// the length of the certificate and stores the public key in `key`.
fn certify(
    dpe: &mut CaliptraDpeMldsa87<'_>,
    label: &[u8; 48],
    key: &mut Mldsa87PublicKey,
) -> Result<(), &'static str> {
    // The buffer holds only the start of the certificate. The length of the
    // buffer is not a multiple of 4, so the buffer ends inside a mailbox
    // word.
    let mut certificate = [0; 63];
    let output = dpe
        .certify_key(
            &ContextHandle::DEFAULT,
            label,
            CertificateFormat::X509,
            key,
            &mut certificate,
        )
        .map_err(|error| failed("CertifyKey", error))?;
    if output.handle != ContextHandle::DEFAULT {
        return Err("CertifyKey replaced the default handle");
    }
    if der_sequence_len(&certificate) != Some(output.certificate_len) {
        return Err("certificate is not one DER sequence");
    }
    // The certificate holds the public key and a signature.
    if output.certificate_len < Mldsa87PublicKey::LEN + Mldsa87Signature::LEN {
        return Err("certificate is too short");
    }
    Ok(())
}

/// Computes the message representative of the message `parts` with the
/// context string `context`.
fn mu(
    sha: &mut CaliptraSha<'_>,
    tr: &Tr,
    context: &[u8],
    parts: &[&[u8]],
) -> Result<Mu, &'static str> {
    message_representative(sha, tr, context, parts).map_err(|_| "message representative failed")
}

/// Signs `mu` and logs the error if the command fails.
fn sign(
    dpe: &mut CaliptraDpeMldsa87<'_>,
    handle: &ContextHandle,
    label: &[u8; 48],
    mu: &Mu,
    signature: &mut Mldsa87Signature,
) -> Result<ContextHandle, &'static str> {
    dpe.sign(handle, label, mu, signature)
        .map_err(|error| failed("Sign", error))
}

/// Checks whether `signature` is a signature of `message`, with the empty
/// context string, by `key`.
fn verify(
    verifier: &mut CaliptraMldsa<'_>,
    key: &Mldsa87PublicKey,
    message: &[u8],
    signature: &Mldsa87Signature,
) -> Result<bool, &'static str> {
    match verifier.verify(key, message, b"", signature) {
        Ok(()) => Ok(true),
        Err(CaliptraMldsaError::InvalidSignature) => Ok(false),
        Err(CaliptraMldsaError::Mailbox(MailboxError::CommandFailed(code))) => {
            pw_log::error!("verify: Caliptra error {:#x}", code as u32);
            Err("verify command failed")
        }
        Err(_) => Err("verify command failed"),
    }
}

/// Reads the certificate chain and checks that it holds the expected number
/// of DER certificates.
fn check_chain(mailbox: &Mailbox, dpe: &mut CaliptraDpeMldsa87<'_>) -> Result<(), &'static str> {
    let mut read = |offset: usize, chain: &mut [u8]| {
        dpe.get_certificate_chain(offset, chain)
            .map_err(|error| failed("GetCertificateChain", error))
    };

    // Each certificate starts where the previous one ends.
    let mut end = 0usize;
    for _ in 0..CHAIN_CERTIFICATES {
        let mut start = [0; 4];
        if read(end, &mut start)? != start.len() {
            return Err("chain ends before its last certificate");
        }
        let len = der_sequence_len(&start).ok_or("chain does not hold a DER sequence")?;
        // A certificate holds a public key and a signature.
        if len < Mldsa87PublicKey::LEN + Mldsa87Signature::LEN {
            return Err("certificate of the chain is too short");
        }
        end = end.saturating_add(len);
    }
    if read(end, &mut [0; 4])? != 0 {
        return Err("chain has data after its last certificate");
    }

    // `CaliptraDpeChain` reports the same length. A read of 3000 bytes
    // takes more than one `GetCertificateChain` command and returns all
    // 3000 bytes.
    let mut chain =
        CaliptraDpeChain::new_mldsa87(mailbox).map_err(|error| failed("chain length", error))?;
    if chain.len() != Ok(end) {
        return Err("certificate chain has the wrong length");
    }
    let mut first = [0; 4];
    let mut across = [0; 3000];
    if chain.read(0, &mut first) != Ok(first.len()) || chain.read(0, &mut across) != Ok(3000) {
        return Err("read of the certificate chain is short");
    }
    if across.get(..4) != Some(first.as_slice()) || read(2990, &mut first)? != first.len() {
        return Err("read of the certificate chain is wrong");
    }
    if across.get(2990..2994) != Some(first.as_slice()) {
        return Err("two reads of the chain differ");
    }
    Ok(())
}

/// Checks that a `CertifyKey` command of the MLDSA-87 profile ends a
/// SHAKE256 computation that is in progress. Caliptra uses its SHA-3
/// hardware to sign the certificate.
fn shake_ends_at_certify(
    dpe: &mut CaliptraDpeMldsa87<'_>,
    sha: &mut CaliptraSha<'_>,
    key: &mut Mldsa87PublicKey,
) -> Result<(), &'static str> {
    let mut op = sha.init(Shake256_512).map_err(|_| "SHAKE256 init failed")?;
    op.update(b"a").map_err(|_| "SHAKE256 update failed")?;
    certify(dpe, &LABEL, key)?;
    if op.update(b"b").is_ok() {
        return Err("SHAKE256 computation continues after CertifyKey");
    }
    Ok(())
}

fn run(mailbox: &Mailbox) -> Result<(), &'static str> {
    let mut dpe = CaliptraDpeMldsa87::new(mailbox);
    let mut sha = CaliptraSha::new(mailbox);
    let mut verifier = CaliptraMldsa::new(mailbox);

    let mut key = Mldsa87PublicKey([0; Mldsa87PublicKey::WORDS]);
    certify(&mut dpe, &LABEL, &mut key)?;
    pw_log::info!("certify key: ok");

    let tr = public_key_hash(&mut sha, key.as_ref()).map_err(|_| "public key hash failed")?;
    let message_mu = mu(&mut sha, &tr, b"", &[MESSAGE])?;
    let mut signature = Mldsa87Signature([0; Mldsa87Signature::WORDS]);
    let handle = sign(
        &mut dpe,
        &ContextHandle::DEFAULT,
        &LABEL,
        &message_mu,
        &mut signature,
    )?;
    if !verify(&mut verifier, &key, MESSAGE, &signature)? {
        return Err("signature does not verify");
    }
    // The last word of the signature holds one byte of padding, in its high
    // bits on this little-endian CPU.
    if signature.0.last().map(|word| word >> 24) != Some(0) {
        return Err("padding of the signature is not zero");
    }
    pw_log::info!("sign: ok");

    // The signature does not verify for another message.
    if verify(&mut verifier, &key, b"another message", &signature)? {
        return Err("signature verifies with another message");
    }

    // Caliptra fails the command for a signature whose padding is not zero.
    // The next `Sign` command stores a new signature.
    if let Some(last) = signature.0.last_mut() {
        *last |= 0xff00_0000;
    }
    match verifier.verify(&key, MESSAGE, b"", &signature) {
        Err(CaliptraMldsaError::Mailbox(MailboxError::CommandFailed(_))) => {}
        _ => return Err("signature with padding that is not zero gives the wrong result"),
    }
    pw_log::info!("padding: ok");

    // A message in parts has the same message representative as the
    // message in one part.
    let parts_mu = mu(&mut sha, &tr, b"", &MESSAGE_PARTS)?;
    if parts_mu.as_bytes() != message_mu.as_bytes() {
        return Err("message in parts gives another message representative");
    }

    // A signature with a context string does not verify with the empty
    // context string.
    let context_mu = mu(&mut sha, &tr, b"context", &[MESSAGE])?;
    let handle = sign(&mut dpe, &handle, &LABEL, &context_mu, &mut signature)?;
    if verify(&mut verifier, &key, MESSAGE, &signature)? {
        return Err("signature with a context string verifies without it");
    }
    match verifier.verify(&key, MESSAGE, b"context", &signature) {
        Err(error) if error.kind() == mldsa::ErrorKind::NotSupported => {}
        _ => return Err("verify accepts a context string"),
    }
    pw_log::info!("context string: ok");

    // The next command takes the handle that the previous one returned.
    let handle = sign(&mut dpe, &handle, &OTHER_LABEL, &message_mu, &mut signature)?;
    if verify(&mut verifier, &key, MESSAGE, &signature)? {
        return Err("another label signs with the same key");
    }
    pw_log::info!("other label: ok");

    let unknown = ContextHandle([0xa5; 16]);
    match dpe.sign(&unknown, &LABEL, &message_mu, &mut signature) {
        Err(error) if error.kind() == ErrorKind::InvalidHandle => {}
        Err(_) => return Err("unknown handle gives the wrong error"),
        Ok(_) => return Err("unknown handle signs"),
    }
    pw_log::info!("unknown handle: ok");

    // The DPE still signs after a command that failed.
    sign(&mut dpe, &handle, &LABEL, &message_mu, &mut signature)?;
    if !verify(&mut verifier, &key, MESSAGE, &signature)? {
        return Err("signature after an error does not verify");
    }
    pw_log::info!("sign after error: ok");

    check_chain(mailbox, &mut dpe)?;
    pw_log::info!("certificate chain: ok");

    shake_ends_at_certify(&mut dpe, &mut sha, &mut key)?;
    pw_log::info!("SHAKE256 and CertifyKey: ok");
    Ok(())
}

#[entry]
fn entry() -> pw_status::Result<()> {
    // SAFETY: the system config maps the registers for this process, and
    // this image has no other user of the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };
    let result = run(&mailbox).map_err(|reason| {
        pw_log::error!("MLDSA test failed: {}", reason as &str);
        Error::Internal
    });
    // The kernel logs PASS or FAIL, which the test runner looks for.
    let _ = syscall::debug_shutdown(result);
    result
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("FAIL: panic in MLDSA test");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
