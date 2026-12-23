// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the Caliptra key import and HMAC drivers.
//!
//! The test imports keys and compares the HMAC-SHA-384 outputs with known
//! answers: test cases 1 to 4 of RFC 4231, whose keys are shorter than 48
//! bytes, and two messages with a 48-byte key, the empty message and the
//! largest one that the driver takes. The answers for the last two were
//! computed with Python's `hmac` module.
//!
//! It also checks that the drivers reject a key and a message that are too
//! long, that Caliptra fails the command for a key that was modified, and
//! that two imports of one key give different `Cmk` values with the same
//! HMAC output.
//!
//! The test is a userspace app because the stack of the kernel's bootstrap
//! thread is too small for it.

#![no_std]
#![no_main]

use kernel_config::{MBOX_BASE, SOC_IFC_BASE};
use pw_status::Error;
use userspace::{entry, syscall};
use veer_caliptra_mailbox::{Mailbox, MailboxError};
use veer_cmk::{CaliptraKeys, Cmk, CmkError, HMAC_KEY_SIZE};
use veer_hmac::{CaliptraHmac, CaliptraHmacError, MAX_DATA_SIZE};

/// Size in bytes of an HMAC-SHA-384 output.
const MAC_SIZE: usize = 48;

/// A key, a message and the HMAC-SHA-384 of the message with the key.
struct Case {
    name: &'static str,
    key: &'static [u8],
    data: &'static [u8],
    mac: [u8; MAC_SIZE],
}

/// Test cases 1 to 4 of RFC 4231.
const RFC_4231: [Case; 4] = [
    Case {
        name: "RFC 4231 test case 1",
        key: &[0x0b; 20],
        data: b"Hi There",
        mac: [
            0xaf, 0xd0, 0x39, 0x44, 0xd8, 0x48, 0x95, 0x62, 0x6b, 0x08, 0x25, 0xf4, 0xab, 0x46,
            0x90, 0x7f, 0x15, 0xf9, 0xda, 0xdb, 0xe4, 0x10, 0x1e, 0xc6, 0x82, 0xaa, 0x03, 0x4c,
            0x7c, 0xeb, 0xc5, 0x9c, 0xfa, 0xea, 0x9e, 0xa9, 0x07, 0x6e, 0xde, 0x7f, 0x4a, 0xf1,
            0x52, 0xe8, 0xb2, 0xfa, 0x9c, 0xb6,
        ],
    },
    Case {
        name: "RFC 4231 test case 2",
        key: b"Jefe",
        data: b"what do ya want for nothing?",
        mac: [
            0xaf, 0x45, 0xd2, 0xe3, 0x76, 0x48, 0x40, 0x31, 0x61, 0x7f, 0x78, 0xd2, 0xb5, 0x8a,
            0x6b, 0x1b, 0x9c, 0x7e, 0xf4, 0x64, 0xf5, 0xa0, 0x1b, 0x47, 0xe4, 0x2e, 0xc3, 0x73,
            0x63, 0x22, 0x44, 0x5e, 0x8e, 0x22, 0x40, 0xca, 0x5e, 0x69, 0xe2, 0xc7, 0x8b, 0x32,
            0x39, 0xec, 0xfa, 0xb2, 0x16, 0x49,
        ],
    },
    Case {
        name: "RFC 4231 test case 3",
        key: &[0xaa; 20],
        data: &[0xdd; 50],
        mac: [
            0x88, 0x06, 0x26, 0x08, 0xd3, 0xe6, 0xad, 0x8a, 0x0a, 0xa2, 0xac, 0xe0, 0x14, 0xc8,
            0xa8, 0x6f, 0x0a, 0xa6, 0x35, 0xd9, 0x47, 0xac, 0x9f, 0xeb, 0xe8, 0x3e, 0xf4, 0xe5,
            0x59, 0x66, 0x14, 0x4b, 0x2a, 0x5a, 0xb3, 0x9d, 0xc1, 0x38, 0x14, 0xb9, 0x4e, 0x3a,
            0xb6, 0xe1, 0x01, 0xa3, 0x4f, 0x27,
        ],
    },
    Case {
        name: "RFC 4231 test case 4",
        key: &[
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
            0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19,
        ],
        data: &[0xcd; 50],
        mac: [
            0x3e, 0x8a, 0x69, 0xb7, 0x78, 0x3c, 0x25, 0x85, 0x19, 0x33, 0xab, 0x62, 0x90, 0xaf,
            0x6c, 0xa7, 0x7a, 0x99, 0x81, 0x48, 0x08, 0x50, 0x00, 0x9c, 0xc5, 0x57, 0x7c, 0x6e,
            0x1f, 0x57, 0x3b, 0x4e, 0x68, 0x01, 0xdd, 0x23, 0xc4, 0xa7, 0xd6, 0x79, 0xcc, 0xf8,
            0xa3, 0x86, 0xc6, 0x74, 0xcf, 0xfb,
        ],
    },
];

/// The HMAC-SHA-384 of the empty message with the key of [`full_key`].
const EMPTY_MAC: [u8; MAC_SIZE] = [
    0x0f, 0xb9, 0x62, 0x8b, 0xdd, 0x60, 0xc8, 0x62, 0x61, 0xda, 0x4e, 0x83, 0xc7, 0x30, 0xa5, 0x54,
    0x00, 0x03, 0x60, 0x0a, 0x1f, 0x55, 0x60, 0xc5, 0x5a, 0xb6, 0x8c, 0xf6, 0xfb, 0x11, 0x7f, 0x87,
    0x20, 0x38, 0x4f, 0x16, 0x38, 0xdf, 0x4c, 0x98, 0xe5, 0xcd, 0xc2, 0x16, 0x4b, 0xfe, 0x40, 0x86,
];

