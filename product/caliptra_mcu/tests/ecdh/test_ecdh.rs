// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the Caliptra ECDH driver.
//!
//! A shared secret is a `Cmk`, which the test cannot read, so the test
//! compares secrets through the HMAC-SHA-384 of one message with each
//! secret as the key.
//!
//! The test checks that two key pairs give the same secret from each side
//! and that a third key pair gives another secret. It checks the value of a
//! secret with the base point of the curve as the public key of the peer:
//! the shared point is then the public key of the key pair, so the secret
//! is the `x` coordinate of that public key, which the test imports as a
//! key. It also checks that Caliptra fails the command for a public key
//! that is not on the curve.
//!
//! The test is a userspace app because the stack of the kernel's bootstrap
//! thread is too small for it.

#![no_std]
#![no_main]

use kernel_config::{MBOX_BASE, SOC_IFC_BASE};
use pw_status::Error;
use userspace::{entry, syscall};
use veer_caliptra_mailbox::{Mailbox, MailboxError};
use veer_cmk::{CaliptraKeys, Cmk};
use veer_ecdh::{CaliptraEcdh, CaliptraEcdhError, EXCHANGE_DATA_SIZE};
use veer_hmac::CaliptraHmac;

/// Size in bytes of a coordinate of a point.
const COORDINATE_SIZE: usize = EXCHANGE_DATA_SIZE / 2;

/// Size in bytes of an HMAC-SHA-384 output.
const MAC_SIZE: usize = 48;

/// The message whose HMAC the test compares.
const MESSAGE: &[u8] = b"ECDH test";

/// The base point of the P-384 curve (FIPS 186-4, D.1.2.4): `x` and then
/// `y`.
const BASE_POINT: [u8; EXCHANGE_DATA_SIZE] = [
    0xaa, 0x87, 0xca, 0x22, 0xbe, 0x8b, 0x05, 0x37, 0x8e, 0xb1, 0xc7, 0x1e, 0xf3, 0x20, 0xad, 0x74,
    0x6e, 0x1d, 0x3b, 0x62, 0x8b, 0xa7, 0x9b, 0x98, 0x59, 0xf7, 0x41, 0xe0, 0x82, 0x54, 0x2a, 0x38,
    0x55, 0x02, 0xf2, 0x5d, 0xbf, 0x55, 0x29, 0x6c, 0x3a, 0x54, 0x5e, 0x38, 0x72, 0x76, 0x0a, 0xb7,
    0x36, 0x17, 0xde, 0x4a, 0x96, 0x26, 0x2c, 0x6f, 0x5d, 0x9e, 0x98, 0xbf, 0x92, 0x92, 0xdc, 0x29,
    0xf8, 0xf4, 0x1d, 0xbd, 0x28, 0x9a, 0x14, 0x7c, 0xe9, 0xda, 0x31, 0x13, 0xb5, 0xf0, 0xb8, 0xc0,
    0x0a, 0x60, 0xb1, 0xce, 0x1d, 0x7e, 0x81, 0x9d, 0x7a, 0x43, 0x1d, 0x7c, 0x90, 0xea, 0x0e, 0x5f,
];

/// The HMAC-SHA-384 of [`MESSAGE`] with `key`.
fn mac(hmac: &CaliptraHmac<'_>, key: &Cmk) -> Result<[u8; MAC_SIZE], &'static str> {
    let digest = hmac.hmac_sha384(key, MESSAGE).map_err(|_| "HMAC failed")?;
    let mut mac = [0u8; MAC_SIZE];
    if digest.as_bytes().len() != mac.len() {
        return Err("wrong HMAC size");
    }
    mac.iter_mut()
        .zip(digest.as_bytes())
        .for_each(|(dst, &src)| *dst = src);
    Ok(mac)
}

fn run(mailbox: &Mailbox) -> Result<(), &'static str> {
    let ecdh = CaliptraEcdh::new(mailbox);
    let hmac = CaliptraHmac::new(mailbox);
    let keys = CaliptraKeys::new(mailbox);

    let mut public_a = [0u8; EXCHANGE_DATA_SIZE];
    let mut public_b = [0u8; EXCHANGE_DATA_SIZE];
    let mut public_c = [0u8; EXCHANGE_DATA_SIZE];
    let context_a = ecdh
        .generate(&mut public_a)
        .map_err(|_| "generate failed")?;
    let context_b = ecdh
        .generate(&mut public_b)
        .map_err(|_| "generate failed")?;
    let context_c = ecdh
        .generate(&mut public_c)
        .map_err(|_| "generate failed")?;
    if public_a == [0u8; EXCHANGE_DATA_SIZE] {
        return Err("public key was not written");
    }
    if public_a == public_b || public_a == public_c || public_b == public_c {
        return Err("two public keys are equal");
    }
    pw_log::info!("generate: ok");

    // Each side computes the same secret.
    let secret_ab = ecdh
        .finish(&context_a, &public_b)
        .map_err(|_| "finish failed")?;
    let secret_ba = ecdh
        .finish(&context_b, &public_a)
        .map_err(|_| "finish failed")?;
    let mac_ab = mac(&hmac, &secret_ab)?;
    if mac(&hmac, &secret_ba)? != mac_ab {
        return Err("the two sides have different secrets");
    }
    // Another peer gives another secret.
    let secret_ac = ecdh
        .finish(&context_a, &public_c)
        .map_err(|_| "finish failed")?;
    let secret_ca = ecdh
        .finish(&context_c, &public_a)
        .map_err(|_| "finish failed")?;
    let mac_ac = mac(&hmac, &secret_ac)?;
    if mac(&hmac, &secret_ca)? != mac_ac {
        return Err("the two sides have different secrets");
    }
    if mac_ac == mac_ab {
        return Err("two peers give the same secret");
    }
    pw_log::info!("agreement: ok");

    // With the base point as the peer, the shared point is the public key
    // of the key pair.
    let secret = ecdh
        .finish(&context_a, &BASE_POINT)
        .map_err(|_| "finish with the base point failed")?;
    let (x, _) = public_a.split_at(COORDINATE_SIZE);
    let expected = keys.import_hmac_key(x).map_err(|_| "import failed")?;
    if mac(&hmac, &secret)? != mac(&hmac, &expected)? {
        return Err("the secret is not the x coordinate of the shared point");
    }
    pw_log::info!("value of the secret: ok");

    // A point that is not on the curve.
    let mut invalid = BASE_POINT;
    if let Some(byte) = invalid.last_mut() {
        *byte ^= 1;
    }
    match ecdh.finish(&context_a, &invalid) {
        Err(CaliptraEcdhError::Mailbox(MailboxError::CommandFailed(code))) => {
            pw_log::info!("invalid point: command failed with {:#x}", code as u32);
        }
        _ => return Err("point that is not on the curve was not rejected"),
    }
    Ok(())
}

#[entry]
fn entry() -> pw_status::Result<()> {
    // SAFETY: the system config maps the registers for this process, and
    // this image has no other user of the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };
    let result = run(&mailbox).map_err(|reason| {
        pw_log::error!("ECDH test failed: {}", reason as &str);
        Error::Internal
    });
    // The kernel logs PASS or FAIL, which the test runner looks for.
    let _ = syscall::debug_shutdown(result);
    result
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("FAIL: panic in ECDH test");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
