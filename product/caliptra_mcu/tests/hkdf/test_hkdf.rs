// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the Caliptra HKDF driver.
//!
//! A key from the driver is a `Cmk`, which the test cannot read, so the
//! test checks a key through the HMAC-SHA-384 of one message with the key.
//!
//! The test compares the keys of HKDF-Extract and HKDF-Expand with known
//! answers, which were computed with Python's `hmac` module and agree with
//! the HKDF of Python's `cryptography` package. The cases have a salt
//! shorter than 48 bytes, an empty salt and an empty `info`, the largest
//! `info` that the driver takes, and a key from HKDF-Expand as the salt.
//!
//! It also checks that the two sides of an ECDH exchange get the same key
//! from HKDF-Extract of their shared secrets, that the driver rejects an
//! `info` that is too long, and that Caliptra fails the commands for a key
//! that was modified.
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
use veer_ecdh::{CaliptraEcdh, EXCHANGE_DATA_SIZE};
use veer_hkdf::{CaliptraHkdf, CaliptraHkdfError, MAX_INFO_SIZE};
use veer_hmac::CaliptraHmac;

/// Size in bytes of an HMAC-SHA-384 output.
const MAC_SIZE: usize = 48;

/// The message whose HMAC the test compares.
const MESSAGE: &[u8] = b"HKDF test";

/// Inputs of HKDF, and the HMAC-SHA-384 of [`MESSAGE`] with the output of
/// HKDF-Extract and with the 48-byte output of HKDF-Expand.
struct Case {
    name: &'static str,
    salt: &'static [u8],
    ikm: &'static [u8],
    info: &'static [u8],
    prk_mac: [u8; MAC_SIZE],
    okm_mac: [u8; MAC_SIZE],
}

const CASES: [Case; 2] = [
    Case {
        name: "short salt",
        salt: &[
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
        ],
        ikm: &[0x0b; 48],
        info: &[0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9],
        prk_mac: [
            0xd6, 0x39, 0xd4, 0xf2, 0xde, 0x8b, 0x8d, 0x2e, 0xd6, 0xf4, 0x37, 0xa6, 0xd1, 0x10,
            0xa5, 0x67, 0x14, 0x8d, 0xf2, 0x49, 0x6d, 0xe8, 0x45, 0x73, 0xb9, 0xda, 0x69, 0x32,
            0xc5, 0x71, 0xc5, 0x73, 0xfa, 0x75, 0x24, 0x1c, 0xee, 0x43, 0xc1, 0x8a, 0x5c, 0x47,
            0x91, 0xc5, 0x42, 0xd6, 0x5f, 0xca,
        ],
        okm_mac: [
            0x2d, 0x89, 0x54, 0xce, 0x31, 0x67, 0x83, 0x55, 0x5d, 0xf5, 0xf1, 0x0d, 0x4a, 0xcc,
            0xeb, 0xd1, 0xdc, 0xf5, 0x0e, 0x94, 0xff, 0x35, 0xa7, 0xae, 0xb5, 0xf4, 0xf5, 0x62,
            0x39, 0x18, 0x23, 0x88, 0xea, 0x11, 0x78, 0x73, 0xab, 0x66, 0x60, 0xc7, 0x48, 0x82,
            0xd7, 0xd1, 0x08, 0xff, 0x73, 0x63,
        ],
    },
    Case {
        name: "empty salt and info",
        salt: &[],
        ikm: &[0x0b; 48],
        info: &[],
        prk_mac: [
            0x68, 0x84, 0x79, 0x4f, 0x85, 0x48, 0xb8, 0x90, 0x18, 0x14, 0xa7, 0x3b, 0xd0, 0xc6,
            0xed, 0x5b, 0xe5, 0x6f, 0xf9, 0xbd, 0x18, 0x30, 0xb3, 0xb5, 0xc0, 0x2b, 0xe9, 0xa0,
            0x35, 0x12, 0x41, 0x5f, 0xb9, 0x35, 0xb8, 0xf5, 0xd6, 0xa1, 0xec, 0x23, 0x58, 0x04,
            0x8c, 0x40, 0xa5, 0x4b, 0x6b, 0xce,
        ],
        okm_mac: [
            0x3c, 0x16, 0xdf, 0x94, 0x7c, 0x6b, 0x95, 0xc7, 0x7a, 0x2e, 0x2e, 0x3a, 0x85, 0x7e,
            0x71, 0xfd, 0xa1, 0x79, 0x6d, 0xe3, 0xf8, 0x65, 0xdc, 0x96, 0x3d, 0x81, 0x31, 0x71,
            0x9e, 0xe7, 0x92, 0xf8, 0x59, 0xa9, 0x75, 0x95, 0x27, 0x20, 0xc4, 0x4b, 0x0b, 0xfe,
            0xb3, 0x96, 0x0a, 0x76, 0x91, 0x4e,
        ],
    },
];

