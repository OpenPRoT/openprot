// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Process of the fail-stop test. It returns from its entry, which a process
//! of the runtime image is not meant to do, and reports nothing itself.

#![no_main]
#![no_std]

use userspace::process_entry;
use userspace::time::{Clock, Duration, Instant, SystemClock};

/// How long the process runs before it returns: several times the interval
/// of the supervisor's wait, so that the supervisor waits again more than
/// once before the process ends.
const RUN_TIME: Duration = Duration::from_millis(50);

#[process_entry("quitter")]
fn entry() -> u32 {
    let end = SystemClock::now()
        .checked_add_duration(RUN_TIME)
        .unwrap_or(Instant::MAX);
    while SystemClock::now() < end {
        core::hint::spin_loop();
    }
    pw_log::info!("quitter: returning from its entry");
    7
}
