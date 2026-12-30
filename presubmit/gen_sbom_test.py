# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Tests for the source SBOM generator."""

import base64
import contextlib
import copy
import dataclasses
import hashlib
import io
import json
import os
import shutil
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock
from urllib.parse import quote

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
checksum = "e665b8803e7b1d2a727f4023456bbbbe74da67099c585258af0ad9c5013b9b99"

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
    def test_root_packages_without_a_source_are_first_party_packages(self):
        packages = gen_sbom.crates_from_cargo_locks([_LOCK_A], ["a/Cargo.lock"])
        root = next(p for p in packages if p.name == "rust_crates")
        self.assertEqual(root.scope, "a/Cargo.lock")
        self.assertEqual(root.purl, "")
        self.assertEqual(root.download_location, "NOASSERTION")
        self.assertIn("a/Cargo.lock", root.comment)
        self.assertIn("First-party", root.comment)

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
            f'source = "{_REGISTRY}"\nchecksum = "{"0" * 64}"\n'
        )
        (x,) = gen_sbom.crates_from_cargo_locks([lock])
        self.assertEqual(x.purl, "pkg:cargo/x@1.0.0%2Bbuild.5")


_GIT_A = "git+https://example.com/gamma.git?rev=aaaa"
_GIT_B = "git+https://example.com/gamma.git"

_GRAPH_LOCK = f"""\
version = 4

[[package]]
name = "alpha"
version = "1.0.0"
source = "{_REGISTRY}"
checksum = "{"a" * 64}"
dependencies = [
 "beta 1.0.0",
 "beta 2.0.0",
]

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "alpha",
 "gamma 2.0.0 ({_GIT_A})",
 "gamma 2.0.0 ({_GIT_B})",
 "member",
]

[[package]]
name = "beta"
version = "1.0.0"
source = "{_REGISTRY}"
checksum = "{"b" * 64}"

[[package]]
name = "beta"
version = "2.0.0"
source = "{_REGISTRY}"
checksum = "{"c" * 64}"
dependencies = [
 "delta",
]

[[package]]
name = "delta"
version = "0.3.0"
source = "{_REGISTRY}"
checksum = "{"d" * 64}"

[[package]]
name = "gamma"
version = "2.0.0"
source = "{_GIT_A}#{"1" * 40}"

[[package]]
name = "gamma"
version = "2.0.0"
source = "{_GIT_B}#{"2" * 40}"

[[package]]
name = "member"
version = "0.2.0"
dependencies = [
 "alpha",
]
"""


def _graph(lock=_GRAPH_LOCK, label="w/Cargo.lock"):
    packages = gen_sbom.crates_from_cargo_locks([lock], [label])
    return {p.key: p for p in packages}, packages


def _named(packages, name, version=None):
    found = [p for p in packages if p.name == name and version in (None, p.version)]
    assert len(found) == 1, (name, version, found)
    return found[0]


class DependencyGraphTest(unittest.TestCase):
    def _depends(self, name, version=None, lock=_GRAPH_LOCK):
        by_key, packages = _graph(lock)
        package = _named(packages, name, version)
        return sorted((by_key[k].name, by_key[k].version) for k in package.depends_on)

    def test_a_dependency_with_a_version_names_that_version(self):
        self.assertEqual(self._depends("alpha"), [("beta", "1.0.0"), ("beta", "2.0.0")])

    def test_a_dependency_without_a_version_names_the_only_package(self):
        self.assertEqual(self._depends("beta", "2.0.0"), [("delta", "0.3.0")])

    def test_two_sources_of_one_version_are_told_apart_by_the_source(self):
        by_key, packages = _graph()
        app = _named(packages, "app")
        gammas = [by_key[k] for k in app.depends_on if by_key[k].name == "gamma"]
        self.assertEqual(len(gammas), 2)
        self.assertEqual(
            sorted(g.download_location.rpartition("@")[2] for g in gammas),
            ["1" * 40, "2" * 40],
        )

    def test_the_commit_after_the_hash_is_not_part_of_the_entry(self):
        by_key, packages = _graph()
        app = _named(packages, "app")
        locations = {by_key[k].download_location for k in app.depends_on}
        self.assertIn(f"git+https://example.com/gamma.git@{'1' * 40}", locations)

    def test_the_root_depends_on_its_members_and_the_members_on_their_crates(self):
        self.assertEqual(
            self._depends("app"),
            [
                ("alpha", "1.0.0"),
                ("gamma", "2.0.0"),
                ("gamma", "2.0.0"),
                ("member", "0.2.0"),
            ],
        )
        self.assertEqual(self._depends("member"), [("alpha", "1.0.0")])

    def test_a_crate_without_dependencies_has_none(self):
        self.assertEqual(self._depends("delta"), [])

    def test_a_workspace_member_is_a_first_party_package_of_its_lockfile(self):
        _, packages = _graph(label="w/Cargo.lock")
        for name in ("app", "member"):
            package = _named(packages, name)
            self.assertEqual(package.scope, "w/Cargo.lock")
            self.assertEqual(package.purl, "")
        self.assertEqual(_named(packages, "alpha").scope, "")

    def test_a_dependency_that_no_package_matches_is_an_error(self):
        lock = _GRAPH_LOCK.replace('"member",\n', '"missing",\n')
        with self.assertRaisesRegex(ValueError, "'missing' matches 0 packages"):
            _graph(lock)

    def test_a_dependency_with_a_wrong_version_is_an_error(self):
        lock = _GRAPH_LOCK.replace('"beta 1.0.0"', '"beta 9.9.9"')
        with self.assertRaisesRegex(ValueError, "beta 9.9.9"):
            _graph(lock)

    def test_a_name_that_two_packages_share_is_ambiguous(self):
        lock = _GRAPH_LOCK.replace('"beta 1.0.0"', '"beta"')
        with self.assertRaisesRegex(ValueError, "'beta' matches 2 packages"):
            _graph(lock)

    def test_a_version_that_two_sources_share_is_ambiguous(self):
        lock = _GRAPH_LOCK.replace(f'"gamma 2.0.0 ({_GIT_A})"', '"gamma 2.0.0"')
        with self.assertRaisesRegex(ValueError, "gamma 2.0.0' matches 2 packages"):
            _graph(lock)

    def test_the_error_names_the_lockfile(self):
        lock = _GRAPH_LOCK.replace('"member",\n', '"missing",\n')
        with self.assertRaisesRegex(ValueError, "w/Cargo.lock"):
            _graph(lock)

    def test_a_crate_in_two_lockfiles_depends_on_the_union(self):
        other = _GRAPH_LOCK.replace(
            'dependencies = [\n "beta 1.0.0",\n "beta 2.0.0",\n]\n', ""
        ).replace(
            'name = "delta"\nversion = "0.3.0"',
            'name = "delta"\nversion = "0.3.0"\ndependencies = ["beta 1.0.0"]',
        )
        packages = gen_sbom.crates_from_cargo_locks([_GRAPH_LOCK, other], ["a", "b"])
        by_key = {p.key: p for p in packages}
        alpha = _named(packages, "alpha")
        self.assertEqual(len(alpha.depends_on), 2)
        delta = _named(packages, "delta")
        self.assertEqual([by_key[k].name for k in delta.depends_on], ["beta"])

    def test_a_first_party_name_in_two_lockfiles_stays_two_packages(self):
        packages = gen_sbom.crates_from_cargo_locks(
            [_GRAPH_LOCK, _GRAPH_LOCK], ["one/Cargo.lock", "two/Cargo.lock"]
        )
        self.assertEqual(
            sorted(p.scope for p in packages if p.name == "app"),
            ["one/Cargo.lock", "two/Cargo.lock"],
        )
        self.assertEqual(len([p for p in packages if p.name == "alpha"]), 1)

    def test_lockfiles_without_labels_do_not_depend_on_their_order(self):
        first = gen_sbom.crates_from_cargo_locks([_GRAPH_LOCK, _LOCK_B])
        second = gen_sbom.crates_from_cargo_locks([_LOCK_B, _GRAPH_LOCK])
        self.assertEqual(
            sorted(first, key=lambda p: p.key), sorted(second, key=lambda p: p.key)
        )

    def test_a_malformed_entry_is_an_error(self):
        lock = _GRAPH_LOCK.replace('"member",\n', '"bad entry here now",\n')
        with self.assertRaises(ValueError):
            _graph(lock)


class PackageKeyTest(unittest.TestCase):
    def test_the_key_names_its_parts(self):
        package = gen_sbom.Package(
            "x", "1.2", "pkg:generic/x@1.2", "https://e.com/x", scope="a/Cargo.lock"
        )
        key = package.key
        self.assertIsInstance(key, gen_sbom.PackageKey)
        self.assertEqual(
            (key.name, key.version, key.purl, key.download_location, key.scope),
            ("x", "1.2", "pkg:generic/x@1.2", "https://e.com/x", "a/Cargo.lock"),
        )

    def test_the_key_is_a_tuple_that_sorts_and_hashes_like_one(self):
        key = gen_sbom.Package("x", "1", "p", "d").key
        self.assertEqual(key, ("x", "1", "p", "d", ""))
        self.assertEqual(hash(key), hash(("x", "1", "p", "d", "")))
        later = gen_sbom.Package("y", "1", "p", "d").key
        self.assertEqual(sorted([later, key]), [key, later])

    def test_a_first_party_package_differs_from_a_crate_by_its_lockfile(self):
        a = gen_sbom.Package("x", "1", "", "NOASSERTION", scope="a/Cargo.lock")
        b = gen_sbom.Package("x", "1", "", "NOASSERTION", scope="b/Cargo.lock")
        self.assertNotEqual(a.key, b.key)


class TopLevelTest(unittest.TestCase):
    def _package(self, name, depends_on=()):
        return gen_sbom.Package(
            name,
            "1",
            f"pkg:generic/{name}@1",
            "NOASSERTION",
            depends_on=tuple(depends_on),
        )

    def test_packages_that_nothing_depends_on_are_top_level(self):
        leaf = self._package("leaf")
        mid = self._package("mid", [leaf.key])
        top = self._package("top", [mid.key])
        module = self._package("module")
        result = gen_sbom._top_level([leaf, mid, module, top])
        self.assertEqual([p.name for p in result], ["module", "top"])

    def test_a_package_that_two_packages_share_is_not_top_level(self):
        shared = self._package("shared")
        a = self._package("a", [shared.key])
        b = self._package("b", [shared.key])
        result = gen_sbom._top_level([a, b, shared])
        self.assertEqual([p.name for p in result], ["a", "b"])

    def test_packages_that_only_depend_on_each_other_stay_reachable(self):
        a = self._package("a")
        b = self._package("b")
        a = dataclasses.replace(a, depends_on=(b.key,))
        b = dataclasses.replace(b, depends_on=(a.key,))
        lone = self._package("lone")
        result = gen_sbom._top_level([a, b, lone])
        self.assertEqual([p.name for p in result], ["lone", "a"])

    def test_no_packages_have_no_top_level(self):
        self.assertEqual(gen_sbom._top_level([]), [])


