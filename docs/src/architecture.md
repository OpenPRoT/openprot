# Architecture

openprot is a `no_std` Rust firmware project for Platform Root-of-Trust
devices, organized as a Bazel module so that HAL traits, OS-agnostic
services, and chip-specific code can stay decoupled.

## Terminology

- **Product**: This is the ultimate umbrella term for which we will construct a
  firmware bundle, that is, it is where the specific processor, memory map,
  board, features, configuration, etc., are finally combined. For two things to
  be the same product, they should be able to run the same firmware binary. This
  could be a single chip, a family of chips, a board, or a family of boards.
  This combines the Pigweed **target** along with all of the details for the
  final firmware build. Examples: AST1060 QEMU, Earlgrey Verilator, Caliptra MCU
  Test FPGA, Caliptra MCU Emulator.
- **Product class**: Useful to talk about groups of products, like Caliptra MCU
  implementations, though not something we will build specific firmware for.
- **Chip**: this is the SoC that a product uses, that is, collecting together
  the processor architecture (rv32imc, Cortex-M4F, etc.), interrupt controller,
  internal I2C/I3C controllers and targets, and all other internal components,
  the memory map, interrupt assignments, I2C/I3C addresses, etc., may
  not be static. This corresponds roughly to a Pigweed **target**. For example:
  AST1060 chip, Earlgrey 1.0 chip, Caliptra MCU 2.2 VeeR. Drivers might be
  chip-specific but rarely should be product-specific (though might be
  configured differently per product or product class).

Use "product" where you might say "board", "system" or "platform". Use "chip"
where you might say "SoC", "CPU", "processor" or "MCU".

"Platform" and "target" are not used on their own for a product or a chip.
They are used with the name of the project that defines them, as in "Pigweed
target" or "Bazel platform".

"Driver" is used only for code that touches chip-specific or product-specific
hardware directly. `services/internal/usart/` is a service, because its client
and server talk over kernel IPC. The backend that touches the USART is in the
chip directory.

"Target", "platform", "board" and "SoC" are used in these cases:

- Pigweed's kernel build names: the `:target` binary, `target.rs`,
  `target_common`, `declare_target!`, `target_codegen` and
  `target_linker_script`.
- Bazel's vocabulary: build target, `target_compatible_with`, `platform()`,
  `--platforms`, and the `platform` input of `reproducibility.yml`, which takes
  a Bazel platform label.
- Rust target triples and Cargo's `target/` output directory.
- "Target" as the I2C and I3C bus role.
- "Platform" as the system the PRoT protects: Platform Root of Trust, Platform
  Level Data Model, and the chapters under `docs/src/specification/`.
- "Board" for a physical circuit board, such as the AST1060 test harness board
  or the VCK190.
- "SoC" as a description of what a chip is.
- The `:platform` target and the `platforms` package in
  `third_party/caliptra/`, which follow the naming in caliptra-mcu-sw.

## Repository layout

```
openprot/
├── MODULE.bazel              # Bazel module + crate_universe extensions
├── workflows.json            # Pigweed workflow groups (./pw …)
├── BUILD.bazel               # Top-level Bazel package
├── docs/                     # mdbook sources (this site)
├── hal/                      # Hardware abstraction trait crates
├── presubmit/                # Python presubmit scripts
├── product/                  # A directory per product class, and shared Bazel files
├── services/                 # Protocol and service crates: APIs, clients, servers
├── third_party/              # External code and its Bazel integration
├── tools/                    # Host-side tools
└── util/                     # Shared support crates
```

Hardware-facing contracts live under `hal/` or in a service's public API.
Reusable protocol and service logic lives under `services/`. Code for one chip
or product, such as register definitions, drivers, linker scripts, system images
and test runners, lives under `product/`. For example,
`services/internal/usart/` defines an interface that does not depend on the
chip, and `product/ast1060/chip/backend/usart/` implements it for the AST1060.

`services/internal/` is for services that other firmware on the device uses over
kernel IPC.

## Chips and products

Each product class has a directory, `product/<class>/`. It holds the class's
chip code, its products, and what the products share:

```
product/
├── *.bzl                     # Shared by all classes
├── ast1060/                  # ASPEED AST1060
│   ├── chip/
│   ├── qemu/                 # QEMU
│   └── test_harness/         # The AST1060 test harness board
├── caliptra_mcu/             # Caliptra MCU, a VeeR EL2 core
│   ├── chip/
│   ├── ast1080/              # The Caliptra MCU built into the ASPEED AST1080
│   ├── emulator/             # The Caliptra MCU emulator
│   └── fpga/                 # The test FPGA, a VCK190 board
└── earlgrey/                 # OpenTitan Earl Grey
    ├── chip/
    ├── fpga/                 # The CW310 and CW340 boards
    ├── qemu/                 # QEMU
    ├── silicon/              # Earl Grey silicon
    └── verilator/            # The Verilator simulation
```

