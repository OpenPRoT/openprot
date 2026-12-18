# Earl Grey

Firmware for the OpenTitan Earl Grey chip, on the Pigweed kernel. This
directory is the Earl Grey product class. "Terminology" in
[`docs/src/architecture.md`](../../docs/src/architecture.md) defines "product"
and "chip".

## Products

`chip/` holds the code that every product uses, such as the entry code, the
console and the drivers. Each product has a directory here, which defines its
Bazel platform, and a config in the root `.bazelrc`, which builds for that
platform when it is passed as `--config=<config>`.

| Directory    | Config               | Runs on                    |
| ------------ | -------------------- | -------------------------- |
| `fpga/`      | `earlgrey_fpga`      | The CW310 and CW340 boards |
| `qemu/`      | `earlgrey_qemu`      | QEMU                       |
| `silicon/`   | `earlgrey_silicon`   | Earl Grey silicon          |
| `verilator/` | `earlgrey_verilator` | The Verilator simulation   |

[`third_party/qemu/README.md`](../../third_party/qemu/README.md) describes the
QEMU that the `qemu` product runs on.

## Building

`earlgrey_system_image` in `defs.bzl` defines a firmware image as one Bazel
target per product, named `<image>_<product>` after the product's directory. To
build the image of the IPC test for QEMU, run:

```bash
bazel build //product/earlgrey/tests/ipc/user:ipc_qemu
```

`:ipc`, with no product in the name, is the image of the product that the
config selects. This builds the same image:

```bash
bazel build --config=earlgrey_qemu //product/earlgrey/tests/ipc/user:ipc
```

Without a product config, `:ipc` is the silicon image.

## Testing

`opentitan_test` in `tooling/opentitan_runner.bzl` loads an image and checks
its console output. Its `interface` attribute selects what the image runs on. A
test has one `opentitan_test` target per interface. For the IPC test:

| Runs on   | `interface` | Command                                                                  |
| --------- | ----------- | ------------------------------------------------------------------------ |
| QEMU      | `qemu`      | `bazel test //product/earlgrey/tests/ipc/user:ipc_runner_qemu_test`      |
| Verilator | `verilator` | `bazel test //product/earlgrey/tests/ipc/user:ipc_runner_verilator_test` |
| CW310     | `hyper310`  | `bazel test //product/earlgrey/tests/ipc/user:ipc_runner_hyper310_test`  |
| CW340     | `hyper340`  | `bazel test //product/earlgrey/tests/ipc/user:ipc_runner_hyper340_test`  |
| Silicon   | `teacup`    | `bazel test //product/earlgrey/tests/ipc/user:ipc_runner_silicon_test`   |

The CW310, CW340 and silicon tests are tagged `hardware` and need the hardware
connected.

The kernel unit tests have targets for the two FPGA boards only:

```bash
bazel test --test_output=all --cache_test_results=no //product/earlgrey/tests/unittest_runner:hyper310_test
```

```bash
bazel test --test_output=all --cache_test_results=no //product/earlgrey/tests/unittest_runner:hyper340_test
```

`--test_output=all` prints the output of the test, and
`--cache_test_results=no` runs the test even if Bazel has a cached result.

[`docs/src/usage.md`](../../docs/src/usage.md) describes the `./pw` commands.
`./pw ci`, which runs on every pull request, includes `earlgrey_qemu_tests`
from `workflows.json`, which runs every test under `//product/earlgrey/...`
that is tagged `qemu`. `./pw upstream_pigweed` includes
`earlgrey_verilator_tests`, which runs the tests that are tagged `verilator`
and not `nightly_test`.

## Running a test on QEMU

To run a test on QEMU as well, add an `opentitan_test` to the `BUILD.bazel` of
the test, next to the ones for the other interfaces:

```python
opentitan_test(
    name = "<test>_qemu_test",
    timeout = "moderate",
    interface = "qemu",
    tags = ["qemu"],
    target = ":<image>_qemu",
)
```

`:<image>_qemu` is the QEMU image that `earlgrey_system_image` defines (see
[Building](#building)). The test ROM of the `qemu` product boots the image
without checking a signature, so the test has no `ecdsa_key` or `spx_key`. It
does not need the `nightly_test` tag, which keeps a Verilator test out of
`./pw upstream_pigweed`.

`workflows.json` needs no change, because `earlgrey_qemu_tests` selects tests
by the `qemu` tag.

`ipc_runner_qemu_test` in `product/earlgrey/tests/ipc/user/BUILD.bazel` is an
example.

## rust-analyzer

To generate `rust-project.json` for the Earl Grey crates, run:

```bash
bazel run @rules_rust//tools/rust_analyzer:gen_rust_project -- --config=earlgrey_silicon //product/earlgrey/...
```

Most of these crates do not build for the build machine, so the command needs
the config of a product. The root [`README.md`](../../README.md) has more on
the editor setup.
