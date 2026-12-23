// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Sends commands to the Caliptra core through the mailbox service. The
//! process has a channel to the service and no mapping of the mailbox
//! registers.
//!
//! The test checks that the service refuses a command that is not in the
//! list of the channel, that a request and a response whose parts do not end
//! at the end of a word arrive as they do with the mailbox driver, and that
//! the SHA driver works over the service.

#![no_main]
#![no_std]

use caliptra_api::mailbox::CommandId;
use mailbox_client_codegen::handle;
use openprot_hal_blocking::digest::scoped::{DigestInit, DigestOp};
use openprot_hal_blocking::digest::Sha2_384;
use pw_status::Error;
use userspace::{process_entry, syscall};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};
use veer_caliptra_mailbox_client::MailboxClient;
use veer_sha::CaliptraSha;

/// SHA-384 of "abc".
const SHA384_ABC: [u8; 48] = [
    0xcb, 0x00, 0x75, 0x3f, 0x45, 0xa3, 0x5e, 0x8b, 0xb5, 0xa0, 0x3d, 0x69, 0x9a, 0xc6, 0x50, 0x07,
    0x27, 0x2c, 0x32, 0xab, 0x0e, 0xde, 0xd1, 0x63, 0x1a, 0x8b, 0x60, 0x5a, 0x43, 0xff, 0x5b, 0xed,
    0x80, 0x86, 0x07, 0x2b, 0xa1, 0xe7, 0xcc, 0x23, 0x58, 0xba, 0xec, 0xa1, 0x34, 0xc8, 0x25, 0xa7,
];

/// Number of random bytes that `test_parts` asks for.
const RANDOM_BYTES: u32 = 9;

/// Asks for 9 random bytes and takes the response in parts: the header, 5
/// bytes and a word. The service returns whole words, so the 3 bytes after
/// the first part are discarded and the word holds the last random byte.
fn test_parts(mailbox: &dyn CaliptraMailbox) -> Result<(), &'static str> {
    // The checksum, the FIPS status and the number of random bytes.
    let mut header = [0u32; 3];
    let mut first = [0u8; 5];
    let mut last = [u32::MAX; 2];
    let len = mailbox
        .execute(
            CommandId::CM_RANDOM_GENERATE.0,
            &[RequestPart::Words(&[RANDOM_BYTES])],
            &mut [
                ResponsePart::Words(&mut header),
                ResponsePart::Bytes(&mut first),
                ResponsePart::Words(&mut last),
            ],
        )
        .map_err(|_| "random generate failed")?;
    let [_checksum, _fips_status, data_len] = header;
    if len != size_of_val(&header) + RANDOM_BYTES as usize || data_len != RANDOM_BYTES {
        return Err("unexpected length of the random bytes");
    }
    // The response ends in the first byte of the word, and the mailbox
    // clears the bytes after the end. The second word is not reached.
    let [word, untouched] = last;
    if word > 0xff || untouched != u32::MAX {
        return Err("the response did not fill the parts as the driver does");
    }
    Ok(())
}

fn run() -> Result<(), &'static str> {
    let mailbox = MailboxClient::new(handle::MAILBOX);

    // The channel of this process is the one of the SPDM responder, which
    // has no use for the version of Caliptra.
    let mut response = [0u32; 2];
    let version = mailbox.execute(
        CommandId::VERSION.0,
        &[],
        &mut [ResponsePart::Words(&mut response)],
    );
    if version != Err(MailboxError::NotPermitted) {
        return Err("the service did not refuse a command that is not in the list");
    }

    test_parts(&mailbox)?;

    // "abc" does not end at the end of a word.
    let mut sha = CaliptraSha::new(&mailbox);
    let mut op = sha.init(Sha2_384).map_err(|_| "init failed")?;
    op.update(b"abc").map_err(|_| "update failed")?;
    let digest = op.finalize().map_err(|_| "finalize failed")?;
    if digest.as_ref() != SHA384_ABC {
        return Err("wrong digest");
    }
    Ok(())
}

#[process_entry("mailbox_client")]
fn entry() {
    let result = run().map_err(|reason| {
        pw_log::error!("mailbox service test failed: {}", reason as &str);
        Error::Internal
    });
    // The kernel logs PASS or FAIL, which the test runner looks for.
    let _ = syscall::debug_shutdown(result);
}