class CollectGraphTest(unittest.TestCase):
    def test_a_dependency_on_an_unknown_package_is_an_error(self):
        bogus = gen_sbom.Package(
            "x",
            "1",
            "pkg:generic/x@1",
            "NOASSERTION",
            depends_on=(gen_sbom.PackageKey("nothing", "0", "p", "d", ""),),
        )
        with self.assertRaisesRegex(ValueError, "x depends on unknown packages"):
            gen_sbom.collect_packages([_LOCK_A], _MODULE_LOCK, [bogus])

    def test_a_pin_and_a_crate_with_one_identity_keep_the_crate_edges(self):
        crates = gen_sbom.crates_from_cargo_locks([_GRAPH_LOCK], ["w"])
        alpha = _named(crates, "alpha")
        pin = dataclasses.replace(alpha, depends_on=(), comment="pinned too")
        packages = gen_sbom.collect_packages([_GRAPH_LOCK], _MODULE_LOCK, [pin])
        self.assertEqual(len(_named(packages, "alpha").depends_on), 2)

    def test_labels_name_the_first_party_packages(self):
        packages = gen_sbom.collect_packages(
            [_GRAPH_LOCK], _MODULE_LOCK, None, None, ["third_party/x/Cargo.lock"]
        )
        self.assertEqual(_named(packages, "app").scope, "third_party/x/Cargo.lock")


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

    def test_creators_name_the_organization_and_the_tool_version(self):
        self.assertEqual(
            self._document()["creationInfo"]["creators"],
            [
                "Organization: OpenPRoT",
                f"Tool: openprot-gen-sbom-{gen_sbom.TOOL_VERSION}",
            ],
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


class SpdxGraphTest(unittest.TestCase):
    def _document(self, locks=(_GRAPH_LOCK,), labels=("w/Cargo.lock",)):
        packages = gen_sbom.collect_packages(
            list(locks), _MODULE_LOCK, None, None, list(labels)
        )
        return gen_sbom.build_spdx(
            "openprot", _COMMIT, "2026-12-11T15:00:00Z", packages
        )

    def _ids(self, doc):
        return {(p["name"], p["versionInfo"]): p["SPDXID"] for p in doc["packages"]}

    def _depends(self, doc, name, version):
        ids = self._ids(doc)
        by_id = {v: k for k, v in ids.items()}
        return sorted(
            by_id[r["relatedSpdxElement"]]
            for r in doc["relationships"]
            if r["relationshipType"] == "DEPENDS_ON"
            and r["spdxElementId"] == ids[(name, version)]
        )

    def test_the_root_depends_on_the_first_party_packages_and_the_modules_only(self):
        doc = self._document()
        names = {
            name
            for name, _ in self._depends(
                doc, "openprot", doc["packages"][0]["versionInfo"]
            )
        }
        self.assertEqual(names, {"app", "rules_rust", "bazel_skylib"})

    def test_a_crate_depends_on_the_crates_of_its_lockfile_entry(self):
        doc = self._document()
        self.assertEqual(
            self._depends(doc, "alpha", "1.0.0"), [("beta", "1.0.0"), ("beta", "2.0.0")]
        )
        self.assertEqual(self._depends(doc, "beta", "1.0.0"), [])

    def test_every_package_is_reachable_from_the_root(self):
        doc = self._document()
        edges = {}
        for r in doc["relationships"]:
            if r["relationshipType"] == "DEPENDS_ON":
                edges.setdefault(r["spdxElementId"], []).append(r["relatedSpdxElement"])
        reached, stack = set(), ["SPDXRef-RootPackage"]
        while stack:
            node = stack.pop()
            if node not in reached:
                reached.add(node)
                stack.extend(edges.get(node, []))
        self.assertEqual(reached, {p["SPDXID"] for p in doc["packages"]})

    def test_every_relationship_names_a_package_of_the_document(self):
        doc = self._document()
        ids = {p["SPDXID"] for p in doc["packages"]} | {"SPDXRef-DOCUMENT"}
        for r in doc["relationships"]:
            self.assertIn(r["spdxElementId"], ids)
            self.assertIn(r["relatedSpdxElement"], ids)

    def test_no_relationship_is_listed_twice(self):
        relationships = [
            (r["spdxElementId"], r["relationshipType"], r["relatedSpdxElement"])
            for r in self._document()["relationships"]
        ]
        self.assertEqual(len(relationships), len(set(relationships)))

    def test_a_first_party_package_has_no_purl_and_names_its_supplier(self):
        packages = {p["name"]: p for p in self._document()["packages"]}
        self.assertNotIn("externalRefs", packages["app"])
        self.assertEqual(packages["app"]["supplier"], "Organization: OpenPRoT")
        self.assertIn("w/Cargo.lock", packages["app"]["comment"])
        self.assertIn("externalRefs", packages["alpha"])
        self.assertEqual(packages["alpha"]["supplier"], "Organization: crates.io")

    def test_the_document_does_not_depend_on_the_order_of_the_lockfiles(self):
        first = self._document((_GRAPH_LOCK, _LOCK_B), ("a/Cargo.lock", "b/Cargo.lock"))
        second = self._document(
            (_LOCK_B, _GRAPH_LOCK), ("b/Cargo.lock", "a/Cargo.lock")
        )
        self.assertEqual(
            json.dumps(first, sort_keys=True), json.dumps(second, sort_keys=True)
        )

    def test_a_crate_that_two_lockfiles_share_is_related_once_each_way(self):
        doc = self._document(
            (_GRAPH_LOCK, _GRAPH_LOCK), ("one/Cargo.lock", "two/Cargo.lock")
        )
        ids = [p["SPDXID"] for p in doc["packages"] if p["name"] == "app"]
        self.assertEqual(len(ids), 2)
        alpha = [p for p in doc["packages"] if p["name"] == "alpha"]
        self.assertEqual(len(alpha), 1)
        into_alpha = [
            r
            for r in doc["relationships"]
            if r["relatedSpdxElement"] == alpha[0]["SPDXID"]
        ]
        self.assertEqual(len(into_alpha), 4)  # the app and the member of each lockfile


def _package_at(location, scope="", name="x"):
    return gen_sbom.Package(name, "1", "pkg:generic/x@1", location, scope=scope)


class SupplierTest(unittest.TestCase):
    def _supplier(self, location, **kwargs):
        return gen_sbom.supplier(_package_at(location, **kwargs))

    def test_registries_supply_their_packages(self):
        cases = {
            "https://crates.io/api/v1/crates/serde/1.0.0/download": "crates.io",
            "https://static.crates.io/crates/serde/1.0.0/download": "crates.io",
            "https://bcr.bazel.build/modules/rules_rust/0.70.0/": "Bazel Central Registry",
            "https://pypi.org/project/hjson/3.1.0/": "PyPI",
            "https://files.pythonhosted.org/packages/x/hjson.tar.gz": "PyPI",
        }
        for location, organization in cases.items():
            with self.subTest(location=location):
                self.assertEqual(
                    self._supplier(location), f"Organization: {organization}"
                )

    def test_a_github_repository_is_supplied_by_its_owner(self):
        cases = {
            "git+https://github.com/CodeConstruct/mctp-rs.git@"
            + "a" * 40: "CodeConstruct",
            "git+https://github.com/chipsalliance/caliptra-sw@"
            + "b" * 40: "chipsalliance",
            "https://github.com/lowRISC/qemu/releases/download/v1/q.tar.gz": "lowRISC",
            "https://raw.githubusercontent.com/chipsalliance/x/abc/f.hjson": "chipsalliance",
            "git+ssh://git@github.com/AspeedTech-BMC/ast1060-pac.git@"
            + "c" * 40: "AspeedTech-BMC",
        }
        for location, owner in cases.items():
            with self.subTest(location=location):
                self.assertEqual(self._supplier(location), f"Organization: {owner}")

    def test_a_googlesource_host_is_supplied_by_its_project(self):
        location = "git+https://pigweed.googlesource.com/pigweed/pigweed@" + "d" * 40
        self.assertEqual(self._supplier(location), "Organization: pigweed")

    def test_the_host_is_compared_in_lower_case(self):
        self.assertEqual(
            self._supplier("https://CRATES.IO/api/v1/crates/x/1/download"),
            "Organization: crates.io",
        )

    def test_an_unknown_host_is_noassertion(self):
        for location in (
            "https://storage.googleapis.com/bucket/a/b.pdi",
            "https://example.com/org/repo.tar.gz",
            "git+https://gitlab.com/org/repo.git@" + "e" * 40,
        ):
            with self.subTest(location=location):
                self.assertEqual(self._supplier(location), "NOASSERTION")

    def test_the_caliptra_bitstream_bucket_is_supplied_by_chipsalliance(self):
        location = (
            "https://storage.googleapis.com/caliptra-github-ci-bitstreams/v1/"
            "a2cd177353b7f06170766f367743b98c900b1d7b/runtime_a2cd177.pdi"
        )
        self.assertEqual(self._supplier(location), "Organization: chipsalliance")

    def test_only_the_bucket_on_the_list_is_trusted(self):
        for location in (
            "https://storage.googleapis.com/caliptra-github-ci-bitstreams-other/a.pdi",
            "https://storage.googleapis.com/other/caliptra-github-ci-bitstreams/a.pdi",
            "https://example.com/caliptra-github-ci-bitstreams/a.pdi",
            "https://storage.googleapis.com/",
        ):
            with self.subTest(location=location):
                self.assertEqual(self._supplier(location), "NOASSERTION")

    def test_every_bucket_on_the_list_names_an_organization(self):
        for (host, bucket), owner in gen_sbom._BUCKET_SUPPLIERS.items():
            with self.subTest(bucket=bucket):
                self.assertTrue(host and bucket and owner)
                self.assertNotIn("/", bucket)

    def test_a_download_location_that_is_not_a_url_is_noassertion(self):
        for location in ("NOASSERTION", "NONE", ""):
            with self.subTest(location=location):
                self.assertEqual(self._supplier(location), "NOASSERTION")

    def test_a_github_url_without_an_owner_is_noassertion(self):
        self.assertEqual(self._supplier("https://github.com/"), "NOASSERTION")

    def test_a_first_party_package_is_supplied_by_this_project(self):
        self.assertEqual(
            self._supplier("NOASSERTION", scope="a/Cargo.lock"),
            "Organization: OpenPRoT",
        )

    def test_the_supplier_names_an_organization_in_the_spdx_form(self):
        self.assertRegex(
            self._supplier("https://github.com/o/r.git"), r"^Organization: \S"
        )


class NtiaElementsTest(unittest.TestCase):
    """The minimum elements that the NTIA names, checked on the document."""

    def _document(self):
        packages = gen_sbom.collect_packages(
            [_GRAPH_LOCK, _LOCK_A],
            _MODULE_LOCK,
            None,
            None,
            ["w/Cargo.lock", "a/Cargo.lock"],
        )
        return gen_sbom.build_spdx(
            "openprot", _COMMIT, "2026-12-11T15:00:00Z", packages
        )

    def test_every_package_has_a_name_a_version_and_a_supplier(self):
        for package in self._document()["packages"]:
            with self.subTest(package=package["name"]):
                self.assertTrue(package["name"])
                self.assertTrue(package["versionInfo"])
                self.assertRegex(
                    package["supplier"], r"^(Organization: \S.*|NOASSERTION)$"
                )

    def test_every_package_but_the_first_party_ones_has_a_unique_identifier(self):
        for package in self._document()["packages"]:
            if package["supplier"] == "Organization: OpenPRoT":
                continue
            with self.subTest(package=package["name"]):
                refs = package["externalRefs"]
                self.assertTrue(any(r["referenceType"] == "purl" for r in refs))

    def test_the_document_names_its_author_and_when_it_was_made(self):
        info = self._document()["creationInfo"]
        self.assertRegex(info["created"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        self.assertTrue(any(c.startswith("Organization: ") for c in info["creators"]))

    def test_the_dependencies_are_related(self):
        relationships = self._document()["relationships"]
        self.assertTrue(
            any(r["relationshipType"] == "DEPENDS_ON" for r in relationships)
        )

    def test_a_crate_is_supplied_by_its_registry_and_a_git_crate_by_its_owner(self):
        suppliers = {
            (p["name"], p["downloadLocation"].split("@")[0]): p["supplier"]
            for p in self._document()["packages"]
        }
        self.assertEqual(
            suppliers[
                ("bitflags", "https://crates.io/api/v1/crates/bitflags/2.9.1/download")
            ],
            "Organization: crates.io",
        )
        self.assertEqual(
            suppliers[("mctp", "git+https://github.com/CodeConstruct/mctp-rs.git")],
            "Organization: CodeConstruct",
        )


def _crate(name, sha, dependencies=()):
    deps = "".join(f' "{d}",\n' for d in dependencies)
    return f"""
[[package]]
name = "{name}"
version = "1.0.0"
source = "{_REGISTRY}"
checksum = "{sha * 64}"
dependencies = [
{deps}]
"""


_FW_LOCK = (
    'version = 4\n\n[[package]]\nname = "fw-root"\nversion = "0.1.0"\n'
    'dependencies = [\n "deep",\n "fw-only",\n "gitcrate",\n "shared",\n]\n'
    + _crate("deep", "1")
    + _crate("fw-only", "2", ["deep"])
    + _crate("shared", "3")
    + f'\n[[package]]\nname = "gitcrate"\nversion = "0.1.0"\nsource = "{_GIT_A}#{"4" * 40}"\n'
)
_TOOL_LOCK = (
    'version = 4\n\n[[package]]\nname = "tool-root"\nversion = "0.1.0"\n'
    'dependencies = [\n "shared",\n "tool-only",\n]\n'
    + _crate("shared", "3")
    + _crate("tool-only", "5")
)
_ROLES = {
    "fw/Cargo.lock": gen_sbom.LockfileRole("firmware", "A fixture."),
    "tool/Cargo.lock": gen_sbom.LockfileRole("development tool", "A fixture."),
}
_LABELS = ["fw/Cargo.lock", "tool/Cargo.lock"]


def _tagged(roles=None, locks=(_FW_LOCK, _TOOL_LOCK), labels=_LABELS):
    return gen_sbom.collect_packages(
        list(locks), _MODULE_LOCK, None, None, list(labels), roles
    )


class LockfileRolesTest(unittest.TestCase):
    def test_a_lockfile_with_a_role_passes(self):
        gen_sbom.check_lockfile_roles(_LABELS, _ROLES)

    def test_a_lockfile_without_a_role_is_an_error(self):
        with self.assertRaisesRegex(ValueError, r"no role.*new/Cargo.lock"):
            gen_sbom.check_lockfile_roles(_LABELS + ["new/Cargo.lock"], _ROLES)

    def test_a_role_for_a_lockfile_that_is_not_passed_is_an_error(self):
        with self.assertRaisesRegex(ValueError, r"not passed.*tool/Cargo.lock"):
            gen_sbom.check_lockfile_roles(["fw/Cargo.lock"], _ROLES)

    def test_both_problems_are_reported_and_the_fix_is_named(self):
        with self.assertRaises(ValueError) as raised:
            gen_sbom.check_lockfile_roles(["fw/Cargo.lock", "new/Cargo.lock"], _ROLES)
        message = str(raised.exception)
        self.assertIn("new/Cargo.lock", message)
        self.assertIn("tool/Cargo.lock", message)
        self.assertIn("_LOCKFILE_ROLES", message)

    def test_the_roles_of_the_repository_are_well_formed(self):
        kinds = {"firmware", "mixed", "build tool", "development tool"}
        for label, role in gen_sbom._LOCKFILE_ROLES.items():
            with self.subTest(label=label):
                self.assertTrue(label.endswith("Cargo.lock"))
                self.assertIn(role.kind, kinds)
                self.assertGreater(len(role.reason), 20)
        self.assertLessEqual(
            set(gen_sbom._TOOL_RELATIONSHIPS), kinds - {"firmware", "mixed"}
        )

    def test_first_party_packages_carry_the_role_of_their_lockfile(self):
        packages = gen_sbom.crates_from_cargo_locks(
            [_FW_LOCK], ["fw/Cargo.lock"], _ROLES
        )
        root = next(p for p in packages if p.name == "fw-root")
        self.assertEqual(root.role, "firmware")

    def test_a_lockfile_without_a_role_gives_first_party_packages_none(self):
        packages = gen_sbom.crates_from_cargo_locks([_FW_LOCK], ["fw/Cargo.lock"], {})
        self.assertEqual({p.role for p in packages}, {""})


class OriginTagsTest(unittest.TestCase):
    def _comment(self, name, packages=None):
        packages = packages or _tagged(_ROLES)
        return next(p for p in packages if p.name == name).comment

    def test_a_crate_says_which_lockfile_lists_it(self):
        self.assertEqual(
            self._comment("fw-only"), "Listed by fw/Cargo.lock (firmware)."
        )

    def test_a_crate_that_only_tool_lockfiles_list_is_marked(self):
        self.assertEqual(
            self._comment("tool-only"),
            "Listed by tool/Cargo.lock (development tool). "
            "Only lockfiles for tools list it.",
        )

    def test_a_crate_in_both_is_not_marked_as_a_tool_crate(self):
        comment = self._comment("shared")
        self.assertEqual(
            comment,
            "Listed by fw/Cargo.lock (firmware), tool/Cargo.lock (development tool).",
        )

    def test_a_crate_that_a_dependency_reaches_is_listed_by_the_lockfile(self):
        self.assertEqual(self._comment("deep"), "Listed by fw/Cargo.lock (firmware).")

    def test_a_crate_that_only_a_mixed_lockfile_lists_is_not_marked(self):
        roles = dict(_ROLES, **{"tool/Cargo.lock": gen_sbom.LockfileRole("mixed", "x")})
        self.assertEqual(
            self._comment("tool-only", _tagged(roles)),
            "Listed by tool/Cargo.lock (mixed).",
        )

    def test_the_note_is_added_to_the_existing_comment(self):
        comment = self._comment("gitcrate")
        self.assertTrue(comment.startswith("Fetched from git: "))
        self.assertTrue(comment.endswith("Listed by fw/Cargo.lock (firmware)."))

    def test_a_first_party_package_says_the_role_of_its_lockfile(self):
        comment = self._comment("tool-root")
        self.assertIn("First-party package of the Cargo workspace", comment)
        self.assertTrue(comment.endswith("Role of the lockfile: development tool."))

    def test_modules_are_not_tagged(self):
        packages = _tagged(_ROLES)
        plain = _tagged()
        self.assertEqual(
            next(p for p in packages if p.name == "rules_rust"),
            next(p for p in plain if p.name == "rules_rust"),
        )

    def test_without_roles_no_comment_changes(self):
        packages = _tagged()
        self.assertIsNone(self._comment("fw-only", packages))
        self.assertNotIn("Listed by", self._comment("gitcrate", packages))

    def test_the_tags_do_not_depend_on_the_order_of_the_lockfiles(self):
        first = _tagged(_ROLES)
        second = _tagged(_ROLES, (_TOOL_LOCK, _FW_LOCK), _LABELS[::-1])
        self.assertEqual(first, second)

    def test_the_tags_leave_the_graph_as_it_was(self):
        tagged = {p.key: p.depends_on for p in _tagged(_ROLES)}
        plain = {p.key: p.depends_on for p in _tagged()}
        self.assertEqual(tagged, plain)


class ToolRelationshipTest(unittest.TestCase):
    def _document(self, roles):
        return gen_sbom.build_spdx(
            "openprot", _COMMIT, "2026-12-11T15:00:00Z", _tagged(roles)
        )

    def _relationships(self, doc, name):
        ids = {p["name"]: p["SPDXID"] for p in doc["packages"]}
        return [
            r["relationshipType"]
            for r in doc["relationships"]
            if {r["spdxElementId"], r["relatedSpdxElement"]}
            == {ids[name], "SPDXRef-RootPackage"}
        ]

    def test_the_root_of_a_firmware_lockfile_is_a_dependency(self):
        self.assertEqual(
            self._relationships(self._document(_ROLES), "fw-root"), ["DEPENDS_ON"]
        )

    def test_the_root_of_a_development_tool_lockfile_is_a_tool_of_the_root(self):
        doc = self._document(_ROLES)
        self.assertEqual(self._relationships(doc, "tool-root"), ["DEV_TOOL_OF"])
        ids = {p["name"]: p["SPDXID"] for p in doc["packages"]}
        self.assertIn(
            {
                "spdxElementId": ids["tool-root"],
                "relationshipType": "DEV_TOOL_OF",
                "relatedSpdxElement": "SPDXRef-RootPackage",
            },
            doc["relationships"],
        )

    def test_a_build_tool_lockfile_gives_build_tool_of(self):
        roles = dict(
            _ROLES, **{"tool/Cargo.lock": gen_sbom.LockfileRole("build tool", "x")}
        )
        self.assertEqual(
            self._relationships(self._document(roles), "tool-root"), ["BUILD_TOOL_OF"]
        )

    def test_a_mixed_lockfile_is_a_dependency(self):
        roles = dict(_ROLES, **{"tool/Cargo.lock": gen_sbom.LockfileRole("mixed", "x")})
        self.assertEqual(
            self._relationships(self._document(roles), "tool-root"), ["DEPENDS_ON"]
        )

    def test_without_roles_every_root_is_a_dependency(self):
        doc = self._document(None)
        for name in ("fw-root", "tool-root"):
            self.assertEqual(self._relationships(doc, name), ["DEPENDS_ON"])

    def test_the_crates_of_a_tool_still_depend_on_each_other(self):
        doc = self._document(_ROLES)
        ids = {p["name"]: p["SPDXID"] for p in doc["packages"]}
        self.assertIn(
            {
                "spdxElementId": ids["tool-root"],
                "relationshipType": "DEPENDS_ON",
                "relatedSpdxElement": ids["tool-only"],
            },
            doc["relationships"],
        )

    def test_every_relationship_names_a_package_of_the_document(self):
        doc = self._document(_ROLES)
        ids = {p["SPDXID"] for p in doc["packages"]} | {"SPDXRef-DOCUMENT"}
        for r in doc["relationships"]:
            self.assertIn(r["spdxElementId"], ids)
            self.assertIn(r["relatedSpdxElement"], ids)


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


_PIGWEED_PATCH = "third_party/pigweed/channel_respond_after_read.patch"
_MCU_PATCH = "third_party/caliptra/caliptra-mcu-sw/emulator_i3c_recovery_fifo.patch"
_SW_PATCH = "third_party/caliptra/caliptra-sw/caliptra_sw_rustcrypto.patch"
_DEVBUNDLE_INTEGRITY = "sha256-LGKvET6WY+P4kwrZMSnkBrkqxS1f/ES/rmkPBQmfnwg="
_DEVBUNDLE_SHA256 = base64.b64decode(_DEVBUNDLE_INTEGRITY[len("sha256-") :]).hex()

_MODULE_BAZEL = f"""\
# Comment with (unbalanced parentheses
git_override(
    module_name = "pigweed",
    commit = "4b642c8c361dda7a3cc0cfe384d17287d8cbe05b",
    patch_strip = 1,
    patches = [
        "//third_party/pigweed:channel_respond_after_read.patch",
    ],
    remote = "https://pigweed.googlesource.com/pigweed/pigweed",
)

git_override(
    module_name = "ureg",
    commit = "4762ed5eef323a4267720a6b6da287c88738f901",
    remote = "https://github.com/chipsalliance/caliptra-ureg",
)

archive_override(
    module_name = "opentitan_devbundle",
    integrity = "{_DEVBUNDLE_INTEGRITY}",
    url = "https://github.com/lowRISC/opentitan/releases/download/devbundle-2026-06-02-1/devbundle.tar.xz",
)

http_file = use_repo_rule("@bazel_tools//tools/build_defs/repo:http.bzl", "http_file")

http_file(
    name = "caliptra_fpga_bitstream",
    downloaded_file_path = "caliptra-bitstream.pdi",
    sha256 = "bb4892661af8769104694e5bd307a993264460a286437e0d8bc3b2f1de60173d",
    urls = ["https://storage.googleapis.com/caliptra-github-ci-bitstreams/v1/a2cd177353b7f06170766f367743b98c900b1d7b/runtime_a2cd177.pdi"],
)

http_file(
    name = "caliptra_ss_otp_ctrl_mmap",
    sha256 = "1c9dad8e3bf3b114ac55a81abcd692076f48c0c91a9519972725c1d284ecb033",
    urls = ["https://raw.githubusercontent.com/chipsalliance/caliptra-ss/726db5ba926ec523f72962d8703d605fdd479ec9/src/fuse_ctrl/data/otp_ctrl_mmap.hjson"],
)
"""

_PAC_BZL = """\
load("@bazel_tools//tools/build_defs/repo:git.bzl", "git_repository")
load("@bazel_tools//tools/build_defs/repo:http.bzl", "http_archive")

def _impl(module_ctx):
    http_archive(
        name = "vcell",
        urls = ["https://crates.io/api/v1/crates/vcell/0.1.2/download"],
        sha256 = "876e32dcadfe563a4289e994f7cb391197f362b6315dc45e8ba4aa6f564a4b3c",
    )

    git_repository(
        name = "ast1060_pac",
        remote = "https://github.com/AspeedTech-BMC/ast1060-pac.git",
        commit = "35ce8190e9b40deff918300b69d23079ca15a3f4",
    )
"""

_CALIPTRA_EXTENSIONS = """\
def _caliptra_repos_impl(module_ctx):
    git_repository(
        name = "caliptra_mcu_sw",
        commit = CALIPTRA_VERSIONS["caliptra_mcu_sw"],
        remote = "https://github.com/chipsalliance/caliptra-mcu-sw",
        patches = [
            # Lets a host test fill and drain the FIFO (see //product/x)
            "//third_party/caliptra/caliptra-mcu-sw:emulator_i3c_recovery_fifo.patch",
        ],
    )
    git_repository(
        name = "caliptra_sw",
        commit = CALIPTRA_VERSIONS["caliptra_sw"],
        remote = "https://github.com/chipsalliance/caliptra-sw",
        patches = [
            "//third_party/caliptra/caliptra-sw:caliptra_sw_rustcrypto.patch",
        ],
    )
"""

_CALIPTRA_VERSIONS = """\
CALIPTRA_VERSIONS = {
    "caliptra_cfi": "72c75dc70cde4120a9ce149d4f5cb21621399958",
    "caliptra_dpe": "f2b7121b69aa2bd05e69cee57f7a6993a07e5fef",
    "caliptra_mcu_sw": "47d6c1bda2389583ff514eb5990233b3c89b6812",
    "caliptra_sw": "757b7445b18483d624612f03b195cbff2b415963",
    "release_tag": "",
    "ureg": "4762ed5eef323a4267720a6b6da287c88738f901",
}
"""

_HSM_BZL = """\
def _hsm_repos():
    http_archive(
        name = "cloud_kms_hsm",
        url = "https://github.com/GoogleCloudPlatform/kms-integrations/releases/download/pkcs11-v1.8/libkmsp11-1.8-linux-amd64.tar.gz",
        sha256 = "3b932f22a8abb631442c3276e9c309554c81855526b74fbc9edaddcb57a557f7",
    )
"""

_QEMU_BZL = """\
def _qemu_opentitan_repos():
    QEMU_VERSION = "v10.2.0-2026-06-14"

    url = "/".join([
        "https://github.com/lowRISC/qemu/releases/download",
        QEMU_VERSION,
        "qemu-ot-earlgrey-{}-x86_64-unknown-linux-gnu.tar.gz".format(QEMU_VERSION),
    ])

    http_archive(
        name = "qemu_opentitan_src",
        url = url,
        sha256 = "0162acd6a5d262669910592304cd7771a4b4944889305357a22dcf10706dab36",
        patch_cmds = ["touch {}".format(_ARCHIVE_MARKER_FILE)],
    )
"""

_REQUIREMENTS = """\
#    pip-compile --generate-hashes --output-file=requirements.txt requirements.in
#
hjson==3.1.0 \\
    --hash=sha256:55af475a27cf83a7969c808399d7bccdec8fb836a07ddbd574587593b9cdcf75 \\
    --hash=sha256:65713cdcf13214fb554eb8b4ef803419733f4f5e551047c9b711098ab7186b89
    # via -r requirements.in
pyelftools==0.29 \\
    --hash=sha256:519f38cf412f073b2d7393aa4682b0190fa901f7c3fa0bff2b82d537690c7fc1
    # via -r requirements.in
"""

_VENDORED_MD = """\
# Vendored RTL Constants

**Upstream commit:** `76d47da22f2310207ae72224f3835969f5a6d274`
"""

_ASPEED_SDK_BZL = """\
def _aspeed_sdk_repos():
    http_archive(
        name = "aspeed_sdk_ast2600",
        url = "https://github.com/AspeedTech-BMC/openbmc/releases/download/v11.01/ast2600-default-image.tar.gz",
        sha256 = "3c5b4d4ccf27b0d208a073f98426db54cd751b96143180cd15df1a83978f832c",
    )
"""

_REPO_FILES = {
    "MODULE.bazel": _MODULE_BAZEL,
    "third_party/ast1060_pac.bzl": _PAC_BZL,
    "third_party/caliptra/extensions.bzl": _CALIPTRA_EXTENSIONS,
    "third_party/caliptra/versions.bzl": _CALIPTRA_VERSIONS,
    "third_party/aspeed_sdk/extensions.bzl": _ASPEED_SDK_BZL,
    "third_party/hsm/extensions.bzl": _HSM_BZL,
    "third_party/qemu/extensions.bzl": _QEMU_BZL,
    "third_party/qemu/requirements.txt": _REQUIREMENTS,
    "third_party/opentitan_rtl/VENDORED_FROM.md": _VENDORED_MD,
    _PIGWEED_PATCH: "pigweed patch",
    _MCU_PATCH: "mcu patch",
    _SW_PATCH: "sw patch",
}


# What check_fetch_calls should find in _REPO_FILES. Tests swap it in for the
# table of the real repository.
_FIXTURE_FETCH_CALLS = {
    "MODULE.bazel": {
        "archive_override": 1,
        "git_override": 2,
        "http_file": 3,
        "use_repo_rule": 1,
    },
    "third_party/ast1060_pac.bzl": {"git_repository": 1, "http_archive": 1},
    "third_party/caliptra/extensions.bzl": {"git_repository": 2},
    "third_party/aspeed_sdk/extensions.bzl": {"http_archive": 1},
    "third_party/hsm/extensions.bzl": {"http_archive": 1},
    "third_party/qemu/extensions.bzl": {"http_archive": 1},
}


# The roles of the lockfiles that the git checkout tests create.
_FIXTURE_ROLES = {
    "a/Cargo.lock": gen_sbom.LockfileRole("firmware", "A fixture."),
    "b/Cargo.lock": gen_sbom.LockfileRole("development tool", "A fixture."),
}


def _use_fixture_fetch_calls(test: unittest.TestCase) -> None:
    for name, value in (
        ("_KNOWN_FETCH_CALLS", _FIXTURE_FETCH_CALLS),
        ("_LOCKFILE_ROLES", _FIXTURE_ROLES),
    ):
        patcher = mock.patch.object(gen_sbom, name, value)
        patcher.start()
        test.addCleanup(patcher.stop)


def _sha256(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()


def _write_repo(root: Path, files=_REPO_FILES) -> None:
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


def _by_name(packages):
    return {p.name: p for p in packages}


class CallBodiesTest(unittest.TestCase):
    def test_nested_parentheses_comments_and_strings_do_not_end_a_call(self):
        text = (
            "other(1)\n"
            "rule(\n"
            '    a = "x)y",  # ) in a comment\n'
            '    b = fn("z", (1, 2)),\n'
            ")\n"
        )
        (body,) = gen_sbom._call_bodies(text, "rule")
        self.assertIn('b = fn("z", (1, 2))', body)

    def test_comment_lines_and_other_names_are_not_calls(self):
        text = '# rule(a = "x")\nmy_rule(a = "y")\nrule = 1\n'
        self.assertEqual(gen_sbom._call_bodies(text, "rule"), [])

    def test_unbalanced_call_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "unbalanced"):
            gen_sbom._call_bodies('rule(a = "x"', "rule")


class ModulePinsTest(unittest.TestCase):
    def _pins(self, root=None):
        return _by_name(gen_sbom.module_pins(_MODULE_BAZEL, root))

    def test_git_overrides(self):
        pins = self._pins()
        pigweed, ureg = pins["pigweed"], pins["ureg"]
        self.assertEqual(
            pigweed.download_location,
            "git+https://pigweed.googlesource.com/pigweed/pigweed"
            "@4b642c8c361dda7a3cc0cfe384d17287d8cbe05b",
        )
        self.assertEqual(
            pigweed.purl, "pkg:generic/pigweed@4b642c8c361dda7a3cc0cfe384d17287d8cbe05b"
        )
        self.assertEqual(
            ureg.purl,
            "pkg:github/chipsalliance/caliptra-ureg"
            "@4762ed5eef323a4267720a6b6da287c88738f901",
        )
        self.assertIsNone(ureg.comment)

    def test_patch_hashes_come_from_the_patch_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            _write_repo(Path(tmp))
            pigweed = self._pins(Path(tmp))["pigweed"]
        self.assertIn(_PIGWEED_PATCH, pigweed.comment)
        self.assertIn(_sha256("pigweed patch"), pigweed.comment)

    def test_patch_hash_is_unknown_without_a_repo_root(self):
        self.assertIn("sha256 unknown", self._pins()["pigweed"].comment)

    def test_archive_override_decodes_the_integrity_hash(self):
        devbundle = self._pins()["opentitan-devbundle"]
        self.assertEqual(devbundle.sha256, _DEVBUNDLE_SHA256)
        self.assertEqual(devbundle.version, "devbundle-2026-06-02-1")
        self.assertTrue(devbundle.download_location.endswith("devbundle.tar.xz"))

    def test_other_integrity_algorithms_are_an_error(self):
        text = (
            'archive_override(module_name = "m", integrity = "sha512-AA==", url = "u")'
        )
        with self.assertRaisesRegex(ValueError, "unsupported integrity"):
            gen_sbom.module_pins(text, None)

    def test_http_files_are_versioned_by_the_commit_in_the_url(self):
        pins = self._pins()
        bitstream = pins["caliptra_fpga_bitstream"]
        self.assertEqual(bitstream.version, "a2cd177353b7f06170766f367743b98c900b1d7b")
        self.assertTrue(bitstream.sha256.startswith("bb489266"))
        mmap = pins["caliptra_ss_otp_ctrl_mmap"]
        self.assertEqual(mmap.version, "726db5ba926ec523f72962d8703d605fdd479ec9")

    def test_missing_field_is_an_error(self):
        text = 'git_override(module_name = "x", remote = "https://example.com/x")'
        with self.assertRaisesRegex(ValueError, "commit"):
            gen_sbom.module_pins(text, None)

    def test_http_file_without_urls_is_an_error(self):
        text = f'http_file(name = "x", sha256 = "{"0" * 64}")'
        with self.assertRaisesRegex(ValueError, "no urls"):
            gen_sbom.module_pins(text, None)


_MDBOOK_PATCH = "third_party/rules_rust_mdbook/psm_no_undef.patch"
_SECOND_PATCH = "third_party/rules_rust_mdbook/second.patch"
_PATCH_OVERRIDE = """\
single_version_override(
    module_name = "rules_rust",
    patch_strip = 1,
    patches = [
        "//third_party/rules_rust_mdbook:psm_no_undef.patch",
    ],
)
"""


class ModulePatchesTest(unittest.TestCase):
    def _patches(self, text, files=None):
        with tempfile.TemporaryDirectory() as tmp:
            _write_repo(Path(tmp), files or {_MDBOOK_PATCH: "patch text"})
            return gen_sbom.module_patches(text, Path(tmp))

    def test_the_patch_files_are_named_and_hashed(self):
        version, comment = self._patches(_PATCH_OVERRIDE)["rules_rust"]
        self.assertIsNone(version)
        self.assertEqual(
            comment,
            f"Local patches applied: {_MDBOOK_PATCH} (sha256 {_sha256('patch text')})",
        )

    def test_several_patches_are_listed_in_order(self):
        text = _PATCH_OVERRIDE.replace(
            '        "//third_party/rules_rust_mdbook:psm_no_undef.patch",\n',
            '        "//third_party/rules_rust_mdbook:psm_no_undef.patch",\n'
            '        "//third_party/rules_rust_mdbook:second.patch",\n',
        )
        files = {_MDBOOK_PATCH: "one", _SECOND_PATCH: "two"}
        _, comment = self._patches(text, files)["rules_rust"]
        self.assertLess(comment.index(_MDBOOK_PATCH), comment.index(_SECOND_PATCH))
        self.assertIn(_sha256("two"), comment)

    def test_the_version_of_the_override_is_kept(self):
        text = _PATCH_OVERRIDE.replace(
            'module_name = "rules_rust",',
            'module_name = "rules_rust", version = "0.70.0",',
        )
        self.assertEqual(self._patches(text)["rules_rust"][0], "0.70.0")

    def test_the_hash_is_unknown_without_a_repo_root(self):
        _, comment = gen_sbom.module_patches(_PATCH_OVERRIDE, None)["rules_rust"]
        self.assertIn("sha256 unknown", comment)

    def test_an_override_without_patches_records_nothing(self):
        text = (
            'single_version_override(module_name = "rules_rust", version = "0.70.0")\n'
        )
        self.assertEqual(self._patches(text), {})

    def test_other_overrides_and_comments_are_not_read(self):
        text = (
            "# "
            + _PATCH_OVERRIDE.replace("\n", "\n# ")
            + 'git_override(module_name = "x", commit = "c", remote = "r",\n'
            + '    patches = ["//a:b.patch"])\n'
        )
        self.assertEqual(self._patches(text), {})

    def test_an_override_without_a_module_name_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "module_name"):
            self._patches('single_version_override(patches = ["//a:b.patch"])\n')

    def test_two_overrides_of_one_module_are_an_error(self):
        with self.assertRaisesRegex(ValueError, "two single_version_override"):
            self._patches(_PATCH_OVERRIDE + _PATCH_OVERRIDE)

    def test_a_missing_patch_file_is_an_error(self):
        with self.assertRaises(OSError):
            self._patches(_PATCH_OVERRIDE, {"unrelated.txt": "x"})

    def test_patched_modules_reads_module_bazel_of_the_repository(self):
        with tempfile.TemporaryDirectory() as tmp:
            _write_repo(
                Path(tmp),
                {"MODULE.bazel": _PATCH_OVERRIDE, _MDBOOK_PATCH: "patch text"},
            )
            self.assertIn("rules_rust", gen_sbom.patched_modules(Path(tmp)))


class PatchedModulePackagesTest(unittest.TestCase):
    def _packages(self, patches):
        return _by_name(
            gen_sbom.collect_packages([_LOCK_A], _MODULE_LOCK, None, patches)
        )

    def test_the_patch_is_added_to_the_module_that_it_applies_to(self):
        packages = self._packages(
            {"rules_rust": (None, "Local patches applied: a.patch")}
        )
        comment = packages["rules_rust"].comment
        self.assertTrue(
            comment.startswith("Bazel module selected in MODULE.bazel.lock.")
        )
        self.assertTrue(comment.endswith("Local patches applied: a.patch"))

    def test_other_modules_are_unchanged(self):
        patched = self._packages(
            {"rules_rust": (None, "Local patches applied: a.patch")}
        )
        plain = self._packages({})
        self.assertEqual(patched["bazel_skylib"], plain["bazel_skylib"])
        self.assertNotIn("Local patches", plain["rules_rust"].comment)

    def test_the_package_keeps_its_registry_identity(self):
        patched = self._packages(
            {"rules_rust": (None, "Local patches applied: a.patch")}
        )
        plain = self._packages({})
        for field in ("name", "version", "purl", "download_location", "sha256"):
            self.assertEqual(
                getattr(patched["rules_rust"], field),
                getattr(plain["rules_rust"], field),
            )

    def test_a_version_that_matches_the_selected_one_applies(self):
        packages = self._packages(
            {"rules_rust": ("0.70.0", "Local patches applied: a")}
        )
        self.assertIn("Local patches applied", packages["rules_rust"].comment)

    def test_a_version_that_is_not_selected_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "rules_rust"):
            self._packages({"rules_rust": ("0.69.0", "Local patches applied: a")})

    def test_a_module_that_the_lockfile_does_not_select_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "not_selected"):
            self._packages({"not_selected": (None, "Local patches applied: a")})

    def test_the_document_is_the_same_whatever_the_patch_order_of_modules(self):
        patches = {
            "rules_rust": (None, "Local patches applied: a"),
            "bazel_skylib": (None, "Local patches applied: b"),
        }
        first = gen_sbom.collect_packages([_LOCK_A], _MODULE_LOCK, None, patches)
        second = gen_sbom.collect_packages(
            [_LOCK_A], _MODULE_LOCK, None, dict(reversed(list(patches.items())))
        )
        self.assertEqual(first, second)


