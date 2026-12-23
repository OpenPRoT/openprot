// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the Caliptra AES-GCM driver for SPDM secured messages.
//!
//! The test encrypts messages and compares the ciphertexts and the tags
//! with known answers. The answers were computed in Python: the AES key and
//! the IV with the `hmac` module, as the key schedule of SPDM derives them
//! from a major secret, and the ciphertext and the tag with the AES-GCM of
//! the `cryptography` package. The cases have two SPDM versions, a sequence
//! number of 0 and one whose 8 bytes differ, the largest plaintext and
//! additional data that the driver takes, and a key from the HKDF driver.
//! For the largest message the test compares only the tag. The test
//! decrypts each ciphertext and compares the result with the plaintext.
//!
//! It also checks that decryption fails, and leaves no plaintext, for a
//! tag, a ciphertext, additional data, a sequence number or an SPDM version
//! that was changed, that the driver rejects data that is empty or too long
//! and an output buffer of another length, and that Caliptra fails the
//! command for a key that was modified or an SPDM version that it does not
//! know.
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
use veer_hkdf::CaliptraHkdf;
use veer_spdm_aes_gcm::{
    CaliptraSpdmAesGcm, CaliptraSpdmAesGcmError, MessageKey, MAX_DATA_SIZE, TAG_SIZE,
};

/// The major secret of the known answers.
const SECRET: [u8; 48] = [
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x3b, 0x3c, 0x3d, 0x3e, 0x3f,
    0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4c, 0x4d, 0x4e, 0x4f,
    0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x5b, 0x5c, 0x5d, 0x5e, 0x5f,
];

/// The additional data of the known answers.
const AAD: [u8; 14] = [
    0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad,
];

/// The plaintext of the known answers.
const PLAINTEXT: &[u8; 38] = b"SPDM secured message for the AEAD test";

/// A message with the key [`SECRET`] and the additional data [`AAD`], and
/// its ciphertext and tag.
struct Case {
    name: &'static str,
    spdm_version: u8,
    sequence_number: u64,
    plaintext: &'static [u8],
    ciphertext: &'static [u8],
    tag: [u8; TAG_SIZE],
}

const CASES: [Case; 2] = [
    Case {
        name: "SPDM 1.3, sequence number 0",
        spdm_version: 0x13,
        sequence_number: 0,
        plaintext: PLAINTEXT,
        ciphertext: &[
            0x2a, 0x29, 0x94, 0xad, 0x0e, 0xd1, 0x02, 0x1f, 0x5e, 0x47, 0x57, 0x83, 0x60, 0x4a,
            0xa1, 0xeb, 0xb5, 0xb4, 0x92, 0x56, 0x4a, 0xf2, 0x59, 0x2d, 0x9d, 0xad, 0x3f, 0xa2,
            0x8f, 0xb3, 0x6d, 0x27, 0x28, 0xdc, 0x3b, 0x3b, 0x6d, 0xfa,
        ],
        tag: [
            0x7e, 0xd4, 0x4b, 0x84, 0x2a, 0x77, 0xa5, 0x89, 0x92, 0x11, 0xc0, 0x36, 0xef, 0xa0,
            0xd2, 0xc5,
        ],
    },
    Case {
        name: "SPDM 1.2, sequence number 0x0102030405060708",
        spdm_version: 0x12,
        sequence_number: 0x0102_0304_0506_0708,
        plaintext: PLAINTEXT,
        ciphertext: &[
            0x8e, 0xa5, 0x54, 0x2e, 0x43, 0x33, 0xc2, 0x35, 0x07, 0x25, 0xac, 0xca, 0xf3, 0x3d,
            0xad, 0x55, 0x61, 0xf8, 0x9f, 0x7b, 0x7e, 0x79, 0x4f, 0x9a, 0x9b, 0xba, 0x10, 0xe7,
            0x25, 0x91, 0x03, 0xbc, 0xc3, 0xe1, 0xf2, 0x16, 0xf0, 0x89,
        ],
        tag: [
            0xa7, 0xd9, 0xf4, 0x66, 0xcc, 0x99, 0xca, 0xaa, 0x02, 0x15, 0x5d, 0xd3, 0x0f, 0x93,
            0x7b, 0xcf,
        ],
    },
];

