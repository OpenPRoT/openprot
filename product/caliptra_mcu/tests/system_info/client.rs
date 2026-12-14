// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Asks the system info server for each field of the handoff table and
//! checks what the caliptra-mcu-sw ROM records for a boot of this image.
//! Then checks that the server answers a client whose buffer is too small for
//! the response.

#![no_main]
#![no_std]

use pw_status::Error;
use system_info_client_codegen::handle;
use userspace::time::Instant;
use userspace::{process_entry, syscall};
use util_ipc::{ChannelTransport, IpcHandle};
use veer_system_info::{Client, FirmwareBootType, RomCapabilities, RESPONSE_SIZE};

fn run() -> Result<(), &'static str> {
    let mut client = Client::new(ChannelTransport::new(IpcHandle::new(handle::SYSTEM_INFO)));
    let version = client.handoff_version().map_err(|_| "no handoff version")?;
    let boot_type = client
        .firmware_boot_type()
        .map_err(|_| "no firmware boot type")?;
    let capabilities = client
        .rom_capabilities()
        .map_err(|_| "no ROM capabilities")?;
    pw_log::info!(
        "handoff table {}.{}: boot type {}, ROM capabilities {:#x}",
        version.major as u32,
        version.minor as u32,
        boot_type.name() as &str,
        capabilities.bits() as u32,
    );

    // Version 1.3 added the ROM capabilities.
    if version.major != 1 || version.minor < 3 {
        return Err("unexpected handoff version");
    }
    // The ROM records the source of every image that it starts.
    if boot_type == FirmwareBootType::Unknown {
        return Err("the boot type is unknown");
    }
    // The ROM sets this bit in every build (`mcu_rom_capabilities` in
    // `rom/src/cold_boot.rs` of caliptra-mcu-sw).
    if !capabilities.contains(RomCapabilities::STREAMING_BOOT_I3C) {
        return Err("the ROM does not report streaming boot");
    }

    let mut short = [0; RESPONSE_SIZE - 1];
    let len = syscall::channel_transact(
        handle::SYSTEM_INFO,
        &(1u32).to_le_bytes(),
        &mut short,
        Instant::MAX,
    )
    .map_err(|_| "request with a short buffer failed")?;
    if len != 0 {
        return Err("expected an empty response in a short buffer");
    }

    // The server still answers.
    client
        .handoff_version()
        .map_err(|_| "no handoff version after the short buffer")?;
    Ok(())
}

#[process_entry("system_info_client")]
fn entry() {
    let result = run().map_err(|reason| {
        pw_log::error!("system info test failed: {}", reason as &str);
        Error::Internal
    });
    // The kernel logs PASS or FAIL, which the test runner looks for.
    let _ = syscall::debug_shutdown(result);
}
