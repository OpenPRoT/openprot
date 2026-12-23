// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! SPDM responder: answers SPDM requests as a client of the MCTP server.
//!
//! The responder runs `spdm_stack::SpdmStack` over MCTP. It has one
//! certificate chain, signs with the key of the chain's leaf certificate and
//! has one measurement, a quote of Caliptra's PCRs. It supports
//! `GET_VERSION`, `GET_CAPABILITIES`, `NEGOTIATE_ALGORITHMS`, `GET_DIGESTS`,
//! `GET_CERTIFICATE`, `CHALLENGE`, `GET_MEASUREMENTS` and `CHUNK_GET`. It
//! also supports one session at a time: `KEY_EXCHANGE`, then `FINISH`,
//! `GET_MEASUREMENTS` and `END_SESSION` in secured messages.
//! `veer_spdm_platform` has the `SpdmPal` that the stack needs.
//!
//! The process maps the Caliptra mailbox and uses it directly, so it must be
//! the only user of the mailbox in its image. When it cannot start or its
//! transport fails, it logs the reason and exits; the other processes of the
//! image keep running.

#![no_main]
#![no_std]

use kernel_config::{MBOX_BASE, SOC_IFC_BASE};
use openprot_hal_blocking::certificate::Concat;
use openprot_mctp_api::Stack;
use openprot_mctp_client_ipc::IpcMctpClient;
use openprot_spdm_transport_mctp::pal::MctpPalTransport;
use spdm_responder_codegen::handle;
use spdm_stack::SpdmStack;
use userspace::process_entry;
use userspace::syscall;
use veer_caliptra_mailbox::Mailbox;
use veer_dpe::CaliptraDpeChain;
use veer_spdm_platform::{LeafKey, OneSlot, VeerPal};

/// Size in bytes of the buffer for the leaf certificate.
const LEAF_BUF: usize = 2048;

/// Exit code of the process when it fails.
const FAILED: u32 = 1;

/// Logs `reason` and ends the process.
fn fail(reason: &'static str) -> ! {
    pw_log::error!("SPDM responder failed: {}", reason as &str);
    syscall::process_exit(FAILED)
}

#[process_entry("spdm_responder")]
fn entry() {
    // SAFETY: the system config maps the registers for this process, and
    // no other process of the image uses the mailbox.
    let mailbox = unsafe { Mailbox::new(MBOX_BASE, SOC_IFC_BASE) };

    let stack = Stack::new(IpcMctpClient::new(handle::MCTP));
    let Ok(transport) = MctpPalTransport::with_secured_messages(&stack) else {
        fail("no MCTP listener");
    };

    // The chain of slot 0: the chain of Caliptra's DPE, which is read from
    // Caliptra in parts, then the leaf certificate, which is kept in memory.
    let leaf_key = LeafKey::new(&mailbox);
    let mut leaf = [0u8; LEAF_BUF];
    let Some(leaf) = leaf_key.certify(&mut leaf) else {
        fail("no leaf certificate");
    };
    let Ok(dpe_chain) = CaliptraDpeChain::new(&mailbox) else {
        fail("no DPE certificate chain");
    };
    let store = OneSlot::new(Concat::new(dpe_chain, leaf));
    let Some(pal) = VeerPal::new(transport, &mailbox, store, leaf_key) else {
        fail("no root certificate hash");
    };
    pw_log::info!(
        "spdm responder: certificate chain of {} bytes, leaf of {} bytes",
        pal.chain_len().unwrap_or(0) as u32,
        leaf.len() as u32
    );

    // One session slot. The responder has certificates, answers challenges
    // and signs its measurements.
    let mut spdm = SpdmStack::<_, 1>::new(pal);

    pw_log::info!("spdm responder: waiting for request");
    // Returns only on a fatal transport error.
    if spdm.run().is_err() {
        fail("transport failed");
    }
}
