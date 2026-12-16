// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Boots an image of the fail-stop test, in which a process ends, and checks
//! that the supervisor stops the image: the fatal firmware error code, the
//! code of the supervisor and the name of its thread are in the MCI, and the
//! watchdog is stopped.
//!
//! The test runs against two images. The process of one is `faulter`, which
//! faults, and that of the other is `quitter`, which returns from its entry.
//! The test tells them apart by what the process logs before it ends.

use caliptra_mcu_hw_model::McuHwModel;
use fatal_stop_support::{assert_stopped, boot, run_until};

/// The module `SV` of `util/error`, with the process ID 1 of the child in
/// bits 7 to 0. The reason is in bits 15 to 8.
const CHILD_ENDED: u32 = 0x5356_0001;

/// The reason of a child that exited.
const EXITED: u32 = 1 << 8;

/// The reason of a child that faulted.
const FAULTED: u32 = 2 << 8;

/// What the test expects of one process.
struct Case {
    /// Logged by the process before it ends.
    ending: &'static str,
    /// Logged by the supervisor when it has joined the process.
    joined: &'static str,
    /// The code that the supervisor asks for the shutdown with.
    code: u32,
}

const CASES: [Case; 2] = [
    Case {
        ending: "faulter: executing an illegal instruction",
        joined: "supervisor: child ended with exception",
        code: CHILD_ENDED | FAULTED,
    },
    Case {
        ending: "quitter: returning from its entry",
        joined: "supervisor: child exited with code 7",
        code: CHILD_ENDED | EXITED,
    },
];

/// The case of the process that `log` shows.
fn case_of(log: &str) -> Option<&'static Case> {
    CASES.iter().find(|case| log.contains(case.ending))
}

#[test]
fn stops_the_image_when_a_process_ends() {
    let mut hw = boot();

    let log = run_until(&mut hw, |m, log| {
        case_of(log).is_some() && m.mci_fw_fatal_error().is_some()
    });
    let case = case_of(&log).expect("the process did not run");
    assert!(
        log.contains(case.joined),
        "the supervisor did not join the process"
    );
    assert_stopped(&mut hw, case.code, "supervisor_thread");
}