class OtherPinsTest(unittest.TestCase):
    def test_pac_and_vcell(self):
        pins = _by_name(gen_sbom.ast1060_pac_pins(_PAC_BZL))
        self.assertEqual(
            pins["ast1060-pac"].purl,
            "pkg:github/aspeedtech-bmc/ast1060-pac"
            "@35ce8190e9b40deff918300b69d23079ca15a3f4",
        )
        self.assertEqual(pins["vcell"].purl, "pkg:cargo/vcell@0.1.2")
        self.assertTrue(pins["vcell"].sha256.startswith("876e32dc"))

    def test_caliptra_repos_use_the_commits_in_versions_bzl(self):
        pins = _by_name(
            gen_sbom.caliptra_pins(_CALIPTRA_EXTENSIONS, _CALIPTRA_VERSIONS, None)
        )
        self.assertEqual(set(pins), {"caliptra-sw", "caliptra-mcu-sw"})
        self.assertEqual(
            pins["caliptra-sw"].version, "757b7445b18483d624612f03b195cbff2b415963"
        )
        self.assertEqual(
            pins["caliptra-mcu-sw"].download_location,
            "git+https://github.com/chipsalliance/caliptra-mcu-sw"
            "@47d6c1bda2389583ff514eb5990233b3c89b6812",
        )
        self.assertIn(_MCU_PATCH, pins["caliptra-mcu-sw"].comment)

    def test_new_caliptra_versions_key_is_an_error(self):
        versions = _CALIPTRA_VERSIONS.replace(
            '"release_tag"', '"caliptra_new": "abc",\n    "release_tag"'
        )
        with self.assertRaisesRegex(ValueError, "caliptra_new"):
            gen_sbom.caliptra_pins(_CALIPTRA_EXTENSIONS, versions, None)

    def test_caliptra_repo_without_a_pinned_commit_is_an_error(self):
        text = 'git_repository(name = "x", remote = "https://github.com/a/b")'
        with self.assertRaisesRegex(ValueError, "no pinned commit"):
            gen_sbom.caliptra_pins(text, _CALIPTRA_VERSIONS, None)

    def test_hsm_library(self):
        (hsm,) = gen_sbom.hsm_pin(_HSM_BZL)
        self.assertEqual(hsm.version, "pkcs11-v1.8")
        self.assertTrue(hsm.sha256.startswith("3b932f22"))

    def test_http_archive_pins_use_the_url_and_hash_in_the_call(self):
        (sdk,) = gen_sbom.http_archive_pins(_ASPEED_SDK_BZL, "aspeed_sdk")
        self.assertEqual(sdk.name, "aspeed_sdk_ast2600")
        self.assertEqual(sdk.version, "v11.01")
        self.assertTrue(sdk.sha256.startswith("3c5b4d4c"))

    def test_http_archive_without_a_hash_is_an_error(self):
        text = 'http_archive(name = "x", url = "https://example.com/x.tar.gz")'
        with self.assertRaisesRegex(ValueError, "sha256"):
            gen_sbom.http_archive_pins(text, "x")

    def test_qemu_url_is_assembled_from_its_pieces(self):
        (qemu,) = gen_sbom.qemu_pin(_QEMU_BZL)
        self.assertEqual(qemu.version, "v10.2.0-2026-06-14")
        self.assertEqual(
            qemu.download_location,
            "https://github.com/lowRISC/qemu/releases/download/v10.2.0-2026-06-14/"
            "qemu-ot-earlgrey-v10.2.0-2026-06-14-x86_64-unknown-linux-gnu.tar.gz",
        )
        self.assertTrue(qemu.sha256.startswith("0162acd6"))

    def test_qemu_without_a_version_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "QEMU version"):
            gen_sbom.qemu_pin("http_archive(name = 'x')")

    def test_python_pins_record_every_allowed_hash(self):
        pins = _by_name(gen_sbom.python_pins(_REQUIREMENTS))
        self.assertEqual(set(pins), {"hjson", "pyelftools"})
        self.assertEqual(pins["hjson"].purl, "pkg:pypi/hjson@3.1.0")
        self.assertIn("2 allowed hashes", pins["hjson"].comment)
        self.assertIn("1 allowed hashes", pins["pyelftools"].comment)

    def test_python_purl_names_are_lowercase_with_dashes(self):
        text = (
            "Typing_Extensions==4.12.2 \\\n"
            "    --hash=sha256:" + "a" * 64 + "\n"
            "PyYAML==6.0.2 \\\n"
            "    --hash=sha256:" + "b" * 64 + "\n"
        )
        purls = {p.name: p.purl for p in gen_sbom.python_pins(text)}
        self.assertEqual(
            purls,
            {
                "Typing_Extensions": "pkg:pypi/typing-extensions@4.12.2",
                "PyYAML": "pkg:pypi/pyyaml@6.0.2",
            },
        )

    def test_vendored_opentitan_commit(self):
        (opentitan,) = gen_sbom.vendored_opentitan(_VENDORED_MD)
        self.assertEqual(
            opentitan.purl,
            "pkg:github/lowrisc/opentitan@76d47da22f2310207ae72224f3835969f5a6d274",
        )

    def test_vendored_file_without_a_commit_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "no upstream commit"):
            gen_sbom.vendored_opentitan("# nothing here\n")

    def test_pin_packages_reads_every_pin_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            _write_repo(Path(tmp))
            names = {p.name for p in gen_sbom.pin_packages(Path(tmp))}
        self.assertEqual(
            names,
            {
                "pigweed",
                "ureg",
                "opentitan-devbundle",
                "caliptra_fpga_bitstream",
                "caliptra_ss_otp_ctrl_mmap",
                "ast1060-pac",
                "vcell",
                "caliptra-sw",
                "caliptra-mcu-sw",
                "cloud_kms_hsm",
                "aspeed_sdk_ast2600",
                "qemu-opentitan",
                "hjson",
                "pyelftools",
                "opentitan",
            },
        )


