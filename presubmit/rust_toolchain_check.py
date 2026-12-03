# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Fail if rust-toolchain.toml names a different nightly than Bazel's rustc.

Bazel builds use the rustc that pigweed pins, and `rust-toolchain.toml` sets
the compiler for cargo, rustup, the editor and the CI `security-audit` job.
Nothing ties the two together, so rolling pigweed leaves the file behind (see
#915). This check compares them.

Pigweed's rustc is cut from an upstream commit, so the two are compared by date,
not by hash. A rustup nightly `nightly-D` is built from the master tip of day
`D - 1`, so it matches a rustc whose commit date is `D - 1`.
"""

import datetime
import os
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

_TOOLCHAIN_FILE = "rust-toolchain.toml"
_CHANNEL_RE = re.compile(r"^nightly-(\d{4}-\d{2}-\d{2})$")
_COMMIT_DATE_RE = re.compile(r"^commit-date: (\d{4}-\d{2}-\d{2})$", re.MULTILINE)


def expected_channel(commit_date: str) -> str:
    """The rustup nightly built from the upstream tip on `commit_date`."""
    day = datetime.date.fromisoformat(commit_date) + datetime.timedelta(days=1)
    return f"nightly-{day.isoformat()}"


def commit_date(rustc_verbose_version: str) -> str:
    """Extracts the commit date from the output of `rustc -vV`."""
    match = _COMMIT_DATE_RE.search(rustc_verbose_version)
    if match is None:
        raise ValueError("no `commit-date:` line in the `rustc -vV` output")
    return match.group(1)


def check(channel: str, rustc_verbose_version: str) -> str | None:
    """Returns an error message, or None if `channel` matches the Bazel rustc."""
    if _CHANNEL_RE.match(channel) is None:
        return (
            f"{_TOOLCHAIN_FILE} channel is {channel!r}; it must be a dated nightly "
            "such as 'nightly-2026-09-15' so that it can follow the Bazel rustc."
        )
    date = commit_date(rustc_verbose_version)
    expected = expected_channel(date)
    if channel == expected:
        return None
    return (
        f"{_TOOLCHAIN_FILE} channel is {channel}, but the Bazel rustc was built "
        f"from the upstream commit of {date}, which is {expected}.\n"
        f'Set `channel = "{expected}"` in {_TOOLCHAIN_FILE}.'
    )


def main() -> int:
    bazel = shutil.which("bazelisk") or shutil.which("bazel")
    if bazel is None:
        print(
            "rust toolchain check: neither bazelisk nor bazel is on PATH",
            file=sys.stderr,
        )
        return 2

    # `bazel run` executes from the runfiles tree; run in the user's workspace.
    cwd = Path(
        os.environ.get("BUILD_WORKSPACE_DIRECTORY")
        or os.environ.get("BUILD_WORKING_DIRECTORY", ".")
    )

    channel = tomllib.loads((cwd / _TOOLCHAIN_FILE).read_text())["toolchain"]["channel"]

    result = subprocess.run(
        [bazel, "run", "@rules_rust//tools/upstream_wrapper:rustc", "--", "-vV"],
        cwd=cwd,
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        print(result.stderr, file=sys.stderr)
        return result.returncode

    error = check(channel, result.stdout)
    if error is not None:
        print(f"\n{error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
