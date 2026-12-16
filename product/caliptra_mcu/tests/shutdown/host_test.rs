// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Boots the image of the shutdown test, whose process calls
//! `debug_shutdown` with an error, and checks what the SoC can see: the
//! fatal firmware error code and the code of the process in the MCI, and a
//! stopped watchdog. The test then checks that the process does not run on.

use fatal_stop_support::{assert_stopped, boot, run_until_fatal};

/// The code that the process asks for the shutdown with: the module `KE` of
/// `util/error` with the `pw_status` code of `Error::DataLoss`.
const DATA_LOSS: u32 = 0x4b45_000f;

/// Logged by the process before it asks for the shutdown.
const ASKING: &str = "stopper: asking for a shutdown";

/// Logged by the process if it runs after the shutdown.
const RUNNING_AFTER: &str = "stopper: running after the shutdown";

#[test]
fn reports_a_requested_shutdown_and_stops() {
    let mut hw = boot();

    let log = run_until_fatal(&mut hw);
    assert!(log.contains(ASKING), "the process did not run");
    let log = assert_stopped(&mut hw, DATA_LOSS, "stopper_thread");
    assert!(
        !log.contains(RUNNING_AFTER),
        "the process ran after the shutdown"
    );
}
