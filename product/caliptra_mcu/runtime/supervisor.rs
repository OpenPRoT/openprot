// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Supervisor of the runtime image. When a service ends, the supervisor asks
//! the kernel to shut down, and the image reports a fatal firmware error to
//! the SoC and stops. The supervisor starts no service again.

#![no_main]
#![no_std]

use supervisor_codegen::handle;
use supervisor_fail_stop::Child;
use userspace::process_entry;
use userspace::time::Duration;

/// The services of the image. The process ID of each is its position in
/// `system.json5.tmpl`, in which the supervisor is first. The SoC reads the
/// ID in the code of the shutdown, so an ID is not given to another process.
const SERVICES: &[Child] = &[
    Child {
        handle: handle::I3C_SERVER_PROCESS,
        name: "i3c_server",
        id: 1,
    },
    Child {
        handle: handle::MCTP_SERVER_PROCESS,
        name: "mctp_server",
        id: 2,
    },
    Child {
        handle: handle::SPDM_RESPONDER_PROCESS,
        name: "spdm_responder",
        id: 3,
    },
    Child {
        handle: handle::MCTP_CONTROL_PROCESS,
        name: "mctp_control",
        id: 4,
    },
    Child {
        handle: handle::SYSTEM_INFO_SERVER_PROCESS,
        name: "system_info_server",
        id: 5,
    },
    // The AST1080 has no flash layout, so its image has no partition server.
    #[cfg(feature = "partition_server")]
    Child {
        handle: handle::PARTITION_SERVER_PROCESS,
        name: "partition_server",
        id: 6,
    },
    Child {
        handle: handle::MAILBOX_SERVER_PROCESS,
        name: "mailbox_server",
        id: 7,
    },
];

/// The deadline of each wait of the supervisor. The supervisor has nothing
/// to do when it passes, and waits again.
const WAIT_INTERVAL: Duration = Duration::from_secs(1);

#[process_entry("supervisor")]
fn entry() -> u32 {
    supervisor_fail_stop::run(handle::WG, SERVICES, WAIT_INTERVAL)
}
