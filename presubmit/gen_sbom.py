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
    commit for git crates. Entries without a source are the first-party or
    synthetic root packages and are skipped. The script fails if a Cargo.lock
    tracked by git is not passed, or if two lockfiles disagree about the
    checksum of the same crate.
  * The Bazel Central Registry modules that MODULE.bazel.lock selected. The
    script fails on a `source.json` entry from any other registry.

The output is deterministic: packages are sorted, and the creation time and
document namespace come from the commit being released.
"""

import argparse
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
from urllib.parse import quote

NOASSERTION = "NOASSERTION"
TOOL_VERSION = "1"
_DEFAULT_REPO_URL = "https://github.com/OpenPRoT/openprot"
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


@dataclasses.dataclass(frozen=True)
class Package:
    """A third-party component in the source tree's locked dependencies."""

    name: str
    version: str
    purl: str
    download_location: str
    sha256: str | None = None
    comment: str | None = None


def _cargo_purl(name: str, version: str, vcs_url: str | None = None) -> str:
    purl = f"pkg:cargo/{name}@{quote(version, safe='')}"
    if vcs_url:
        # A git crate is not the crates.io crate of the same name and version.
        purl += f"?vcs_url={quote(vcs_url, safe='')}"
    return purl


def _crates_io_download(name: str, version: str) -> str:
    return f"https://crates.io/api/v1/crates/{name}/{version}/download"


def _package_from_lock(pkg: dict) -> Package:
    name, version, source = pkg["name"], pkg["version"], pkg["source"]
    comment = None
    vcs_url = None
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
    return Package(
        name=name,
        version=version,
        purl=_cargo_purl(name, version, vcs_url),
        download_location=download,
        sha256=pkg.get("checksum"),
        comment=comment,
    )


def crates_from_cargo_locks(lock_texts: list[str]) -> list[Package]:
    """The crates of all lockfiles, one per name, version and source.

    Two lockfiles that list the same crate from the same source must agree on
    its checksum, otherwise one of them is wrong and the script fails.
    """
    unique: dict[tuple[str, str, str], dict] = {}
    for text in lock_texts:
        for pkg in tomllib.loads(text).get("package", []):
            if "source" not in pkg:
                continue  # Root and workspace packages are first-party.
            key = (pkg["name"], pkg["version"], pkg["source"])
            seen = unique.setdefault(key, pkg)
            if seen.get("checksum") != pkg.get("checksum"):
                raise ValueError(
                    f"conflicting checksums for {key[0]} {key[1]} ({key[2]}): "
                    f"{seen.get('checksum')} and {pkg.get('checksum')}"
                )
    return [_package_from_lock(pkg) for pkg in unique.values()]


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


def collect_packages(
    cargo_lock_texts: list[str], module_lock_text: str
) -> list[Package]:
    """All packages, sorted by name, version and source."""
    packages = crates_from_cargo_locks(cargo_lock_texts)
    packages += bazel_modules_from_lock(module_lock_text)
    if not packages:
        raise ValueError("no packages found")
    return sorted(
        packages,
        key=lambda p: (p.name, p.version, p.purl, p.download_location),
    )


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
            f"cannot list files with git ({exc}); use --skip-lockfile-check "
            "outside a git checkout"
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
    parsed = datetime.fromisoformat(value)
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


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
        "supplier": "Organization: OpenPRoT",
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
    for package in packages:
        base = _spdx_id("Package", package.name, package.version)
        seen[base] = seen.get(base, 0) + 1
        spdx_id = base if seen[base] == 1 else f"{base}-{seen[base]}"
        entry = {
            "name": package.name,
            "SPDXID": spdx_id,
            "versionInfo": package.version,
            "downloadLocation": package.download_location,
            "filesAnalyzed": False,
            "licenseConcluded": NOASSERTION,
            "licenseDeclared": NOASSERTION,
            "copyrightText": NOASSERTION,
            "externalRefs": [
                {
                    "referenceCategory": "PACKAGE-MANAGER",
                    "referenceType": "purl",
                    "referenceLocator": package.purl,
                }
            ],
        }
        if package.sha256:
            entry["checksums"] = [
                {"algorithm": "SHA256", "checksumValue": package.sha256}
            ]
        if package.comment:
            entry["comment"] = package.comment
        spdx_packages.append(entry)
        relationships.append(
            {
                "spdxElementId": root_id,
                "relationshipType": "DEPENDS_ON",
                "relatedSpdxElement": spdx_id,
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
            "creators": [f"Tool: openprot-gen-sbom-{TOOL_VERSION}"],
            "comment": _DOCUMENT_COMMENT,
        },
        "packages": spdx_packages,
        "relationships": relationships,
    }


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
        help="Repository root, to find the Cargo.lock files that git tracks.",
    )
    parser.add_argument(
        "--skip-lockfile-check",
        action="store_true",
        help="Do not check that every tracked Cargo.lock is passed "
        "(needs git; not allowed in CI).",
    )
    parser.add_argument("--name", default="openprot", help="Root package name.")
    parser.add_argument("--commit", required=True, help="Released commit SHA.")
    parser.add_argument(
        "--version", help="Version of the root package, such as the release tag."
    )
    parser.add_argument(
        "--source-archive",
        type=Path,
        help="Source archive whose SHA-256 goes on the root package.",
    )
    parser.add_argument("--created", required=True, help="Commit time, ISO 8601.")
    parser.add_argument("--repo-url", default=_DEFAULT_REPO_URL)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args(argv)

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
        packages = collect_packages(
            [path.read_text(encoding="utf-8") for path in args.cargo_lock],
            args.module_lock.read_text(encoding="utf-8"),
        )
        document = build_spdx(
            args.name,
            args.commit,
            args.created,
            packages,
            args.repo_url,
            args.version,
            args.source_archive,
        )
    except (OSError, ValueError, KeyError) as exc:
        print(f"gen_sbom: {exc}", file=sys.stderr)
        return 1

    args.output.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
    print(f"SBOM for {args.name} @ {args.commit}: {len(packages)} packages")
    return 0


if __name__ == "__main__":
    sys.exit(main())
