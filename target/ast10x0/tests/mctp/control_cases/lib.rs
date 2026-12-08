// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The MCTP control requests of the control pair tests and the replies each must
//! draw from the responder on device A (EID 8).
//!
//! `control_pair` (I2C) and `control_pair_i3c` run these same cases, so a change
//! to one is a change to both. Each expected reply is written out as literal
//! bytes rather than built by the crate under test, with clause and table
//! numbers from DSP0236 1.3.1. Byte 0 of a request is the request bit, the
//! datagram bit, a reserved bit, then a 5-bit instance ID that the reply repeats
//! with the request bit cleared, so each case uses its own number as the
//! instance ID.

#![no_std]

/// DSP0236 Table 18 reply for the base and control protocols' own versions:
/// header, Success, an entry count of 4, then the versions. Clause 12.6.3 fixes
/// the control protocol's own entries, which for 1.3.1 match these.
const fn version_reply(instance: u8) -> [u8; 20] {
    [
        instance, 0x04, 0x00, 0x04, //
        0xf1, 0xf0, 0xff, 0x00, //
        0xf1, 0xf1, 0xff, 0x00, //
        0xf1, 0xf2, 0xff, 0x00, //
        0xf1, 0xf3, 0xf1, 0x00,
    ]
}

static BASE_VERSIONS_REPLY: [u8; 20] = version_reply(0x01);
static CONTROL_VERSIONS_REPLY: [u8; 20] = version_reply(0x02);

/// One request and the reply it must draw. Request byte 0 carries the instance
/// ID, which the reply repeats.
pub struct Case {
    pub request: &'static [u8],
    pub expected: &'static [u8],
}

pub static CASES: [Case; 8] = [
    // Get Endpoint ID. The responder is static at EID 8 and holds it, so
    // Table 15 reports EID 8, a simple endpoint with EID type 10b (static EID
    // supported, current value matches), then medium-specific information 0.
    Case {
        request: &[0x80, 0x02],
        expected: &[0x00, 0x02, 0x00, 0x08, 0x02, 0x00],
    },
    // Message type 0xff asks for the MCTP base specification version.
    Case {
        request: &[0x81, 0x04, 0xff],
        expected: &BASE_VERSIONS_REPLY,
    },
    // Message type 0x00 asks for the control protocol's own version.
    Case {
        request: &[0x82, 0x04, 0x00],
        expected: &CONTROL_VERSIONS_REPLY,
    },
    // Table 19 counts the types in addition to control itself. The image
    // carries no upper-layer service, so the list is empty.
    Case {
        request: &[0x83, 0x05],
        expected: &[0x03, 0x05, 0x00, 0x00],
    },
    // SPDM is not listed, so Table 18 answers 0x80, "message type number not
    // supported".
    Case {
        request: &[0x84, 0x04, 0x05],
        expected: &[0x04, 0x04, 0x80],
    },
    // Get Endpoint UUID is not implemented, so it answers
    // ERROR_UNSUPPORTED_CMD under its own command code rather than silence.
    Case {
        request: &[0x85, 0x03],
        expected: &[0x05, 0x03, 0x05],
    },
    // Set Endpoint ID assigning the null EID, which Table 14 marks illegal:
    // ERROR_INVALID_DATA. The EID stays put, so nothing later changes.
    Case {
        request: &[0x86, 0x01, 0x00, 0x00],
        expected: &[0x06, 0x01, 0x02],
    },
    // The closing request, instance ID 0x1f, which device A recognizes as the
    // last one and ends its run on. It repeats case 0 and so also shows that
    // the endpoint still reports EID 8 after the illegal assignment.
    Case {
        request: &[0x9f, 0x02],
        expected: &[0x1f, 0x02, 0x00, 0x08, 0x02, 0x00],
    },
];
