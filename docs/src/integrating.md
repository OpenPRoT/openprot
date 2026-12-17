# Using a Release

OpenPRoT releases source code only. An integrator takes a release, adapts it to
their product and hardware, and builds the firmware themselves. This page
explains how to check a release, what the build needs, and where to start
adapting it.

## Get and verify a release

Download the three assets of the release from GitHub, not GitHub's automatic
"Source code" archives:

- `openprot-<tag>.tar.gz`, the source,
- `openprot-<tag>.spdx.json`, the SBOM,
- `SHA256SUMS.txt`.

[Supply Chain Security](supply-chain.md#verifying-a-release) lists the commands
that check the release, the assets and their attestations. Run them before you
unpack anything. The archive unpacks to a directory named `openprot-<tag>/`.

## What the build needs

The build uses Bazel through [Bazelisk](https://github.com/bazelbuild/bazelisk),
which reads the Bazel version from `.bazelversion`. Bazel fetches the
toolchains, so you do not need a compiler installed. The archive does not
contain the dependencies, so the first build downloads them and needs network
access. They are pinned as follows:

| Dependency | Where it is pinned | Pin |
|---|---|---|
| Bazel modules from the Bazel Central Registry | `MODULE.bazel.lock` | Hash of the registry metadata |
| Rust crates | `Cargo.lock` files under `third_party/` | Checksum, or the commit for git crates |
| `pigweed`, with the patches in `third_party/pigweed` | `git_override` in `MODULE.bazel` | Commit |
| `ureg` | `git_override` in `MODULE.bazel` | Commit |
| OpenTitan devbundle | `archive_override` in `MODULE.bazel` | SHA-256 |
| Caliptra FPGA bitstream and OTP map | `http_file` in `MODULE.bazel` | SHA-256 |
| `caliptra-sw` and `caliptra-mcu-sw` | `third_party/caliptra/versions.bzl` | Commit |
| AST1060 PAC | `third_party/ast1060_pac.bzl` | Commit |
| `vcell`, the HSM library and the lowRISC QEMU | `third_party/ast1060_pac.bzl`, `third_party/hsm`, `third_party/qemu` | SHA-256 |
| Python requirements | `third_party/qemu/requirements.txt` | Hashes |
| Rust and clang toolchains | Pigweed, fetched from CIPD | Tag |
| Bazel | `.bazelversion` | Version, no hash |

The SBOM in the release lists everything in the table except the last two rows.

## Build

[Usage](usage.md) describes the build and test commands, including the tag
filters that wildcard builds need. To build the reference image the way CI does:

```bash
bazel build --config=release --platforms=//product/ast1060/test_harness //product/ast1060/erot:erot
```

`--config=release` makes a stale `MODULE.bazel.lock` an error instead of letting
Bazel update it, so the build uses the dependency versions the release was
tested with.

## Adapt it to your product

[Architecture](architecture.md) describes the repository layout and the terms
product, product class and chip. In short, the HAL traits, drivers, services and
utilities are reusable code, and `product/<class>/` holds the glue for a class
of products: the `chip/` directory for the chip, and a directory per product
with its memory map, linker script, system configuration and image rules. Start
from the product closest to yours.

To use a different Caliptra release, change the commits in
`third_party/caliptra/versions.bzl`. That file describes how, and the `uprev`
tool in the same directory keeps the files derived from it in step.

The tree is the Bazel module `openprot`, and it is built in place. Bazel honors
`git_override`, `archive_override` and `local_path_override` only in the root
module, so a project that depends on `openprot` with `bazel_dep` has to repeat
the overrides in `MODULE.bazel`. Nothing in this repository tests that
arrangement. This repository builds and tests the tree in place, so vendor or
fork it and build there.

## Track what you ship

The SBOM describes the source and its locked dependencies. It does not describe
your changes, the toolchains or the other software in your product, so add them
to the SBOM of your own release. `third_party/crates_io/deny.toml` holds the
license and advisory policy that CI checks the crates against, and it is a
starting point for your own.
