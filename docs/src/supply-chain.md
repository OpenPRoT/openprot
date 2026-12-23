# Supply Chain Security (SLSA)

OpenPRoT releases source code only. It does not publish firmware binaries. This
page describes what a release contains, how to verify it, the controls behind
it, and what is not yet covered. [Using a release](integrating.md) explains how
to build from one.

## What a release contains

A release is a git tag of the form `vMAJOR.MINOR.PATCH`, optionally with a
suffix, on `main`. It is published as an immutable GitHub release with three
assets:

- `openprot-<tag>.tar.gz`: a `git archive` of the tagged commit, with the
  directory prefix `openprot-<tag>/`.
- `openprot-<tag>.spdx.json`: the SBOM, in SPDX 2.3 format.
- `SHA256SUMS.txt`: the SHA-256 digests of the two files above.

`.github/workflows/release.yml` creates these files. The archive is made by the
workflow and attached to the release. GitHub's own "Source code" archives are
not part of the release: GitHub does not guarantee their checksum, and
`gh release verify` cannot verify them.

## Verifying a release

Install the [GitHub CLI](https://cli.github.com/). The commands use
`v1.2.3` as an example tag.

First, check the release attestation that GitHub creates for an immutable
release. It ties the tag to its commit and lists the digest of each asset:

```bash
gh release verify v1.2.3 --repo OpenPRoT/openprot
```

Next, check that each file you downloaded is identical to the asset in the
release. Run the command once per file you use:

```bash
gh release verify-asset v1.2.3 openprot-v1.2.3.tar.gz --repo OpenPRoT/openprot
```

The build provenance shows that the release workflow of this repository produced
the file from the commit the attestation names. The same command works for the
SBOM and the checksum file:

```bash
gh attestation verify openprot-v1.2.3.tar.gz \
    --repo OpenPRoT/openprot \
    --signer-workflow OpenPRoT/openprot/.github/workflows/release.yml
```

The SBOM attestation binds the SBOM to the archive:

```bash
gh attestation verify openprot-v1.2.3.tar.gz \
    --repo OpenPRoT/openprot \
    --signer-workflow OpenPRoT/openprot/.github/workflows/release.yml \
    --predicate-type https://spdx.dev/Document/v2.3
```

Finally, `sha256sum -c SHA256SUMS.txt` checks the files against the checksum
file.

## The SBOM

`presubmit/gen_sbom.py` writes a source-code-only SBOM in SPDX 2.3 format from
the lockfiles in the repository. It lists the crates in every `Cargo.lock` file
and the Bazel Central Registry modules that `MODULE.bazel.lock` selected.
Binaries and toolchains are excluded on purpose: rustc, clang, the Python
interpreter and Pigweed's CIPD packages are not listed.

The root package records the release tag as its version and the SHA-256 of the
release archive.

The SBOM is a superset of what any one firmware image links. It includes
host-only tooling, such as the crates of the documentation tools, and crates for
platforms the firmware does not target. A scanner can therefore report findings
against components that do not ship.

Licenses are recorded as `NOASSERTION`. That means the SBOM makes no statement
about the license of a component. It does not mean that the component has no
license.

Dependencies that the lockfiles do not cover are read from where the build
declares them: the git and archive overrides and `http_file` repos in
`MODULE.bazel`, the repos in `third_party/*.bzl`, the Python requirements and
the vendored OpenTitan constants. Each is listed with the commit or hash that
pins it.

The script fails if git tracks a `Cargo.lock` file that was not passed to it, if
two entries for the same component disagree about its checksum (two lockfiles,
or a pin and a lockfile crate), or if `MODULE.bazel.lock` selects a module from
a registry other than `bcr.bazel.build`. It also fails if a tracked
`requirements*.txt` file is not one that it reads.

It fails too if a tracked `.bzl`, `MODULE.bazel`, `BUILD`, `WORKSPACE` or
`.bazelrc` file has a fetch rule, a repository download or a registry flag that
it does not know. Rule names (`*_repository`, `http_*`, `*_override` in
`MODULE.bazel`, `use_repo_rule`, `repository_rule`, `module_extension`) are
found as words in the code, whatever the form of the call, and so is a rule that
`load()` imports under another name. Comments, strings and `load()` statements
are skipped. `./pw presubmit` runs this check (`presubmit/sbom_check.py`), so a
new pin has to be added to the SBOM, or explained in `_KNOWN_FETCH_CALLS`, in
the pull request that introduces it.

The check does not see a download that a repository rule makes by running
another program, a rule whose name the patterns do not match, or the
repositories that other modules generate.

## How the workflow protects a release

- It rejects a tag that does not match the pattern above or is not on `main`.
- It builds the archive twice and compares the two, so a tool that makes the
  archive differ between runs fails the release.
- It signs the build provenance and the SBOM attestation with a short-lived
  Sigstore certificate bound to the workflow identity, and verifies both before
  it publishes. The job that creates the files has no permission to sign. A
  separate job downloads the files and attests them, and it contains no other
  steps, so no step that creates the files can use the workflow's identity.
- It creates the release as a draft, attaches the assets, and then publishes, so
  that the assets are in place before the release becomes immutable. After
  publishing it runs `gh release verify` and `verify-asset`. GitHub creates the
  release attestation after publishing, so the workflow retries for a while.
- A manual run does everything except publish.

The immutable releases setting of the repository must be on. The release
attestation that `gh release verify` checks is created for immutable releases,
so the check after publishing fails without it.

## Repository controls

These are in the repository:

- Third-party actions are pinned to a full commit SHA, with the version in a
  trailing comment. Dependabot's `github-actions` ecosystem keeps them current.
- Workflows declare least-privilege `permissions:`. Only the release workflow
  gets `attestations: write`.
- `MODULE.bazel.lock` is checked on every pull request. `./pw presubmit`
  regenerates it and fails if the result differs from the committed file.
- CI runs `cargo audit` and `cargo deny` on the crates in
  `third_party/crates_io`.

These live in GitHub's repository and organization settings and are tracked in
[OpenPRoT/openprot#676](https://github.com/OpenPRoT/openprot/issues/676): the
rulesets for `main` and the release tags, signed commits and signed tags, DCO
sign-off, `CODEOWNERS`, `SECURITY.md` and the immutable releases setting.

## Reference build checks

CI builds the reference image `//product/ast1060/erot:erot`. It is not released.
`.github/workflows/reproducibility.yml` builds it twice, weekly and on release
tags, in checkouts at different paths, and compares the outputs. The `.bin` image
must be identical. A difference in another output, such as the `.elf` with its
debug information, is a warning. On a difference the workflow uploads a diffoscope
report and rebuilds at the first path to tell a path dependence from a build that
is not deterministic. The same script checks that the image's dependency closure
does not reach the non-hermetic repositories: the Earlgrey signing repositories
that read `$HOME`, the pip repository, the locally built QEMU, and the HSM and
Caliptra repositories. In testing, the image reproduced bit for bit across two
paths. That was one commit, one platform and one runner image, so it is not a
guarantee.

## Level and known gaps

No SLSA level is claimed for a release yet. The Source track controls listed
above have to be in place first.

- Building the source needs network access. `pigweed`, `ureg`, the AST1060 PAC
  and the Caliptra repositories are fetched by commit. The Rust and clang
  toolchains are fetched from CIPD by tag, not by content hash, and Bazelisk
  downloads Bazel without a hash check.
- `third_party/crates_io/Cargo.toml` has git dependencies on floating refs.
  `Cargo.lock` pins them.
- The pip configuration passes `--trusted-host`.
- The release workflow runs on a GitHub-hosted runner. The CI jobs that run
  Bazel (`presubmit`, `test-and-build` and `caliptra-fpga-build`) run on a
  self-hosted runner.
- The organization's CodeQL workflows are referenced at `@main`, which is not a
  pin.