/// The tag of the largest message: the key [`SECRET`], SPDM 1.3, sequence
/// number 2, and the bytes of [`fill_largest`] as the plaintext and as the
/// additional data. The tag covers the whole ciphertext.
const LARGEST_TAG: [u8; TAG_SIZE] = [
    0x3c, 0xf5, 0xca, 0xa7, 0x02, 0x51, 0x80, 0x9b, 0x9e, 0xd5, 0xde, 0xf1, 0x47, 0x56, 0xb7, 0x62,
];

/// The salt, the input key and the `info` of HKDF for the key of
/// [`DERIVED_CIPHERTEXT`].
const DERIVED_SALT: [u8; 13] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
];
const DERIVED_IKM: [u8; 48] = [0x0b; 48];
const DERIVED_INFO: [u8; 10] = [0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9];

/// The ciphertext and the tag of [`PLAINTEXT`] with a key from HKDF, SPDM
/// 1.3, sequence number 0 and the additional data [`AAD`].
const DERIVED_CIPHERTEXT: [u8; 38] = [
    0xe3, 0x0e, 0x7d, 0xc8, 0xcd, 0x91, 0xae, 0x82, 0xc4, 0xef, 0x1f, 0xab, 0x71, 0x09, 0x6d, 0xad,
    0x56, 0xad, 0xdc, 0x28, 0x48, 0xed, 0x47, 0x83, 0x3c, 0x59, 0xc9, 0x4e, 0x57, 0x36, 0xa7, 0xc3,
    0x03, 0xa6, 0x9d, 0xc5, 0x63, 0x13,
];
const DERIVED_TAG: [u8; TAG_SIZE] = [
    0xa9, 0x4c, 0x24, 0x7e, 0xe4, 0x91, 0x0a, 0x57, 0x76, 0x09, 0x6a, 0xfd, 0x63, 0x59, 0x8b, 0x19,
];

/// Fills `data` with the bytes 0 to 250, repeated.
fn fill_largest(data: &mut [u8]) {
    data.iter_mut()
        .zip((0..=250u8).cycle())
        .for_each(|(byte, value)| *byte = value);
}

/// Encrypts `plaintext`, checks the ciphertext and the tag, and checks that
/// the ciphertext decrypts to `plaintext`.
fn check(
    aes_gcm: &CaliptraSpdmAesGcm<'_>,
    key: MessageKey<'_>,
    plaintext: &[u8],
    expected: &[u8],
    expected_tag: &[u8; TAG_SIZE],
) -> Result<(), &'static str> {
    let mut buffer = [0u8; PLAINTEXT.len()];
    let ciphertext = buffer
        .get_mut(..plaintext.len())
        .ok_or("plaintext is too long")?;
    let tag = aes_gcm
        .encrypt(key, &AAD, plaintext, ciphertext)
        .map_err(|_| "encrypt failed")?;
    if ciphertext != expected {
        return Err("wrong ciphertext");
    }
    if tag != *expected_tag {
        return Err("wrong tag");
    }

    let mut buffer = [0u8; PLAINTEXT.len()];
    let decrypted = buffer
        .get_mut(..plaintext.len())
        .ok_or("plaintext is too long")?;
    aes_gcm
        .decrypt(key, &AAD, expected, &tag, decrypted)
        .map_err(|_| "decrypt failed")?;
    if decrypted != plaintext {
        return Err("wrong plaintext");
    }
    Ok(())
}

fn test_known_answers(
    aes_gcm: &CaliptraSpdmAesGcm<'_>,
    secret: &Cmk,
    derived: &Cmk,
) -> Result<(), &'static str> {
    for case in &CASES {
        let key = MessageKey {
            key: secret,
            spdm_version: case.spdm_version,
            sequence_number: case.sequence_number,
        };
        check(aes_gcm, key, case.plaintext, case.ciphertext, &case.tag)?;
        pw_log::info!("{}: ok", case.name as &str);
    }

    let key = MessageKey {
        key: derived,
        spdm_version: 0x13,
        sequence_number: 0,
    };
    check(aes_gcm, key, PLAINTEXT, &DERIVED_CIPHERTEXT, &DERIVED_TAG)?;
    pw_log::info!("key from HKDF: ok");
    Ok(())
}

