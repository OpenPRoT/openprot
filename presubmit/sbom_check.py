# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Fail if the source SBOM can no longer be generated from the lockfiles.

Runs `gen_sbom.py --check` on the repository, so a Cargo.lock that is not
covered, a fetch rule that the generator does not know, or a lockfile that no
longer parses fails the pull request that causes it and not the release.
"""

import os
import sys
from pathlib import Path

from presubmit import gen_sbom

_MODULE_LOCK = "MODULE.bazel.lock"


def main() -> int:
    # `bazel run` executes from the runfiles tree; run in the user's workspace.
    root = Path(
        os.environ.get("BUILD_WORKSPACE_DIRECTORY")
        or os.environ.get("BUILD_WORKING_DIRECTORY", ".")
    )
    try:
        tracked = gen_sbom.list_tracked_files(root)
    except ValueError as exc:
        print(f"sbom check: {exc}", file=sys.stderr)
        return 1
    cargo_locks = [root / name for name in tracked if Path(name).name == "Cargo.lock"]
    return gen_sbom.main(
        [
            "--check",
            "--repo-root",
            str(root),
            "--module-lock",
            str(root / _MODULE_LOCK),
            "--cargo-lock",
            *map(str, cargo_locks),
        ]
    )


if __name__ == "__main__":
    sys.exit(main())
