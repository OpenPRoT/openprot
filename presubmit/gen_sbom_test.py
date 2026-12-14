# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Tests for the release SBOM generator."""

import json
import tempfile
import unittest
from pathlib import Path

from presubmit import gen_sbom

_CARGO_LOCK = """\
version = 4

[[package]]
name = "bitflags"
version = "2.9.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "1b8e56985ec62d17e9c1001dc89c88ecd7dc08e47eba5ec7c29c7b5eeecde967"

[[package]]
name = "embedded-io"
version = "0.6.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "edd0f118536f44f5ccd48bcb8b111bdc3de888b58c74639dfb034a357d0f206d"

[[package]]
name = "mctp"
version = "0.2.0"
source = "git+https://github.com/CodeConstruct/mctp-rs.git?rev=9e52b626863b916d900ca1ddfdd9215baf0f80fc#9e52b626863b916d900ca1ddfdd9215baf0f80fc"

[[package]]
name = "unused-crate"
version = "1.0.0+build.5"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000000"

[[package]]
name = "openprot-local"
version = "0.1.0"
"""

_MODULE_BAZEL = """\
bazel_dep(name = "pigweed")

git_override(
    module_name = "pigweed",
    commit = "e21bf7763475a456efdcc49dafb651ef952b3be1",
    patch_strip = 1,
    patches = [
        "//third_party/pigweed:one.patch",
        "//third_party/pigweed:two.patch",
    ],
    remote = "https://pigweed.googlesource.com/pigweed/pigweed",
)

git_override(
    module_name = "ureg",
    commit = "4762ed5eef323a4267720a6b6da287c88738f901",
    remote = "https://github.com/chipsalliance/caliptra-ureg",
)
"""

_PAC_BZL = """\
load("@bazel_tools//tools/build_defs/repo:git.bzl", "git_repository")
load("@bazel_tools//tools/build_defs/repo:http.bzl", "http_archive")

def _ast1060_pac_impl(module_ctx):
    http_archive(
        name = "vcell",
        urls = ["https://crates.io/api/v1/crates/vcell/0.1.2/download"],
        type = "tar.gz",
        strip_prefix = "vcell-0.1.2",
        build_file = "@@//third_party:vcell.BUILD.bazel",
        sha256 = "876e32dcadfe563a4289e994f7cb391197f362b6315dc45e8ba4aa6f564a4b3c",
    )

    git_repository(
        name = "ast1060_pac",
        remote = "https://github.com/AspeedTech-BMC/ast1060-pac.git",
        commit = "35ce8190e9b40deff918300b69d23079ca15a3f4",
        build_file = "@@//third_party:ast1060_pac.BUILD.bazel",
    )
"""

_LABELS = """\
@@rules_rust++crate+rust_crates__bitflags-2.9.1//:bitflags (a1b2c3d)
@@rules_rust++crate+rust_crates__embedded-io-0.6.1//:embedded_io (a1b2c3d)
@@rules_rust++crate+rust_crates__embedded-io-0.6.1//:embedded_io (e4f5a6b)
@@rules_rust++crate+rust_crates__mctp-0.2.0//:mctp (a1b2c3d)
@@pigweed+//pw_kernel/kernel:kernel (a1b2c3d)
@@+ast1060_pac_ext+ast1060_pac//:ast1060_pac (a1b2c3d)
@@+ast1060_pac_ext+vcell//:vcell (a1b2c3d)
@@platforms//os:linux (null)
//target/ast10x0:entry (a1b2c3d)
"""


def _collect(labels=_LABELS, **kwargs):
    return gen_sbom.collect_packages(
        labels, _CARGO_LOCK, _MODULE_BAZEL, _PAC_BZL, **kwargs
    )


class CargoLockTest(unittest.TestCase):
    def test_skips_path_crates_and_keys_by_name_and_version(self):
        lock = gen_sbom.parse_cargo_lock(_CARGO_LOCK)
        self.assertIn("bitflags-2.9.1", lock)
        self.assertIn("mctp-0.2.0", lock)
        self.assertNotIn("openprot-local-0.1.0", lock)


