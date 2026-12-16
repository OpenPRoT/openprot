// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Boots the image of the service-stop test, in which the MCTP control
//! responder of the runtime image cannot set its endpoint ID, and checks
//! what the SoC can see: the fatal firmware error code, the code of the
//! responder and the name of its thread in the MCI, and a stopped watchdog.

use fatal_stop_support::{assert_stopped, boot, run_until_fatal};

/// `MCTP_CONTROL_SET_EID_FAILED` of `services/mctp/control`: the module
/// `MC`, with the code 6 above the 5 bits of the `pw_status` code of
/// `Error::Unavailable`.
const SET_EID_FAILED: u32 = 0x4d43_0000 | (6 << 5) | 14;

/// Logged by the responder when its endpoint ID is refused.
const REFUSED: &str = "control static EID refused";

#[test]
fn a_service_that_cannot_go_on_stops_the_image() {
    let mut hw = boot();

    let log = run_until_fatal(&mut hw);
    assert!(log.contains(REFUSED), "the responder did not fail");
    assert_stopped(&mut hw, SET_EID_FAILED, "mctp_control_thread");
}