/// Checks the largest plaintext and additional data, data that is one byte
/// longer, and empty data.
fn test_sizes(aes_gcm: &CaliptraSpdmAesGcm<'_>, secret: &Cmk) -> Result<(), &'static str> {
    let key = MessageKey {
        key: secret,
        spdm_version: 0x13,
        sequence_number: 2,
    };
    let mut data = [0u8; MAX_DATA_SIZE + 1];
    let mut output = [0u8; MAX_DATA_SIZE + 1];
    let (largest, _) = data.split_at_mut(MAX_DATA_SIZE);
    fill_largest(largest);
    let (ciphertext, _) = output.split_at_mut(MAX_DATA_SIZE);
    let tag = aes_gcm
        .encrypt(key, largest, largest, ciphertext)
        .map_err(|_| "encrypt of the largest message failed")?;
    if tag != LARGEST_TAG {
        return Err("wrong tag for the largest message");
    }
    let mut decrypted = [0u8; MAX_DATA_SIZE];
    aes_gcm
        .decrypt(key, largest, ciphertext, &tag, &mut decrypted)
        .map_err(|_| "decrypt of the largest message failed")?;
    if decrypted != *largest {
        return Err("wrong plaintext for the largest message");
    }
    pw_log::info!("largest message: ok");

    let too_large = CaliptraSpdmAesGcmError::DataTooLarge;
    if aes_gcm.encrypt(key, &AAD, &data, &mut output).err() != Some(too_large) {
        return Err("plaintext that is too long was not rejected");
    }
    let mut short = [0u8; PLAINTEXT.len()];
    if aes_gcm.encrypt(key, &data, PLAINTEXT, &mut short).err() != Some(too_large) {
        return Err("additional data that is too long was not rejected");
    }
    if aes_gcm.decrypt(key, &AAD, &data, &tag, &mut output).err() != Some(too_large) {
        return Err("ciphertext that is too long was not rejected");
    }
    pw_log::info!("data that is too long: ok");

    let empty = CaliptraSpdmAesGcmError::EmptyData;
    if aes_gcm.encrypt(key, &AAD, &[], &mut []).err() != Some(empty) {
        return Err("empty plaintext was not rejected");
    }
    if aes_gcm.decrypt(key, &AAD, &[], &tag, &mut []).err() != Some(empty) {
        return Err("empty ciphertext was not rejected");
    }
    pw_log::info!("empty data: ok");
    Ok(())
}

/// Checks that `decrypt` fails with `expected` and leaves `plaintext`
/// zero.
fn check_rejected(
    result: Result<(), CaliptraSpdmAesGcmError>,
    expected: CaliptraSpdmAesGcmError,
    plaintext: &[u8],
) -> Result<(), &'static str> {
    if result != Err(expected) {
        return Err("decrypt did not fail as expected");
    }
    if plaintext.iter().any(|&byte| byte != 0) {
        return Err("decrypt failed and left plaintext");
    }
    Ok(())
}

