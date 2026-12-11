// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Checks the driver for the image metadata of the Caliptra core.
//!
//! The SoC manifest of the test lists the MCU image only. The test checks
//! the image information of the MCU image, and the error for an image that
//! the manifest does not list.

#![no_std]
#![no_main]

use kernel_config::{MBOX_BASE, SOC_IFC_BASE};
use openprot_hal_blocking::image_auth::{Error as _, ErrorKind, GetImageInfo, ImageId};
use pw_status::Error;
use userspace::{entry, syscall};
use veer_image_auth::{CaliptraImageAuth, CaliptraImageAuthError, MCU_IMAGE};
use veer_mailbox::{Mailbox, MailboxError};

/// An image that the SoC manifest does not list.
const UNKNOWN: ImageId = ImageId(9);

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

fn run(mailbox: &Mailbox) -> Result<(), &'static str> {
    let mut auth = CaliptraImageAuth::new(mailbox);
    let mcu = expect_ok(
        auth.image_info(MCU_IMAGE),
        "no information for the MCU image",
    )?;
    if mcu.component_id != MCU_IMAGE.0 {
        return Err("wrong component identifier of the MCU image");
    }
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
    Ok(())
}

#[entry]
fn entry() -> pw_status::Result<()> {
    // SAFETY: the system config maps the registers for this process, and
    // this image has no other user of the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };
    let result = run(&mailbox).map_err(|reason| {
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
