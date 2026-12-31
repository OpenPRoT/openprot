# OpenPRoT

## Technical Charter

The OpenPRoT Technical Charter can be found at
[<u>https://github.com/OpenPRoT/.github/blob/main/GOVERNANCE.md</u>](https://github.com/OpenPRoT/.github/blob/main/GOVERNANCE.md)

## Getting Started

NOTE: We are converting our build system to [bazel](https://bazel.build/).  We recommend installing [bazelisk](https://github.com/bazelbuild/bazelisk) to automatically manage bazel versions.

### Available Tasks


You can run tasks using the Pigweed workflow launcher `pw` or `bazel`.

- `./pw presubmit` - Run presubmit checks: formatting, license checks, C/C++ header checks and `clippy`.
- `./pw format` - Run the code formatters.
- `./pw default` - Build everything buildable on a dev host, without running tests.
- `./pw ci` - Build and run the CI tests, excluding hardware and Verilator targets.
- `bazel test //path/to:target` - Run the tests of one target. Wildcard builds and tests need
  tag filters; see [docs/src/usage.md](docs/src/usage.md).
- `bazel build //docs` - Build documentation.
- `bazel run //:watch build //docs` - Rebuild documentation when files change. `./pw watch build //docs` does the same.
- `bazel run //docs:serve` - Serve documentation on `http://localhost:8000`.

### Development

The project is structured as a bazel module. See
[docs/src/architecture.md](docs/src/architecture.md) for the repository layout (`hal/`,
`services/`, `product/`, `third_party/`) and [AGENTS.md](AGENTS.md) for the build, test and
pre-push commands.

### Supply chain security

OpenPRoT releases source code only and does not publish firmware binaries. See
[docs/src/supply-chain.md](docs/src/supply-chain.md) for the supply chain
controls and which of them apply.

## Requirements

- [Bazel](https://bazel.build/).  We recommend installing [bazelisk](https://github.com/bazelbuild/bazelisk) to automatically manage bazel versions.

No additional tools are required to build and test - all dependencies are managed by bazel.
The sections below are optional and only describe editor setup.

## VS Code setup

### 1. Install tools

- **Rust toolchain and rust-analyzer.** Builds do not use `rustup`, but the editor does.
  Install [rustup](https://rustup.rs/). The repository's `rust-toolchain.toml` pins the
  nightly channel and lists the `rust-analyzer`, `rust-src`, `rustfmt` and `clippy`
  components, so rustup installs them automatically the first time `rustc` or
  `cargo` runs in the repository. To install them eagerly (or to add the component to an
  older checkout), run:

  ```bash
  rustup show                              # installs the pinned toolchain + components
  rustup component add rust-analyzer       # only if it is missing
  ```

- **Buildifier** formats `BUILD.bazel`/`.bzl` files. Download a prebuilt binary from the
  [buildtools releases](https://github.com/bazelbuild/buildtools/releases) and put it on
  your `PATH` (use `buildifier-linux-arm64` on ARM Linux, or `buildifier-darwin-amd64` /
  `buildifier-darwin-arm64` on macOS):

  ```bash
  sudo curl -fsSL -o /usr/local/bin/buildifier \
    https://github.com/bazelbuild/buildtools/releases/latest/download/buildifier-linux-amd64
  sudo chmod +x /usr/local/bin/buildifier
  buildifier --version
  ```

  Alternatively, `go install github.com/bazelbuild/buildtools/buildifier@latest`.
  `./pw format` also runs buildifier, so the editor tool is only for format-on-save.

### 2. Install extensions

- [Bazel](https://marketplace.visualstudio.com/items?itemName=BazelBuild.vscode-bazel)
  (`BazelBuild.vscode-bazel`): Starlark syntax, target browsing, and buildifier integration.
- [rust-analyzer](https://marketplace.visualstudio.com/items?itemName=rust-lang.rust-analyzer)
  (`rust-lang.rust-analyzer`).

### 3. Generate `rust-project.json`

There is no Cargo workspace, so rust-analyzer gets its crate graph from a generated
`rust-project.json` (git-ignored) at the repository root:

```bash
bazel run @rules_rust//tools/rust_analyzer:gen_rust_project
```

This covers `//...`, which is large (hundreds of crates) and can use more than 10 GB of
memory in rust-analyzer, which may get it killed on small machines or WSL. Prefer
generating for only the targets you are working on:

```bash
bazel run @rules_rust//tools/rust_analyzer:gen_rust_project -- \
  //services/orchestrator/... //services/internal/usart/...
```

Crates that only build for a chip (those with
`target_compatible_with = CHIP_COMPATIBLE_WITH`, e.g. everything under
`product/ast1060/`) are skipped when generating for the host, so their files get no
highlighting or hover. Pass the product's Bazel config to the generator's inner build
with `--config`:

```bash
bazel run @rules_rust//tools/rust_analyzer:gen_rust_project -- \
  --config=ast1060_qemu //product/ast1060/chip/peripherals:peripherals
```

The same applies to Earl Grey:

```bash
bazel run @rules_rust//tools/rust_analyzer:gen_rust_project -- \
  --config=earlgrey_silicon //product/earlgrey/...
```

#### Troubleshooting: rust-analyzer shows nothing for a file or a new target

If a file has no highlighting, hover or go-to-definition, its crate is most likely not
in `rust-project.json`. Check, in order:

1. **Is the target listed?** Search `rust-project.json` for the crate name or file path.
   If it is missing, add the target (or a parent package such as `//path/to/pkg/...`)
   to the `gen_rust_project` command. Remember that each run overwrites the file.
2. **Is it embedded-only?** If the target uses `target_compatible_with`, it is skipped
   on the host, with no error. Pass the config that selects its Bazel platform
   after the `--`. The configs are defined in `.bazelrc`:

   | Directory               | Config                                                      |
   |-------------------------|-------------------------------------------------------------|
   | `product/ast1060/`      | `--config=ast1060_qemu` (or `ast1060_test_harness` for the board) |
   | `product/earlgrey/`     | `--config=earlgrey_silicon`                                 |
   | `product/caliptra_mcu/` | `--config=caliptra_mcu_emulator`                            |

3. **No config exists for your product?** Add one to `.bazelrc` next to the existing
   ones. It must use the `common:` prefix, not just `build:`, so the setting also
   reaches the generator's inner build:

   ```
   common:myclass_myproduct --platforms=//product/myclass/myproduct
   build:myclass_myproduct --build_tag_filters=-do_not_build,-kernel_doc_test
   ```

4. **Reload.** After regenerating, run "rust-analyzer: Reload Workspace". Double-check
   the spelling of the command and config names, since a typo in either fails the run.

Notes:

- Put `--config` after the `--`. Using `--platforms` on `bazel run` itself builds the
  generator for the chip and fails.
- Each run overwrites `rust-project.json`, so list every target you need in one command.
- Regenerate after adding crates or changing dependencies, then run
  "rust-analyzer: Reload Workspace".

### 4. Configure `.vscode/settings.json`

`.vscode/settings.json` is git-ignored, so each developer keeps their own copy. A
suggested starting point:

```json
{
    "rust-analyzer.workspace.discoverConfig": {
        "command": [
            "bazel", "run",
            "--noshow_progress", "--noshow_loading_progress", "--show_result=0",
            "--ui_event_filters=-info,-warning,-debug", "--curses=no", "--color=no",
            "--build_tag_filters=-do_not_build,-kernel_doc_test",
            "@rules_rust//tools/rust_analyzer:discover_bazel_rust_project", "--",
            "--bazel_arg=--config=ast1060_qemu",
            "{arg}"
        ],
        "progressLabel": "bazel",
        "filesToWatch": ["BUILD", "BUILD.bazel", "MODULE.bazel", "*.bzl"]
    },
    "rust-analyzer.cachePriming.enable": false,
    "rust-analyzer.numThreads": 4,
    "rust-analyzer.checkOnSave": true,
    "rust-analyzer.check.overrideCommand": [
        "bazel", "build", "--keep_going", "--config=ast1060_qemu",
        "--@rules_rust//:error_format=json",
        "--noshow_progress", "--ui_event_filters=-info,-warning,-debug",
        "//product/ast1060/..."
    ],
    "rust-analyzer.files.exclude": ["third_party/**", "bazel-*/**"],
    "rust-analyzer.inlayHints.implicitDrops.enable": false,
    "bazel.executable": "/usr/bin/bazel",
    "bazel.buildifier.executable": "/usr/local/bin/buildifier",
    "bazel.codeLens.enable": true,
    "[rust]": {
        "editor.defaultFormatter": "rust-lang.rust-analyzer",
        "editor.formatOnSave": true
    },
    "[starlark]": {
        "editor.defaultFormatter": "BazelBuild.vscode-bazel",
        "editor.formatOnSave": true
    }
}
```

- `discoverConfig` makes rust-analyzer ask Bazel for the crate graph, so you do not need
  to generate `rust-project.json` by hand. The `--bazel_arg`, `--ui_event_filters` and
  `--build_tag_filters` flags matter (the last one skips targets tagged `do_not_build` or
  `kernel_doc_test`): rust-analyzer parses every line the command prints as JSON, so any Bazel
  progress output on stderr makes discovery fail with `expected value`. Rerunning
  `gen_rust_project` (step 3) and setting `"rust-analyzer.linkedProjects":
  ["rust-project.json"]` instead is still supported.
- `"{arg}"` is a placeholder that rust-analyzer replaces with the file you open, so
  discovery covers only that file's package instead of `//...` (which is large; see the
  memory note in step 3). Keep it as the last element of the command.
- `checkOnSave` and `check.overrideCommand` show compiler errors inline. rust-analyzer
  needs `--@rules_rust//:error_format=json` so rustc emits machine-readable diagnostics.
  This builds the whole target tree on every save, so narrow the label
  (e.g. `//product/ast1060/chip/peripherals/...`) if it is slow.
- `cachePriming.enable`, `numThreads` and `files.exclude` limit rust-analyzer's memory
  use; relax them if your machine has plenty of RAM.
- Set `bazel.executable` and `bazel.buildifier.executable` to the output of `which bazel`
  and `which buildifier`.
- `[rust]` formats on save with rustfmt, which the pinned toolchain in `rust-toolchain.toml`
  provides. Run "Format Document" once to confirm it works.

**Use the config for your product.** `--config=ast1060_qemu` appears twice above, in
`discoverConfig` (as `--bazel_arg=--config=...`) and in `check.overrideCommand`. Change both
to the config for the code you work on, and change the label in `check.overrideCommand` to
match. The configs are listed in the table in step 3 and defined in `.bazelrc`; for
example, use `earlgrey_silicon` and `//product/earlgrey/...` for Earl Grey. Without the right
config, crates that only build for a chip are skipped with no error, so their
files get no highlighting or diagnostics. After changing either command, run
"rust-analyzer: Restart server".