/// Checks decryption of messages that were changed.
fn test_rejected(aes_gcm: &CaliptraSpdmAesGcm<'_>, secret: &Cmk) -> Result<(), &'static str> {
    let [case, ..] = &CASES;
    let key = MessageKey {
        key: secret,
        spdm_version: case.spdm_version,
        sequence_number: case.sequence_number,
    };
    let invalid_tag = CaliptraSpdmAesGcmError::InvalidTag;
    let mut plaintext = [0xffu8; PLAINTEXT.len()];

    let mut tag = case.tag;
    if let Some(byte) = tag.last_mut() {
        *byte ^= 1;
    }
    let result = aes_gcm.decrypt(key, &AAD, case.ciphertext, &tag, &mut plaintext);
    check_rejected(result, invalid_tag, &plaintext)?;

    let mut ciphertext = [0u8; PLAINTEXT.len()];
    ciphertext
        .iter_mut()
        .zip(case.ciphertext)
        .for_each(|(dst, &src)| *dst = src);
    if let Some(byte) = ciphertext.first_mut() {
        *byte ^= 1;
    }
    plaintext.fill(0xff);
    let result = aes_gcm.decrypt(key, &AAD, &ciphertext, &case.tag, &mut plaintext);
    check_rejected(result, invalid_tag, &plaintext)?;

    let mut aad = AAD;
    if let Some(byte) = aad.first_mut() {
        *byte ^= 1;
    }
    plaintext.fill(0xff);
    let result = aes_gcm.decrypt(key, &aad, case.ciphertext, &case.tag, &mut plaintext);
    check_rejected(result, invalid_tag, &plaintext)?;

    let other_sequence_number = MessageKey {
        sequence_number: case.sequence_number + 1,
        ..key
    };
    plaintext.fill(0xff);
    let result = aes_gcm.decrypt(
        other_sequence_number,
        &AAD,
        case.ciphertext,
        &case.tag,
        &mut plaintext,
    );
    check_rejected(result, invalid_tag, &plaintext)?;

    let other_version = MessageKey {
        spdm_version: 0x12,
        ..key
    };
    plaintext.fill(0xff);
    let result = aes_gcm.decrypt(
        other_version,
        &AAD,
        case.ciphertext,
        &case.tag,
        &mut plaintext,
    );
    check_rejected(result, invalid_tag, &plaintext)?;
    pw_log::info!("changed messages: ok");

    // An output buffer that is shorter than the input.
    let invalid_length = CaliptraSpdmAesGcmError::InvalidLength;
    let (short, _) = plaintext.split_at_mut(PLAINTEXT.len() - 1);
    short.fill(0xff);
    let result = aes_gcm.decrypt(key, &AAD, case.ciphertext, &case.tag, short);
    check_rejected(result, invalid_length, short)?;
    if aes_gcm.encrypt(key, &AAD, PLAINTEXT, short).err() != Some(invalid_length) {
        return Err("output buffer of another length was not rejected");
    }
    pw_log::info!("output buffer of another length: ok");

    // A key with one bit changed does not pass Caliptra's integrity check.
    let mut words = *secret.as_words();
    if let Some(word) = words.get_mut(8) {
        *word ^= 1;
    }
    let modified = Cmk::from_words(words);
    let modified_key = MessageKey {
        key: &modified,
        ..key
    };
    plaintext.fill(0xff);
    match aes_gcm.decrypt(
        modified_key,
        &AAD,
        case.ciphertext,
        &case.tag,
        &mut plaintext,
    ) {
        Err(CaliptraSpdmAesGcmError::Mailbox(MailboxError::CommandFailed(code))) => {
            pw_log::info!("modified key: command failed with {:#x}", code as u32);
        }
        _ => return Err("modified key was not rejected"),
    }
    if plaintext.iter().any(|&byte| byte != 0) {
        return Err("decrypt failed and left plaintext");
    }

    // An SPDM version that Caliptra does not know.
    let unknown_version = MessageKey {
        spdm_version: 0x20,
        ..key
    };
    match aes_gcm.encrypt(unknown_version, &AAD, PLAINTEXT, &mut plaintext) {
        Err(CaliptraSpdmAesGcmError::Mailbox(MailboxError::CommandFailed(code))) => {
            pw_log::info!("unknown version: command failed with {:#x}", code as u32);
        }
        _ => return Err("unknown SPDM version was not rejected"),
    }
    Ok(())
}

fn run(mailbox: &Mailbox) -> Result<(), &'static str> {
    let keys = CaliptraKeys::new(mailbox);
    let hkdf = CaliptraHkdf::new(mailbox);
    let aes_gcm = CaliptraSpdmAesGcm::new(mailbox);

    let secret = keys.import_hmac_key(&SECRET).map_err(|_| "import failed")?;
    let salt = keys
        .import_hmac_key(&DERIVED_SALT)
        .map_err(|_| "import failed")?;
    let ikm = keys
        .import_hmac_key(&DERIVED_IKM)
        .map_err(|_| "import failed")?;
    let prk = hkdf.extract(&salt, &ikm).map_err(|_| "extract failed")?;
    let derived = hkdf
        .expand(&prk, &DERIVED_INFO)
        .map_err(|_| "expand failed")?;

    test_known_answers(&aes_gcm, &secret, &derived)?;
    test_sizes(&aes_gcm, &secret)?;
    test_rejected(&aes_gcm, &secret)
}

#[entry]
fn entry() -> pw_status::Result<()> {
    // SAFETY: the system config maps the registers for this process, and
    // this image has no other user of the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };
    let result = run(&mailbox).map_err(|reason| {
        pw_log::error!("SPDM AES-GCM test failed: {}", reason as &str);
        Error::Internal
    });
    // The kernel logs PASS or FAIL, which the test runner looks for.
    let _ = syscall::debug_shutdown(result);
    result
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    pw_log::error!("FAIL: panic in SPDM AES-GCM test");
    let _ = syscall::debug_shutdown(Err(Error::Internal));
    loop {}
}
