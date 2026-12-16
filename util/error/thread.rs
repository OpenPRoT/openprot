// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! The code of a thread in the details of a fatal error.

/// The start value of the 32-bit FNV-1a hash.
const OFFSET_BASIS: u32 = 0x811c_9dc5;

/// The multiplier of the 32-bit FNV-1a hash.
const PRIME: u32 = 0x0100_0193;

/// Returns the code of the thread called `name`: the 32-bit FNV-1a hash of the
/// whole name, taken as bytes.
///
/// The code depends on the name only, so it is the same in every build. The
/// stop path of an image writes it to word 1 of `FW_EXTENDED_ERROR_INFO`, and
/// the section "Thread codes" in `docs/src/design/caliptra-mcu/supervision.md`
/// lists the code of each thread of the runtime image. Changing this function
/// changes every code in that table.
pub fn thread_code(name: &str) -> u32 {
    name.bytes().fold(OFFSET_BASIS, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(PRIME)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_published_fnv1a_vectors() {
        assert_eq!(thread_code(""), 0x811c_9dc5);
        assert_eq!(thread_code("a"), 0xe40c_292c);
        assert_eq!(thread_code("foobar"), 0xbf9c_f968);
    }

    #[test]
    fn covers_the_whole_name() {
        // These names share their first 16 bytes.
        assert_ne!(
            thread_code("mctp_control_thread"),
            thread_code("mctp_control_thread2")
        );
    }
}