class ClosureTest(unittest.TestCase):
    def test_repos_ignore_config_suffix_and_main_repo(self):
        repos = gen_sbom.repos_in_closure(_LABELS)
        self.assertIn("rules_rust++crate+rust_crates__bitflags-2.9.1", repos)
        self.assertIn("pigweed+", repos)
        self.assertIn("platforms", repos)
        self.assertNotIn("", repos)

    def test_only_closure_crates_are_listed(self):
        names = {p.name for p in _collect()}
        self.assertIn("bitflags", names)
        self.assertIn("embedded-io", names)
        self.assertNotIn("unused-crate", names)

    def test_duplicate_configurations_list_a_crate_once(self):
        packages = [p for p in _collect() if p.name == "embedded-io"]
        self.assertEqual(len(packages), 1)

    def test_crate_fields(self):
        by_name = {p.name: p for p in _collect()}
        bitflags = by_name["bitflags"]
        self.assertEqual(bitflags.purl, "pkg:cargo/bitflags@2.9.1")
        self.assertEqual(
            bitflags.download_location,
            "https://crates.io/api/v1/crates/bitflags/2.9.1/download",
        )
        self.assertEqual(
            bitflags.sha256,
            "1b8e56985ec62d17e9c1001dc89c88ecd7dc08e47eba5ec7c29c7b5eeecde967",
        )

    def test_git_crate_records_commit_and_has_no_checksum(self):
        mctp = {p.name: p for p in _collect()}["mctp"]
        self.assertEqual(
            mctp.download_location,
            "git+https://github.com/CodeConstruct/mctp-rs.git"
            "@9e52b626863b916d900ca1ddfdd9215baf0f80fc",
        )
        self.assertIsNone(mctp.sha256)

    def test_version_with_plus_is_percent_encoded_in_purl(self):
        labels = _LABELS + (
            "@@rules_rust++crate+rust_crates__unused-crate-1.0.0+build.5"
            "//:unused_crate (a1b2c3d)\n"
        )
        purls = {p.purl for p in _collect(labels)}
        self.assertIn("pkg:cargo/unused-crate@1.0.0%2Bbuild.5", purls)

    def test_unknown_crate_repo_is_an_error(self):
        labels = _LABELS + "@@x+crate+rust_crates__nope-9.9.9//:nope (a)\n"
        with self.assertRaisesRegex(ValueError, "not found in Cargo.lock"):
            _collect(labels)

    def test_no_crates_is_an_error(self):
        with self.assertRaisesRegex(ValueError, "no crates found"):
            _collect("@@pigweed+//pw_kernel/kernel:kernel (a)\n")

    def test_missing_required_component_is_an_error(self):
        labels = "\n".join(line for line in _LABELS.splitlines() if "vcell" not in line)
        with self.assertRaisesRegex(ValueError, "vcell"):
            _collect(labels)

    def test_required_can_be_relaxed(self):
        labels = "\n".join(line for line in _LABELS.splitlines() if "vcell" not in line)
        names = {p.name for p in _collect(labels, required=("pigweed",))}
        self.assertNotIn("vcell", names)


class PinsTest(unittest.TestCase):
    def test_pigweed_pin(self):
        pin = gen_sbom.parse_pigweed_pin(_MODULE_BAZEL)
        self.assertEqual(pin["commit"], "e21bf7763475a456efdcc49dafb651ef952b3be1")
        self.assertEqual(
            pin["patches"],
            ["third_party/pigweed/one.patch", "third_party/pigweed/two.patch"],
        )

    def test_missing_pigweed_override_is_an_error(self):
        with self.assertRaises(ValueError):
            gen_sbom.parse_pigweed_pin('bazel_dep(name = "pigweed")\n')

    def test_pac_pins(self):
        pins = gen_sbom.parse_pac_pins(_PAC_BZL)
        self.assertEqual(
            pins["ast1060_pac"]["commit"],
            "35ce8190e9b40deff918300b69d23079ca15a3f4",
        )
        self.assertEqual(pins["vcell"]["version"], "0.1.2")
        self.assertTrue(pins["vcell"]["sha256"].startswith("876e32dc"))

    def test_pigweed_package_hashes_patches(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "third_party/pigweed").mkdir(parents=True)
            (root / "third_party/pigweed/one.patch").write_bytes(b"one")
            (root / "third_party/pigweed/two.patch").write_bytes(b"two")
            packages = _collect(repo_root=root)
        pigweed = {p.name: p for p in packages}["pigweed"]
        self.assertEqual(
            pigweed.download_location,
            "git+https://pigweed.googlesource.com/pigweed/pigweed"
            "@e21bf7763475a456efdcc49dafb651ef952b3be1",
        )
        self.assertIn("third_party/pigweed/one.patch", pigweed.comment)
        # sha256("one")
        self.assertIn(
            "7692c3ad3540bb803c020b3aee66cd8887123234ea0c6e7143c0add73ff431ed",
            pigweed.comment,
        )

    def test_pac_purl_is_a_github_purl(self):
        pac = {p.name: p for p in _collect()}["ast1060-pac"]
        self.assertEqual(
            pac.purl,
            "pkg:github/aspeedtech-bmc/ast1060-pac"
            "@35ce8190e9b40deff918300b69d23079ca15a3f4",
        )