The tree leaves out the other directories of each class, such as `tests/`. They
hold what its products share.

### Contents of a class directory

- `product/<class>/chip/` holds the code for the chip:
  - register definitions, peripheral drivers, and the backends of services
  - the kernel entry code, console backend and linker script template
  - the chip's value of Pigweed's `pw_kernel/target` constraint, and the Bazel
    platform that the class's products have as their parent
- `product/<class>/<product>/` holds what only that product uses:
  - its Bazel platform
  - its crate, `:product_crate`, which gives the chip code values such as clock
    rates and, for Caliptra MCU, the memory map
  - drivers for hardware that only this product has
  - a test runner that only this product uses, and images that only this product
    builds
- `product/<class>/` holds what more than one product of the class uses, such as
  tests, images and signing keys. Runner rules and the tools that build images
  go in its `tooling/` directory, and other host tools that only this class uses
  go in `tools/`.

A directory in a class directory is a product if it defines a product's Bazel
platform. A class with one product has the same layout, so every product is at
`product/<class>/<product>/`.

These stay outside the class directory, even when only one class uses them:

- third-party code and its build files, in `third_party/`
- design pages, in `docs/src/design/`
- version pins in `MODULE.bazel`, `.bazelrc` configs, `workflows.json` builds and
  GitHub workflows

### Dependencies

- A class may depend on `hal/`, `services/`, `util/`, `third_party/` and the
  Bazel files directly in `product/`.
- `hal/`, `services/`, `util/` and the Bazel files directly in `product/` do not
  depend on a class.
- A class does not depend on another class, with one exception. Caliptra MCU is
  built into larger SoCs. A Caliptra MCU in such an SoC is a product of the
  Caliptra MCU class, as `ast1080` is. If the SoC gets a class of its own, for
  example to share drivers with firmware on its other cores, that class may
  depend on `product/caliptra_mcu/`, except for its product directories.

`./pw presubmit` checks the second and third rules on the Bazel labels in
`BUILD.bazel` and `.bzl` files (`presubmit/class_deps.py`).

### Building for a product

