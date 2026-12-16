# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Tests for the source SBOM generator."""

import hashlib
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from presubmit import gen_sbom

_REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
_BITFLAGS_SUM = "1b8e56985ec62d17e9c1001dc89c88ecd7dc08e47eba5ec7c29c7b5eeecde967"

_LOCK_A = f"""\
version = 4

[[package]]
name = "bitflags"
version = "2.9.1"
source = "{_REGISTRY}"
checksum = "{_BITFLAGS_SUM}"

[[package]]
name = "embedded-io"
version = "0.6.1"
source = "{_REGISTRY}"
checksum = "edd0f118536f44f5ccd48bcb8b111bdc3de888b58c74639dfb034a357d0f206d"

[[package]]
name = "mctp"
version = "0.2.0"
source = "git+https://github.com/CodeConstruct/mctp-rs.git?rev=9e52b62#9e52b626863b916d900ca1ddfdd9215baf0f80fc"

[[package]]
name = "rust_crates"
version = "0.0.0"
dependencies = ["bitflags"]
"""

_LOCK_B = f"""\
version = 4

[[package]]
name = "bitflags"
version = "2.9.1"
source = "{_REGISTRY}"
checksum = "{_BITFLAGS_SUM}"

[[package]]
name = "syn"
version = "1.0.109"
source = "{_REGISTRY}"
checksum = "72b64191b275b66ffe2469e8af2c1cfe3bafa67b529ead792a6d0160888b4237"

[[package]]
name = "syn"
version = "2.0.117"
source = "{_REGISTRY}"
checksum = "e665b8803e7b1d2a727f4023456bbbbe74b4b4c6d2f2e0e3e5b1c8e2d0f6a1b"

[[package]]
name = "mctp"
version = "0.2.0"
source = "git+https://github.com/CodeConstruct/mctp-rs.git#5a7b9067b4a4515b05ef8b5f4948ba542e8ae1c9"

[[package]]
name = "rust_caliptra_crates"
version = "0.0.0"
"""

_MODULE_LOCK = json.dumps(
    {
        "lockFileVersion": 28,
        "registryFileHashes": {
            "https://bcr.bazel.build/bazel_registry.json": "aaa",
            "https://bcr.bazel.build/modules/rules_rust/0.70.0/MODULE.bazel": "b",
            "https://bcr.bazel.build/modules/rules_rust/0.70.0/source.json": "c",
            "https://bcr.bazel.build/modules/rules_rust/0.69.0/MODULE.bazel": "d",
            "https://bcr.bazel.build/modules/bazel_skylib/1.9.0/MODULE.bazel": "e",
            "https://bcr.bazel.build/modules/bazel_skylib/1.9.0/source.json": "f",
        },
    }
)


def _collect(locks=(_LOCK_A, _LOCK_B), module_lock=_MODULE_LOCK):
    return gen_sbom.collect_packages(list(locks), module_lock)