class SpdxTest(unittest.TestCase):
    def _document(self, labels=_LABELS):
        return gen_sbom.build_spdx(
            "erot",
            "0123456789abcdef0123456789abcdef01234567",
            "2026-12-11T10:00:00-05:00",
            _collect(labels, repo_root=None),
        )

    def test_document_header(self):
        doc = self._document()
        self.assertEqual(doc["spdxVersion"], "SPDX-2.3")
        self.assertEqual(doc["dataLicense"], "CC0-1.0")
        self.assertEqual(doc["SPDXID"], "SPDXRef-DOCUMENT")
        self.assertEqual(doc["creationInfo"]["created"], "2026-12-11T15:00:00Z")
        self.assertTrue(
            doc["documentNamespace"].endswith(
                "/spdx/erot-0123456789abcdef0123456789abcdef01234567"
            )
        )

    def test_spdx_ids_are_unique_and_valid(self):
        doc = self._document()
        ids = [p["SPDXID"] for p in doc["packages"]]
        self.assertEqual(len(ids), len(set(ids)))
        for spdx_id in ids:
            self.assertRegex(spdx_id, r"^SPDXRef-[A-Za-z0-9.-]+$")

    def test_every_dependency_is_related_to_the_root(self):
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
        doc = self._document()
        for package in doc["packages"][1:]:
            self.assertEqual(package["licenseConcluded"], "NOASSERTION")
            self.assertEqual(package["licenseDeclared"], "NOASSERTION")

    def test_output_does_not_depend_on_input_order(self):
        reordered = "\n".join(reversed(_LABELS.splitlines())) + "\n"
        self.assertEqual(self._document(), self._document(reordered))

    def test_output_is_stable_across_runs(self):
        self.assertEqual(json.dumps(self._document()), json.dumps(self._document()))

    def test_naive_timestamp_is_taken_as_utc(self):
        self.assertEqual(
            gen_sbom._utc_timestamp("2026-12-11T10:00:00"), "2026-12-11T10:00:00Z"
        )


class MainTest(unittest.TestCase):
    def _run(self, labels=_LABELS, extra=()):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "third_party/pigweed").mkdir(parents=True)
            (root / "third_party/pigweed/one.patch").write_bytes(b"one")
            (root / "third_party/pigweed/two.patch").write_bytes(b"two")
            files = {
                "labels.txt": labels,
                "Cargo.lock": _CARGO_LOCK,
                "MODULE.bazel": _MODULE_BAZEL,
                "ast1060_pac.bzl": _PAC_BZL,
            }
            for name, text in files.items():
                (root / name).write_text(text)
            out = root / "sbom.json"
            code = gen_sbom.main(
                [
                    "--labels",
                    str(root / "labels.txt"),
                    "--cargo-lock",
                    str(root / "Cargo.lock"),
                    "--module-bazel",
                    str(root / "MODULE.bazel"),
                    "--pac-bzl",
                    str(root / "ast1060_pac.bzl"),
                    "--repo-root",
                    str(root),
                    "--name",
                    "erot",
                    "--commit",
                    "0123456789abcdef0123456789abcdef01234567",
                    "--created",
                    "2026-12-11T15:00:00Z",
                    "--output",
                    str(out),
                    *extra,
                ]
            )
            return code, (json.loads(out.read_text()) if out.exists() else None)

    def test_writes_a_document(self):
        code, doc = self._run()
        self.assertEqual(code, 0)
        self.assertEqual(doc["spdxVersion"], "SPDX-2.3")
        self.assertGreater(len(doc["packages"]), 1)

    def test_bad_input_returns_an_error_and_writes_nothing(self):
        code, doc = self._run(labels="//target/ast10x0:entry (a)\n")
        self.assertEqual(code, 1)
        self.assertIsNone(doc)


if __name__ == "__main__":
    unittest.main()