/// The salt and the input key of the case with the largest `info`.
const LARGEST_SALT: [u8; 48] = [0xaa; 48];
const LARGEST_IKM: [u8; 48] = [0xdd; 48];

/// The HMAC-SHA-384 of [`MESSAGE`] with the output of HKDF-Expand for
/// [`LARGEST_SALT`], [`LARGEST_IKM`] and the `info` of [`fill_largest`].
const LARGEST_OKM_MAC: [u8; MAC_SIZE] = [
    0x86, 0x15, 0x30, 0xce, 0xca, 0xd2, 0xf8, 0xde, 0x5a, 0xc8, 0xc3, 0x64, 0x0c, 0x0c, 0xbc, 0x8f,
    0x41, 0xb0, 0xfb, 0x87, 0x2d, 0xc6, 0x11, 0xb4, 0x7b, 0x64, 0xc5, 0x97, 0x42, 0xa8, 0xb2, 0xe5,
    0x4e, 0x4a, 0x35, 0x2a, 0x95, 0x75, 0x23, 0x42, 0x8d, 0x15, 0xe4, 0x1a, 0x3d, 0xf2, 0xa3, 0xec,
];

/// The HMAC-SHA-384 of [`MESSAGE`] with the output of HKDF-Extract for a
/// salt that is the output of HKDF-Expand of the first of [`CASES`] and an
/// input key of 48 zero bytes.
const CHAIN_PRK_MAC: [u8; MAC_SIZE] = [
    0x86, 0x4a, 0x89, 0x12, 0x52, 0xd3, 0xa3, 0x9e, 0x2f, 0xf8, 0x91, 0xb8, 0x68, 0x55, 0xdf, 0xda,
    0x22, 0xe1, 0x65, 0x16, 0xc7, 0x1b, 0x3c, 0x23, 0x7d, 0xce, 0xca, 0x96, 0xc9, 0xb2, 0x43, 0x51,
    0xa6, 0x6f, 0x8a, 0x74, 0x44, 0x4a, 0x45, 0xf1, 0x2c, 0x53, 0x51, 0x9d, 0x7a, 0xf0, 0xb8, 0x6d,
];

/// The drivers that the test uses.
struct Drivers<'m> {
    keys: CaliptraKeys<'m>,
    hmac: CaliptraHmac<'m>,
    hkdf: CaliptraHkdf<'m>,
    ecdh: CaliptraEcdh<'m>,
}

/// Fills `info` with the bytes 0 to 250, repeated.
fn fill_largest(info: &mut [u8]) {
    info.iter_mut()
        .zip((0..=250u8).cycle())
        .for_each(|(byte, value)| *byte = value);
}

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

/// `key` with one bit changed.
fn modified(key: &Cmk) -> Cmk {
    let mut words = *key.as_words();
    if let Some(word) = words.get_mut(8) {
        *word ^= 1;
    }
    Cmk::from_words(words)
}

