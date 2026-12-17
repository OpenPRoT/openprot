# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Reject Bazel labels that break the dependency rule for class directories.

A class directory is `product/<class>/`, or `target/<class>/` for a class that
has not moved to `product/`. It holds what only that class uses. Shared code
does not name a label in one: the BUILD and `.bzl` files under `hal/`,
`services/`, `util/` and `drivers/`, and those directly in `product/` and
`target/`. A class directory does not name a label in another class, with one
exception: a class may name a label in `product/caliptra_mcu/` that is not in
one of its product directories, for a product built on a Caliptra MCU in a
larger SoC.

Labels are found as strings that start with `//`, `@//` or `@@//`, so a label
in a comment is not checked unless it is quoted.
"""

import ast
import logging
import re
from pathlib import Path

from pw_presubmit.presubmit import PresubmitContext, PresubmitFailure, filter_paths

_LOG = logging.getLogger("class_deps")

_CLASS_ROOTS = ("product", "target")
_SHARED_DIRS = ("hal", "services", "util", "drivers")
_SHARED = "shared"

# The class that other classes may depend on, except for its product
# directories, which `PRODUCTS` in its `defs.bzl` lists.
_BASE_CLASS = "product/caliptra_mcu"

# A quoted label in a class directory: the class directory and the rest of the
# package path.
_LABEL = re.compile(r'"(?:@@?)?//((?:product|target)/[a-z0-9_]+)(?:/([^":]+))?')


def _owner(path: str) -> str | None:
    """Returns the class directory that holds `path`, `_SHARED`, or None.

    None means the file is not checked.
    """
    parts = path.split("/")
    if parts[0] in _CLASS_ROOTS:
        return "/".join(parts[:2]) if len(parts) > 2 else _SHARED
    if parts[0] in _SHARED_DIRS:
        return _SHARED
    return None


def read_products(defs_bzl: str) -> frozenset[str]:
    """Returns the names in the `PRODUCTS = [...]` assignment of `defs_bzl`.

    Raises ValueError if there is no such assignment of a literal.
    """
    for node in ast.parse(defs_bzl).body:
        if (
            isinstance(node, ast.Assign)
            and len(node.targets) == 1
            and isinstance(node.targets[0], ast.Name)
            and node.targets[0].id == "PRODUCTS"
        ):
            return frozenset(ast.literal_eval(node.value))
    raise ValueError("no PRODUCTS assignment")


def find_violations(
    path: str, source: str, base_products: frozenset[str]
) -> list[tuple[int, str]]:
    """Returns (line, label) for each label in `source` that `path` may not name.

    `path` is relative to the repository root, with `/` separators.
    `base_products` are the product directories of `_BASE_CLASS`.
    """
    owner = _owner(path)
    if owner is None:
        return []
    violations = []
    for lineno, line in enumerate(source.splitlines(), start=1):
        for match in _LABEL.finditer(line):
            target, package = match.group(1), match.group(2) or ""
            if target == owner:
                continue
            subdir = package.split("/")[0]
            if (
                owner != _SHARED
                and target == _BASE_CLASS
                and subdir not in base_products
            ):
                continue
            violations.append((lineno, match.group(0).lstrip('"')))
    return violations


@filter_paths(endswith=(".bazel", ".bzl"), exclude=(r"\bthird_party/",))
def class_deps_check(ctx: PresubmitContext):
    """Checks that shared code and other classes do not name a class's labels."""
    defs_bzl = ctx.root / _BASE_CLASS / "defs.bzl"
    try:
        base_products = read_products(defs_bzl.read_text())
    except (OSError, SyntaxError, ValueError) as exc:
        raise PresubmitFailure(
            f"failed to read PRODUCTS from {defs_bzl}: {exc}"
        ) from exc

    failed = False
    for path in ctx.paths:
        rel = Path(path).relative_to(ctx.root).as_posix()
        for line, label in find_violations(rel, path.read_text(), base_products):
            failed = True
            _LOG.warning(
                "%s:%d: %s is in a class directory that this file may not depend on",
                rel,
                line,
                label,
            )
    if failed:
        raise PresubmitFailure