class DriftGuardTest(unittest.TestCase):
    def setUp(self):
        _use_fixture_fetch_calls(self)

    def _files(self):
        return {
            name: text
            for name, text in _REPO_FILES.items()
            if name.endswith((".bzl", "MODULE.bazel"))
        }

    def test_the_known_fetch_rules_pass(self):
        gen_sbom.check_fetch_calls(self._files())

    def test_a_fetch_rule_in_a_new_file_is_an_error(self):
        files = self._files() | {"third_party/new.bzl": "    http_archive(\n    )\n"}
        with self.assertRaisesRegex(ValueError, "third_party/new.bzl"):
            gen_sbom.check_fetch_calls(files)

    def test_a_new_kind_of_rule_in_a_known_file_is_an_error(self):
        files = self._files()
        files["MODULE.bazel"] += 'new_thing_repository(name = "new")\n'
        with self.assertRaisesRegex(ValueError, "new_thing_repository"):
            gen_sbom.check_fetch_calls(files)

    def test_an_extra_fetch_rule_in_a_known_file_is_an_error(self):
        files = self._files()
        files[
            "MODULE.bazel"
        ] += f'http_file(name = "new", sha256 = "{"0" * 64}", urls = [])\n'
        with self.assertRaisesRegex(ValueError, "MODULE.bazel"):
            gen_sbom.check_fetch_calls(files)

    def test_a_removed_fetch_rule_is_an_error(self):
        files = self._files()
        files["third_party/hsm/extensions.bzl"] = "# no fetches\n"
        with self.assertRaisesRegex(ValueError, "hsm"):
            gen_sbom.check_fetch_calls(files)

    def test_a_registry_flag_in_bazelrc_is_an_error(self):
        files = self._files() | {".bazelrc": "build --registry=https://example.com\n"}
        with self.assertRaisesRegex(ValueError, "--registry"):
            gen_sbom.check_fetch_calls(files)

    def test_a_download_in_a_repository_rule_is_an_error(self):
        files = self._files() | {
            "third_party/repo.bzl": "    repository_ctx.download(url = 'u')\n"
        }
        with self.assertRaisesRegex(ValueError, r"\.download"):
            gen_sbom.check_fetch_calls(files)

    def test_loads_and_comments_are_not_fetch_calls(self):
        files = self._files() | {
            "third_party/other.bzl": (
                'load("//x:http.bzl", "http_archive")\n'
                '# http_archive(name = "x")\n'
                'x = "http_archive("\n'
            )
        }
        gen_sbom.check_fetch_calls(files)

    def test_the_error_says_what_to_do(self):
        files = self._files() | {"third_party/new.bzl": "http_archive(\n)\n"}
        with self.assertRaisesRegex(ValueError, "_KNOWN_FETCH_CALLS"):
            gen_sbom.check_fetch_calls(files)

    def test_scan_outside_a_git_checkout_is_an_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(ValueError, "skip-lockfile-check"):
                gen_sbom._fetch_scan_files(Path(tmp))


