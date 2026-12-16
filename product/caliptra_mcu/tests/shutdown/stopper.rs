// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Process of the shutdown test. It asks the kernel to shut down with an
//! error, as a service does when it cannot go on.

#![no_main]
#![no_std]

use pw_status::Error;
use userspace::process_entry;
use util_error::ErrorCode;

#[process_entry("stopper")]
fn entry() -> u32 {
    pw_log::info!("stopper: asking for a shutdown");
    util_shutdown::shutdown(ErrorCode::kernel_error(Error::DataLoss));
    // The image has stopped, so this line is not reached.
    pw_log::error!("stopper: running after the shutdown");
    1
}
