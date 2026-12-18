// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Round count shared by both images: the requester stops after this many full
//! VCA + auth rounds and the responder stops after replying to the same number
//! of GET_MEASUREMENTS, so both boards reach `TEST_RESULT:PASS`.

pub const MAX_ROUNDS: u32 = 10;