class CratesTest(unittest.TestCase):
    def test_root_packages_without_a_source_are_skipped(self):
        names = {p.name for p in gen_sbom.crates_from_cargo_locks([_LOCK_A])}
        self.assertNotIn("rust_crates", names)

    def test_same_crate_in_two_lockfiles_is_listed_once(self):
        crates = gen_sbom.crates_from_cargo_locks([_LOCK_A, _LOCK_B])
        self.assertEqual([p.version for p in crates if p.name == "bitflags"], ["2.9.1"])

    def test_versions_of_one_crate_are_listed_separately(self):
        crates = gen_sbom.crates_from_cargo_locks([_LOCK_B])
        self.assertEqual(
            sorted(p.version for p in crates if p.name == "syn"),
            ["1.0.109", "2.0.117"],
        )

    def test_git_crates_at_different_commits_are_listed_separately(self):
        crates = gen_sbom.crates_from_cargo_locks([_LOCK_A, _LOCK_B])
        self.assertEqual(
            sorted(p.download_location for p in crates if p.name == "mctp"),
            [
                "git+https://github.com/CodeConstruct/mctp-rs.git"
                "@5a7b9067b4a4515b05ef8b5f4948ba542e8ae1c9",
                "git+https://github.com/CodeConstruct/mctp-rs.git"
                "@9e52b626863b916d900ca1ddfdd9215baf0f80fc",
            ],
        )

    def test_registry_crate_fields(self):
        crates = {p.name: p for p in gen_sbom.crates_from_cargo_locks([_LOCK_A])}
        bitflags = crates["bitflags"]
        self.assertEqual(bitflags.purl, "pkg:cargo/bitflags@2.9.1")
        self.assertEqual(
            bitflags.download_location,
            "https://crates.io/api/v1/crates/bitflags/2.9.1/download",
        )
        self.assertEqual(bitflags.sha256, _BITFLAGS_SUM)
        self.assertIsNone(bitflags.comment)

    def test_git_crate_has_no_checksum_and_records_its_source(self):
        mctp = {p.name: p for p in gen_sbom.crates_from_cargo_locks([_LOCK_A])}["mctp"]
        self.assertIsNone(mctp.sha256)
        self.assertIn("git+https://github.com/CodeConstruct", mctp.comment)

    def test_git_crate_purl_records_the_vcs_url(self):
        mctp = {p.name: p for p in gen_sbom.crates_from_cargo_locks([_LOCK_A])}["mctp"]
        self.assertEqual(
            mctp.purl,
            "pkg:cargo/mctp@0.2.0?vcs_url=git%2Bhttps%3A%2F%2Fgithub.com%2F"
            "CodeConstruct%2Fmctp-rs.git%409e52b626863b916d900ca1ddfdd9215baf0f80fc",
        )

    def test_git_crate_purl_differs_from_the_registry_crate_of_the_same_name(self):
        lock = (
            '[[package]]\nname = "bitflags"\nversion = "2.9.1"\n'
            'source = "git+https://github.com/example/bitflags.git#'
            '0123456789abcdef0123456789abcdef01234567"\n'
        )
        (git_bitflags,) = gen_sbom.crates_from_cargo_locks([lock])
        (registry_bitflags,) = [
            p
            for p in gen_sbom.crates_from_cargo_locks([_LOCK_A])
            if p.name == "bitflags"
        ]
        self.assertNotEqual(git_bitflags.purl, registry_bitflags.purl)
        self.assertTrue(
            git_bitflags.purl.startswith("pkg:cargo/bitflags@2.9.1?vcs_url=")
        )

    def test_conflicting_checksums_for_the_same_crate_are_an_error(self):
        other = _LOCK_A.replace(_BITFLAGS_SUM, "f" * 64)
        with self.assertRaisesRegex(ValueError, "conflicting checksums for bitflags"):
            gen_sbom.crates_from_cargo_locks([_LOCK_A, other])

    def test_a_missing_checksum_conflicts_with_a_present_one(self):
        without = _LOCK_A.replace(f'checksum = "{_BITFLAGS_SUM}"\n', "")
        with self.assertRaisesRegex(ValueError, "conflicting checksums"):
            gen_sbom.crates_from_cargo_locks([_LOCK_A, without])

    def test_unknown_source_is_kept_without_a_download_location(self):
        lock = (
            '[[package]]\nname = "odd"\nversion = "1.0.0"\n'
            'source = "registry+https://example.com/index"\n'
        )
        (odd,) = gen_sbom.crates_from_cargo_locks([lock])
        self.assertEqual(odd.download_location, "NOASSERTION")
        self.assertIn("Unrecognised", odd.comment)

    def test_version_with_plus_is_percent_encoded_in_the_purl(self):
        lock = (
            '[[package]]\nname = "x"\nversion = "1.0.0+build.5"\n'
            f'source = "{_REGISTRY}"\nchecksum = "00"\n'
        )
        (x,) = gen_sbom.crates_from_cargo_locks([lock])
        self.assertEqual(x.purl, "pkg:cargo/x@1.0.0%2Bbuild.5")


