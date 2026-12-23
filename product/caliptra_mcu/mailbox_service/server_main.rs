// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The Caliptra mailbox server process of the runtime image. Its client is
//! the SPDM responder.
//!
//! The system config gives the process a wait group `wg`, the channel
//! handler `spdm`, and the Caliptra mailbox and SoC interface registers.

#![no_main]
#![no_std]

use caliptra_api::mailbox::CommandId;
use kernel_config::{MBOX_BASE, SOC_IFC_BASE};
use mailbox_server_codegen::handle;
use pw_status::Result;
use userspace::process_entry;
use veer_caliptra_mailbox::Mailbox;
use veer_caliptra_mailbox_server::{serve, CM_BUFFER_SIZE};
use veer_caliptra_mailbox_service::Policy;

/// The policy of the SPDM responder: the commands of the drivers that
/// `veer_spdm_platform` uses.
const SPDM: Policy<'_> = Policy {
    execute: &[
        CommandId::CM_AES_GCM_DECRYPT_FINAL.0,
        CommandId::CM_AES_GCM_ENCRYPT_FINAL.0,
        CommandId::CM_AES_GCM_SPDM_DECRYPT_INIT.0,
        CommandId::CM_AES_GCM_SPDM_ENCRYPT_INIT.0,
        CommandId::CM_ECDH_FINISH.0,
        CommandId::CM_ECDH_GENERATE.0,
        CommandId::CM_HKDF_EXPAND.0,
        CommandId::CM_HKDF_EXTRACT.0,
        CommandId::CM_HMAC.0,
        CommandId::CM_IMPORT.0,
        CommandId::CM_RANDOM_GENERATE.0,
        CommandId::CM_SHA_FINAL.0,
        CommandId::CM_SHA_INIT.0,
        CommandId::CM_SHA_UPDATE.0,
        CommandId::INVOKE_DPE_ECC384.0,
        CommandId::QUOTE_PCRS_ECC384.0,
    ],
    ..Policy::NONE
};

#[process_entry("mailbox_server")]
fn entry() -> Result<()> {
    // SAFETY: the system config maps the registers for this process, and
    // no other process of the image uses the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };
    serve(
        mailbox,
        handle::WG,
        [handle::SPDM],
        &[SPDM],
        &mut [0; CM_BUFFER_SIZE],
        &mut [0; CM_BUFFER_SIZE],
    )
}