fn test_known_answers(drivers: &Drivers<'_>) -> Result<(), &'static str> {
    let Drivers {
        keys, hmac, hkdf, ..
    } = drivers;

    for case in &CASES {
        let salt = keys
            .import_hmac_key(case.salt)
            .map_err(|_| "import failed")?;
        let ikm = keys
            .import_hmac_key(case.ikm)
            .map_err(|_| "import failed")?;
        let prk = hkdf.extract(&salt, &ikm).map_err(|_| "extract failed")?;
        if mac(hmac, &prk)? != case.prk_mac {
            return Err("wrong output of extract");
        }
        let okm = hkdf.expand(&prk, case.info).map_err(|_| "expand failed")?;
        if mac(hmac, &okm)? != case.okm_mac {
            return Err("wrong output of expand");
        }
        pw_log::info!("{}: ok", case.name as &str);
    }

    let salt = keys
        .import_hmac_key(&LARGEST_SALT)
        .map_err(|_| "import failed")?;
    let ikm = keys
        .import_hmac_key(&LARGEST_IKM)
        .map_err(|_| "import failed")?;
    let prk = hkdf.extract(&salt, &ikm).map_err(|_| "extract failed")?;
    // One byte more than the largest `info`.
    let mut info = [0u8; MAX_INFO_SIZE + 1];
    let (largest, _) = info.split_at_mut(MAX_INFO_SIZE);
    fill_largest(largest);
    let okm = hkdf.expand(&prk, largest).map_err(|_| "expand failed")?;
    if mac(hmac, &okm)? != LARGEST_OKM_MAC {
        return Err("wrong output of expand");
    }
    pw_log::info!("largest info: ok");

    if hkdf.expand(&prk, &info).err() != Some(CaliptraHkdfError::InfoTooLarge) {
        return Err("info that is too long was not rejected");
    }
    pw_log::info!("info that is too long: ok");
    Ok(())
}

/// Checks HKDF-Extract with keys that other commands made.
fn test_keys(drivers: &Drivers<'_>) -> Result<(), &'static str> {
    let Drivers {
        keys,
        hmac,
        hkdf,
        ecdh,
    } = drivers;

    // A key from HKDF-Expand as the salt.
    let [case, _] = &CASES;
    let salt = keys
        .import_hmac_key(case.salt)
        .map_err(|_| "import failed")?;
    let ikm = keys
        .import_hmac_key(case.ikm)
        .map_err(|_| "import failed")?;
    let prk = hkdf.extract(&salt, &ikm).map_err(|_| "extract failed")?;
    let okm = hkdf.expand(&prk, case.info).map_err(|_| "expand failed")?;
    let zeros = keys.import_hmac_key(&[]).map_err(|_| "import failed")?;
    let chained = hkdf.extract(&okm, &zeros).map_err(|_| "extract failed")?;
    if mac(hmac, &chained)? != CHAIN_PRK_MAC {
        return Err("wrong output of extract with a derived salt");
    }
    pw_log::info!("derived salt: ok");

    // A shared secret from ECDH as the input key. The two sides of the
    // exchange derive the same key.
    let mut public_a = [0u8; EXCHANGE_DATA_SIZE];
    let mut public_b = [0u8; EXCHANGE_DATA_SIZE];
    let context_a = ecdh
        .generate(&mut public_a)
        .map_err(|_| "generate failed")?;
    let context_b = ecdh
        .generate(&mut public_b)
        .map_err(|_| "generate failed")?;
    let secret_a = ecdh
        .finish(&context_a, &public_b)
        .map_err(|_| "finish failed")?;
    let secret_b = ecdh
        .finish(&context_b, &public_a)
        .map_err(|_| "finish failed")?;
    let prk_a = hkdf
        .extract(&salt, &secret_a)
        .map_err(|_| "extract of an ECDH secret failed")?;
    let prk_b = hkdf
        .extract(&salt, &secret_b)
        .map_err(|_| "extract of an ECDH secret failed")?;
    if mac(hmac, &prk_a)? != mac(hmac, &prk_b)? {
        return Err("the two sides derive different keys");
    }
    pw_log::info!("ECDH secret: ok");

    // A key with one bit changed does not pass Caliptra's integrity check.
    let results = [
        hkdf.extract(&modified(&salt), &ikm),
        hkdf.extract(&salt, &modified(&ikm)),
        hkdf.expand(&modified(&prk), case.info),
    ];
    for result in results {
        match result {
            Err(CaliptraHkdfError::Mailbox(MailboxError::CommandFailed(code))) => {
                pw_log::info!("modified key: command failed with {:#x}", code as u32);
            }
            _ => return Err("modified key was not rejected"),
        }
    }
    Ok(())
}

fn run(mailbox: &Mailbox) -> Result<(), &'static str> {
    let drivers = Drivers {
        keys: CaliptraKeys::new(mailbox),
        hmac: CaliptraHmac::new(mailbox),
        hkdf: CaliptraHkdf::new(mailbox),
        ecdh: CaliptraEcdh::new(mailbox),
    };
    test_known_answers(&drivers)?;
    test_keys(&drivers)
}

#[entry]
fn entry() -> pw_status::Result<()> {
    // SAFETY: the system config maps the registers for this process, and
    // this image has no other user of the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };
    let result = run(&mailbox).map_err(|reason| {
        pw_log::error!("HKDF test failed: {}", reason as &str);
        Error::Internal
    });
    // The kernel logs PASS or FAIL, which the test runner looks for.
    let _ = syscall::debug_shutdown(result);
    result
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("FAIL: panic in HKDF test");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