/// The HMAC-SHA-384 of the message of [`fill_largest`] with the key of
/// [`full_key`].
const LARGEST_MAC: [u8; MAC_SIZE] = [
    0x08, 0xff, 0x96, 0x5d, 0x48, 0x42, 0x91, 0xdb, 0x3f, 0x3c, 0x56, 0x95, 0xda, 0xe8, 0x7b, 0xb1,
    0x21, 0xd4, 0x4b, 0x18, 0x21, 0x3b, 0xad, 0xe2, 0x9a, 0xf7, 0x31, 0x75, 0x14, 0x37, 0xb9, 0x93,
    0x90, 0x21, 0x82, 0x58, 0xcd, 0xa6, 0xca, 0x9f, 0xbb, 0xf8, 0x55, 0xfd, 0xc9, 0x24, 0x38, 0x25,
];

/// A key of [`HMAC_KEY_SIZE`] bytes: 0x30, 0x31 and so on.
fn full_key() -> [u8; HMAC_KEY_SIZE] {
    let mut key = [0u8; HMAC_KEY_SIZE];
    key.iter_mut()
        .zip(0x30u8..)
        .for_each(|(byte, value)| *byte = value);
    key
}

/// Fills `data` with the bytes 0 to 250, repeated.
fn fill_largest(data: &mut [u8]) {
    data.iter_mut()
        .zip((0..=250u8).cycle())
        .for_each(|(byte, value)| *byte = value);
}

/// Checks that the HMAC-SHA-384 of `data` with `key` is `expected`.
fn check(
    hmac: &CaliptraHmac<'_>,
    key: &Cmk,
    data: &[u8],
    expected: &[u8; MAC_SIZE],
) -> Result<(), &'static str> {
    let mac = hmac.hmac_sha384(key, data).map_err(|_| "HMAC failed")?;
    if mac.as_bytes() != expected {
        return Err("wrong HMAC output");
    }
    Ok(())
}

fn test_known_answers(
    keys: &CaliptraKeys<'_>,
    hmac: &CaliptraHmac<'_>,
) -> Result<(), &'static str> {
    for case in &RFC_4231 {
        let key = keys
            .import_hmac_key(case.key)
            .map_err(|_| "import failed")?;
        check(hmac, &key, case.data, &case.mac)?;
        pw_log::info!("{}: ok", case.name as &str);
    }

    let key = keys
        .import_hmac_key(&full_key())
        .map_err(|_| "import failed")?;
    check(hmac, &key, &[], &EMPTY_MAC)?;
    pw_log::info!("empty message: ok");

    // One byte more than the largest message.
    let mut data = [0u8; MAX_DATA_SIZE + 1];
    let (largest, _) = data.split_at_mut(MAX_DATA_SIZE);
    fill_largest(largest);
    check(hmac, &key, largest, &LARGEST_MAC)?;
    pw_log::info!("largest message: ok");

    if hmac.hmac_sha384(&key, &data).err() != Some(CaliptraHmacError::DataTooLarge) {
        return Err("message that is too long was not rejected");
    }
    pw_log::info!("message that is too long: ok");
    Ok(())
}

fn test_keys(keys: &CaliptraKeys<'_>, hmac: &CaliptraHmac<'_>) -> Result<(), &'static str> {
    if keys.import_hmac_key(&[0u8; HMAC_KEY_SIZE + 1]).err() != Some(CmkError::InvalidKeyLength) {
        return Err("key that is too long was not rejected");
    }

    // Caliptra encrypts each key with a new IV, so two imports of one key
    // differ.
    let case = &RFC_4231[1];
    let first = keys
        .import_hmac_key(case.key)
        .map_err(|_| "import failed")?;
    let second = keys
        .import_hmac_key(case.key)
        .map_err(|_| "import failed")?;
    if first.as_words() == second.as_words() {
        return Err("two imports of one key are equal");
    }
    check(hmac, &first, case.data, &case.mac)?;
    check(hmac, &second, case.data, &case.mac)?;

    // A key with one bit changed does not pass Caliptra's integrity check.
    let mut words = *first.as_words();
    if let Some(word) = words.get_mut(8) {
        *word ^= 1;
    }
    let modified = Cmk::from_words(words);
    match hmac.hmac_sha384(&modified, case.data) {
        Err(CaliptraHmacError::Mailbox(MailboxError::CommandFailed(code))) => {
            pw_log::info!("modified key: command failed with {:#x}", code as u32);
        }
        _ => return Err("modified key was not rejected"),
    }
    pw_log::info!("keys: ok");
    Ok(())
}

fn run(mailbox: &Mailbox) -> Result<(), &'static str> {
    let keys = CaliptraKeys::new(mailbox);
    let hmac = CaliptraHmac::new(mailbox);
    test_known_answers(&keys, &hmac)?;
    test_keys(&keys, &hmac)
}

#[entry]
fn entry() -> pw_status::Result<()> {
    // SAFETY: the system config maps the registers for this process, and
    // this image has no other user of the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };
    let result = run(&mailbox).map_err(|reason| {
        pw_log::error!("HMAC test failed: {}", reason as &str);
        Error::Internal
    });
    // The kernel logs PASS or FAIL, which the test runner looks for.
    let _ = syscall::debug_shutdown(result);
    result
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("FAIL: panic in HMAC test");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
