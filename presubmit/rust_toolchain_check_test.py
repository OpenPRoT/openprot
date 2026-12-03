# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Tests for the rust_toolchain_check presubmit."""

import unittest

from presubmit import rust_toolchain_check

_RUSTC_VV = """\
rustc 1.100.0-nightly (c26ce708d 2026-09-14)
binary: rustc
commit-hash: c26ce708de5d14682647895d2f3caf38f70b5aa6
commit-date: 2026-09-14
host: x86_64-unknown-linux-gnu
release: 1.100.0-nightly
"""


class ExpectedChannelTest(unittest.TestCase):
    def test_is_the_day_after_the_commit(self):
        self.assertEqual(
            rust_toolchain_check.expected_channel("2026-09-14"), "nightly-2026-09-15"
        )

    def test_rolls_over_month_and_year(self):
        self.assertEqual(
            rust_toolchain_check.expected_channel("2026-12-31"), "nightly-2027-01-01"
        )


class CommitDateTest(unittest.TestCase):
    def test_parses_rustc_verbose_version(self):
        self.assertEqual(rust_toolchain_check.commit_date(_RUSTC_VV), "2026-09-14")

    def test_missing_line_is_an_error(self):
        with self.assertRaises(ValueError):
            rust_toolchain_check.commit_date("rustc 1.100.0\n")


class CheckTest(unittest.TestCase):
    def test_matching_channel_passes(self):
        self.assertIsNone(rust_toolchain_check.check("nightly-2026-09-15", _RUSTC_VV))

    def test_older_channel_names_the_fix(self):
        error = rust_toolchain_check.check("nightly-2025-07-20", _RUSTC_VV)
        self.assertIn("nightly-2026-09-15", error)
        self.assertIn("2026-09-14", error)

    def test_floating_channel_is_rejected(self):
        for channel in ("nightly", "stable", "1.90.0"):
            with self.subTest(channel=channel):
                self.assertIn(
                    "dated nightly", rust_toolchain_check.check(channel, _RUSTC_VV)
                )


if __name__ == "__main__":
    unittest.main()
