// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Process of the fail-stop test. It executes an illegal instruction, so the
//! kernel ends it with an exception and it reports nothing itself.

#![no_main]
#![no_std]

use userspace::process_entry;
use userspace::time::{Clock, Duration, Instant, SystemClock};

/// How long the process runs before it faults: several times the interval
/// of the supervisor's wait, so that the supervisor waits again more than
/// once before the process ends.
const RUN_TIME: Duration = Duration::from_millis(50);

#[process_entry("faulter")]
fn entry() -> u32 {
    let end = SystemClock::now()
        .checked_add_duration(RUN_TIME)
        .unwrap_or(Instant::MAX);
    while SystemClock::now() < end {
        core::hint::spin_loop();
    }
    pw_log::info!("faulter: executing an illegal instruction");
    // SAFETY: `unimp` raises an illegal instruction exception and changes no
    // state. The kernel ends the process in the exception handler, so the
    // instruction does not return.
    unsafe { core::arch::asm!("unimp") };
    // The process has ended, so this line is not reached.
    pw_log::error!("faulter: running after its end");
    1
}
