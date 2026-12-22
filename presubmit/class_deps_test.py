# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
"""Tests for the class_deps presubmit check."""

import tempfile
import unittest
from pathlib import Path

from pw_presubmit.presubmit import PresubmitFailure
from pw_presubmit.presubmit_context import PresubmitContext

from presubmit.class_deps import class_deps_check, find_violations, read_products

_PRODUCTS = frozenset(("emulator", "fpga"))


def _violations(path: str, source: str) -> list[tuple[int, str]]:
    return find_violations(path, source, _PRODUCTS)


class FindViolationsTest(unittest.TestCase):
    def test_flags_class_label_in_shared_dirs(self):
        src = 'load("//product/caliptra_mcu:defs.bzl", "X")\n'
        for path in (
            "hal/a/BUILD.bazel",
            "services/a/BUILD.bazel",
            "util/a/BUILD.bazel",
            "drivers/a/BUILD.bazel",
        ):
            self.assertEqual(
                _violations(path, src), [(1, "//product/caliptra_mcu")], path
            )

    def test_flags_class_label_in_shared_product_file(self):
        src = 'x = select({"//product/ast1060/chip:pw_kernel_target": []})\n'
        self.assertEqual(
            _violations("product/defs.bzl", src), [(1, "//product/ast1060/chip")]
        )

    def test_flags_repo_prefixed_labels(self):
        src = 'deps = ["@//product/earlgrey/chip:a", "@@//product/earlgrey"]\n'
        self.assertEqual(
            _violations("util/a/BUILD.bazel", src),
            [(1, "@//product/earlgrey/chip"), (1, "@@//product/earlgrey")],
        )

    def test_allows_shared_labels(self):
        src = 'load("//product:defs.bzl", "K")\ndeps = ["//util/pec", "@platforms//os:none"]\n'
        self.assertEqual(_violations("services/a/BUILD.bazel", src), [])

    def test_allows_own_class(self):
        src = 'deps = ["//product/earlgrey/chip:a", "//product/earlgrey/qemu"]\n'
        self.assertEqual(_violations("product/earlgrey/tests/BUILD.bazel", src), [])

    def test_flags_other_class(self):
        src = 'deps = ["//product/ast1060/chip/peripherals"]\n'
        self.assertEqual(
            _violations("product/earlgrey/BUILD.bazel", src),
            [(1, "//product/ast1060/chip/peripherals")],
        )

    def test_allows_base_class_outside_its_products(self):
        src = 'deps = ["//product/caliptra_mcu/chip/peripherals/i3c", "//product/caliptra_mcu:defs.bzl"]\n'
        self.assertEqual(_violations("product/ast1080/BUILD.bazel", src), [])

    def test_flags_base_class_products(self):
        src = 'deps = ["//product/caliptra_mcu/emulator:a"]\n'
        self.assertEqual(
            _violations("product/ast1080/BUILD.bazel", src),
            [(1, "//product/caliptra_mcu/emulator")],
        )

    def test_ignores_unquoted_and_other_dirs(self):
        src = "# //product/caliptra_mcu/tooling:render fills them in\n"
        self.assertEqual(_violations("util/a/BUILD.bazel", src), [])
        src = 'deps = ["//product/caliptra_mcu/chip"]\n'
        self.assertEqual(_violations("presubmit/BUILD.bazel", src), [])
        self.assertEqual(_violations("third_party/a/BUILD.bazel", src), [])


class ReadProductsTest(unittest.TestCase):
    def test_reads_list(self):
        src = 'load("//x:y.bzl", "z")\n\nPRODUCTS = [\n    "a",\n    "b",\n]\n'
        self.assertEqual(read_products(src), frozenset(("a", "b")))

    def test_rejects_missing_list(self):
        with self.assertRaises(ValueError):
            read_products('OTHER = ["a"]\n')


class ClassDepsCheckTest(unittest.TestCase):
    def _run(self, files: dict[str, str]) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            defs = root / "product/caliptra_mcu/defs.bzl"
            defs.parent.mkdir(parents=True)
            defs.write_text('PRODUCTS = ["emulator"]\n')
            paths = []
            for name, source in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(source)
                paths.append(path)
            ctx = PresubmitContext.create_for_testing(root=root, paths=tuple(paths))
            # Run the wrapped function directly; the Check object applies the
            # path filter separately (see FilterTest).
            class_deps_check.substeps()[0](ctx)

    def test_fails_on_util_label_in_class(self):
        with self.assertRaises(PresubmitFailure):
            self._run(
                {"util/a/BUILD.bazel": 'deps = ["//product/caliptra_mcu/chip:a"]\n'}
            )

    def test_passes_when_clean(self):
        self._run({"util/a/BUILD.bazel": 'deps = ["//util/pec"]\n'})


class FilterTest(unittest.TestCase):
    def test_selects_build_files(self):
        matches = class_deps_check.filter.matches
        self.assertTrue(matches("util/a/BUILD.bazel"))
        self.assertTrue(matches("product/defs.bzl"))
        self.assertFalse(matches("util/a/lib.rs"))
        self.assertFalse(matches("third_party/a/BUILD.bazel"))


if __name__ == "__main__":
    unittest.main()