Each product has a config in the root `.bazelrc` named `<class>_<product>`, such
as `ast1060_qemu`. The `README.md` files of the
[AST1060](https://github.com/OpenPRoT/openprot/blob/main/product/ast1060/README.md)
and
[Earl Grey](https://github.com/OpenPRoT/openprot/blob/main/product/earlgrey/README.md)
classes and of the
[Caliptra MCU test FPGA](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/fpga/README.md)
describe how to build and run their tests.

These commands run the tests of a class:

```bash
# AST1060 on QEMU
bazel test --config=ast1060_qemu //product/ast1060/...
# Caliptra MCU on the emulator, then on the VCK190
bazel test //product/caliptra_mcu/...
bazel test --config=caliptra_mcu_fpga //product/caliptra_mcu/...
# Earl Grey on QEMU
bazel test --build_tag_filters=qemu --test_tag_filters=qemu //product/earlgrey/...
```

The VCK190 command also needs the board's host name, which the test FPGA's
README describes. An Earl Grey test has one Bazel target for each product or
board that it runs on, with a tag such as `qemu` or `verilator`. CI runs the
QEMU and emulator tests of all three classes on pull requests to `main`.

### Adding code to a class

Use the helpers in the class's `defs.bzl`, and set `target_compatible_with` on
each target that only builds for the chip to the `CHIP_COMPATIBLE_WITH` constant
in that file. Wildcard builds for the build machine then skip it. For code
outside the class directories that needs the kernel, use
`KERNEL_COMPATIBLE_WITH` from `product/defs.bzl`.

A new product is a directory whose `BUILD.bazel` calls the macro in the class's
`product.bzl` and defines `:product_crate`. The comment at the top of
`product.bzl` lists what the crate exports. Add the product's name to `PRODUCTS`
in `defs.bzl` and its config to `.bazelrc`.

## Interfaces, implementations, and protocols

The repository separates contracts from implementations so that protocol
logic can be tested on a host without importing a device PAC or kernel:

- `hal/{async,blocking,nb}/` contains hardware abstraction traits grouped by
  execution model. The blocking HAL includes interfaces for flash, GPIO, I2C,
  cryptography, key vaults, and system control.
- `services/internal/usart/{api,client,server}/` separates the USART wire
  contract, client facade, and server dispatcher from the backend for the chip.
- `services/internal/i2c/` and `services/mctp/` follow the same pattern: public
  API, client/server logic that does not depend on the chip, and IPC adapters.
  A backend for a chip is in the chip's directory.
- `services/spdm/` connects the `spdm-stack` crate to the MCTP service and
  provides buffers for its allocator.

The `README.md` files under `services/` document public interfaces, invariants
and host tests.

## Build system

The build is driven by Bazel via Pigweed's workflow launcher; there is no
Cargo workspace. The relevant pieces:

- `MODULE.bazel` declares Bazel module dependencies (`bazel_skylib`,
  `pigweed`, `platforms`, `rules_rust`, `rules_rust_mdbook`, `rules_python`,
  plus `caliptra_deps` and `ureg` via overrides).
- `git_override` pins Pigweed to a specific upstream commit, keeping the
  kernel/build/log/status/toolchain pieces reproducible.
- `register_toolchains` registers Pigweed's Rust toolchains, and its C/C++
  toolchains for the build machine, Cortex-M4 and `rv32imc`.
- `crate_universe` workspaces govern Rust crate dependencies:
  - `@rust_crates` — crates for firmware and the build machine, declared in
    `third_party/crates_io/Cargo.toml`.
  - `@rust_caliptra_crates` — embedded Caliptra crates (rv32imc, no
    std/alloc).
  - `@rust_caliptra_crates_host` — Caliptra host tools (need std).
  - `@rust_mdbook_plugins` — host tools for building this book.
- `./pw` is `bazelisk run //:pw -- "$@"` and dispatches to the named groups
  in `workflows.json` (`presubmit`, `default`, `ci`, `upstream_pigweed`).

See [`usage.md`](./usage.md) for the everyday command surface and
[`workflows.json`](https://github.com/OpenPRoT/openprot/blob/main/workflows.json)
for the authoritative workflow definitions.

## Pigweed integration

The firmware of every product class builds on Pigweed's microkernel and runtime
crates:

- `@pigweed//pw_kernel` — the microkernel. Provides scheduling, IPC channels,
  interrupt objects, userspace isolation, and the `#[entry]` /
  `#[process_entry]` macros.
- `@pigweed//pw_log/rust:pw_log` — structured logging used throughout
  userspace and kernel code.
- `@pigweed//pw_status/rust:pw_status` — `Result<T, pw_status::Error>` is
  the syscall and IPC return type.
- `@pigweed//pw_toolchain` — the Rust and C/C++ toolchains for the build
  machine and the chips.

For a concrete cross-process example, see
[`design/pw-kernel-ipc.md`](./design/pw-kernel-ipc.md) and
[`product/caliptra_mcu/ipc/`](https://github.com/OpenPRoT/openprot/tree/main/product/caliptra_mcu/ipc).

## Firmware images and tests

An image lives in the directory of the class or product that builds it. Its
`system.json5` declares the processes, their memory and their IPC objects.
Pigweed's `system_image` rule combines that file with the kernel and the
applications. The `defs.bzl` of each class wraps the rule in a macro, such as
`ast1060_system_image`, that defines one Bazel target per product, named
`<image>_<product>`. `<image>` is the image of the product that the config
selects, or of the class's default product without a config. In the Caliptra MCU
class, products have different memory maps, so the file is a template,
`system.json5.tmpl`, that the build fills in for each product.

Examples are the AST1060 USART client and server image in
`product/ast1060/tests/usart/`, and the syscall latency images in
`product/earlgrey/syscall_latency/` and `product/caliptra_mcu/syscall_latency/`.

Host tests normally live next to the API or service that they test. Tests that
need an emulator, a simulator or a board live under `product/<class>/`, with the
runner and build configuration that they need. Host tests can then run without an
emulator or a board, and still exercise the protocol codecs and dispatch logic
that the firmware uses.

## Third-party integration

- `third_party/pigweed/` — local patches to Pigweed.
- `third_party/caliptra/` — integration with `caliptra-sw` and
  `caliptra-mcu-sw`. Version bumps go through `uprev.py`, which writes the
  commit pins in `versions.bzl` and both Caliptra `Cargo.toml` files.
- `third_party/crates_io/` — pinned crates.io dependencies for the main
  workspace; `third_party/caliptra/crates_io/{embedded,host}/` for the two
  Caliptra crate hubs.

## Where to read next

- [`coding-style.md`](./coding-style.md) — formatter configs and Rust
  conventions.
- [`contributing.md`](./contributing.md) and
  [`development-process.md`](./development-process.md) — review and merge
  process.
- [`design/`](./design/index.md) — focused notes on individual subsystems
  (e.g. [pw_kernel IPC](./design/pw-kernel-ipc.md)).
