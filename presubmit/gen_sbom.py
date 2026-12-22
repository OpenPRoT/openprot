# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Generate an SPDX 2.3 SBOM for the OpenPRoT source and its locked dependencies.

This is a source-code-only SBOM. Binaries and toolchains (rustc, clang, the
Python interpreter, Pigweed's CIPD packages) are intentionally excluded. It is
also a superset of what any one firmware image links: it includes host-only
tooling and crates for platforms the firmware does not target.

The SBOM is built from the lockfiles in the repository, not from a build:

  * Every Cargo.lock passed with --cargo-lock. Crates are listed once per
    name, version and source, with the checksum for registry crates and the
    commit for git crates. Entries without a source are first-party packages,
    the roots and members of the Cargo workspaces; each is listed with the
    lockfile it comes from. The script fails if a Cargo.lock tracked by git is
    not passed, or if two lockfiles disagree about the checksum of the same
    crate.
  * The dependency graph. Each package depends on the packages that the
    `dependencies` list of its Cargo.lock entry names, and a crate in several
    lockfiles depends on the union of what they list. The root depends on the
    packages that nothing else depends on: the first-party roots, the Bazel
    modules and the pins, whose dependencies the lockfiles do not record. The
    script fails on an entry that does not name exactly one package.
  * The supplier of each package, as SPDX defines it: the distribution source.
    That is the registry (crates.io, the Bazel Central Registry, PyPI), the
    owner of a GitHub repository, or this project for first-party packages.
    NOASSERTION says that the source names no owner. The SBOM names this
    project as its author and the tool, with its version, as its creator.
  * The role of each Cargo.lock, in _LOCKFILE_ROLES: firmware, mixed, or a
    tool for building or development. Each crate says in its comment which
    lockfiles list it, and a crate that only lockfiles for tools list says so.
    The first-party root of a tooling lockfile is a BUILD_TOOL_OF or DEV_TOOL_OF
    the root of the SBOM, not a dependency of it. The script fails on a
    lockfile that has no role, and on a role for a lockfile that is not passed.
  * The Bazel Central Registry modules that MODULE.bazel.lock selected. The
    script fails on a `source.json` entry from any other registry.
  * The dependencies pinned outside the lockfiles: the git and archive
    overrides and `http_file` repos in MODULE.bazel, the repos declared in
    third_party/*.bzl, the Python requirements and the vendored OpenTitan
    constants. A BCR module that `single_version_override` patches keeps its
    registry entry and gets the names and hashes of its patches in the package
    comment. The script fails if a Bazel file (.bzl, MODULE.bazel, BUILD,
    WORKSPACE or .bazelrc) declares a fetch rule, a repository download or a
    registry flag that it does not know, so a new pin cannot be left out of
    the SBOM unnoticed. Rule names are found as words in the code, outside
    comments, strings and `load()` statements, and a rule imported under
    another name is reported. A tracked pip requirements file that is not read
    here fails too. Not detected: a fetch made by running another program from
    a repository rule, and a rule whose name the patterns do not match.
  * The repos that module extensions generated, which MODULE.bazel.lock lists
    with their rules, including the repos of other modules. Each one that
    fetches code (a git, http or CIPD repo, by its attributes) must have an SBOM
    package with its commit, sha256 or URL, or be on the reviewed list
    _EXCLUDED_REPOS, which gives a reason per entry. A repo with no fetch
    attribute passes only if its rule is in _INERT_RULES (read in the module's
    sources: it neither downloads nor runs a program); any other rule may
    download by running `curl`, `git`, `pip` or `cargo`, so its repos have to
    be on _EXCLUDED_REPOS as well. An entry that excuses no repo fails too, so
    the list cannot go stale. Repos made with `use_repo_rule` are not in the
    lockfile; the scan of MODULE.bazel above covers them.

`--check` runs all of these checks without writing an SBOM; presubmit uses it.
Both a check and a run build the document and validate its structure before
anything is written: the SPDX IDs, the fields and checksums of each package,
the package URLs, and that the relationships tie every package to the root.
A document that fails is not written.

The output is deterministic: packages are sorted, and the creation time and
document namespace come from the commit being released.
"""

import argparse
import base64
import collections
import dataclasses
import hashlib
import json
import os
import re
import subprocess
import sys
import tomllib
from datetime import datetime, timezone
from pathlib import Path
from typing import NamedTuple
from urllib.parse import quote, urlsplit

NOASSERTION = "NOASSERTION"
TOOL_VERSION = "1"
_DEFAULT_REPO_URL = "https://github.com/OpenPRoT/openprot"
ORGANIZATION = "OpenPRoT"

# SPDX defines the supplier of a package as its distribution source, which can
# differ from whoever wrote it. Registries distribute every package in them.
_REGISTRY_SUPPLIERS = {
    "crates.io": "crates.io",
    "static.crates.io": "crates.io",
    "bcr.bazel.build": "Bazel Central Registry",
    "pypi.org": "PyPI",
    "files.pythonhosted.org": "PyPI",
}
# Code hosts where the first part of a path names the owner of the repository.
_OWNER_HOSTS = ("github.com", "raw.githubusercontent.com")
# Cloud Storage buckets, as (host, bucket), whose owner the URL does not name
# but a maintainer has confirmed. A file in any other bucket has no supplier.
_BUCKET_SUPPLIERS = {
    # The Caliptra FPGA bitstream. Confirmed on #1183: the Caliptra team manages
    # it as part of the caliptra-infra repository of chipsalliance.
    ("storage.googleapis.com", "caliptra-github-ci-bitstreams"): "chipsalliance",
}
_CRATES_IO_SOURCES = (
    "registry+https://github.com/rust-lang/crates.io-index",
    "registry+sparse+https://index.crates.io/",
)
_BCR_SOURCE_JSON = re.compile(
    r"^https://bcr\.bazel\.build/modules/(?P<name>[^/]+)/(?P<version>[^/]+)"
    r"/source\.json$"
)
_DOCUMENT_COMMENT = (
    "Source-code-only SBOM, generated from the lockfiles in the repository. "
    "Binaries and toolchains (rustc, clang, the Python interpreter, Pigweed's "
    "CIPD packages) are intentionally excluded. The list is a superset of what "
    "any one firmware image links: it includes host-only tooling and crates "
    "for platforms the firmware does not target. NOASSERTION in a license "
    "field means that no statement is made about the license. It does not "
    "mean that the component has no license."
)


class PackageKey(NamedTuple):
    """The identity of a package."""

    name: str
    version: str
    purl: str
    download_location: str
    # The lockfile that a first-party package comes from; empty for the others.
    scope: str


@dataclasses.dataclass(frozen=True)
class Package:
    """A component of the source tree: a dependency, or a first-party root."""

    name: str
    version: str
    purl: str
    download_location: str
    sha256: str | None = None
    comment: str | None = None
    # The packages that this one depends on, by key, sorted.
    depends_on: tuple[PackageKey, ...] = ()
    # The lockfile of a first-party package, which is part of its identity.
    scope: str = ""
    # The role of that lockfile, such as "firmware"; empty if it has none.
    role: str = ""

    @property
    def key(self) -> PackageKey:
        return PackageKey(
            self.name, self.version, self.purl, self.download_location, self.scope
        )


def _cargo_purl(
    name: str,
    version: str,
    vcs_url: str | None = None,
    repository_url: str | None = None,
) -> str:
    purl = f"pkg:cargo/{name}@{quote(version, safe='')}"
    # A git crate, or a crate from another registry, is not the crates.io crate
    # of the same name and version, and a scanner would match it to that one.
    if vcs_url:
        purl += f"?vcs_url={quote(vcs_url, safe='')}"
    elif repository_url:
        purl += f"?repository_url={quote(repository_url, safe='')}"
    return purl


def _crates_io_download(name: str, version: str) -> str:
    return f"https://crates.io/api/v1/crates/{name}/{version}/download"


def _package_from_lock(pkg: dict) -> Package:
    name, version, source = pkg["name"], pkg["version"], pkg["source"]
    comment = None
    vcs_url = None
    repository_url = None
    if source in _CRATES_IO_SOURCES:
        download = _crates_io_download(name, version)
    elif source.startswith("git+"):
        url = source[len("git+") :].split("#")[0].split("?")[0]
        commit = source.split("#")[1] if "#" in source else ""
        vcs_url = f"git+{url}@{commit}" if commit else f"git+{url}"
        download = vcs_url
        comment = f"Fetched from git: {source}"
    else:
        download = NOASSERTION
        comment = f"Unrecognised Cargo source: {source}"
        if source.startswith("registry+"):
            repository_url = source[len("registry+") :]
    return Package(
        name=name,
        version=version,
        purl=_cargo_purl(name, version, vcs_url, repository_url),
        download_location=download,
        sha256=pkg.get("checksum"),
        comment=comment,
    )


@dataclasses.dataclass(frozen=True)
class LockfileRole:
    """What the crates of a Cargo.lock are for."""

    # "firmware": resolves crates that reach firmware images.
    # "mixed": resolves crates for firmware and for tools, and a lockfile
    #     cannot tell which is which.
    # "build tool" or "development tool": resolves host tools only.
    kind: str
    reason: str  # Where the repository says so.


# The role of each Cargo.lock in the repository. A tracked lockfile that is not
# here fails the check, and so does an entry for a file that is not passed, so
# whoever adds a lockfile has to say what it is for. Each reason cites what the
# repository itself states.
_LOCKFILE_ROLES = {
    "third_party/crates_io/Cargo.lock": LockfileRole(
        "mixed",
        "The crates of the root module. Firmware links most of them. They also "
        "include the dependencies of Pigweed's tools, because MODULE.bazel "
        "overrides Pigweed's rust_crates with this universe.",
    ),
    "third_party/caliptra/crates_io/embedded/Cargo.lock": LockfileRole(
        "firmware",
        "third_party/caliptra/crates_io/README.md: resolves the Caliptra and "
        "MCU crates that reach embedded firmware.",
    ),
    "third_party/caliptra/crates_io/host/Cargo.lock": LockfileRole(
        "development tool",
        "third_party/caliptra/crates_io/README.md: host triples only, for host "
        "tools and the emulator.",
    ),
    "third_party/mdbook_plugins/Cargo.lock": LockfileRole(
        "build tool",
        "MODULE.bazel: mdbook preprocessors for the documentation, host-only " "tools.",
    ),
}

# The SPDX relationship of a tooling lockfile's root to the root of the SBOM.
# `A BUILD_TOOL_OF B` says that A is a tool for building B and is not part of it.
_TOOL_RELATIONSHIPS = {
    "build tool": "BUILD_TOOL_OF",
    "development tool": "DEV_TOOL_OF",
}


def check_lockfile_roles(
    labels: list[str], roles: dict[str, LockfileRole] | None = None
) -> None:
    """Fails if a lockfile has no role, or a role names a lockfile not passed."""
    roles = _LOCKFILE_ROLES if roles is None else roles
    unknown = sorted(set(labels) - set(roles))
    stale = sorted(set(roles) - set(labels))
    problems = []
    if unknown:
        problems.append(
            f"these Cargo.lock files have no role in _LOCKFILE_ROLES: {unknown}"
        )
    if stale:
        problems.append(
            f"_LOCKFILE_ROLES names Cargo.lock files that were not passed: {stale}"
        )
    if problems:
        raise ValueError(
            "; ".join(problems) + ". Say in _LOCKFILE_ROLES what each lockfile is for"
        )


def _first_party_package(pkg: dict, label: str, role: str = "") -> Package:
    """A package without a source: the root or a member of a Cargo workspace."""
    return Package(
        name=pkg["name"],
        version=pkg["version"],
        purl="",
        download_location=NOASSERTION,
        comment=(
            f"First-party package of the Cargo workspace in {label}. It has no "
            "source of its own and lists what the workspace depends on."
        ),
        scope=label,
        role=role,
    )


# A `dependencies` entry of Cargo.lock: `name`, `name version` or
# `name version (source)`. Cargo adds the version when two packages share a
# name and the source when they share a version too.
_DEPENDENCY_ENTRY = re.compile(
    r"(?P<name>\S+)(?: (?P<version>\S+))?(?: \((?P<source>.+)\))?"
)


def _resolve_dependency(entry: str, pkgs: list[dict], label: str) -> int:
    """The index in `pkgs` of the package that a `dependencies` entry names."""
    match = _DEPENDENCY_ENTRY.fullmatch(entry)
    if not match:
        raise ValueError(f"{label}: cannot read the dependency {entry!r}")
    candidates = [i for i, p in enumerate(pkgs) if p["name"] == match["name"]]
    if match["version"]:
        candidates = [i for i in candidates if pkgs[i]["version"] == match["version"]]
    if match["source"]:
        # The entry names the source without the commit that follows `#`.
        candidates = [
            i
            for i in candidates
            if pkgs[i].get("source", "").split("#")[0] == match["source"]
        ]
    if len(candidates) != 1:
        raise ValueError(
            f"{label}: the dependency {entry!r} matches {len(candidates)} packages"
        )
    return candidates[0]


def _anonymous_label(lock_text: str) -> str:
    """A name for a lockfile that has none, from its content and not its place."""
    digest = hashlib.sha256(lock_text.encode("utf-8")).hexdigest()
    return f"Cargo.lock {digest[:12]}"


def crates_from_cargo_locks(
    lock_texts: list[str],
    labels: list[str] | None = None,
    roles: dict[str, LockfileRole] | None = None,
) -> list[Package]:
    """The packages of all lockfiles, one per identity, with their dependencies.

    A package with a source is a crate. A package without one is first-party,
    such as the root of a workspace, and is kept apart for each lockfile. Each
    package depends on the packages that its `dependencies` list names, and
    a package in several lockfiles depends on the union of what they list.

    Two lockfiles that list the same crate from the same source must agree on
    its checksum, otherwise one of them is wrong and the script fails.
    `labels` names the lockfiles in messages and on first-party packages, and
    `roles` gives the role of each lockfile by label.
    """
    unique: dict[PackageKey, Package] = {}
    for number, text in enumerate(lock_texts):
        label = labels[number] if labels else _anonymous_label(text)
        try:
            pkgs = tomllib.loads(text).get("package", [])
        except tomllib.TOMLDecodeError as exc:
            raise ValueError(f"{label} is not valid TOML: {exc}") from exc
        for pkg in pkgs:
            for field in ("name", "version"):
                if field not in pkg:
                    raise ValueError(
                        f"{label} has a package with no {field}: "
                        f"{pkg.get('name') or pkg.get('version') or pkg}"
                    )
        role = roles[label].kind if roles and label in roles else ""
        built = [
            (
                _package_from_lock(p)
                if "source" in p
                else _first_party_package(p, label, role)
            )
            for p in pkgs
        ]
        for pkg, package in zip(pkgs, built):
            depends_on = {
                built[_resolve_dependency(entry, pkgs, label)].key
                for entry in pkg.get("dependencies", [])
            }
            package = dataclasses.replace(package, depends_on=tuple(sorted(depends_on)))
            seen = unique.get(package.key)
            if seen is not None:
                if seen.sha256 != package.sha256:
                    raise ValueError(
                        f"conflicting checksums for {package.name} {package.version} "
                        f"({pkg.get('source')}): {seen.sha256} and {package.sha256}"
                    )
                union = set(seen.depends_on) | depends_on
                package = dataclasses.replace(seen, depends_on=tuple(sorted(union)))
            unique[package.key] = package
    return list(unique.values())


def bazel_modules_from_lock(lock_text: str) -> list[Package]:
    """The BCR modules that MODULE.bazel.lock selected.

    `registryFileHashes` has a `MODULE.bazel` key for every module version seen
    during resolution but a `source.json` key only for the selected ones. The
    values are hashes of the registry metadata, not of the module sources. A
    `source.json` key from another registry fails instead of being dropped.
    """
    try:
        hashes = json.loads(lock_text)["registryFileHashes"]
    except (KeyError, TypeError, json.JSONDecodeError) as exc:
        raise ValueError(f"MODULE.bazel.lock has no registryFileHashes: {exc}") from exc

    packages = []
    foreign = []
    for key in hashes:
        if not key.endswith("/source.json"):
            continue
        match = _BCR_SOURCE_JSON.match(key)
        if not match:
            foreign.append(key)
            continue
        name, version = match["name"], match["version"]
        packages.append(
            Package(
                name=name,
                version=version,
                purl=f"pkg:generic/{name}@{quote(version, safe='')}",
                download_location=(
                    f"https://bcr.bazel.build/modules/{name}/{version}/"
                ),
                comment=(
                    "Bazel module selected in MODULE.bazel.lock. The "
                    "lockfile records a hash of the registry metadata, "
                    "not of the module source."
                ),
            )
        )
    if foreign:
        raise ValueError(
            "MODULE.bazel.lock selects modules that are not from "
            f"bcr.bazel.build, so they cannot be listed: {sorted(foreign)}"
        )
    if not packages:
        raise ValueError(
            "no BCR modules found in MODULE.bazel.lock; has the lockfile "
            "format changed?"
        )
    return packages


# Names that fetch code or define how it is fetched. They are matched by
# pattern, so a new `*_repository`, `http_*` or `*_override` rule fails the
# check instead of being missed, and as words anywhere in the code, so
# `native.http_archive(...)`, `maybe(http_archive, ...)`, `return http_archive(...)`
# and a call nested in another call are found too. Comments, string contents
# and `load()` statements are skipped. `*_override` is matched only in
# MODULE.bazel, where it is a module override; elsewhere the name is an
# ordinary function.
_FETCH_NAME = re.compile(
    r"\b(\w+_repository|http_\w+|\w+_override|use_repo_rule|repository_rule"
    r"|module_extension)\b"
)
# A rule that `load()` imports under another name, as in
# `load("...", dl = "http_archive")`. The calls of `dl` cannot be told apart
# from other calls, so the import is what is reported.
_LOAD_ALIAS = re.compile(r'\b\w+\s*=\s*"(\w+)"')
# A download from inside a repository rule or module extension, which
# declares no fetch rule of its own.
_DOWNLOAD_CALL = re.compile(r"\.(download|download_and_extract)\b")
# A pip requirements file read by pin_packages. Another tracked one is not in
# the SBOM.
_REQUIREMENTS_FILES = ("third_party/qemu/requirements.txt",)
_REQUIREMENTS_NAME = re.compile(r"requirements[\w.-]*\.txt")
# Bazel flags that change where modules or repositories come from.
_BAZELRC_FLAG = re.compile(
    r"^[^#\n]*?(--(?:registry|override_repository|override_module|distdir))\b",
    re.MULTILINE,
)

# What each file with a fetch rule contains, with why it needs no pin of its
# own. A rule anywhere else, or a different count in one of these files, fails
# the drift check, so whoever adds a rule has to decide how the SBOM covers it.
#
# MODULE.bazel: git_override and archive_override are read by module_pins, the
# http_file repos too (two calls, and the name that use_repo_rule binds).
# single_version_override only patches a BCR module that is already in
# MODULE.bazel.lock; module_patches records its patches on that module's
# package. local_path_override is a directory of this repository.
# The two use_repo_rule calls load http_file and the nonhermetic repo, which
# reads the environment and fetches nothing.
# The module_extension and repository_rule definitions live next to the repos
# they create, which the pin readers below list.
_KNOWN_FETCH_CALLS = {
    "MODULE.bazel": {
        "archive_override": 1,
        "git_override": 2,
        "http_file": 3,
        "local_path_override": 1,
        "single_version_override": 1,
        "use_repo_rule": 2,
    },
    "product/earlgrey/tooling/signing/nonhermetic.bzl": {"repository_rule": 1},
    "third_party/ast1060_pac.bzl": {
        "git_repository": 1,
        "http_archive": 1,
        "module_extension": 1,
    },
    "third_party/caliptra/extensions.bzl": {
        "git_repository": 2,
        "module_extension": 1,
    },
    "third_party/aspeed_sdk/extensions.bzl": {
        "http_archive": 1,
        "module_extension": 1,
    },
    "third_party/hsm/extensions.bzl": {"http_archive": 1, "module_extension": 1},
    "third_party/qemu/extensions.bzl": {
        "http_archive": 1,
        "module_extension": 1,
        "repository_rule": 1,
    },
}

# Keys of CALIPTRA_VERSIONS. The cfi and dpe repos are listed through the
# git crates in Cargo.lock and ureg through its git_override, so only the two
# git_repository pins are listed from this file.
_CALIPTRA_KEYS = {
    "caliptra_cfi",
    "caliptra_dpe",
    "caliptra_mcu_sw",
    "caliptra_sw",
    "release_tag",
    "ureg",
}


def _is_starlark(base: str) -> bool:
    return base.endswith((".bzl", ".bazel", ".BUILD")) or base.startswith(
        ("BUILD", "WORKSPACE")
    )


def _is_bazelrc(base: str) -> bool:
    return base.endswith(".bazelrc") or base.startswith(".bazelrc")


def _strip_comments(text: str) -> str:
    """`text` without `#` comments; a `#` in a string stays."""
    out = []
    quote = None
    i = 0
    while i < len(text):
        char = text[i]
        if quote:
            out.append(char)
            if char == "\\":
                out.append(text[i + 1 : i + 2])
                i += 1
            elif char == quote:
                quote = None
        elif char in "\"'":
            quote = char
            out.append(char)
        elif char == "#":
            i = text.find("\n", i)
            if i == -1:
                break
            continue
        else:
            out.append(char)
        i += 1
    return "".join(out)


def _blank_strings(text: str) -> str:
    """`text` with the content of every string removed."""
    out = []
    i = 0
    while i < len(text):
        char = text[i]
        if char in "\"'":
            i += 1
            while i < len(text) and text[i] != char:
                i += 2 if text[i] == "\\" else 1
            out.append('""')
        else:
            out.append(char)
        i += 1
    return "".join(out)


def _after_call(text: str, start: int) -> int:
    """The index after the parenthesis that closes the call opened before `start`."""
    depth, quote = 1, None
    i = start
    while i < len(text):
        char = text[i]
        if quote:
            if char == "\\":
                i += 1
            elif char == quote:
                quote = None
        elif char in "\"'":
            quote = char
        elif char == "(":
            depth += 1
        elif char == ")":
            depth -= 1
            if not depth:
                return i + 1
        i += 1
    raise ValueError("unbalanced parentheses in a load() statement")


def _remove_loads(text: str) -> tuple[str, list[str]]:
    """`text` without `load()` statements, and the rules they import by alias."""
    kept, aliased, pos = [], [], 0
    for match in re.finditer(r"^[ \t]*load\(", text, re.MULTILINE):
        if match.start() < pos:
            continue
        end = _after_call(text, match.end())
        body = text[match.end() : end - 1]
        aliased += [r for r in _LOAD_ALIAS.findall(body) if _FETCH_NAME.fullmatch(r)]
        kept.append(text[pos : match.start()])
        pos = end
    kept.append(text[pos:])
    return "".join(kept), aliased


def fetch_calls(path: str, text: str) -> dict[str, int]:
    """The fetch rules, downloads and registry flags in one file, by name."""
    base = path.rsplit("/", 1)[-1]
    counts = collections.Counter()
    if _is_starlark(base):
        code, aliased = _remove_loads(_strip_comments(text))
        code = _blank_strings(code)

        def is_rule(name: str) -> bool:
            # An override is a module override only in MODULE.bazel.
            return base == "MODULE.bazel" or not name.endswith("_override")

        counts.update(r for r in _FETCH_NAME.findall(code) if is_rule(r))
        counts.update(f"{r} (imported by alias)" for r in aliased if is_rule(r))
        counts.update(f".{name}" for name in _DOWNLOAD_CALL.findall(code))
    elif _is_bazelrc(base):
        counts.update(_BAZELRC_FLAG.findall(text))
    return dict(counts)


def check_fetch_calls(files: dict[str, str]) -> None:
    """Fails if a fetch rule is used in a file this script does not read."""
    found = {}
    for path, text in files.items():
        counts = fetch_calls(path, text)
        if counts:
            found[path] = counts
    problems = [
        f"{path}: found {found.get(path, {})}, expected "
        f"{_KNOWN_FETCH_CALLS.get(path, {})}"
        for path in sorted(found.keys() | _KNOWN_FETCH_CALLS.keys())
        if found.get(path) != _KNOWN_FETCH_CALLS.get(path)
    ]
    if problems:
        raise ValueError(
            "fetch rules changed; make sure the SBOM lists the new pins, then "
            "update _KNOWN_FETCH_CALLS in gen_sbom.py: " + "; ".join(problems)
        )


def _fetch_scan_files(repo_root: Path) -> dict[str, str]:
    """The tracked Bazel files that can declare external repositories."""
    files = {}
    for name in list_tracked_files(repo_root):
        base = name.rsplit("/", 1)[-1]
        if "testdata" in name or not (_is_starlark(base) or _is_bazelrc(base)):
            continue
        files[name] = (repo_root / name).read_text(encoding="utf-8")
    return files


def untracked_requirements(tracked: list[str]) -> list[str]:
    """Tracked pip requirements files that pin_packages does not read."""
    return [
        name
        for name in tracked
        if "testdata" not in name
        and _REQUIREMENTS_NAME.fullmatch(name.rsplit("/", 1)[-1])
        and name not in _REQUIREMENTS_FILES
    ]


def _call_bodies(text: str, rule: str) -> list[str]:
    """The text between the parentheses of every `rule(...)` call."""
    bodies = []
    for match in re.finditer(rf"^[^#\n]*?\b{rule}\(", text, re.MULTILINE):
        start = i = match.end()
        depth, quote_char = 1, None
        while i < len(text) and depth:
            char = text[i]
            if quote_char:
                if char == "\\":
                    i += 1
                elif char == quote_char:
                    quote_char = None
            elif char in "\"'":
                quote_char = char
            elif char == "#":
                i = text.find("\n", i)
                if i == -1:
                    break
            elif char == "(":
                depth += 1
            elif char == ")":
                depth -= 1
            i += 1
        if depth:
            raise ValueError(f"unbalanced parentheses in a {rule}() call")
        bodies.append(text[start : i - 1])
    return bodies


def _fields(body: str) -> dict[str, str]:
    """The `key = "value"` fields of a call body."""
    return dict(re.findall(r'\b(\w+)\s*=\s*"([^"]*)"', body))


def _strings(body: str, key: str) -> list[str]:
    """The strings of a `key = [...]` list in a call body."""
    match = re.search(rf"\b{key}\s*=\s*\[(.*?)\]", body, re.DOTALL)
    return re.findall(r'"([^"]+)"', match.group(1)) if match else []


def _require(fields: dict[str, str], *keys: str, where: str) -> None:
    missing = [k for k in keys if k not in fields]
    if missing:
        raise ValueError(f"{where} has no {missing}; has the format changed?")


def _git_purl(remote: str, name: str, commit: str) -> str:
    match = re.match(r"https://github\.com/([^/]+)/([^/]+?)(?:\.git)?/?$", remote)
    if match:
        owner, repo = match.group(1).lower(), match.group(2).lower()
        return f"pkg:github/{owner}/{repo}@{commit}"
    return f"pkg:generic/{name}@{commit}"


def _git_package(
    name: str, remote: str, commit: str, comment: str | None = None
) -> Package:
    return Package(
        name=name,
        version=commit,
        purl=_git_purl(remote, name, commit),
        download_location=f"git+{remote}@{commit}",
        comment=comment,
    )


def _archive_package(
    name: str, version: str, url: str, sha256: str, comment: str | None = None
) -> Package:
    return Package(
        name=name,
        version=version,
        purl=f"pkg:generic/{name}@{quote(version, safe='')}",
        download_location=url,
        sha256=sha256,
        comment=comment,
    )


def _patch_comment(labels: list[str], repo_root: Path | None) -> str | None:
    """Names and hashes the patch files that Bazel applies to a repository."""
    if not labels:
        return None
    parts = []
    for label in labels:
        path = label.lstrip("/").replace(":", "/")
        digest = "unknown"
        if repo_root is not None:
            digest = hashlib.sha256((repo_root / path).read_bytes()).hexdigest()
        parts.append(f"{path} (sha256 {digest})")
    return "Local patches applied: " + "; ".join(parts)


def _tag_from_url(url: str) -> str | None:
    match = re.search(r"/download/([^/]+)/", url)
    return match.group(1) if match else None


def module_pins(module_text: str, repo_root: Path | None) -> list[Package]:
    """The overrides and `http_file` repos declared in MODULE.bazel."""
    packages = []
    for body in _call_bodies(module_text, "git_override"):
        fields = _fields(body)
        _require(fields, "module_name", "commit", "remote", where="git_override")
        packages.append(
            _git_package(
                fields["module_name"],
                fields["remote"],
                fields["commit"],
                _patch_comment(_strings(body, "patches"), repo_root),
            )
        )
    for body in _call_bodies(module_text, "archive_override"):
        fields = _fields(body)
        _require(fields, "module_name", "integrity", "url", where="archive_override")
        algorithm, _, encoded = fields["integrity"].partition("-")
        if algorithm != "sha256":
            raise ValueError(f"unsupported integrity: {fields['integrity']}")
        packages.append(
            _archive_package(
                fields["module_name"].replace("_", "-"),
                _tag_from_url(fields["url"]) or fields["module_name"],
                fields["url"],
                base64.b64decode(encoded).hex(),
            )
        )
    for body in _call_bodies(module_text, "http_file"):
        fields = _fields(body)
        _require(fields, "name", "sha256", where="http_file")
        urls = _strings(body, "urls")
        if not urls:
            raise ValueError(f"http_file {fields['name']} has no urls")
        commit = re.search(r"[0-9a-f]{40}", urls[0])
        packages.append(
            _archive_package(
                fields["name"],
                commit.group(0) if commit else fields["sha256"][:12],
                urls[0],
                fields["sha256"],
            )
        )
    return packages


def module_patches(
    module_text: str, repo_root: Path | None
) -> dict[str, tuple[str | None, str]]:
    """The local patches of modules that `single_version_override` patches.

    The result maps a module name to its version (None if the override does not
    name one) and the comment that names and hashes the patch files. An
    override without patches records nothing.
    """
    patches: dict[str, tuple[str | None, str]] = {}
    for body in _call_bodies(module_text, "single_version_override"):
        fields = _fields(body)
        _require(fields, "module_name", where="single_version_override")
        comment = _patch_comment(_strings(body, "patches"), repo_root)
        if comment is None:
            continue
        name = fields["module_name"]
        if name in patches:
            raise ValueError(f"two single_version_override calls for module {name}")
        patches[name] = (fields.get("version"), comment)
    return patches


def ast1060_pac_pins(bzl_text: str) -> list[Package]:
    """The AST1060 PAC and the vcell crate it needs."""
    packages = []
    for body in _call_bodies(bzl_text, "git_repository"):
        fields = _fields(body)
        _require(fields, "remote", "commit", where="ast1060_pac git_repository")
        packages.append(_git_package("ast1060-pac", fields["remote"], fields["commit"]))
    for body in _call_bodies(bzl_text, "http_archive"):
        fields = _fields(body)
        _require(fields, "sha256", where="vcell http_archive")
        match = re.search(r"crates/vcell/([^/]+)/download", body)
        if not match:
            raise ValueError("cannot find the vcell version in ast1060_pac.bzl")
        version = match.group(1)
        packages.append(
            Package(
                name="vcell",
                version=version,
                purl=_cargo_purl("vcell", version),
                download_location=_crates_io_download("vcell", version),
                sha256=fields["sha256"],
            )
        )
    return packages


def caliptra_pins(
    extensions_text: str, versions_text: str, repo_root: Path | None
) -> list[Package]:
    """The caliptra-sw and caliptra-mcu-sw repos at the commits in versions.bzl."""
    versions = dict(re.findall(r'"(\w+)":\s*"([^"]*)"', versions_text))
    unknown = versions.keys() - _CALIPTRA_KEYS
    if unknown:
        raise ValueError(
            f"new keys in CALIPTRA_VERSIONS: {sorted(unknown)}; decide "
            "whether gen_sbom.py lists them"
        )
    packages = []
    for body in _call_bodies(extensions_text, "git_repository"):
        fields = _fields(body)
        _require(fields, "remote", where="caliptra git_repository")
        key = re.search(r'CALIPTRA_VERSIONS\["(\w+)"\]', body)
        if not key or key.group(1) not in versions:
            raise ValueError("caliptra git_repository has no pinned commit")
        packages.append(
            _git_package(
                fields["remote"].rstrip("/").rsplit("/", 1)[-1],
                fields["remote"],
                versions[key.group(1)],
                _patch_comment(_strings(body, "patches"), repo_root),
            )
        )
    return packages


def http_archive_pins(bzl_text: str, where: str) -> list[Package]:
    """The `http_archive` calls of a file, each with its URL and SHA-256."""
    packages = []
    for body in _call_bodies(bzl_text, "http_archive"):
        fields = _fields(body)
        _require(fields, "name", "url", "sha256", where=where)
        packages.append(
            _archive_package(
                fields["name"],
                _tag_from_url(fields["url"]) or fields["name"],
                fields["url"],
                fields["sha256"],
            )
        )
    return packages


def hsm_pin(bzl_text: str) -> list[Package]:
    """The Cloud KMS PKCS#11 library."""
    return http_archive_pins(bzl_text, "hsm http_archive")


def qemu_pin(bzl_text: str) -> list[Package]:
    """The prebuilt lowRISC QEMU, whose URL the extension assembles."""
    version = re.search(r'QEMU_VERSION\s*=\s*"([^"]+)"', bzl_text)
    base = re.search(r'"(https://[^"]+/releases/download)"', bzl_text)
    template = re.search(r'"(qemu-[^"]*\{\}[^"]*)"', bzl_text)
    if not (version and base and template):
        raise ValueError("cannot read the QEMU version and URL pieces")
    url = "/".join(
        [base.group(1), version.group(1), template.group(1).format(version.group(1))]
    )
    packages = []
    for body in _call_bodies(bzl_text, "http_archive"):
        fields = _fields(body)
        _require(fields, "sha256", where="qemu http_archive")
        packages.append(
            _archive_package("qemu-opentitan", version.group(1), url, fields["sha256"])
        )
    return packages


def python_pins(requirements_text: str) -> list[Package]:
    """The packages pinned with hashes in a pip-compile requirements file."""
    packages = []
    current: dict | None = None
    for line in requirements_text.splitlines():
        pin = re.match(r"^([A-Za-z0-9_.-]+)==([^\s\\]+)", line)
        digest = re.search(r"--hash=sha256:([0-9a-f]+)", line)
        if pin:
            current = {"name": pin.group(1), "version": pin.group(2), "hashes": []}
            packages.append(current)
        elif digest and current:
            current["hashes"].append(digest.group(1))
    return [
        Package(
            name=p["name"],
            version=p["version"],
            purl=f"pkg:pypi/{p['name'].lower().replace('_', '-')}@{p['version']}",
            download_location=(f"https://pypi.org/project/{p['name']}/{p['version']}/"),
            comment=(
                f"Pinned with {len(p['hashes'])} allowed hashes: "
                + ", ".join(p["hashes"])
            ),
        )
        for p in packages
    ]


def vendored_opentitan(markdown_text: str) -> list[Package]:
    """The OpenTitan commit that the vendored constants were extracted from."""
    match = re.search(r"Upstream commit:\*\*\s*`([0-9a-f]{40})`", markdown_text)
    if not match:
        raise ValueError("no upstream commit in VENDORED_FROM.md")
    return [
        _git_package(
            "opentitan",
            "https://github.com/lowRISC/opentitan",
            match.group(1),
            "Constants extracted into third_party/opentitan_rtl; not a Bazel "
            "dependency.",
        )
    ]


def pin_packages(repo_root: Path) -> list[Package]:
    """The dependencies pinned outside the lockfiles, read from `repo_root`."""

    def read(path: str) -> str:
        return (repo_root / path).read_text(encoding="utf-8")

    return (
        module_pins(read("MODULE.bazel"), repo_root)
        + ast1060_pac_pins(read("third_party/ast1060_pac.bzl"))
        + caliptra_pins(
            read("third_party/caliptra/extensions.bzl"),
            read("third_party/caliptra/versions.bzl"),
            repo_root,
        )
        + hsm_pin(read("third_party/hsm/extensions.bzl"))
        + http_archive_pins(
            read("third_party/aspeed_sdk/extensions.bzl"), "aspeed_sdk http_archive"
        )
        + qemu_pin(read("third_party/qemu/extensions.bzl"))
        + [pkg for path in _REQUIREMENTS_FILES for pkg in python_pins(read(path))]
        + vendored_opentitan(read("third_party/opentitan_rtl/VENDORED_FROM.md"))
    )


def patched_modules(repo_root: Path) -> dict[str, tuple[str | None, str]]:
    """The patched BCR modules of MODULE.bazel in `repo_root`."""
    text = (repo_root / "MODULE.bazel").read_text(encoding="utf-8")
    return module_patches(text, repo_root)


def _apply_module_patches(
    modules: list[Package], patches: dict[str, tuple[str | None, str]]
) -> list[Package]:
    """Adds the local patches to the module packages that they apply to.

    A patch for a module that the lockfile does not select, or for another
    version than the selected one, fails: the override is stale or the SBOM
    would claim an unpatched module.
    """
    applied = set()
    result = []
    for module in modules:
        patch = patches.get(module.name)
        if patch and patch[0] in (None, module.version):
            applied.add(module.name)
            module = dataclasses.replace(module, comment=f"{module.comment} {patch[1]}")
        result.append(module)
    missing = sorted(set(patches) - applied)
    if missing:
        raise ValueError(
            "single_version_override patches modules that MODULE.bazel.lock "
            f"does not select at that version: {missing}"
        )
    return result


def collect_packages(
    cargo_lock_texts: list[str],
    module_lock_text: str,
    pins: list[Package] | None = None,
    patches: dict[str, tuple[str | None, str]] | None = None,
    cargo_lock_labels: list[str] | None = None,
    lockfile_roles: dict[str, LockfileRole] | None = None,
) -> list[Package]:
    """All packages once each, sorted by name, version and source.

    A package that several sources list keeps the union of their dependencies.
    With `lockfile_roles`, each crate says which lockfiles list it and for what
    they are.
    """
    packages = crates_from_cargo_locks(
        cargo_lock_texts, cargo_lock_labels, lockfile_roles
    )
    packages += _apply_module_patches(
        bazel_modules_from_lock(module_lock_text), patches or {}
    )
    packages += pins or []
    unique: dict[PackageKey, Package] = {}
    for package in packages:
        seen = unique.setdefault(package.key, package)
        if seen.sha256 != package.sha256:
            raise ValueError(
                f"conflicting checksums for {package.name} {package.version} "
                f"({package.purl}): {seen.sha256} and {package.sha256}"
            )
        if seen is not package:
            union = tuple(sorted(set(seen.depends_on) | set(package.depends_on)))
            unique[package.key] = dataclasses.replace(seen, depends_on=union)
    if not unique:
        raise ValueError("no packages found")
    for package in unique.values():
        missing = [dep for dep in package.depends_on if dep not in unique]
        if missing:
            raise ValueError(f"{package.name} depends on unknown packages: {missing}")
    return _tag_origins([unique[key] for key in sorted(unique)])


def _tag_origins(packages: list[Package]) -> list[Package]:
    """Says in each package's comment which lockfiles list it, and their roles.

    A lockfile lists the packages that its first-party packages reach through
    their dependencies. A package that only tooling lockfiles list is marked,
    because no lockfile for firmware lists it. A package that no lockfile with
    a role lists, such as a Bazel module, is left as it is.
    """
    by_key = {p.key: p for p in packages}
    listed_by: dict[PackageKey, dict[str, str]] = {}
    for start in packages:
        if not (start.scope and start.role):
            continue
        seen: set[PackageKey] = set()
        stack = [start.key]
        while stack:
            key = stack.pop()
            if key not in seen:
                seen.add(key)
                listed_by.setdefault(key, {})[start.scope] = start.role
                stack.extend(by_key[key].depends_on)
    tagged = []
    for package in packages:
        origins = listed_by.get(package.key)
        if not origins:
            tagged.append(package)
            continue
        if package.scope:
            note = f"Role of the lockfile: {package.role}."
        else:
            listed = ", ".join(f"{s} ({r})" for s, r in sorted(origins.items()))
            note = f"Listed by {listed}."
            if all(role in _TOOL_RELATIONSHIPS for role in origins.values()):
                note += " Only lockfiles for tools list it."
        comment = f"{package.comment} {note}" if package.comment else note
        tagged.append(dataclasses.replace(package, comment=comment))
    return tagged


@dataclasses.dataclass(frozen=True)
class ExcludedRepo:
    """Generated repos that the SBOM leaves out on purpose."""

    extension: str  # The module extension that generates them, as in the lockfile.
    name: str  # A regular expression that matches the whole repo name.
    reason: str


# The repos that module extensions generate and that fetch code, but that no
# SBOM package accounts for. Each entry says why, so the exclusions are a
# reviewed list. An entry that matches no such repo is stale and fails the
# check, so the list cannot outlive what it excuses.
_EXCLUDED_REPOS = (
    ExcludedRepo(
        "@@pigweed+//pw_toolchain/rust:extensions.bzl%pw_rust",
        r"rust_(toolchain|analyzer|bindgen)_.*",
        "The Rust toolchain, rust-analyzer and bindgen from Pigweed's CIPD "
        "packages. The SBOM lists no toolchains.",
    ),
    ExcludedRepo(
        "@@rules_probe_rs+//probe_rs:extensions.bzl%probe_rs",
        r"probe_rs_tools_.*",
        "probe-rs release binaries, a flashing tool that comes with a module "
        "dependency. No file of this repository refers to it.",
    ),
    ExcludedRepo(
        "@@rules_libusb+//:extensions.bzl%libusb",
        r"libusb",
        "libusb sources that come with a module dependency. No file of this "
        "repository refers to them.",
    ),
    ExcludedRepo(
        "@@rules_rust+//crate_universe:extensions.bzl%crate",
        r"crates__.*",
        "Crates of the protobuf module's own `crates` universe that no "
        "Cargo.lock of this repository lists (googletest, linkme and a newer "
        "syn). No file of this repository refers to them.",
    ),
    ExcludedRepo(
        "@@rules_rust+//crate_universe:extensions.bzl%crate",
        r"crates_(no_)?std__.*",
        "Crates of Pigweed's crates_std and crates_no_std universes that no "
        "Cargo.lock of this repository lists. No file of this repository "
        "refers to them; MODULE.bazel overrides Pigweed's rust_crates with "
        "its own. Whether to list them is open (see #1129).",
    ),
    # These repos run a program, which is how a repo can download without a url
    # attribute, so a rule that is not in _INERT_RULES has to be listed here.
    ExcludedRepo(
        "@@rules_rust+//crate_universe/private:internal_extensions.bzl%cu_nr",
        r"cargo_bazel_bootstrap",
        "Builds rules_rust's crate_universe tool with `cargo build --locked`. "
        "Cargo downloads the crates of that tool from crates.io, pinned by the "
        "Cargo.lock that the build uses. A build tool that no firmware links.",
    ),
    ExcludedRepo(
        "@@protobuf+//python/dist:system_python.bzl%system_python_extension",
        r"system_python",
        "Runs the host's `python3` to read its version and include path. "
        "Downloads nothing; the Python interpreter is not listed.",
    ),
    ExcludedRepo(
        "//third_party/qemu:extensions.bzl%qemu",
        r"qemu_opentitan",
        "Builds QEMU with third_party/qemu/build_qemu.sh, which has no network "
        "command, from the qemu_opentitan_src archive that the SBOM lists.",
    ),
)

# A generated repo fetches code if its rule is a CIPD rule or it has one of
# these attributes, whatever the rule is called.
_FETCH_ATTRIBUTES = ("url", "urls", "remote", "commit", "sha256", "integrity")

# Rules whose repos neither download nor run a program, so that a repo of one
# of them needs no SBOM package. These were read in the sources of their
# modules (Pigweed, rules_rust, rules_python, rules_probe_rs). A repo of any
# other rule that has no fetch attribute is not known to be harmless: a rule
# can download by running `curl`, `git`, `pip` or `cargo` and show none, so
# the repo has to be on _EXCLUDED_REPOS.
_INERT_RULES = {
    "_toolchain_repository_hub": "Pigweed's hub that selects the toolchain repos.",
    "_crates_io_hub": "Pigweed's hub of crate aliases.",
    "probe_rs_repo": "A hub that selects the probe-rs archive repos.",
    "uv_toolchains_repo": "A hub of toolchain declarations.",
    "crates_vendor_remote_repository": "Holds the files that crate_universe "
    "generated. The crates are separate http_archive and git_repository repos.",
}


def generated_repos(lock_text: str) -> dict[tuple[str, str], list[dict]]:
    """The repos generated by module extensions, as their specs by platform."""
    try:
        extensions = json.loads(lock_text).get("moduleExtensions") or {}
    except json.JSONDecodeError as exc:
        raise ValueError(f"MODULE.bazel.lock is not valid JSON: {exc}") from exc
    repos: dict[tuple[str, str], list[dict]] = {}
    for extension, platforms in extensions.items():
        for platform in platforms.values():
            for name, spec in (platform.get("generatedRepoSpecs") or {}).items():
                repos.setdefault((extension, name), []).append(spec)
    if not repos:
        raise ValueError(
            "no generated repos found in MODULE.bazel.lock; has the lockfile "
            "format changed?"
        )
    return repos


def _repo_evidence(spec: dict) -> dict | None:
    """The attributes that say what a repo fetches, or None if it fetches nothing."""
    attributes = spec.get("attributes") or {}
    rule = spec.get("repoRuleId", "")
    if rule.endswith("cipd_repository") or any(
        key in attributes for key in _FETCH_ATTRIBUTES
    ):
        return attributes
    return None


def _repo_sha256(attributes: dict) -> str | None:
    if attributes.get("sha256"):
        return attributes["sha256"]
    algorithm, _, encoded = (attributes.get("integrity") or "").partition("-")
    if algorithm == "sha256" and encoded:
        return base64.b64decode(encoded).hex()
    return None


def _repo_in_sbom(attributes: dict, packages: list[Package]) -> bool:
    """Whether a package has the commit, the sha256 or the URL of the repo."""
    if attributes.get("commit"):
        return any(
            attributes["commit"] in (p.version, p.download_location.rpartition("@")[2])
            for p in packages
        )
    sha256 = _repo_sha256(attributes)
    if sha256 and any(sha256 == p.sha256 for p in packages):
        return True
    urls = set(attributes.get("urls") or []) | {attributes.get("url")}
    return any(p.download_location in urls for p in packages)


def _rule_name(spec: dict) -> str:
    """The name of the repository rule of a spec, without its module and file."""
    return spec.get("repoRuleId", "").rpartition("%")[2]


def _describe_repo(attributes: dict) -> str:
    keys = ("remote", "commit", "url", "urls", "sha256", "integrity", "path", "tag")
    return ", ".join(f"{k}={attributes[k]}" for k in keys if k in attributes)


def _describe_unknown_rule(spec: dict) -> str:
    attributes = ", ".join(sorted(spec.get("attributes") or {})) or "none"
    return f"rule {_rule_name(spec) or 'unknown'}, attributes: {attributes}"


def check_generated_repos(
    module_lock_text: str,
    packages: list[Package],
    excluded: tuple[ExcludedRepo, ...] | None = None,
) -> None:
    """Fails if a generated repo may fetch code that the SBOM does not account for.

    Every repo that a module extension generated, including those of other
    modules, must be one of these:

    * a repo with a fetch attribute (or a CIPD repo) that a package matches by
      commit, sha256 or URL;
    * a repo of a rule in _INERT_RULES, which neither downloads nor runs a
      program;
    * a repo on the list of excluded repos.

    A repo of any other rule that has no fetch attribute may download by
    running a program, so it fails too. An entry of the list that excuses
    nothing fails.
    """
    if excluded is None:
        excluded = _EXCLUDED_REPOS
    unaccounted = []
    unknown = []
    used: set[ExcludedRepo] = set()
    for (extension, name), specs in sorted(generated_repos(module_lock_text).items()):
        for spec in specs:
            attributes = _repo_evidence(spec)
            if attributes is not None and _repo_in_sbom(attributes, packages):
                continue
            if attributes is None and _rule_name(spec) in _INERT_RULES:
                continue
            entry = next(
                (
                    e
                    for e in excluded
                    if e.extension == extension and re.fullmatch(e.name, name)
                ),
                None,
            )
            if entry:
                used.add(entry)
            elif attributes is None:
                unknown.append(f"{name} ({_describe_unknown_rule(spec)})")
                break
            else:
                unaccounted.append(f"{name} ({_describe_repo(attributes)})")
                break
    problems = []
    if unaccounted:
        shown = "; ".join(unaccounted[:10])
        more = f"; and {len(unaccounted) - 10} more" if len(unaccounted) > 10 else ""
        problems.append(
            f"{len(unaccounted)} repos generated in MODULE.bazel.lock fetch code "
            f"that the SBOM does not list: {shown}{more}. List them in "
            "gen_sbom.py, or add them to _EXCLUDED_REPOS with a reason"
        )
    if unknown:
        shown = "; ".join(unknown[:10])
        more = f"; and {len(unknown) - 10} more" if len(unknown) > 10 else ""
        problems.append(
            f"{len(unknown)} repos generated in MODULE.bazel.lock use a rule that "
            "this script does not know, and a rule can download by running a "
            f"program: {shown}{more}. Read the rule, then add the rule to "
            "_INERT_RULES if it neither downloads nor runs a program, or the "
            "repos to _EXCLUDED_REPOS with a reason"
        )
    stale = [f"{e.extension} {e.name}" for e in excluded if e not in used]
    if stale:
        problems.append(
            "_EXCLUDED_REPOS has entries that no longer excuse a repo, remove "
            f"them: {'; '.join(stale)}"
        )
    if problems:
        raise ValueError(". ".join(problems))


def list_tracked_files(repo_root: Path) -> list[str]:
    """The files that git tracks under `repo_root`, as posix paths."""
    try:
        listing = subprocess.run(
            ["git", "-C", str(repo_root), "ls-files", "-z"],
            check=True,
            capture_output=True,
            text=True,
            encoding="utf-8",
        ).stdout
    except (OSError, subprocess.CalledProcessError) as exc:
        raise ValueError(
            f"cannot list files with git ({exc}); use --skip-lockfile-check and "
            "--skip-drift-check outside a git checkout"
        ) from exc
    return [name for name in listing.split("\0") if name]


def missing_cargo_locks(
    passed: list[Path], tracked: list[str], repo_root: Path
) -> list[str]:
    """Tracked Cargo.lock files that are not in `passed`."""
    root = Path(os.path.abspath(repo_root))
    given = set()
    for path in passed:
        try:
            given.add(Path(os.path.abspath(path)).relative_to(root).as_posix())
        except ValueError:
            given.add(Path(path).as_posix())
    return sorted(
        name
        for name in tracked
        if Path(name).name == "Cargo.lock" and name not in given
    )


def _lockfile_label(path: Path, repo_root: Path) -> str:
    """The path of a lockfile relative to the repository, as posix."""
    try:
        root = Path(os.path.abspath(repo_root))
        return Path(os.path.abspath(path)).relative_to(root).as_posix()
    except ValueError:
        return path.as_posix()


def _refuse_in_ci(flag: str) -> None:
    if os.environ.get("CI") or os.environ.get("GITHUB_ACTIONS"):
        raise ValueError(f"{flag} is not allowed in CI")


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _spdx_id(prefix: str, *parts: str) -> str:
    return "SPDXRef-" + re.sub(r"[^A-Za-z0-9.-]", "-", "-".join((prefix, *parts)))


def _utc_timestamp(value: str) -> str:
    try:
        parsed = datetime.fromisoformat(value)
    except ValueError as exc:
        raise ValueError(
            f"cannot read the creation time {value!r}; use ISO 8601, such as "
            "2026-12-11T15:00:00Z"
        ) from exc
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def supplier(package: Package) -> str:
    """The SPDX supplier of a package: its distribution source, if known.

    A first-party package is supplied by this project. A package from a
    registry is supplied by the registry, and one from a git or archive URL on
    a code host by the owner of the repository, such as the GitHub organization.
    A file in a Cloud Storage bucket on the reviewed list has the owner that a
    maintainer confirmed. Anything else is NOASSERTION, which says that the
    source is not known and not that there is none.
    """
    if package.scope:
        return f"Organization: {ORGANIZATION}"
    url = urlsplit(package.download_location.removeprefix("git+"))
    host = url.hostname or ""
    if host in _REGISTRY_SUPPLIERS:
        return f"Organization: {_REGISTRY_SUPPLIERS[host]}"
    owner = url.path.strip("/").split("/")[0]
    if host in _OWNER_HOSTS and owner:
        return f"Organization: {owner}"
    if host.endswith(".googlesource.com"):
        return f"Organization: {host.split('.')[0]}"
    if (host, owner) in _BUCKET_SUPPLIERS:
        return f"Organization: {_BUCKET_SUPPLIERS[(host, owner)]}"
    return NOASSERTION


def _top_level(packages: list[Package]) -> list[Package]:
    """The packages that the root depends on directly.

    These are the packages that no other package depends on. A group of
    packages that only depend on each other has no such package, so one of
    them, the first by order, is added to keep every package reachable.
    """
    by_key = {p.key: p for p in packages}
    reached: set[PackageKey] = set()

    def reach(start: PackageKey) -> None:
        stack = [start]
        while stack:
            key = stack.pop()
            if key not in reached:
                reached.add(key)
                stack.extend(by_key[key].depends_on)

    depended_on = {dep for p in packages for dep in p.depends_on}
    top = [p for p in packages if p.key not in depended_on]
    for package in top:
        reach(package.key)
    for package in packages:
        if package.key not in reached:
            top.append(package)
            reach(package.key)
    return top


def build_spdx(
    root_name: str,
    commit: str,
    created: str,
    packages: list[Package],
    repo_url: str = _DEFAULT_REPO_URL,
    version: str | None = None,
    source_archive: Path | None = None,
) -> dict:
    """An SPDX 2.3 document describing `root_name` and its dependencies.

    The root package's version is `version`, such as the release tag, or the
    commit when there is none. Its download location always names the commit.
    With `source_archive`, the root package carries the file's SHA-256, which
    ties the SBOM to the archive that people download.
    """
    root_id = "SPDXRef-RootPackage"
    root = {
        "name": root_name,
        "SPDXID": root_id,
        "versionInfo": version or commit,
        "downloadLocation": f"git+{repo_url}@{commit}",
        "filesAnalyzed": False,
        "supplier": f"Organization: {ORGANIZATION}",
        "licenseConcluded": NOASSERTION,
        "licenseDeclared": "Apache-2.0",
        "copyrightText": NOASSERTION,
    }
    if source_archive is not None:
        root["packageFileName"] = source_archive.name
        root["checksums"] = [
            {"algorithm": "SHA256", "checksumValue": _sha256_file(source_archive)}
        ]
    spdx_packages = [root]
    relationships = [
        {
            "spdxElementId": "SPDXRef-DOCUMENT",
            "relationshipType": "DESCRIBES",
            "relatedSpdxElement": root_id,
        }
    ]

    seen: dict[str, int] = {}
    ids: dict[PackageKey, str] = {}
    for package in packages:
        base = _spdx_id("Package", package.name, package.version)
        seen[base] = seen.get(base, 0) + 1
        spdx_id = base if seen[base] == 1 else f"{base}-{seen[base]}"
        ids[package.key] = spdx_id
        entry = {
            "name": package.name,
            "SPDXID": spdx_id,
            "versionInfo": package.version,
            "downloadLocation": package.download_location,
            "filesAnalyzed": False,
            "supplier": supplier(package),
            "licenseConcluded": NOASSERTION,
            "licenseDeclared": NOASSERTION,
            "copyrightText": NOASSERTION,
        }
        if package.purl:
            entry["externalRefs"] = [
                {
                    "referenceCategory": "PACKAGE-MANAGER",
                    "referenceType": "purl",
                    "referenceLocator": package.purl,
                }
            ]
        if package.sha256:
            entry["checksums"] = [
                {"algorithm": "SHA256", "checksumValue": package.sha256}
            ]
        if package.comment:
            entry["comment"] = package.comment
        spdx_packages.append(entry)

    # The root depends on the packages that nothing else depends on: the
    # first-party roots of the lockfiles, the Bazel modules and the pins. A
    # root of a lockfile for tools is instead a tool of the root, which says
    # that it is not part of what the root ships. Each package depends on the
    # packages that its lockfile lists for it.
    for package in _top_level(packages):
        tool = _TOOL_RELATIONSHIPS.get(package.role) if package.scope else None
        if tool:
            relationship = {
                "spdxElementId": ids[package.key],
                "relationshipType": tool,
                "relatedSpdxElement": root_id,
            }
        else:
            relationship = {
                "spdxElementId": root_id,
                "relationshipType": "DEPENDS_ON",
                "relatedSpdxElement": ids[package.key],
            }
        relationships.append(relationship)
    for package in packages:
        for dependency in package.depends_on:
            relationships.append(
                {
                    "spdxElementId": ids[package.key],
                    "relationshipType": "DEPENDS_ON",
                    "relatedSpdxElement": ids[dependency],
                }
            )

    return {
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": f"{root_name}-sbom",
        "documentNamespace": f"{repo_url}/spdx/{root_name}-{commit}",
        "creationInfo": {
            "created": _utc_timestamp(created),
            "creators": [
                f"Organization: {ORGANIZATION}",
                f"Tool: openprot-gen-sbom-{TOOL_VERSION}",
            ],
            "comment": _DOCUMENT_COMMENT,
        },
        "packages": spdx_packages,
        "relationships": relationships,
    }


_CHECK_COMMIT = "0" * 40
_CHECK_CREATED = "1970-01-01T00:00:00Z"

_SPDX_ID = re.compile(r"^SPDXRef-[A-Za-z0-9.-]+$")
_SHA256 = re.compile(r"^[0-9a-f]{64}$")
_CREATED = re.compile(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
_PURL = re.compile(r"^pkg:[a-z][a-z0-9.+-]*/[^@\s]+@\S+$")
_CREATOR = re.compile(r"^(Tool|Organization|Person): \S")
_SUPPLIER = re.compile(r"^(NOASSERTION|(Organization|Person): \S.*)$")
# DESCRIBES ties the document to the root, and the others tie packages.
_RELATIONSHIP_TYPES = {"DESCRIBES", "DEPENDS_ON", "BUILD_TOOL_OF", "DEV_TOOL_OF"}


def validate_document(doc: dict) -> list[str]:
    """The ways in which an SPDX document of this script is malformed.

    This is a structural check of what the script writes, without the SPDX
    libraries: the header, the creators, the SPDX IDs, the fields and the
    checksum of each package, the package URLs, and that the relationships
    tie every package to the root. An empty list means that none was found.
    """
    problems = []
    if doc.get("spdxVersion") != "SPDX-2.3":
        problems.append(f"spdxVersion is {doc.get('spdxVersion')!r}")
    if doc.get("dataLicense") != "CC0-1.0":
        problems.append(f"dataLicense is {doc.get('dataLicense')!r}")
    if doc.get("SPDXID") != "SPDXRef-DOCUMENT":
        problems.append(f"the document SPDXID is {doc.get('SPDXID')!r}")
    for field in ("name", "documentNamespace"):
        if not doc.get(field):
            problems.append(f"the document has no {field}")
    info = doc.get("creationInfo") or {}
    if not _CREATED.match(str(info.get("created", ""))):
        problems.append(f"created is {info.get('created')!r}")
    creators = info.get("creators") or []
    if not creators:
        problems.append("there are no creators")
    problems += [
        f"creator {c!r} is malformed" for c in creators if not _CREATOR.match(c)
    ]

    ids = []
    for package in doc.get("packages") or []:
        name = package.get("name") or "(no name)"
        spdx_id = package.get("SPDXID", "")
        ids.append(spdx_id)
        if not _SPDX_ID.match(spdx_id):
            problems.append(f"package {name} has the SPDXID {spdx_id!r}")
        for field in ("name", "versionInfo", "downloadLocation"):
            if not package.get(field):
                problems.append(f"package {spdx_id} has no {field}")
        if package.get("filesAnalyzed") is not False:
            problems.append(f"package {name} does not say filesAnalyzed is false")
        for field in ("licenseConcluded", "licenseDeclared", "copyrightText"):
            if field not in package:
                problems.append(f"package {name} has no {field}")
        if "supplier" in package and not _SUPPLIER.match(package["supplier"]):
            problems.append(f"package {name} has the supplier {package['supplier']!r}")
        for checksum in package.get("checksums", []):
            if checksum.get("algorithm") != "SHA256" or not _SHA256.match(
                str(checksum.get("checksumValue", ""))
            ):
                problems.append(f"package {name} has the checksum {checksum!r}")
        for ref in package.get("externalRefs", []):
            if ref.get("referenceType") == "purl" and not _PURL.match(
                str(ref.get("referenceLocator", ""))
            ):
                problems.append(
                    f"package {name} has the package URL {ref.get('referenceLocator')!r}"
                )
    duplicated = sorted({i for i in ids if ids.count(i) > 1})
    if duplicated:
        problems.append(f"SPDXIDs used twice: {duplicated}")

    known = set(ids) | {"SPDXRef-DOCUMENT"}
    seen = set()
    neighbours: dict[str, set[str]] = {}
    described = 0
    for r in doc.get("relationships") or []:
        edge = (
            r.get("spdxElementId"),
            r.get("relationshipType"),
            r.get("relatedSpdxElement"),
        )
        if edge in seen:
            problems.append(f"relationship {edge} is listed twice")
        seen.add(edge)
        if edge[1] not in _RELATIONSHIP_TYPES:
            problems.append(f"relationship {edge} has an unknown type")
        described += edge[1] == "DESCRIBES"
        for end in (edge[0], edge[2]):
            if end not in known:
                problems.append(
                    f"relationship {edge} names {end!r}, which is not in the document"
                )
        neighbours.setdefault(edge[0], set()).add(edge[2])
        neighbours.setdefault(edge[2], set()).add(edge[0])
    if described != 1:
        problems.append(f"the document describes {described} packages, not one")
    reached = set()
    stack = ["SPDXRef-DOCUMENT"]
    while stack:
        node = stack.pop()
        if node not in reached:
            reached.add(node)
            stack.extend(neighbours.get(node, ()))
    problems += [
        f"package {i} is not related to the root" for i in ids if i not in reached
    ]
    return problems


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--cargo-lock", type=Path, nargs="+", required=True)
    parser.add_argument("--module-lock", type=Path, required=True)
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path("."),
        help="Repository root, for the tracked files, the pinned dependencies "
        "and the patch hashes.",
    )
    parser.add_argument(
        "--skip-lockfile-check",
        action="store_true",
        help="Do not check that every tracked Cargo.lock is passed "
        "(needs git; not allowed in CI).",
    )
    parser.add_argument(
        "--skip-drift-check",
        action="store_true",
        help="Do not scan the tracked files for unknown fetch rules "
        "(needs git; not allowed in CI).",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Check that the SBOM can be generated and write nothing. "
        "--commit, --created and --output are not needed.",
    )
    parser.add_argument("--name", default="openprot", help="Root package name.")
    parser.add_argument("--commit", help="Released commit SHA.")
    parser.add_argument(
        "--version", help="Version of the root package, such as the release tag."
    )
    parser.add_argument(
        "--source-archive",
        type=Path,
        help="Source archive whose SHA-256 goes on the root package.",
    )
    parser.add_argument("--created", help="Commit time, ISO 8601.")
    parser.add_argument("--repo-url", default=_DEFAULT_REPO_URL)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args(argv)
    if not args.check:
        for flag in ("commit", "created", "output"):
            if getattr(args, flag) is None:
                parser.error(f"--{flag} is required unless --check is given")

    try:
        if args.skip_lockfile_check:
            _refuse_in_ci("--skip-lockfile-check")
        else:
            missing = missing_cargo_locks(
                args.cargo_lock,
                list_tracked_files(args.repo_root),
                args.repo_root,
            )
            if missing:
                raise ValueError(
                    "Cargo.lock files tracked by git are not passed with "
                    f"--cargo-lock, so their crates would be missing: {missing}"
                )
            check_lockfile_roles(
                [_lockfile_label(path, args.repo_root) for path in args.cargo_lock]
            )
        if args.skip_drift_check:
            _refuse_in_ci("--skip-drift-check")
        else:
            check_fetch_calls(_fetch_scan_files(args.repo_root))
            unread = untracked_requirements(list_tracked_files(args.repo_root))
            if unread:
                raise ValueError(
                    "pip requirements files tracked by git are not read by "
                    f"gen_sbom.py, so their packages would be missing: {unread}; "
                    "read them in pin_packages and add them to _REQUIREMENTS_FILES"
                )
        module_lock = args.module_lock.read_text(encoding="utf-8")
        packages = collect_packages(
            [path.read_text(encoding="utf-8") for path in args.cargo_lock],
            module_lock,
            pin_packages(args.repo_root),
            patched_modules(args.repo_root),
            [_lockfile_label(path, args.repo_root) for path in args.cargo_lock],
            _LOCKFILE_ROLES,
        )
        if not args.skip_drift_check:
            check_generated_repos(module_lock, packages)
        # A check builds the document too, with a placeholder commit and time,
        # so that the output is validated on the real lockfiles in presubmit.
        document = build_spdx(
            args.name,
            _CHECK_COMMIT if args.commit is None else args.commit,
            _CHECK_CREATED if args.created is None else args.created,
            packages,
            args.repo_url,
            args.version,
            args.source_archive,
        )
        problems = validate_document(document)
        if problems:
            shown = "; ".join(problems[:10])
            more = f"; and {len(problems) - 10} more" if len(problems) > 10 else ""
            raise ValueError(f"the SBOM is not valid: {shown}{more}")
        if args.check:
            print(f"SBOM check passed: {len(packages)} packages")
            return 0
        args.output.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
    except (OSError, ValueError, KeyError) as exc:
        print(f"gen_sbom: {exc}", file=sys.stderr)
        return 1

    print(f"SBOM for {args.name} @ {args.commit}: {len(packages)} packages")
    return 0


if __name__ == "__main__":
    sys.exit(main())