class BazelModulesTest(unittest.TestCase):
    def test_only_selected_modules_are_listed(self):
        modules = gen_sbom.bazel_modules_from_lock(_MODULE_LOCK)
        self.assertEqual(
            sorted((p.name, p.version) for p in modules),
            [("bazel_skylib", "1.9.0"), ("rules_rust", "0.70.0")],
        )

    def test_module_fields(self):
        modules = {p.name: p for p in gen_sbom.bazel_modules_from_lock(_MODULE_LOCK)}
        rules_rust = modules["rules_rust"]
        self.assertEqual(rules_rust.purl, "pkg:generic/rules_rust@0.70.0")
        self.assertEqual(
            rules_rust.download_location,
            "https://bcr.bazel.build/modules/rules_rust/0.70.0/",
        )
        self.assertIsNone(rules_rust.sha256)
        self.assertIn("not of the module source", rules_rust.comment)

    def test_lockfile_without_registry_hashes_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "registryFileHashes"):
            gen_sbom.bazel_modules_from_lock('{"lockFileVersion": 99}')

    def test_lockfile_that_is_not_json_is_an_error(self):
        with self.assertRaises(ValueError):
            gen_sbom.bazel_modules_from_lock("not json")

    def test_source_json_from_another_registry_is_an_error(self):
        lock = json.dumps(
            {
                "registryFileHashes": {
                    "https://bcr.bazel.build/modules/a/1.0/source.json": "x",
                    "https://registry.example.com/modules/b/2.0/source.json": "y",
                }
            }
        )
        with self.assertRaisesRegex(ValueError, "registry.example.com/modules/b"):
            gen_sbom.bazel_modules_from_lock(lock)

    def test_other_registry_files_that_are_not_source_json_are_ignored(self):
        lock = json.dumps(
            {
                "registryFileHashes": {
                    "https://bcr.bazel.build/modules/a/1.0/source.json": "x",
                    "https://registry.example.com/bazel_registry.json": "y",
                }
            }
        )
        (a,) = gen_sbom.bazel_modules_from_lock(lock)
        self.assertEqual(a.name, "a")

    def test_lockfile_without_selected_modules_is_an_error(self):
        lock = json.dumps(
            {
                "registryFileHashes": {
                    "https://bcr.bazel.build/modules/a/1/MODULE.bazel": "x"
                }
            }
        )
        with self.assertRaisesRegex(ValueError, "no BCR modules"):
            gen_sbom.bazel_modules_from_lock(lock)


class CollectTest(unittest.TestCase):
    def test_crates_and_modules_are_combined_and_sorted(self):
        packages = _collect()
        keys = [(p.name, p.version) for p in packages]
        self.assertEqual(keys, sorted(keys))
        self.assertIn(("rules_rust", "0.70.0"), keys)
        self.assertIn(("embedded-io", "0.6.1"), keys)

    def test_result_does_not_depend_on_lockfile_order(self):
        self.assertEqual(_collect((_LOCK_A, _LOCK_B)), _collect((_LOCK_B, _LOCK_A)))


