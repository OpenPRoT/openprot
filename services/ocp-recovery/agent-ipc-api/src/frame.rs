// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

use crate::{Request, Response};

/// The length of the reserved bytes after the first byte of a request frame
/// and of a response frame.
pub(crate) const RESERVED_LEN: usize = 3;

/// The length of the largest frame in either direction, so 1 buffer of this
/// length holds any request frame and any response frame.
pub const MAX_FRAME: usize = if Request::WIRE_LEN > Response::WIRE_LEN {
    Request::WIRE_LEN
} else {
    Response::WIRE_LEN
};
