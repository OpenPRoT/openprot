# AST1060

Firmware for the ASPEED AST1060 chip, on the Pigweed kernel. This directory is
the AST1060 product class. "Terminology" in
[`docs/src/architecture.md`](../../docs/src/architecture.md) defines "product"
and "chip".

## Products

`chip/` holds the code that every product uses, such as the entry code, the
console, the peripheral drivers and the service backends. Each product has a
directory here, which defines its Bazel platform, and a config in the root
`.bazelrc`, which builds for that Bazel platform and runs the tests on the
product.

| Directory       | Config                 | Runs on                                                  |
| --------------- | ---------------------- | -------------------------------------------------------- |
| `qemu/`         | `ast1060_qemu`         | QEMU's `ast1030-evb` machine                             |
| `test_harness/` | `ast1060_test_harness` | The [AST1060 Test Harness board](test_harness/BOARDS.md) |

`ast1060_system_image` in `defs.bzl` defines a firmware image as one Bazel
target per product, named `<image>_<product>` after the product's directory.
`<image>`, with no product in the name, is the image of the product that the
config selects, or the test harness's image without a config.

## Building

Build everything in the AST1060 class with:

```console
bazel build //product/ast1060/...
```

Run the AST1060 tests with:

```console
bazel test //product/ast1060/...
```

This builds the AST1060 tests and any required dependencies. Firmware-backed
tests are skipped unless a runner is configured.

## MMIO Policy

Raw register access (`Pac::ptr()`, `steal()`, volatile) is allowed only in a
legacy peripheral's `registers.rs` and in `chip/peripherals/tokens.rs`, where the ownership
tokens are made. Token-owned drivers reach their registers through the PAC peripheral they
own. See [`MMIO.md`](MMIO.md) for the rules, the safety
invariants, and how CI checks them.

## Running Tests Under QEMU

Run the full AST1060 test suite under QEMU with:

```console
bazel test --config=ast1060_qemu //product/ast1060/...
```

The `ast1060_qemu` config launches images under QEMU (`ast1030-evb` machine)
using a local sentinel-based runner. Pass/fail is signalled by the firmware
writing `TEST_RESULT:PASS` or `TEST_RESULT:FAIL` to UART. See
`product/ast1060/tests/README.md` for details.

For more detailed failures:

```console
bazel test --config=ast1060_qemu --verbose_failures //product/ast1060/...
```

## Running Tests On Hardware

Run the AST1060 tests on the Test Harness board, attached to a Raspberry Pi test
fixture, with:

```console
AST1060_TEST_HARNESS_PI_HOST=<user>@<pi-host> bazel test --config=ast1060_test_harness //product/ast1060/tests/...
```

Key-based SSH auth to the Pi is required. See `product/ast1060/tests/README.md`
for the fixture details.

### Flaky Test Assessment

To check the hardware tests for flakiness, run each test multiple times with
result caching disabled:

Using Pigweed workflow

```console
AST1060_TEST_HARNESS_PI_HOST=<user>@<pi-host> ./pw flaky
```

Or directly with Bazel

```console
AST1060_TEST_HARNESS_PI_HOST=<user>@<pi-host> bazel test \
  --runs_per_test=2 \
  --runs_per_test_detects_flakes \
  --cache_test_results=no \
  --keep_going \
  --test_output=errors \
  --config=ast1060_test_harness \
  //product/ast1060/tests/...
```

- `--runs_per_test=3` runs every test thrice (increase for a stricter check).
- `--runs_per_test_detects_flakes` reports a test that passes in some runs and
  fails in others as `FLAKY` instead of `FAILED`.
- `--cache_test_results=no` forces real runs on the board.
- `--keep_going` continues past failures so the whole suite is assessed.
- `--test_output=errors` prints the log of failing runs.

## Notes

- `bazel build //product/ast1060/...` builds everything in the AST1060 class.
- `bazel test //product/ast1060/...` builds the AST1060 tests and any required
  dependencies, but skips bare-metal test execution.
- `bazel test --config=ast1060_qemu //product/ast1060/...` executes the AST1060
  system-image tests under QEMU.