class SpdxTest(unittest.TestCase):
    def _document(self, locks=(_LOCK_A, _LOCK_B)):
        return gen_sbom.build_spdx(
            "openprot",
            "0123456789abcdef0123456789abcdef01234567",
            "2026-12-11T10:00:00-05:00",
            _collect(locks),
        )

    def test_document_header(self):
        doc = self._document()
        self.assertEqual(doc["spdxVersion"], "SPDX-2.3")
        self.assertEqual(doc["dataLicense"], "CC0-1.0")
        self.assertEqual(doc["SPDXID"], "SPDXRef-DOCUMENT")
        self.assertEqual(doc["creationInfo"]["created"], "2026-12-11T15:00:00Z")
        self.assertTrue(
            doc["documentNamespace"].endswith(
                "/spdx/openprot-0123456789abcdef0123456789abcdef01234567"
            )
        )

    def test_spdx_ids_are_unique_and_valid(self):
        ids = [p["SPDXID"] for p in self._document()["packages"]]
        self.assertEqual(len(ids), len(set(ids)))
        for spdx_id in ids:
            self.assertRegex(spdx_id, r"^SPDXRef-[A-Za-z0-9.-]+$")

    def test_every_package_is_related_to_the_root(self):
        doc = self._document()
        ids = {p["SPDXID"] for p in doc["packages"]}
        depends = {
            r["relatedSpdxElement"]
            for r in doc["relationships"]
            if r["relationshipType"] == "DEPENDS_ON"
        }
        self.assertEqual(depends, ids - {"SPDXRef-RootPackage"})
        self.assertIn(
            {
                "spdxElementId": "SPDXRef-DOCUMENT",
                "relationshipType": "DESCRIBES",
                "relatedSpdxElement": "SPDXRef-RootPackage",
            },
            doc["relationships"],
        )

    def test_licenses_are_not_asserted_for_dependencies(self):
        for package in self._document()["packages"][1:]:
            self.assertEqual(package["licenseConcluded"], "NOASSERTION")
            self.assertEqual(package["licenseDeclared"], "NOASSERTION")

    def test_checksums_only_for_packages_that_have_one(self):
        by_name = {p["name"]: p for p in self._document()["packages"]}
        self.assertEqual(
            by_name["bitflags"]["checksums"],
            [{"algorithm": "SHA256", "checksumValue": _BITFLAGS_SUM}],
        )
        self.assertNotIn("checksums", by_name["rules_rust"])

    def test_output_is_stable_and_independent_of_lockfile_order(self):
        self.assertEqual(
            json.dumps(self._document((_LOCK_A, _LOCK_B))),
            json.dumps(self._document((_LOCK_B, _LOCK_A))),
        )

    def test_naive_timestamp_is_taken_as_utc(self):
        self.assertEqual(
            gen_sbom._utc_timestamp("2026-12-11T10:00:00"),
            "2026-12-11T10:00:00Z",
        )

    def test_document_says_it_is_a_source_only_superset(self):
        comment = self._document()["creationInfo"]["comment"]
        self.assertIn("Source-code-only SBOM", comment)
        self.assertIn("Binaries and toolchains", comment)
        self.assertIn("rustc, clang, the Python interpreter", comment)
        self.assertIn("superset", comment)

    def test_document_says_what_noassertion_means(self):
        comment = self._document()["creationInfo"]["comment"]
        self.assertIn("NOASSERTION", comment)
        self.assertIn("no statement is made about the license", comment)
        self.assertIn("does not mean that the component has no license", comment)

    def test_creator_names_the_tool_version(self):
        self.assertEqual(
            self._document()["creationInfo"]["creators"],
            [f"Tool: openprot-gen-sbom-{gen_sbom.TOOL_VERSION}"],
        )

    def test_root_version_is_the_commit_without_a_version(self):
        root = self._document()["packages"][0]
        self.assertEqual(root["versionInfo"], _COMMIT)
        self.assertNotIn("checksums", root)
        self.assertNotIn("packageFileName", root)

    def test_root_version_is_the_release_tag_and_the_commit_stays_in_the_download(self):
        doc = gen_sbom.build_spdx(
            "openprot", _COMMIT, "2026-12-11T10:00:00Z", _collect(), version="v1.2.3"
        )
        root = doc["packages"][0]
        self.assertEqual(root["versionInfo"], "v1.2.3")
        self.assertTrue(root["downloadLocation"].endswith(f"@{_COMMIT}"))

    def test_root_package_carries_the_source_archive_checksum(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp) / "openprot-v1.2.3.tar.gz"
            archive.write_bytes(b"archive bytes")
            doc = gen_sbom.build_spdx(
                "openprot",
                _COMMIT,
                "2026-12-11T10:00:00Z",
                _collect(),
                source_archive=archive,
            )
        root = doc["packages"][0]
        self.assertEqual(root["packageFileName"], "openprot-v1.2.3.tar.gz")
        self.assertEqual(
            root["checksums"],
            [
                {
                    "algorithm": "SHA256",
                    "checksumValue": hashlib.sha256(b"archive bytes").hexdigest(),
                }
            ],
        )


