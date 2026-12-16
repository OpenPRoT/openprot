// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Supervisor of the fail-stop test. It watches the one other process of the
//! image as the supervisor of the runtime image watches the services.

#![no_main]
#![no_std]

use supervisor_codegen::handle;
use supervisor_fail_stop::Child;
use userspace::process_entry;
use userspace::time::Duration;

/// The process ID of the child is its position in `system.json5.tmpl.in`.
const CHILDREN: [Child; 1] = [Child {
    handle: handle::CHILD_PROCESS,
    name: "child",
    id: 1,
}];

/// Shorter than the time that the child runs, so that the wait of the
/// supervisor reaches its deadline before the child ends.
const WAIT_INTERVAL: Duration = Duration::from_millis(10);

#[process_entry("supervisor")]
fn entry() -> u32 {
    pw_log::info!("supervisor: started");
    supervisor_fail_stop::run(handle::WG, &CHILDREN, WAIT_INTERVAL)
}
