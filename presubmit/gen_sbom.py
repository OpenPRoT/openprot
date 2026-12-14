# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Generate an SPDX 2.3 SBOM for the release firmware.

Used by .github/workflows/release.yml. The SBOM lists what is linked into the
firmware image, not the build environment (toolchains, Bazel, host tools).

Inputs:
  * A list of labels from `bazel cquery --notool_deps --noimplicit_deps
    --output=label 'deps(<release target>)'`. Crates are recognised by their
    `rust_crates__<name>-<version>` repository names and looked up in
    Cargo.lock for their checksum and source. `--notool_deps` leaves out
    exec-configuration dependencies (build scripts, proc macros, host tools).
  * Cargo.lock, MODULE.bazel (the pigweed git_override) and
    third_party/ast1060_pac.bzl (the PAC and vcell pins).

The output is deterministic: packages are sorted, and the creation time and
document namespace come from the commit being released.
"""

import argparse
import dataclasses
import hashlib
import json
import re
import sys
import tomllib
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import quote

NOASSERTION = "NOASSERTION"
_CRATE_PREFIX = "rust_crates__"
_REPO_RE = re.compile(r"@@?([^/\s()]*)//")
_CRATES_IO_SOURCES = (
    "registry+https://github.com/rust-lang/crates.io-index",
    "registry+sparse+https://index.crates.io/",
)
_DEFAULT_REQUIRED = ("pigweed", "ast1060_pac", "vcell")
_DEFAULT_REPO_URL = "https://github.com/OpenPRoT/openprot"


@dataclasses.dataclass(frozen=True)
class Package:
    """A third-party component that ends up in the firmware."""

    name: str
    version: str
    purl: str
    download_location: str
    sha256: str | None = None
    comment: str | None = None


def parse_cargo_lock(text: str) -> dict[str, list[dict]]:
    """Maps `<name>-<version>` to the Cargo.lock entries with a source."""
    packages: dict[str, list[dict]] = {}
    for pkg in tomllib.loads(text).get("package", []):
        if "source" not in pkg:
            continue  # Workspace and path crates are first-party.
        packages.setdefault(f"{pkg['name']}-{pkg['version']}", []).append(pkg)
    return packages


def repos_in_closure(labels_text: str) -> set[str]:
    """Names of the external repositories that appear in cquery labels."""
    repos = set()
    for line in labels_text.splitlines():
        repos.update(r for r in _REPO_RE.findall(line) if r)
    return repos


def _cargo_purl(name: str, version: str) -> str:
    return f"pkg:cargo/{name}@{quote(version, safe='')}"


def _crates_io_download(name: str, version: str) -> str:
    return f"https://crates.io/api/v1/crates/{name}/{version}/download"


def _package_from_lock(pkg: dict) -> Package:
    name, version, source = pkg["name"], pkg["version"], pkg["source"]
    comment = None
    if source in _CRATES_IO_SOURCES:
        download = _crates_io_download(name, version)
    elif source.startswith("git+"):
        url = source[len("git+") :].split("#")[0].split("?")[0]
        commit = source.split("#")[1] if "#" in source else ""
        download = f"git+{url}@{commit}" if commit else f"git+{url}"
        comment = f"Fetched from git: {source}"
    else:
        download = NOASSERTION
        comment = f"Unrecognised Cargo source: {source}"
    return Package(
        name=name,
        version=version,
        purl=_cargo_purl(name, version),
        download_location=download,
        sha256=pkg.get("checksum"),
        comment=comment,
    )


def crates_in_closure(repos: set[str], lock: dict[str, list[dict]]) -> list[Package]:
    """Crates for every `rust_crates__<name>-<version>` repo in `repos`."""
    idents = sorted({r.split(_CRATE_PREFIX, 1)[1] for r in repos if _CRATE_PREFIX in r})
    unknown = [i for i in idents if i not in lock]
    if unknown:
        raise ValueError(
            "crate repos not found in Cargo.lock (stale lockfile or a "
            f"different repo naming scheme?): {unknown}"
        )
    return [_package_from_lock(p) for i in idents for p in lock[i]]


def _block_fields(body: str) -> dict[str, str]:
    """String-valued `key = "value"` fields of a Starlark call body."""
    return dict(re.findall(r'\b(\w+)\s*=\s*"([^"]*)"', body))


def parse_pigweed_pin(module_text: str) -> dict:
    """The pigweed git_override: commit, remote and patch file paths."""
    for body in re.findall(r"git_override\(\s*(.*?)\n\)", module_text, re.S):
        fields = _block_fields(body)
        if fields.get("module_name") != "pigweed":
            continue
        patches = []
        m = re.search(r"patches\s*=\s*\[(.*?)\]", body, re.S)
        if m:
            for label in re.findall(r'"([^"]+)"', m.group(1)):
                patches.append(label.lstrip("/").replace(":", "/"))
        return {
            "commit": fields["commit"],
            "remote": fields["remote"],
            "patches": patches,
        }
    raise ValueError("no git_override for pigweed found in MODULE.bazel")


def parse_pac_pins(bzl_text: str) -> dict:
    """The ast1060_pac git pin and the vcell archive pin."""
    pins: dict = {}
    for rule, body in re.findall(
        r"(http_archive|git_repository)\(\s*(.*?)\n\s*\)", bzl_text, re.S
    ):
        fields = _block_fields(body)
        if fields.get("name") == "ast1060_pac" and rule == "git_repository":
            pins["ast1060_pac"] = {
                "remote": fields["remote"],
                "commit": fields["commit"],
            }
        elif fields.get("name") == "vcell" and rule == "http_archive":
            m = re.search(r"crates/vcell/([^/]+)/download", body)
            if not m:
                raise ValueError("cannot find the vcell version in the pin")
            pins["vcell"] = {"version": m.group(1), "sha256": fields["sha256"]}
    missing = {"ast1060_pac", "vcell"} - pins.keys()
    if missing:
        raise ValueError(f"pins not found in ast1060_pac.bzl: {sorted(missing)}")
    return pins


def _git_purl(remote: str, name: str, commit: str) -> str:
    m = re.match(r"https://github\.com/([^/]+)/([^/]+?)(?:\.git)?/?$", remote)
    if m:
        return f"pkg:github/{m.group(1).lower()}/{m.group(2).lower()}@{commit}"
    return f"pkg:generic/{name}@{commit}"


def pigweed_package(pin: dict, repo_root: Path | None) -> Package:
    comment = None
    if pin["patches"]:
        parts = []
        for patch in pin["patches"]:
            digest = "unknown"
            if repo_root is not None:
                digest = hashlib.sha256((repo_root / patch).read_bytes()).hexdigest()
            parts.append(f"{patch} (sha256 {digest})")
        comment = "Local patches applied: " + "; ".join(parts)
    return Package(
        name="pigweed",
        version=pin["commit"],
        purl=_git_purl(pin["remote"], "pigweed", pin["commit"]),
        download_location=f"git+{pin['remote']}@{pin['commit']}",
        comment=comment,
    )


def pac_packages(pins: dict) -> dict[str, Package]:
    pac = pins["ast1060_pac"]
    vcell = pins["vcell"]
    return {
        "ast1060_pac": Package(
            name="ast1060-pac",
            version=pac["commit"],
            purl=_git_purl(pac["remote"], "ast1060-pac", pac["commit"]),
            download_location=f"git+{pac['remote']}@{pac['commit']}",
        ),
        "vcell": Package(
            name="vcell",
            version=vcell["version"],
            purl=_cargo_purl("vcell", vcell["version"]),
            download_location=_crates_io_download("vcell", vcell["version"]),
            sha256=vcell["sha256"],
        ),
    }


def _has_repo(repos: set[str], key: str) -> bool:
    if key == "pigweed":
        return any(r == "pigweed" or r.startswith("pigweed+") for r in repos)
    return any(r == key or r.endswith("+" + key) for r in repos)


def collect_packages(
    labels_text: str,
    cargo_lock_text: str,
    module_text: str,
    pac_bzl_text: str,
    repo_root: Path | None = None,
    required: tuple[str, ...] = _DEFAULT_REQUIRED,
) -> list[Package]:
    """All third-party packages in the closure, sorted by name and version."""
    repos = repos_in_closure(labels_text)
    packages = crates_in_closure(repos, parse_cargo_lock(cargo_lock_text))
    if not packages:
        raise ValueError(
            "no crates found in the closure labels; has the label format "
            "or the crate repository naming changed?"
        )

    missing = [r for r in required if not _has_repo(repos, r)]
    if missing:
        raise ValueError(f"required components not in the closure: {missing}")

    if _has_repo(repos, "pigweed"):
        packages.append(pigweed_package(parse_pigweed_pin(module_text), repo_root))
    pac = pac_packages(parse_pac_pins(pac_bzl_text))
    for key, package in pac.items():
        if _has_repo(repos, key):
            packages.append(package)
    return sorted(packages, key=lambda p: (p.name, p.version, p.purl))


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
) -> dict:
    """An SPDX 2.3 document describing `root_name` and its dependencies."""
    root_id = "SPDXRef-RootPackage"
    spdx_packages = [
        {
            "name": root_name,
            "SPDXID": root_id,
            "versionInfo": commit,
            "downloadLocation": f"git+{repo_url}@{commit}",
            "filesAnalyzed": False,
            "supplier": "Organization: OpenPRoT",
            "licenseConcluded": NOASSERTION,
            "licenseDeclared": "Apache-2.0",
            "copyrightText": NOASSERTION,
        }
    ]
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
            "creators": ["Tool: openprot-gen-sbom"],
        },
        "packages": spdx_packages,
        "relationships": relationships,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--labels", type=Path, required=True)
    parser.add_argument("--cargo-lock", type=Path, required=True)
    parser.add_argument("--module-bazel", type=Path, required=True)
    parser.add_argument("--pac-bzl", type=Path, required=True)
    parser.add_argument("--repo-root", type=Path, default=Path("."))
    parser.add_argument("--name", required=True, help="Root package name.")
    parser.add_argument("--commit", required=True, help="Released commit SHA.")
    parser.add_argument("--created", required=True, help="Commit time, ISO 8601.")
    parser.add_argument("--repo-url", default=_DEFAULT_REPO_URL)
    parser.add_argument(
        "--require",
        nargs="*",
        default=list(_DEFAULT_REQUIRED),
        help="Non-crate components that must be in the closure.",
    )
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args(argv)

    try:
        packages = collect_packages(
            args.labels.read_text(),
            args.cargo_lock.read_text(),
            args.module_bazel.read_text(),
            args.pac_bzl.read_text(),
            repo_root=args.repo_root,
            required=tuple(args.require),
        )
    except (OSError, ValueError, KeyError) as exc:
        print(f"gen_sbom: {exc}", file=sys.stderr)
        return 1

    document = build_spdx(args.name, args.commit, args.created, packages, args.repo_url)
    args.output.write_text(json.dumps(document, indent=2) + "\n")

    print(f"SBOM for {args.name} @ {args.commit}: {len(packages)} packages")
    for package in packages:
        print(f"  {package.name} {package.version}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