class FetchCallsTest(unittest.TestCase):
    def test_rules_are_matched_by_pattern(self):
        text = "".join(
            f"{rule}(\n    name = 'x',\n)\n"
            for rule in (
                "new_git_repository",
                "new_local_repository",
                "crates_repository",
                "http_jar",
                "http_deb",
            )
        )
        self.assertEqual(
            gen_sbom.fetch_calls("deps.bzl", text),
            {
                "new_git_repository": 1,
                "new_local_repository": 1,
                "crates_repository": 1,
                "http_jar": 1,
                "http_deb": 1,
            },
        )

    def test_overrides_are_matched_by_pattern_in_module_bazel(self):
        text = "multiple_version_override(\n)\nfuture_override(\n)\n"
        self.assertEqual(
            gen_sbom.fetch_calls("MODULE.bazel", text),
            {"multiple_version_override": 1, "future_override": 1},
        )

    def test_a_function_that_ends_in_override_is_not_a_rule_outside_module_bazel(self):
        text = 'key = get_override(ctx, "attr.key", kwargs)\nget_override(a)\n'
        self.assertEqual(gen_sbom.fetch_calls("signing.bzl", text), {})

    def test_rule_definitions_and_rule_loads_are_found(self):
        text = (
            "my_repo = repository_rule(\n    implementation = _impl,\n)\n"
            "ext = module_extension(\n    implementation = _impl,\n)\n"
            'http_file = use_repo_rule("//x:http.bzl", "http_file")\n'
        )
        self.assertEqual(
            gen_sbom.fetch_calls("ext.bzl", text),
            {
                "repository_rule": 1,
                "module_extension": 1,
                "use_repo_rule": 1,
                "http_file": 1,
            },
        )

    def test_rules_are_found_in_every_form_a_statement_can_take(self):
        forms = {
            "native.http_archive(name = 'x')": "http_archive",
            "maybe(http_archive, name = 'x')": "http_archive",
            "    return http_archive(name = 'x')": "http_archive",
            "deps = [http_archive(name = 'x')]": "http_archive",
            "outer(inner(git_repository(name = 'x')))": "git_repository",
            "x = struct(rule = http_jar)": "http_jar",
            "native.new_local_repository(name = 'x')": "new_local_repository",
        }
        for text, rule in forms.items():
            with self.subTest(text=text):
                self.assertEqual(
                    gen_sbom.fetch_calls("deps.bzl", text + "\n"), {rule: 1}
                )

    def test_a_rule_imported_under_another_name_is_found(self):
        text = (
            'load("@bazel_tools//tools/build_defs/repo:http.bzl", dl = "http_archive")\n'
            "dl(name = 'x')\n"
        )
        self.assertEqual(
            gen_sbom.fetch_calls("deps.bzl", text),
            {"http_archive (imported by alias)": 1},
        )

    def test_a_multi_line_load_of_an_alias_is_found(self):
        text = (
            "load(\n"
            '    "@bazel_tools//tools/build_defs/repo:git.bzl",\n'
            "    # the alias hides the rule from a name search\n"
            '    clone = "new_git_repository",\n'
            ")\n"
        )
        self.assertEqual(
            gen_sbom.fetch_calls("deps.bzl", text),
            {"new_git_repository (imported by alias)": 1},
        )

    def test_loads_comments_and_strings_are_not_uses(self):
        text = (
            'load("//x:http.bzl", "http_archive", "http_file")\n'
            "load(\n"
            '    "//x:git.bzl",\n'
            '    "git_repository",\n'
            ")\n"
            "# http_archive(name = 'commented')\n"
            'doc = "call http_archive( or git_repository( here"  # git_repository(\n'
            "ok = 'a # not a comment, http_jar'\n"
            "def helper(repository_ctx, get_override):\n"
            "    return get_override(repository_ctx)\n"
        )
        self.assertEqual(gen_sbom.fetch_calls("deps.bzl", text), {})

    def test_a_call_after_a_string_with_a_hash_is_found(self):
        text = "x = 'a # b'; http_archive(name = 'x')\n"
        self.assertEqual(gen_sbom.fetch_calls("deps.bzl", text), {"http_archive": 1})

    def test_unbalanced_load_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "unbalanced"):
            gen_sbom.fetch_calls("deps.bzl", 'load("x.bzl", "y"\n')

    def test_downloads_inside_a_repository_rule_are_found(self):
        text = (
            "def _impl(repository_ctx):\n"
            '    repository_ctx.download(url = "https://x", output = "y")\n'
            '    rctx.download_and_extract(url = "https://x")\n'
            '    # repository_ctx.download(url = "commented out")\n'
        )
        self.assertEqual(
            gen_sbom.fetch_calls("repo.bzl", text),
            {".download": 1, ".download_and_extract": 1},
        )

    def test_build_workspace_and_overlay_files_are_scanned(self):
        text = 'http_archive(\n    name = "x",\n)\n'
        for path in (
            "BUILD",
            "a/BUILD.bazel",
            "third_party/x.BUILD",
            "third_party/x.BUILD.bazel",
            "third_party/BUILD.qemu.bazel",
            "third_party/caliptra/WORKSPACE",
            "WORKSPACE.bzlmod",
            "a/MODULE.bazel",
        ):
            with self.subTest(path=path):
                self.assertEqual(gen_sbom.fetch_calls(path, text), {"http_archive": 1})

    def test_other_files_are_not_scanned(self):
        text = "http_archive(\n)\nrepository_ctx.download(\n)\n--registry=x\n"
        for path in ("README.md", "a/script.sh", "a/lib.rs", "Cargo.toml"):
            with self.subTest(path=path):
                self.assertEqual(gen_sbom.fetch_calls(path, text), {})

    def test_bazelrc_flags_that_change_where_code_comes_from_are_found(self):
        text = (
            "build --registry=https://example.com/registry\n"
            "build:ci --override_repository=qemu=/opt/qemu\n"
            "build --override_module=foo=/src/foo\n"
            "build --distdir=/mnt/dist\n"
            "build --distdir=/mnt/other\n"
            "# build --registry=https://commented.out\n"
            "build --config=release  # --registry in a trailing comment\n"
            "build --keep_going\n"
        )
        for path in (".bazelrc", "user.bazelrc", ".bazelrc.local"):
            with self.subTest(path=path):
                self.assertEqual(
                    gen_sbom.fetch_calls(path, text),
                    {
                        "--registry": 1,
                        "--override_repository": 1,
                        "--override_module": 1,
                        "--distdir": 2,
                    },
                )

    def test_flags_are_not_looked_for_in_starlark(self):
        self.assertEqual(gen_sbom.fetch_calls("flags.bzl", 'x = "--registry=a"\n'), {})

    @unittest.skipUnless(shutil.which("git"), "git is not installed")
    def test_scan_reads_tracked_bazel_files_only(self):
        tracked = {
            "MODULE.bazel": "m",
            "a/b.bzl": "b",
            "a/BUILD.bazel": "build",
            "a/BUILD": "build2",
            "third_party/x.BUILD": "overlay",
            "WORKSPACE": "w",
            ".bazelrc": "rc",
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_repo(root, tracked)
            _write_repo(root, {"c.txt": "z", "README.md": "r"})
            _write_repo(root, {"third_party/testdata/t.bzl": "w"})
            subprocess.run(["git", "-C", tmp, "init", "-q"], check=True)
            subprocess.run(["git", "-C", tmp, "add", "."], check=True)
            (root / "untracked.bzl").write_text("u", encoding="utf-8")
            self.assertEqual(gen_sbom._fetch_scan_files(root), tracked)

    @unittest.skipUnless(shutil.which("git"), "git is not installed")
    def test_scan_reads_files_as_utf_8(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_repo(root, {"a.bzl": "# café — テスト\n"})
            subprocess.run(["git", "-C", tmp, "init", "-q"], check=True)
            subprocess.run(["git", "-C", tmp, "add", "."], check=True)
            self.assertIn("—", gen_sbom._fetch_scan_files(root)["a.bzl"])


class CollectPinsTest(unittest.TestCase):
    def test_pins_are_added_and_listed_once(self):
        pin = gen_sbom.Package("pigweed", "abc", "pkg:generic/pigweed@abc", "git+u@abc")
        packages = _collect_with_pins([pin, pin])
        self.assertEqual([p.name for p in packages].count("pigweed"), 1)

    def _bitflags_pin(self, sha256):
        return gen_sbom.Package(
            "bitflags",
            "2.9.1",
            gen_sbom._cargo_purl("bitflags", "2.9.1"),
            gen_sbom._crates_io_download("bitflags", "2.9.1"),
            sha256=sha256,
        )

    def test_a_pin_that_agrees_with_a_lockfile_crate_is_listed_once(self):
        packages = _collect_with_pins([self._bitflags_pin(_BITFLAGS_SUM)])
        self.assertEqual([p.name for p in packages].count("bitflags"), 1)

    def test_a_pin_and_a_lockfile_crate_with_different_checksums_are_an_error(self):
        with self.assertRaisesRegex(ValueError, "conflicting checksums") as raised:
            _collect_with_pins([self._bitflags_pin("f" * 64)])
        self.assertIn(_BITFLAGS_SUM, str(raised.exception))
        self.assertIn("f" * 64, str(raised.exception))

    def test_a_pin_without_a_checksum_conflicts_with_a_lockfile_crate(self):
        with self.assertRaisesRegex(ValueError, "conflicting checksums"):
            _collect_with_pins([self._bitflags_pin(None)])

    def test_two_pins_with_different_checksums_are_an_error(self):
        pins = [self._bitflags_pin("e" * 64), self._bitflags_pin("f" * 64)]
        with self.assertRaisesRegex(ValueError, "conflicting checksums"):
            gen_sbom.collect_packages([], _MODULE_LOCK, pins)


class RequirementsFilesTest(unittest.TestCase):
    def test_the_file_that_is_read_is_not_reported(self):
        self.assertEqual(
            gen_sbom.untracked_requirements(["third_party/qemu/requirements.txt"]), []
        )

    def test_another_requirements_file_is_reported(self):
        tracked = [
            "third_party/qemu/requirements.txt",
            "docs/requirements.txt",
            "tools/requirements-dev.txt",
            "tools/requirements_lock.txt",
        ]
        self.assertEqual(
            gen_sbom.untracked_requirements(tracked),
            [
                "docs/requirements.txt",
                "tools/requirements-dev.txt",
                "tools/requirements_lock.txt",
            ],
        )

    def test_other_files_are_not_requirements_files(self):
        tracked = [
            "third_party/qemu/requirements.in",
            "docs/my-requirements.txt",
            "docs/requirements.txt.md",
            "x/testdata/requirements.txt",
        ]
        self.assertEqual(gen_sbom.untracked_requirements(tracked), [])


def _collect_with_pins(pins):
    return gen_sbom.collect_packages([_LOCK_A], _MODULE_LOCK, pins)


_COMMIT = "0123456789abcdef0123456789abcdef01234567"
_SKIP_CHECKS = ("--skip-lockfile-check", "--skip-drift-check")


class MainTest(unittest.TestCase):
    def _run(
        self,
        module_lock=_MODULE_LOCK,
        locks=(_LOCK_A, _LOCK_B),
        extra=_SKIP_CHECKS,
        env=None,
    ):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_repo(root)
            lock_paths = []
            for i, text in enumerate(locks):
                path = root / f"Cargo{i}.lock"
                path.write_text(text, encoding="utf-8")
                lock_paths.append(str(path))
            (root / "MODULE.bazel.lock").write_text(module_lock, encoding="utf-8")
            out = root / "sbom.json"
            with mock.patch.dict(
                os.environ, {"CI": "", "GITHUB_ACTIONS": "", **(env or {})}
            ):
                code = gen_sbom.main(
                    [
                        "--cargo-lock",
                        *lock_paths,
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
        code, doc = self._run(
            extra=("--skip-lockfile-check",), env={"GITHUB_ACTIONS": "true"}
        )
        self.assertEqual(code, 1)
        self.assertIsNone(doc)

    def test_skipping_the_drift_check_fails_in_ci(self):
        for variable in ("CI", "GITHUB_ACTIONS"):
            with self.subTest(variable=variable):
                code, doc = self._run(
                    extra=("--skip-drift-check",), env={variable: "true"}
                )
                self.assertEqual(code, 1)
                self.assertIsNone(doc)

    def test_check_writes_nothing_and_needs_no_commit_time_or_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_repo(root)
            (root / "Cargo.lock").write_text(_LOCK_A, encoding="utf-8")
            (root / "MODULE.bazel.lock").write_text(_MODULE_LOCK, encoding="utf-8")
            code = gen_sbom.main(
                [
                    "--check",
                    *_SKIP_CHECKS,
                    "--repo-root",
                    tmp,
                    "--cargo-lock",
                    str(root / "Cargo.lock"),
                    "--module-lock",
                    str(root / "MODULE.bazel.lock"),
                ]
            )
            self.assertEqual(code, 0)
            self.assertEqual(
                sorted(p.name for p in root.iterdir() if p.suffix == ".json"), []
            )

    def test_check_still_reports_a_bad_lockfile(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_repo(root)
            (root / "Cargo.lock").write_text(_LOCK_A, encoding="utf-8")
            (root / "MODULE.bazel.lock").write_text("{}", encoding="utf-8")
            code = gen_sbom.main(
                [
                    "--check",
                    *_SKIP_CHECKS,
                    "--repo-root",
                    tmp,
                    "--cargo-lock",
                    str(root / "Cargo.lock"),
                    "--module-lock",
                    str(root / "MODULE.bazel.lock"),
                ]
            )
            self.assertEqual(code, 1)

    def test_commit_created_and_output_are_required_without_check(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(SystemExit) as raised:
                gen_sbom.main(
                    ["--cargo-lock", "a", "--module-lock", "b", "--repo-root", tmp]
                )
        self.assertEqual(raised.exception.code, 2)

    def test_version_and_source_archive_end_up_on_the_root_package(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp) / "src.tar.gz"
            archive.write_bytes(b"bytes")
            code, doc = self._run(
                extra=(
                    *_SKIP_CHECKS,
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

    def _run_with_repo_files(self, files):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_repo(root, _REPO_FILES | files)
            (root / "Cargo.lock").write_text(_LOCK_A, encoding="utf-8")
            (root / "MODULE.bazel.lock").write_text(_MODULE_LOCK, encoding="utf-8")
            with mock.patch.dict(os.environ, {"CI": "", "GITHUB_ACTIONS": ""}):
                code = gen_sbom.main(
                    [
                        *_SKIP_CHECKS,
                        "--repo-root",
                        tmp,
                        "--cargo-lock",
                        str(root / "Cargo.lock"),
                        "--module-lock",
                        str(root / "MODULE.bazel.lock"),
                        "--commit",
                        _COMMIT,
                        "--created",
                        "2026-12-11T15:00:00Z",
                        "--output",
                        str(root / "sbom.json"),
                    ]
                )
            out = root / "sbom.json"
            return code, (
                json.loads(out.read_text(encoding="utf-8")) if out.exists() else None
            )

    def test_a_patched_module_shows_its_patch_in_the_document(self):
        files = {
            "MODULE.bazel": _MODULE_BAZEL + _PATCH_OVERRIDE,
            _MDBOOK_PATCH: "patch text",
        }
        code, doc = self._run_with_repo_files(files)
        self.assertEqual(code, 0)
        modules = {p["name"]: p for p in doc["packages"]}
        self.assertIn(_MDBOOK_PATCH, modules["rules_rust"]["comment"])
        self.assertIn(_sha256("patch text"), modules["rules_rust"]["comment"])
        self.assertNotIn("Local patches", modules["bazel_skylib"]["comment"])

    def test_an_override_of_a_module_that_is_not_selected_returns_an_error(self):
        files = {
            "MODULE.bazel": _MODULE_BAZEL
            + _PATCH_OVERRIDE.replace('"rules_rust"', '"rules_unknown"'),
            _MDBOOK_PATCH: "patch text",
        }
        code, doc = self._run_with_repo_files(files)
        self.assertEqual(code, 1)
        self.assertIsNone(doc)

    def test_missing_source_archive_returns_an_error(self):
        code, doc = self._run(
            extra=(*_SKIP_CHECKS, "--source-archive", "/no/such/archive")
        )
        self.assertEqual(code, 1)
        self.assertIsNone(doc)


@unittest.skipUnless(shutil.which("git"), "git is not installed")
class GitCheckoutTest(unittest.TestCase):
    def setUp(self):
        _use_fixture_fetch_calls(self)

    def _checkout(self, tmp: str) -> Path:
        root = Path(tmp)
        _write_repo(root)
        (root / "a").mkdir()
        (root / "b").mkdir()
        (root / "a/Cargo.lock").write_text(_LOCK_A, encoding="utf-8")
        (root / "b/Cargo.lock").write_text(_LOCK_B, encoding="utf-8")
        (root / "MODULE.bazel.lock").write_text(_MODULE_LOCK, encoding="utf-8")
        subprocess.run(["git", "-C", tmp, "init", "-q"], check=True)
        subprocess.run(["git", "-C", tmp, "add", "."], check=True)
        return root

    def _main(
        self, root: Path, locks: list[str] = ("a/Cargo.lock", "b/Cargo.lock"), *extra
    ) -> tuple[int, Path]:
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
                    *extra,
                ]
            )
        return code, out

    def _track(self, root: Path, name: str, text: str) -> None:
        _write_repo(root, {name: text})
        subprocess.run(["git", "-C", str(root), "add", name], check=True)

    def test_every_tracked_lockfile_passed_writes_a_document(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            code, out = self._main(root)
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
            self._track(root, "c/Cargo.lock", _LOCK_A)
            code, out = self._main(root)
            self.assertEqual(code, 1)
            self.assertFalse(out.exists())

    def test_a_lockfile_without_a_role_fails_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            only_a = {"a/Cargo.lock": _FIXTURE_ROLES["a/Cargo.lock"]}
            with mock.patch.object(gen_sbom, "_LOCKFILE_ROLES", only_a):
                code, out = self._main(root)
            self.assertEqual(code, 1)
            self.assertFalse(out.exists())

    def test_a_role_for_a_lockfile_that_is_gone_fails_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            gone = {"gone/Cargo.lock": _FIXTURE_ROLES["a/Cargo.lock"]}
            with mock.patch.object(gen_sbom, "_LOCKFILE_ROLES", _FIXTURE_ROLES | gone):
                code, out = self._main(root)
            self.assertEqual(code, 1)
            self.assertFalse(out.exists())

    def test_the_document_says_which_lockfile_lists_each_crate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            code, out = self._main(root)
            self.assertEqual(code, 0)
            doc = json.loads(out.read_text(encoding="utf-8"))
        comments = {p["name"]: p.get("comment", "") for p in doc["packages"]}
        self.assertIn("Listed by a/Cargo.lock (firmware)", comments["bitflags"])
        self.assertIn(
            "Role of the lockfile: development tool", comments["rust_caliptra_crates"]
        )
        relationships = {r["relationshipType"] for r in doc["relationships"]}
        self.assertIn("DEV_TOOL_OF", relationships)

    def test_the_role_check_is_skipped_with_the_lockfile_check(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            with mock.patch.object(gen_sbom, "_LOCKFILE_ROLES", {}):
                code, out = self._main(
                    root, ["a/Cargo.lock", "b/Cargo.lock"], "--skip-lockfile-check"
                )
            self.assertEqual(code, 0)
            doc = json.loads(out.read_text(encoding="utf-8"))
        comments = " ".join(p.get("comment", "") for p in doc["packages"])
        self.assertNotIn("Listed by", comments)

    def test_a_new_fetch_rule_in_a_build_file_fails_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            self._track(root, "a/BUILD.bazel", 'http_archive(name = "x")\n')
            code, out = self._main(root)
            self.assertEqual(code, 1)
            self.assertFalse(out.exists())

    def test_a_registry_flag_in_bazelrc_fails_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            self._track(root, ".bazelrc", "build --registry=https://example.com\n")
            code, out = self._main(root)
            self.assertEqual(code, 1)
            self.assertFalse(out.exists())

    def test_a_requirements_file_that_is_not_read_fails_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            self._track(root, "tools/requirements.txt", "six==1.16.0\n")
            code, out = self._main(root)
            self.assertEqual(code, 1)
            self.assertFalse(out.exists())

    def test_the_drift_check_can_be_skipped_outside_ci(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            self._track(root, "a/BUILD.bazel", 'http_archive(name = "x")\n')
            code, out = self._main(
                root, ["a/Cargo.lock", "b/Cargo.lock"], "--skip-drift-check"
            )
            self.assertEqual(code, 0)
            self.assertTrue(out.exists())

    def test_check_passes_on_a_clean_checkout_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self._checkout(tmp)
            with mock.patch.dict(os.environ, clear=True):
                code = gen_sbom.main(
                    [
                        "--check",
                        "--repo-root",
                        tmp,
                        "--module-lock",
                        str(root / "MODULE.bazel.lock"),
                        "--cargo-lock",
                        str(root / "a/Cargo.lock"),
                        str(root / "b/Cargo.lock"),
                    ]
                )
            self.assertEqual(code, 0)
            self.assertFalse((root / "sbom.json").exists())


def _crate_from(source, checksum="f" * 64, name="n", version="1.2.3"):
    pkg = {"name": name, "version": version, "source": source}
    if checksum is not None:
        pkg["checksum"] = checksum
    return gen_sbom._package_from_lock(pkg)


class CargoSourceVariantsTest(unittest.TestCase):
    def _git(self, source):
        return _crate_from(source, checksum=None)

    def test_a_branch_a_tag_and_a_bare_url_all_name_the_commit(self):
        commit = "a" * 40
        for query in ("?branch=main", "?tag=v1.0", "?rev=" + "a" * 7, ""):
            with self.subTest(query=query):
                package = self._git(f"git+https://github.com/o/r.git{query}#{commit}")
                self.assertEqual(
                    package.download_location,
                    f"git+https://github.com/o/r.git@{commit}",
                )
                self.assertIn(quote(f"@{commit}", safe=""), package.purl)

    def test_a_git_source_without_a_commit_has_no_commit_in_its_location(self):
        package = self._git("git+https://github.com/o/r.git")
        self.assertEqual(package.download_location, "git+https://github.com/o/r.git")
        self.assertTrue(
            package.purl.endswith(quote("git+https://github.com/o/r.git", safe=""))
        )

    def test_hosts_other_than_github_and_ssh_urls_are_kept(self):
        commit = "b" * 40
        for url in (
            "https://gitlab.com/o/r",
            "https://git.example.org/path/to/r.git",
            "ssh://git@github.com/o/r.git",
        ):
            with self.subTest(url=url):
                package = self._git(f"git+{url}#{commit}")
                self.assertEqual(package.download_location, f"git+{url}@{commit}")

    def test_the_git_suffix_and_its_absence_give_different_packages(self):
        commit = "c" * 40
        with_suffix = self._git(f"git+https://github.com/o/r.git#{commit}")
        without = self._git(f"git+https://github.com/o/r#{commit}")
        self.assertNotEqual(with_suffix.key, without.key)

    def test_a_git_crate_is_not_the_registry_crate_of_the_same_name(self):
        registry = _crate_from(_REGISTRY)
        git = self._git("git+https://github.com/o/r.git#" + "d" * 40)
        self.assertNotEqual(registry.purl, git.purl)
        self.assertEqual(registry.purl, "pkg:cargo/n@1.2.3")

    def test_the_sparse_registry_is_crates_io(self):
        sparse = _crate_from("registry+sparse+https://index.crates.io/")
        git_index = _crate_from(_REGISTRY)
        self.assertEqual(sparse.download_location, git_index.download_location)
        self.assertEqual(sparse.purl, git_index.purl)
        self.assertEqual(sparse.sha256, "f" * 64)

    def test_a_registry_crate_without_a_checksum_has_none(self):
        package = _crate_from(_REGISTRY, checksum=None)
        self.assertIsNone(package.sha256)
        doc = gen_sbom.build_spdx("o", _COMMIT, "2026-12-11T15:00:00Z", [package])
        self.assertNotIn("checksums", doc["packages"][1])

    def test_a_crate_from_another_registry_is_not_the_crates_io_crate(self):
        other = _crate_from("registry+https://example.com/index")
        self.assertNotEqual(other.purl, _crate_from(_REGISTRY).purl)
        self.assertIn("repository_url=https%3A%2F%2Fexample.com%2Findex", other.purl)
        self.assertEqual(other.download_location, "NOASSERTION")
        self.assertIn("Unrecognised Cargo source", other.comment)

    def test_two_other_registries_give_two_packages(self):
        a = _crate_from("registry+https://a.example.com/index")
        b = _crate_from("registry+https://b.example.com/index")
        self.assertNotEqual(a.key, b.key)

    def test_a_checksum_is_kept_as_the_lockfile_has_it(self):
        self.assertEqual(_crate_from(_REGISTRY, "ab" * 32).sha256, "ab" * 32)


class BazelNamesTest(unittest.TestCase):
    def _packages(self, *keys):
        hashes = {
            f"https://bcr.bazel.build/modules/{name}/{version}/source.json": "a" * 64
            for name, version in keys
        }
        return gen_sbom.bazel_modules_from_lock(
            json.dumps({"registryFileHashes": hashes})
        )

    def test_names_with_dots_and_versions_with_suffixes_are_kept(self):
        cases = [
            ("toml.bzl", "1.18.0.bcr.1"),
            ("rules_rust", "0.70.0"),
            ("abseil-cpp", "20250814.1"),
            ("protobuf", "2.2.2-develop.bcr.20260420-79b38e95"),
        ]
        packages = self._packages(*cases)
        self.assertEqual({(p.name, p.version) for p in packages}, set(cases))

    def test_the_purl_and_location_use_the_name_and_version(self):
        (package,) = self._packages(("toml.bzl", "1.18.0.bcr.1"))
        self.assertEqual(package.purl, "pkg:generic/toml.bzl@1.18.0.bcr.1")
        self.assertEqual(
            package.download_location,
            "https://bcr.bazel.build/modules/toml.bzl/1.18.0.bcr.1/",
        )

    def test_the_spdx_id_is_valid_for_these_names(self):
        packages = self._packages(
            ("toml.bzl", "1.18.0.bcr.1"),
            ("protobuf", "2.2.2-develop.bcr.20260420-79b38e95"),
        )
        doc = gen_sbom.build_spdx("o", _COMMIT, "2026-12-11T15:00:00Z", packages)
        ids = [p["SPDXID"] for p in doc["packages"][1:]]
        self.assertIn("SPDXRef-Package-toml.bzl-1.18.0.bcr.1", ids)
        self.assertIn(
            "SPDXRef-Package-protobuf-2.2.2-develop.bcr.20260420-79b38e95", ids
        )
        self.assertEqual(gen_sbom.validate_document(doc), [])

    def test_a_version_with_a_plus_is_encoded_in_the_purl(self):
        (package,) = self._packages(("m", "1.0+build.5"))
        self.assertEqual(package.purl, "pkg:generic/m@1.0%2Bbuild.5")

    def test_a_key_that_is_not_a_module_version_is_an_error(self):
        lock = json.dumps(
            {
                "registryFileHashes": {
                    "https://bcr.bazel.build/modules/a/source.json": "x"
                }
            }
        )
        with self.assertRaises(ValueError):
            gen_sbom.bazel_modules_from_lock(lock)


class SpdxIdTest(unittest.TestCase):
    def _ids(self, packages):
        doc = gen_sbom.build_spdx("o", _COMMIT, "2026-12-11T15:00:00Z", packages)
        return [p["SPDXID"] for p in doc["packages"][1:]]

    def _package(self, name, version, purl):
        return gen_sbom.Package(name, version, purl, "NOASSERTION")

    def test_two_packages_with_one_name_and_version_get_a_suffix(self):
        ids = self._ids(
            [
                self._package("mctp", "0.2.0", "pkg:cargo/mctp@0.2.0?vcs_url=a"),
                self._package("mctp", "0.2.0", "pkg:cargo/mctp@0.2.0?vcs_url=b"),
            ]
        )
        self.assertEqual(
            ids, ["SPDXRef-Package-mctp-0.2.0", "SPDXRef-Package-mctp-0.2.0-2"]
        )

    def test_three_packages_count_up(self):
        ids = self._ids(
            [self._package("x", "1", f"pkg:cargo/x@1?vcs_url={n}") for n in "abc"]
        )
        self.assertEqual(
            ids,
            ["SPDXRef-Package-x-1", "SPDXRef-Package-x-1-2", "SPDXRef-Package-x-1-3"],
        )

    def test_names_that_differ_only_in_characters_the_id_replaces_still_differ(self):
        ids = self._ids(
            [
                self._package("a_b", "1", "pkg:generic/a_b@1"),
                self._package("a-b", "1", "pkg:generic/a-b@1"),
            ]
        )
        self.assertEqual(len(set(ids)), 2)
        for spdx_id in ids:
            self.assertRegex(spdx_id, r"^SPDXRef-[A-Za-z0-9.-]+$")

    def test_a_version_with_odd_characters_gives_a_valid_id(self):
        ids = self._ids([self._package("x", "1.0+b/1 (c)", "pkg:generic/x@1")])
        self.assertRegex(ids[0], r"^SPDXRef-[A-Za-z0-9.-]+$")

    def test_the_ids_do_not_depend_on_the_order_of_the_inputs(self):
        packages = _collect()
        self.assertEqual(
            self._ids(packages), self._ids(sorted(packages, key=lambda p: p.key))
        )


class RootPackageTest(unittest.TestCase):
    def _doc(self, **kwargs):
        return gen_sbom.build_spdx(
            kwargs.pop("name", "openprot"),
            _COMMIT,
            "2026-12-11T15:00:00Z",
            _collect(),
            **kwargs,
        )

    def test_the_root_has_the_fields_of_the_project(self):
        root = self._doc()["packages"][0]
        self.assertEqual(root["name"], "openprot")
        self.assertEqual(root["SPDXID"], "SPDXRef-RootPackage")
        self.assertEqual(root["licenseDeclared"], "Apache-2.0")
        self.assertEqual(root["licenseConcluded"], "NOASSERTION")
        self.assertIs(root["filesAnalyzed"], False)
        self.assertEqual(
            root["downloadLocation"],
            f"git+https://github.com/OpenPRoT/openprot@{_COMMIT}",
        )

    def test_the_name_option_names_the_root_the_document_and_the_namespace(self):
        doc = self._doc(name="my-product")
        self.assertEqual(doc["packages"][0]["name"], "my-product")
        self.assertEqual(doc["name"], "my-product-sbom")
        self.assertTrue(
            doc["documentNamespace"].endswith(f"/spdx/my-product-{_COMMIT}")
        )

    def test_the_repo_url_option_sets_the_location_and_the_namespace(self):
        doc = self._doc(repo_url="https://git.example.com/team/fork")
        self.assertEqual(
            doc["packages"][0]["downloadLocation"],
            f"git+https://git.example.com/team/fork@{_COMMIT}",
        )
        self.assertEqual(
            doc["documentNamespace"],
            f"https://git.example.com/team/fork/spdx/openprot-{_COMMIT}",
        )

    def test_the_namespace_names_the_commit_so_each_release_has_its_own(self):
        a = gen_sbom.build_spdx("o", "1" * 40, "2026-12-11T15:00:00Z", _collect())
        b = gen_sbom.build_spdx("o", "2" * 40, "2026-12-11T15:00:00Z", _collect())
        self.assertNotEqual(a["documentNamespace"], b["documentNamespace"])

    def test_the_document_describes_the_root_once(self):
        doc = self._doc()
        described = [
            r for r in doc["relationships"] if r["relationshipType"] == "DESCRIBES"
        ]
        self.assertEqual(
            described,
            [
                {
                    "spdxElementId": "SPDXRef-DOCUMENT",
                    "relationshipType": "DESCRIBES",
                    "relatedSpdxElement": "SPDXRef-RootPackage",
                }
            ],
        )

    def test_the_creators_name_the_tool(self):
        creators = self._doc()["creationInfo"]["creators"]
        self.assertTrue(any(c.startswith("Tool: openprot-gen-sbom-") for c in creators))

    def test_the_time_is_in_utc_whatever_the_offset(self):
        for given, expected in {
            "2026-12-11T15:00:00Z": "2026-12-11T15:00:00Z",
            "2026-12-11T10:00:00-05:00": "2026-12-11T15:00:00Z",
            "2026-12-11T15:00:00+05:30": "2026-12-11T09:30:00Z",
            "2026-12-11 15:00:00": "2026-12-11T15:00:00Z",
            "2026-12-11": "2026-12-11T00:00:00Z",
        }.items():
            with self.subTest(given=given):
                doc = gen_sbom.build_spdx("o", _COMMIT, given, _collect())
                self.assertEqual(doc["creationInfo"]["created"], expected)


class MainErrorPathsTest(unittest.TestCase):
    def _main(
        self, lock_text=_LOCK_A, module_lock=_MODULE_LOCK, extra=(), output="sbom.json"
    ):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_repo(root)
            if lock_text is not None:
                (root / "Cargo.lock").write_text(lock_text, encoding="utf-8")
            if module_lock is not None:
                (root / "MODULE.bazel.lock").write_text(module_lock, encoding="utf-8")
            args = [
                *_SKIP_CHECKS,
                "--repo-root",
                tmp,
                "--cargo-lock",
                str(root / "Cargo.lock"),
                "--module-lock",
                str(root / "MODULE.bazel.lock"),
                "--commit",
                _COMMIT,
                "--created",
                "2026-12-11T15:00:00Z",
                "--output",
                str(root / output),
                *extra,
            ]
            errors = io.StringIO()
            with mock.patch.dict(os.environ, {"CI": "", "GITHUB_ACTIONS": ""}):
                with contextlib.redirect_stderr(errors), contextlib.redirect_stdout(
                    io.StringIO()
                ):
                    code = gen_sbom.main(args)
            out = root / output
            doc = json.loads(out.read_text(encoding="utf-8")) if out.exists() else None
            return code, errors.getvalue(), doc

    def _fails(self, message, **kwargs):
        code, errors, doc = self._main(**kwargs)
        self.assertEqual(code, 1)
        self.assertIsNone(doc)
        self.assertIn(message, errors)
        self.assertTrue(errors.startswith("gen_sbom: "))

    def test_a_missing_cargo_lock_is_an_error_that_names_the_file(self):
        self._fails("Cargo.lock", lock_text=None)

    def test_a_missing_module_lock_is_an_error_that_names_the_file(self):
        self._fails("MODULE.bazel.lock", module_lock=None)

    def test_a_malformed_cargo_lock_is_an_error_that_names_the_file(self):
        self._fails("Cargo.lock is not valid TOML", lock_text="this is = = not toml")

    def test_a_package_without_a_name_is_an_error(self):
        lock = f'[[package]]\nversion = "1"\nsource = "{_REGISTRY}"\n'
        self._fails("has a package with no name", lock_text=lock)

    def test_a_package_without_a_version_is_an_error_that_names_the_package(self):
        lock = f'[[package]]\nname = "x"\nsource = "{_REGISTRY}"\n'
        self._fails("has a package with no version: x", lock_text=lock)

    def test_a_module_lock_that_is_not_json_is_an_error(self):
        self._fails("MODULE.bazel.lock", module_lock="{not json")

    def test_a_module_lock_without_modules_is_an_error(self):
        self._fails(
            "no BCR modules", module_lock=json.dumps({"registryFileHashes": {}})
        )

    def test_an_empty_cargo_lock_gives_a_document_of_the_modules_and_pins(self):
        code, errors, doc = self._main(lock_text="")
        self.assertEqual(code, 0, errors)
        names = {p["name"] for p in doc["packages"]}
        self.assertIn("rules_rust", names)
        self.assertNotIn("bitflags", names)
        self.assertEqual(gen_sbom.validate_document(doc), [])

    def test_a_cargo_lock_with_only_a_version_is_like_an_empty_one(self):
        code, _, doc = self._main(lock_text="version = 4\n")
        self.assertEqual(code, 0)
        self.assertIsNotNone(doc)

    def test_a_creation_time_that_is_not_iso_8601_is_an_error_naming_the_fix(self):
        for created in ("garbage", "2026-13-45", "", "yesterday"):
            with self.subTest(created=created):
                self._fails("creation time", extra=("--created", created))

    def test_an_output_in_a_missing_directory_is_an_error_naming_it(self):
        code, errors, _ = self._main(output="missing/dir/sbom.json")
        self.assertEqual(code, 1)
        self.assertIn("missing", errors)

    def test_an_invalid_document_is_not_written(self):
        with mock.patch.object(
            gen_sbom, "validate_document", return_value=["bad thing"]
        ):
            self._fails("the SBOM is not valid: bad thing")

    def test_many_problems_are_cut_short(self):
        problems = [f"problem {i}" for i in range(14)]
        with mock.patch.object(gen_sbom, "validate_document", return_value=problems):
            self._fails("and 4 more")

    def test_the_options_end_up_in_the_document(self):
        code, _, doc = self._main(
            extra=("--name", "my-product", "--repo-url", "https://git.example.com/t/f")
        )
        self.assertEqual(code, 0)
        self.assertEqual(doc["packages"][0]["name"], "my-product")
        self.assertIn("git.example.com/t/f", doc["packages"][0]["downloadLocation"])

    def test_check_validates_the_document_and_writes_nothing(self):
        with mock.patch.object(gen_sbom, "validate_document", return_value=["bad"]):
            self._fails("not valid", extra=("--check",))
        code, _, doc = self._main(extra=("--check",))
        self.assertEqual(code, 0)
        self.assertIsNone(doc)

    def test_check_needs_no_commit_or_time_and_still_builds_the_document(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_repo(root)
            (root / "Cargo.lock").write_text(_LOCK_A, encoding="utf-8")
            (root / "MODULE.bazel.lock").write_text(_MODULE_LOCK, encoding="utf-8")
            with mock.patch.dict(os.environ, {"CI": "", "GITHUB_ACTIONS": ""}):
                with mock.patch.object(
                    gen_sbom, "validate_document", wraps=gen_sbom.validate_document
                ) as validate:
                    code = gen_sbom.main(
                        [
                            "--check",
                            *_SKIP_CHECKS,
                            "--repo-root",
                            tmp,
                            "--cargo-lock",
                            str(root / "Cargo.lock"),
                            "--module-lock",
                            str(root / "MODULE.bazel.lock"),
                        ]
                    )
            self.assertEqual(code, 0)
            validate.assert_called_once()


class ValidateDocumentTest(unittest.TestCase):
    def setUp(self):
        self.good = gen_sbom.build_spdx(
            "openprot", _COMMIT, "2026-12-11T15:00:00Z", _collect()
        )
        self.doc = copy.deepcopy(self.good)

    def _problems(self):
        return gen_sbom.validate_document(self.doc)

    def _first_crate(self):
        return next(p for p in self.doc["packages"] if "checksums" in p)

    def test_a_document_of_the_script_is_valid(self):
        self.assertEqual(self._problems(), [])

    def test_a_document_with_the_graph_and_first_party_packages_is_valid(self):
        packages = gen_sbom.collect_packages(
            [_GRAPH_LOCK, _LOCK_A],
            _MODULE_LOCK,
            None,
            None,
            ["w/Cargo.lock", "a/Cargo.lock"],
        )
        doc = gen_sbom.build_spdx("o", _COMMIT, "2026-12-11T15:00:00Z", packages)
        self.assertEqual(gen_sbom.validate_document(doc), [])

    def _assert_problem(self, text):
        problems = self._problems()
        self.assertTrue(any(text in p for p in problems), problems)

    def test_a_wrong_header_is_reported(self):
        for field, value, text in (
            ("spdxVersion", "SPDX-2.2", "spdxVersion"),
            ("dataLicense", "MIT", "dataLicense"),
            ("SPDXID", "SPDXRef-Other", "document SPDXID"),
            ("name", "", "no name"),
            ("documentNamespace", "", "no documentNamespace"),
        ):
            with self.subTest(field=field):
                self.doc = copy.deepcopy(self.good)
                self.doc[field] = value
                self._assert_problem(text)

    def test_a_creation_time_that_is_not_utc_is_reported(self):
        for created in ("2026-12-11T15:00:00+01:00", "2026-12-11", ""):
            with self.subTest(created=created):
                self.doc = copy.deepcopy(self.good)
                self.doc["creationInfo"]["created"] = created
                self._assert_problem("created is")

    def test_creators_are_checked(self):
        self.doc["creationInfo"]["creators"] = []
        self._assert_problem("no creators")
        self.doc["creationInfo"]["creators"] = ["openprot"]
        self._assert_problem("'openprot' is malformed")

    def test_an_spdx_id_with_other_characters_is_reported(self):
        self._first_crate()["SPDXID"] = "SPDXRef-has space"
        self._assert_problem("has the SPDXID")

    def test_a_repeated_spdx_id_is_reported(self):
        self.doc["packages"][2]["SPDXID"] = self.doc["packages"][1]["SPDXID"]
        self._assert_problem("used twice")

    def test_a_missing_field_is_reported(self):
        for field in ("name", "versionInfo", "downloadLocation"):
            with self.subTest(field=field):
                self.doc = copy.deepcopy(self.good)
                del self._first_crate()[field]
                self._assert_problem(f"has no {field}")

    def test_missing_license_fields_and_analysis_flag_are_reported(self):
        for field in ("licenseConcluded", "licenseDeclared", "copyrightText"):
            with self.subTest(field=field):
                self.doc = copy.deepcopy(self.good)
                del self._first_crate()[field]
                self._assert_problem(f"has no {field}")
        self.doc = copy.deepcopy(self.good)
        self._first_crate()["filesAnalyzed"] = True
        self._assert_problem("filesAnalyzed")

    def test_a_checksum_that_is_not_a_sha256_is_reported(self):
        for value in ("00", "g" * 64, "A" * 64, "a" * 63, "a" * 65, ""):
            with self.subTest(value=value):
                self.doc = copy.deepcopy(self.good)
                self._first_crate()["checksums"] = [
                    {"algorithm": "SHA256", "checksumValue": value}
                ]
                self._assert_problem("has the checksum")

    def test_another_checksum_algorithm_is_reported(self):
        self._first_crate()["checksums"] = [
            {"algorithm": "SHA1", "checksumValue": "a" * 40}
        ]
        self._assert_problem("has the checksum")

    def test_a_package_url_that_is_malformed_is_reported(self):
        for locator in (
            "cargo/x@1",
            "pkg:cargo/x",
            "pkg:cargo/@1",
            "pkg:Cargo/x@1",
            "pkg:cargo/x@ 1",
        ):
            with self.subTest(locator=locator):
                self.doc = copy.deepcopy(self.good)
                self._first_crate()["externalRefs"][0]["referenceLocator"] = locator
                self._assert_problem("package URL")

    def test_a_supplier_that_is_malformed_is_reported(self):
        self._first_crate()["supplier"] = "crates.io"
        self._assert_problem("the supplier")
        self._first_crate()["supplier"] = "Organization: crates.io"
        self.assertEqual(self._problems(), [])
        self._first_crate()["supplier"] = "NOASSERTION"
        self.assertEqual(self._problems(), [])

    def test_a_relationship_to_a_package_that_is_not_there_is_reported(self):
        self.doc["relationships"].append(
            {
                "spdxElementId": "SPDXRef-RootPackage",
                "relationshipType": "DEPENDS_ON",
                "relatedSpdxElement": "SPDXRef-Package-nothing-1",
            }
        )
        self._assert_problem("which is not in the document")

    def test_an_unknown_relationship_type_is_reported(self):
        self.doc["relationships"][1]["relationshipType"] = "CONTAINS"
        self._assert_problem("unknown type")

    def test_a_relationship_listed_twice_is_reported(self):
        self.doc["relationships"].append(dict(self.doc["relationships"][1]))
        self._assert_problem("listed twice")

    def test_a_package_that_nothing_relates_is_reported(self):
        self.doc["relationships"] = [
            r
            for r in self.doc["relationships"]
            if r["relatedSpdxElement"] != self.doc["packages"][1]["SPDXID"]
        ]
        self._assert_problem("is not related to the root")

    def test_a_document_that_describes_nothing_or_two_roots_is_reported(self):
        describes = self.doc["relationships"][0]
        self.doc["relationships"] = self.doc["relationships"][1:]
        self._assert_problem("describes 0 packages")
        self.doc["relationships"] = [
            describes,
            dict(describes, relatedSpdxElement=self.doc["packages"][1]["SPDXID"]),
        ] + self.doc["relationships"]
        self._assert_problem("describes 2 packages")

    def test_a_tool_relationship_ties_a_package_to_the_root(self):
        crate = self._first_crate()["SPDXID"]
        self.doc["relationships"] = [
            r for r in self.doc["relationships"] if r["relatedSpdxElement"] != crate
        ] + [
            {
                "spdxElementId": crate,
                "relationshipType": "DEV_TOOL_OF",
                "relatedSpdxElement": "SPDXRef-RootPackage",
            }
        ]
        self.assertEqual(self._problems(), [])

    def test_an_empty_document_is_reported_many_ways(self):
        self.assertGreater(len(gen_sbom.validate_document({})), 4)


def _sri(algorithm, byte):
    sizes = {"sha256": 32, "sha384": 48, "sha512": 64}
    return f"{algorithm}-" + base64.b64encode(bytes([byte]) * sizes[algorithm]).decode()


def _source_json(url="https://example.com/a-1.tar.gz", integrity=None, **extra):
    data = {
        "integrity": _sri("sha256", 0xAB) if integrity is None else integrity,
        "url": url,
        "strip_prefix": "a-1",
    }
    return json.dumps(data | extra)


class FakeRegistry:
    """The source.json files of a registry, by module, and what was asked for."""

    def __init__(self, modules):
        self.texts = {}
        self.calls = []
        hashes = {}
        for (name, version), text in modules.items():
            url = f"https://bcr.bazel.build/modules/{name}/{version}/source.json"
            self.texts[url] = text.encode()
            hashes[url] = hashlib.sha256(text.encode()).hexdigest()
        self.lock = json.dumps({"registryFileHashes": hashes})

    def fetch(self, url):
        self.calls.append(url)
        return self.texts[url]

    def downloader(self, **kwargs):
        return gen_sbom.Downloader(
            fetch=self.fetch, sleep=lambda seconds: None, **kwargs
        )


class DownloaderTest(unittest.TestCase):
    def setUp(self):
        self.data = b"the file"
        self.sha = hashlib.sha256(self.data).hexdigest()
        self.url = "https://example.com/f"

    def _downloader(self, fetch, **kwargs):
        self.sleeps = []
        return gen_sbom.Downloader(fetch=fetch, sleep=self.sleeps.append, **kwargs)

    def test_a_file_with_the_pinned_hash_is_returned(self):
        calls = []
        downloader = self._downloader(lambda url: calls.append(url) or self.data)
        self.assertEqual(downloader.get(self.url, self.sha), self.data)
        self.assertEqual(calls, [self.url])

    def test_a_file_with_another_hash_is_an_error_that_names_both(self):
        downloader = self._downloader(lambda url: b"substituted")
        with self.assertRaises(ValueError) as raised:
            downloader.get(self.url, self.sha)
        message = str(raised.exception)
        self.assertIn(self.url, message)
        self.assertIn(self.sha, message)
        self.assertIn(hashlib.sha256(b"substituted").hexdigest(), message)

    def test_only_https_is_downloaded(self):
        calls = []
        downloader = self._downloader(lambda url: calls.append(url) or self.data)
        for url in (
            "http://example.com/f",
            "ftp://example.com/f",
            "file:///etc/passwd",
            "example.com/f",
            "",
        ):
            with self.subTest(url=url):
                with self.assertRaisesRegex(ValueError, "only https"):
                    downloader.get(url, self.sha)
        self.assertEqual(calls, [])

    def test_a_hash_that_is_not_a_sha256_is_refused_before_any_download(self):
        calls = []
        downloader = self._downloader(lambda url: calls.append(url) or self.data)
        for value in ("", "abc", "A" * 64, "g" * 64, "a" * 63, "a" * 65):
            with self.subTest(value=value):
                with self.assertRaisesRegex(ValueError, "not a SHA-256"):
                    downloader.get(self.url, value)
        self.assertEqual(calls, [])

    def test_a_failed_download_is_tried_again_with_a_longer_wait(self):
        attempts = []

        def fetch(url):
            attempts.append(url)
            if len(attempts) < 3:
                raise OSError("connection reset")
            return self.data

        downloader = self._downloader(fetch)
        self.assertEqual(downloader.get(self.url, self.sha), self.data)
        self.assertEqual(len(attempts), 3)
        self.assertEqual(self.sleeps, [1, 2])

    def test_a_download_that_keeps_failing_is_an_error_naming_the_url(self):
        def fetch(url):
            raise OSError("no route to host")

        downloader = self._downloader(fetch)
        with self.assertRaisesRegex(
            ValueError, "cannot download https://example.com/f: no route"
        ) as raised:
            downloader.get(self.url, self.sha)
        self.assertIsInstance(raised.exception.__cause__, OSError)
        self.assertEqual(len(self.sleeps), 2)

    def test_an_error_that_is_not_a_network_error_is_not_tried_again(self):
        attempts = []

        def fetch(url):
            attempts.append(url)
            raise ValueError("too large")

        with self.assertRaisesRegex(ValueError, "too large"):
            self._downloader(fetch).get(self.url, self.sha)
        self.assertEqual(len(attempts), 1)

    def test_a_cache_keeps_the_file_by_its_hash_and_serves_a_later_run_offline(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp) / "cache"
            self._downloader(lambda url: self.data, cache_dir=cache).get(
                self.url, self.sha
            )
            self.assertEqual((cache / self.sha).read_bytes(), self.data)
            self.assertEqual([p.name for p in cache.iterdir()], [self.sha])

            def offline(url):
                raise AssertionError("the network was used")

            self.assertEqual(
                self._downloader(offline, cache_dir=cache).get(self.url, self.sha),
                self.data,
            )

    def test_a_cached_file_is_checked_again_and_fetched_anew_if_it_changed(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp)
            (cache / self.sha).write_bytes(b"damaged")
            calls = []
            downloader = self._downloader(
                lambda url: calls.append(url) or self.data, cache_dir=cache
            )
            self.assertEqual(downloader.get(self.url, self.sha), self.data)
            self.assertEqual(calls, [self.url])
            self.assertEqual((cache / self.sha).read_bytes(), self.data)

    def test_a_file_with_the_wrong_hash_is_never_cached(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp) / "cache"
            downloader = self._downloader(lambda url: b"substituted", cache_dir=cache)
            with self.assertRaises(ValueError):
                downloader.get(self.url, self.sha)
            self.assertFalse(cache.exists() and any(cache.iterdir()))

    def test_without_a_cache_directory_nothing_is_written(self):
        with tempfile.TemporaryDirectory() as tmp:
            before = set(Path(tmp).iterdir())
            self._downloader(lambda url: self.data).get(self.url, self.sha)
            self.assertEqual(set(Path(tmp).iterdir()), before)

    def test_fetch_url_reads_a_url_and_refuses_one_that_is_too_large(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "f"
            path.write_bytes(b"x" * 10)
            self.assertEqual(gen_sbom._fetch_url(path.as_uri()), b"x" * 10)
            with mock.patch.object(gen_sbom, "_MAX_DOWNLOAD_BYTES", 5):
                with self.assertRaisesRegex(ValueError, "larger than 5 bytes"):
                    gen_sbom._fetch_url(path.as_uri())


class BcrSourceTest(unittest.TestCase):
    def _package(self, text, name="a", version="1.0", lock_hash="c" * 64):
        return gen_sbom._bcr_source(name, version, text, lock_hash)

    def test_an_archive_has_its_url_and_sha256(self):
        package = self._package(_source_json(url="https://github.com/o/a/a-1.tar.gz"))
        self.assertEqual(package.download_location, "https://github.com/o/a/a-1.tar.gz")
        self.assertEqual(package.sha256, "ab" * 32)
        self.assertEqual(package.checksums, ())
        self.assertEqual(package.purl, "pkg:generic/a@1.0")

    def test_a_sha512_or_sha384_archive_has_that_checksum_and_no_sha256(self):
        for algorithm, digits, name in (
            ("sha512", 128, "SHA512"),
            ("sha384", 96, "SHA384"),
        ):
            with self.subTest(algorithm=algorithm):
                package = self._package(_source_json(integrity=_sri(algorithm, 0xCD)))
                self.assertIsNone(package.sha256)
                self.assertEqual(package.checksums, ((name, "cd" * (digits // 2)),))

    def test_an_integrity_that_is_not_usable_is_an_error_naming_the_module(self):
        for integrity in (
            "",
            "sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            "md5-xx",
            "sha256",
            "sha256-!!!!",
            "sha256-AAAA",
            "sha512-" + _sri("sha256", 1)[7:],
        ):
            with self.subTest(integrity=integrity):
                with self.assertRaisesRegex(ValueError, "a 1.0"):
                    self._package(_source_json(integrity=integrity))

    def test_a_git_repository_has_its_remote_and_commit(self):
        text = json.dumps(
            {
                "type": "git_repository",
                "remote": "https://github.com/o/r.git",
                "commit": "a" * 40,
            }
        )
        package = self._package(text)
        self.assertEqual(
            package.download_location, "git+https://github.com/o/r.git@" + "a" * 40
        )
        self.assertIsNone(package.sha256)

    def test_a_git_repository_without_a_commit_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "no remote or no commit"):
            self._package(json.dumps({"type": "git_repository", "remote": "https://x"}))

    def test_a_type_that_has_no_source_to_list_is_an_error(self):
        for kind in ("local_path", "other"):
            with self.subTest(kind=kind):
                with self.assertRaisesRegex(ValueError, f"unsupported type '{kind}'"):
                    self._package(json.dumps({"type": kind, "path": "/x"}))

    def test_an_archive_without_a_url_is_an_error(self):
        for text in (
            json.dumps({"integrity": _sri("sha256", 1)}),
            json.dumps({"url": "", "integrity": _sri("sha256", 1)}),
            json.dumps({"url": 3, "integrity": _sri("sha256", 1)}),
        ):
            with self.subTest(text=text):
                with self.assertRaisesRegex(ValueError, "has no url"):
                    self._package(text)

    def test_a_file_that_is_not_json_or_not_an_object_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "a 1.0 is not JSON"):
            self._package("{not json")
        with self.assertRaisesRegex(ValueError, "is not an object"):
            self._package("[1, 2]")

    def test_the_registry_patches_and_overlay_are_listed_in_order(self):
        text = _source_json(
            patches={"b.patch": "sha256-bbb=", "a.patch": "sha256-aaa="},
            overlay={"BUILD.bazel": "sha256-ccc="},
        )
        comment = self._package(text).comment
        self.assertIn("The registry adds: ", comment)
        self.assertLess(
            comment.index("patch a.patch (sha256-aaa=)"), comment.index("patch b.patch")
        )
        self.assertIn("overlay BUILD.bazel (sha256-ccc=)", comment)

    def test_the_comment_says_the_file_was_downloaded_and_checked(self):
        comment = self._package(_source_json(), lock_hash="d" * 64).comment
        self.assertIn("SHA-256 " + "d" * 64, comment)
        self.assertIn("downloaded and checked against the lockfile", comment)
        self.assertNotIn("registry adds", comment)


class DownloadedModulesTest(unittest.TestCase):
    def _registry(self):
        return FakeRegistry(
            {
                ("toml.bzl", "1.18.0.bcr.1"): _source_json(
                    url="https://github.com/o/toml/t.tar.gz"
                ),
                ("rules_rust", "0.70.0"): _source_json(
                    integrity=_sri("sha512", 7), url="https://github.com/o/rr/r.tar.gz"
                ),
                ("zlib", "1.3"): json.dumps(
                    {
                        "type": "git_repository",
                        "remote": "https://github.com/madler/zlib",
                        "commit": "e" * 40,
                    }
                ),
            }
        )

    def test_each_selected_module_is_downloaded_once_and_only_those(self):
        registry = self._registry()
        packages = gen_sbom.bazel_modules_from_lock(
            registry.lock, registry.downloader()
        )
        self.assertEqual(sorted(registry.calls), sorted(registry.texts))
        self.assertEqual(len(packages), 3)

    def test_the_modules_have_their_sources(self):
        registry = self._registry()
        by_name = {
            p.name: p
            for p in gen_sbom.bazel_modules_from_lock(
                registry.lock, registry.downloader()
            )
        }
        self.assertEqual(
            by_name["toml.bzl"].download_location, "https://github.com/o/toml/t.tar.gz"
        )
        self.assertEqual(by_name["toml.bzl"].sha256, "ab" * 32)
        self.assertEqual(by_name["rules_rust"].checksums, (("SHA512", "07" * 64),))
        self.assertEqual(
            by_name["zlib"].download_location,
            "git+https://github.com/madler/zlib@" + "e" * 40,
        )

    def test_the_order_does_not_depend_on_when_each_download_finishes(self):
        registry = self._registry()
        delays = {
            url: i * 0.02 for i, url in enumerate(reversed(sorted(registry.texts)))
        }

        def slow(url):
            time.sleep(delays[url])
            return registry.texts[url]

        downloader = gen_sbom.Downloader(fetch=slow)
        first = gen_sbom.bazel_modules_from_lock(registry.lock, downloader)
        second = gen_sbom.bazel_modules_from_lock(registry.lock, registry.downloader())
        self.assertEqual(first, second)

    def test_a_source_json_that_does_not_have_the_lockfile_hash_fails_the_run(self):
        registry = self._registry()
        url = "https://bcr.bazel.build/modules/zlib/1.3/source.json"
        registry.texts[url] = (
            b'{"type": "git_repository", "remote": "https://evil", "commit": "'
            + b"f" * 40
            + b'"}'
        )
        with self.assertRaisesRegex(
            ValueError, "zlib/1.3/source.json has the SHA-256 .* the lockfile says"
        ):
            gen_sbom.bazel_modules_from_lock(registry.lock, registry.downloader())

    def test_a_download_that_fails_fails_the_run_and_names_the_file(self):
        registry = self._registry()

        def broken(url):
            raise OSError("offline")

        downloader = gen_sbom.Downloader(fetch=broken, sleep=lambda s: None)
        with self.assertRaisesRegex(
            ValueError, "cannot download https://bcr.bazel.build/modules/"
        ):
            gen_sbom.bazel_modules_from_lock(registry.lock, downloader)

    def test_a_module_from_another_registry_fails_before_any_download(self):
        registry = self._registry()
        data = json.loads(registry.lock)
        data["registryFileHashes"]["https://example.com/modules/x/1/source.json"] = (
            "a" * 64
        )
        with self.assertRaisesRegex(ValueError, "not from bcr.bazel.build"):
            gen_sbom.bazel_modules_from_lock(json.dumps(data), registry.downloader())
        self.assertEqual(registry.calls, [])

    def test_a_lockfile_hash_that_is_not_a_sha256_is_refused(self):
        with self.assertRaisesRegex(ValueError, "not a SHA-256"):
            gen_sbom.bazel_modules_from_lock(
                _MODULE_LOCK, gen_sbom.Downloader(fetch=lambda url: b"")
            )

    def test_without_a_downloader_nothing_is_downloaded_and_the_modules_are_as_before(
        self,
    ):
        packages = gen_sbom.bazel_modules_from_lock(_MODULE_LOCK)
        for package in packages:
            self.assertEqual(
                package.download_location,
                f"https://bcr.bazel.build/modules/{package.name}/{package.version}/",
            )
            self.assertIsNone(package.sha256)
            self.assertIn("not of the module source", package.comment)

    def test_a_document_with_the_downloaded_modules_is_valid(self):
        registry = self._registry()
        packages = gen_sbom.collect_packages(
            [_LOCK_A], registry.lock, downloader=registry.downloader()
        )
        doc = gen_sbom.build_spdx("o", _COMMIT, "2026-12-11T15:00:00Z", packages)
        self.assertEqual(gen_sbom.validate_document(doc), [])
        module = next(p for p in doc["packages"] if p["name"] == "rules_rust")
        self.assertEqual(
            module["checksums"], [{"algorithm": "SHA512", "checksumValue": "07" * 64}]
        )

    def test_the_local_patches_are_still_added_to_a_downloaded_module(self):
        registry = self._registry()
        packages = gen_sbom.collect_packages(
            [_LOCK_A],
            registry.lock,
            patches={"rules_rust": (None, "Local patches applied: a.patch")},
            downloader=registry.downloader(),
        )
        comment = next(p for p in packages if p.name == "rules_rust").comment
        self.assertIn("downloaded and checked", comment)
        self.assertTrue(comment.endswith("Local patches applied: a.patch"))


class ModuleSupplierTest(unittest.TestCase):
    """A module is supplied by the registry, whatever host its archive is on.

    A real registry run had two modules whose archives are on hosts that name
    no owner (a SourceForge mirror and download.gnome.org). Deriving their
    supplier from the URL made it NOASSERTION, and the SBOM stopped passing the
    NTIA check.
    """

    _BCR = "Organization: Bazel Central Registry"

    def _registry(self):
        return FakeRegistry(
            {
                ("a", "1"): _source_json(url="https://github.com/o/a/a.tar.gz"),
                ("b", "1"): _source_json(
                    url="https://netcologne.dl.sourceforge.net/project/b/b-1.tar.gz"
                ),
                ("c", "1"): _source_json(
                    url="https://download.gnome.org/sources/c/1/c-1.tar.xz"
                ),
                ("d", "1"): json.dumps(
                    {
                        "type": "git_repository",
                        "remote": "https://gitlab.com/o/d",
                        "commit": "a" * 40,
                    }
                ),
            }
        )

    def test_a_downloaded_module_is_supplied_by_the_registry_on_any_host(self):
        registry = self._registry()
        packages = gen_sbom.bazel_modules_from_lock(
            registry.lock, registry.downloader()
        )
        for package in packages:
            with self.subTest(module=package.name):
                self.assertEqual(gen_sbom.supplier(package), self._BCR)

    def test_a_module_that_is_not_downloaded_has_the_same_supplier(self):
        for package in gen_sbom.bazel_modules_from_lock(_MODULE_LOCK):
            self.assertEqual(gen_sbom.supplier(package), self._BCR)

    def test_the_document_has_a_supplier_for_every_module(self):
        registry = self._registry()
        packages = gen_sbom.collect_packages(
            [_LOCK_A], registry.lock, downloader=registry.downloader()
        )
        doc = gen_sbom.build_spdx("o", _COMMIT, "2026-12-11T15:00:00Z", packages)
        for name in "abcd":
            module = next(p for p in doc["packages"] if p["name"] == name)
            self.assertEqual(module["supplier"], self._BCR)
        self.assertNotIn(
            "NOASSERTION",
            [p["supplier"] for p in doc["packages"] if p["name"] in "abcd"],
        )

    def test_the_supplier_does_not_change_with_download(self):
        registry = self._registry()
        before = gen_sbom.bazel_modules_from_lock(registry.lock)
        after = gen_sbom.bazel_modules_from_lock(registry.lock, registry.downloader())
        self.assertEqual(
            [gen_sbom.supplier(p) for p in before],
            [gen_sbom.supplier(p) for p in after],
        )

    def test_a_package_that_names_its_supplier_keeps_it(self):
        package = gen_sbom.Package(
            "x",
            "1",
            "pkg:generic/x@1",
            "https://github.com/o/r",
            supplier="Organization: Someone",
        )
        self.assertEqual(gen_sbom.supplier(package), "Organization: Someone")

    def test_without_a_named_supplier_the_location_decides_as_before(self):
        package = gen_sbom.Package(
            "x", "1", "pkg:generic/x@1", "https://github.com/o/r"
        )
        self.assertEqual(gen_sbom.supplier(package), "Organization: o")


class ValidateChecksumAlgorithmsTest(unittest.TestCase):
    def setUp(self):
        self.doc = gen_sbom.build_spdx("o", _COMMIT, "2026-12-11T15:00:00Z", _collect())
        self.crate = next(p for p in self.doc["packages"] if "checksums" in p)

    def test_sha384_and_sha512_of_the_right_length_are_accepted(self):
        for algorithm, digits in (("SHA384", 96), ("SHA512", 128)):
            with self.subTest(algorithm=algorithm):
                self.crate["checksums"] = [
                    {"algorithm": algorithm, "checksumValue": "a" * digits}
                ]
                self.assertEqual(gen_sbom.validate_document(self.doc), [])

    def test_a_digest_of_the_wrong_length_for_its_algorithm_is_reported(self):
        for algorithm, digits in (("SHA512", 64), ("SHA384", 128), ("SHA256", 96)):
            with self.subTest(algorithm=algorithm):
                self.crate["checksums"] = [
                    {"algorithm": algorithm, "checksumValue": "a" * digits}
                ]
                self.assertTrue(gen_sbom.validate_document(self.doc))

    def test_an_algorithm_the_script_does_not_write_is_reported(self):
        for algorithm in ("SHA1", "MD5", "sha256", ""):
            with self.subTest(algorithm=algorithm):
                self.crate["checksums"] = [
                    {"algorithm": algorithm, "checksumValue": "a" * 64}
                ]
                self.assertTrue(gen_sbom.validate_document(self.doc))


class DownloadOptionTest(unittest.TestCase):
    def _main(self, registry, extra=(), fetch=None):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_repo(root)
            (root / "Cargo.lock").write_text(_LOCK_A, encoding="utf-8")
            (root / "MODULE.bazel.lock").write_text(registry.lock, encoding="utf-8")
            args = [
                *_SKIP_CHECKS,
                "--repo-root",
                tmp,
                "--cargo-lock",
                str(root / "Cargo.lock"),
                "--module-lock",
                str(root / "MODULE.bazel.lock"),
                "--commit",
                _COMMIT,
                "--created",
                "2026-12-11T15:00:00Z",
                "--output",
                str(root / "sbom.json"),
                *extra,
            ]
            errors = io.StringIO()
            with mock.patch.dict(os.environ, {"CI": "", "GITHUB_ACTIONS": ""}):
                with mock.patch.object(gen_sbom, "_fetch_url", fetch or registry.fetch):
                    with contextlib.redirect_stderr(errors), contextlib.redirect_stdout(
                        io.StringIO()
                    ):
                        code = gen_sbom.main(args)
            out = root / "sbom.json"
            doc = json.loads(out.read_text(encoding="utf-8")) if out.exists() else None
            return code, errors.getvalue(), doc

    def _registry(self):
        return FakeRegistry(
            {("a", "1.0"): _source_json(url="https://github.com/o/a/a.tar.gz")}
        )

    def test_without_download_the_network_is_not_used(self):
        registry = self._registry()

        def forbidden(url):
            raise AssertionError("the network was used")

        code, errors, doc = self._main(registry, fetch=forbidden)
        self.assertEqual(code, 0, errors)
        module = next(p for p in doc["packages"] if p["name"] == "a")
        self.assertEqual(
            module["downloadLocation"], "https://bcr.bazel.build/modules/a/1.0/"
        )
        self.assertNotIn("checksums", module)

    def test_download_lists_the_source_of_each_module(self):
        registry = self._registry()
        code, errors, doc = self._main(registry, ("--download",))
        self.assertEqual(code, 0, errors)
        module = next(p for p in doc["packages"] if p["name"] == "a")
        self.assertEqual(module["downloadLocation"], "https://github.com/o/a/a.tar.gz")
        self.assertEqual(
            module["checksums"], [{"algorithm": "SHA256", "checksumValue": "ab" * 32}]
        )

    def test_download_with_a_substituted_file_fails_and_writes_nothing(self):
        registry = self._registry()
        url = next(iter(registry.texts))
        registry.texts[url] = b"{}"
        code, errors, doc = self._main(registry, ("--download",))
        self.assertEqual(code, 1)
        self.assertIsNone(doc)
        self.assertIn("the lockfile says", errors)

    def test_download_with_a_failing_network_fails_and_writes_nothing(self):
        registry = self._registry()

        def broken(url):
            raise OSError("offline")

        with mock.patch.object(gen_sbom.time, "sleep", lambda s: None):
            code, errors, doc = self._main(registry, ("--download",), fetch=broken)
        self.assertEqual(code, 1)
        self.assertIsNone(doc)
        self.assertIn(
            "cannot download https://bcr.bazel.build/modules/a/1.0/source.json", errors
        )

    def test_a_cache_directory_serves_the_next_run_offline(self):
        registry = self._registry()
        with tempfile.TemporaryDirectory() as cache:
            code, _, first = self._main(registry, ("--download", "--cache-dir", cache))
            self.assertEqual(code, 0)

            def forbidden(url):
                raise AssertionError("the network was used")

            code, errors, second = self._main(
                registry, ("--download", "--cache-dir", cache), fetch=forbidden
            )
            self.assertEqual(code, 0, errors)
            self.assertEqual(first, second)

    def test_a_cache_directory_without_download_is_refused(self):
        registry = self._registry()
        with self.assertRaises(SystemExit) as raised:
            self._main(registry, ("--cache-dir", "/tmp/x"))
        self.assertEqual(raised.exception.code, 2)

    def test_the_output_is_the_same_on_every_run(self):
        registry = self._registry()
        _, _, first = self._main(registry, ("--download",))
        _, _, second = self._main(registry, ("--download",))
        self.assertEqual(first, second)


if __name__ == "__main__":
    unittest.main()