class LockfileCoverageTest(unittest.TestCase):
    def test_a_tracked_lockfile_that_is_not_passed_is_reported(self):
        tracked = ["a/Cargo.lock", "b/Cargo.lock", "c/Cargo.toml", "d/other.lock"]
        root = Path("/repo")
        self.assertEqual(
            gen_sbom.missing_cargo_locks([root / "a/Cargo.lock"], tracked, root),
            ["b/Cargo.lock"],
        )

    def test_every_tracked_lockfile_passed_is_not_reported(self):
        tracked = ["a/Cargo.lock", "b/Cargo.lock"]
        root = Path("/repo")
        passed = [root / "b/Cargo.lock", root / "a/Cargo.lock"]
        self.assertEqual(gen_sbom.missing_cargo_locks(passed, tracked, root), [])

    def test_a_lockfile_at_the_repository_root_is_matched(self):
        root = Path("/repo")
        self.assertEqual(
            gen_sbom.missing_cargo_locks([root / "Cargo.lock"], ["Cargo.lock"], root),
            [],
        )

    def test_files_that_merely_end_in_cargo_lock_are_not_lockfiles(self):
        root = Path("/repo")
        tracked = ["testdata/sample_cargo.lock", "x/NotCargo.lock"]
        self.assertEqual(gen_sbom.missing_cargo_locks([], tracked, root), [])

    def test_skipping_the_check_is_refused_in_ci(self):
        for variable in ("CI", "GITHUB_ACTIONS"):
            with mock.patch.dict(os.environ, {variable: "true"}):
                with self.assertRaisesRegex(ValueError, "not allowed in CI"):
                    gen_sbom._refuse_in_ci("--skip-lockfile-check")

    def test_skipping_the_check_is_allowed_outside_ci(self):
        with mock.patch.dict(os.environ, clear=True):
            gen_sbom._refuse_in_ci("--skip-lockfile-check")

    def test_listing_files_outside_a_git_checkout_is_an_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(ValueError, "skip-lockfile-check"):
                gen_sbom.list_tracked_files(Path(tmp))


_COMMIT = "0123456789abcdef0123456789abcdef01234567"


