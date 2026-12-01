# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Canonical caliptra git pins for this openprot checkout.

Downstream integrators: fork this file to target a different
caliptra release. The uprev tool (`bazel run
//third_party/caliptra:uprev -- <subcommand>`) keeps the derived
Cargo.toml and MODULE.bazel entries in sync with whatever values
are set here.

Layout contract — ONE key per line, quoted string values, no
multi-line strings. The uprev regex-edit path depends on this
format. Do not "improve" the formatting.

Subcommands:
  verify               — cross-check that MODULE.bazel,
                         crates_io/embedded/Cargo.toml, and
                         crates_io/host/Cargo.toml all agree with
                         the values set here plus the derived
                         Cargo.lock and core/versions.toml in
                         caliptra-mcu-sw.
  bump <new-mcu-sw-sha> — set caliptra_mcu_sw to the given SHA,
                         derive caliptra_cfi from its Cargo.lock
                         and caliptra_sw from its Cargo.lock or
                         core/versions.toml, update all files.
  latest               — resolve caliptra-mcu-sw HEAD, then bump.
  release <tag>        — resolve a caliptra-mcu-sw tag via
                         `git ls-remote --tags`, then bump, AND
                         set release_tag to the tag string.

NOTE: bzlmod forbids `load()` in MODULE.bazel, so this file is
NOT consumed by MODULE.bazel's caliptra_repos() calls directly.
uprev dual-writes — versions.bzl + Cargo.toml files + MODULE.bazel
are updated in lockstep by every bump/latest/release transaction,
and verify cross-checks them. This is documented in
plans/uprevpy.md under "bump / release / latest — dual-write path".
"""

CALIPTRA_VERSIONS = {
    "caliptra_cfi": "72c75dc70cde4120a9ce149d4f5cb21621399958",
    "caliptra_dpe": "f2b7121b69aa2bd05e69cee57f7a6993a07e5fef",
    "caliptra_mcu_sw": "cdb40e98bbe8e18f02278b5dcf1efae9392a65f5",
    "caliptra_sw": "757b7445b18483d624612f03b195cbff2b415963",
    "release_tag": "",
    "ureg": "4762ed5eef323a4267720a6b6da287c88738f901",
}