class MainTest(unittest.TestCase):
    def _run(
        self,
        module_lock=_MODULE_LOCK,
        locks=(_LOCK_A, _LOCK_B),
        extra=("--skip-lockfile-check",),
        env=None,
    ):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            lock_paths = []
            for i, text in enumerate(locks):
                path = root / f"Cargo{i}.lock"
                path.write_text(text, encoding="utf-8")
                lock_paths.append(str(path))
            (root / "MODULE.bazel.lock").write_text(module_lock, encoding="utf-8")
            out = root / "sbom.json"
            with mock.patch.dict(os.environ, env or {}):
                code = gen_sbom.main(
                    [
                        "--cargo-lock",
                        *lock_paths,
                        "--module-lock",
                        str(root / "MODULE.bazel.lock"),
                        "--commit",
                        _COMMIT,
                        "--created",
                        "2026-12-11T15:00:00Z",
                        "--output",
                        str(out),
                        *extra,
                    ]
                )
            document = (
                json.loads(out.read_text(encoding="utf-8")) if out.exists() else None
            )
            return code, document

    def test_writes_a_document(self):
        code, doc = self._run()
        self.assertEqual(code, 0)
        self.assertEqual(doc["spdxVersion"], "SPDX-2.3")
        self.assertEqual(doc["packages"][0]["name"], "openprot")
        self.assertGreater(len(doc["packages"]), 5)

    def test_bad_module_lock_returns_an_error_and_writes_nothing(self):
        code, doc = self._run(module_lock="{}")
        self.assertEqual(code, 1)
        self.assertIsNone(doc)

    def test_conflicting_lockfiles_return_an_error_and_write_nothing(self):
        other = _LOCK_A.replace(_BITFLAGS_SUM, "f" * 64)
        code, doc = self._run(locks=(_LOCK_A, other))
        self.assertEqual(code, 1)
        self.assertIsNone(doc)

    def test_skipping_the_lockfile_check_fails_in_ci(self):
        code, doc = self._run(env={"GITHUB_ACTIONS": "true"})
        self.assertEqual(code, 1)
        self.assertIsNone(doc)

    def test_version_and_source_archive_end_up_on_the_root_package(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp) / "src.tar.gz"
            archive.write_bytes(b"bytes")
            code, doc = self._run(
                extra=(
                    "--skip-lockfile-check",
                    "--version",
                    "v1.2.3",
                    "--source-archive",
                    str(archive),
                )
            )
        self.assertEqual(code, 0)
        root = doc["packages"][0]
        self.assertEqual(root["versionInfo"], "v1.2.3")
        self.assertEqual(
            root["checksums"][0]["checksumValue"], hashlib.sha256(b"bytes").hexdigest()
        )

    def test_missing_source_archive_returns_an_error(self):
        code, doc = self._run(
            extra=("--skip-lockfile-check", "--source-archive", "/no/such/archive")
        )
        self.assertEqual(code, 1)
        self.assertIsNone(doc)


@unittest.skipUnless(shutil.which("git"), "git is not installed")
class GitCheckoutTest(unittest.TestCase):
    def _checkout(self, tmp: str) -> Path:
        root = Path(tmp)
        (root / "a").mkdir()
        (root / "b").mkdir()
        (root / "a/Cargo.lock").write_text(_LOCK_A, encoding="utf-8")
        (root / "b/Cargo.lock").write_text(_LOCK_B, encoding="utf-8")
        (root / "MODULE.bazel.lock").write_text(_MODULE_LOCK, encoding="utf-8")
        subprocess.run(["git", "-C", tmp, "init", "-q"], check=True)
        subprocess.run(["git", "-C", tmp, "add", "."], check=True)
        return root

    def _main(self, root: Path, locks: list[str]) -> tuple[int, Path]:
        out = root / "sbom.json"
        with mock.patch.dict(os.environ, clear=True):
            code = gen_sbom.main(
                [
                    "--cargo-lock",
                    *[str(root / lock) for lock in locks],
                    "--module-lock",
                    str(root / "MODULE.bazel.lock"),
                    "--repo-root",
                    str(root),
                    "--commit",
                    _COMMIT,
                    "--created",
                    "2026-12-11T15:00:00Z",
                    "--output",
                    str(out),
                ]
            )
        return code, out

    def test_every_tracked_lockfile_passed_writes_a_document(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            code, out = self._main(root, ["a/Cargo.lock", "b/Cargo.lock"])
            self.assertEqual(code, 0)
            self.assertTrue(out.exists())

    def test_a_tracked_lockfile_that_is_not_passed_fails_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            code, out = self._main(root, ["a/Cargo.lock"])
            self.assertEqual(code, 1)
            self.assertFalse(out.exists())

    def test_a_lockfile_added_later_is_caught(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            (root / "c").mkdir()
            (root / "c/Cargo.lock").write_text(_LOCK_A, encoding="utf-8")
            subprocess.run(["git", "-C", tmp, "add", "c"], check=True)
            code, out = self._main(root, ["a/Cargo.lock", "b/Cargo.lock"])
            self.assertEqual(code, 1)
            self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
