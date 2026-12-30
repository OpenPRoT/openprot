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
operating systems and processors that the firmware does not run on. A scanner
can therefore report findings against components that do not ship.

To tell firmware from tooling, `presubmit/gen_sbom.py` has a role for each
`Cargo.lock` in `_LOCKFILE_ROLES`, with the reason taken from what the repository
says about it. A lockfile is for `firmware` (the embedded Caliptra crates), for a
`build tool` (the documentation plugins), for a `development tool` (the Caliptra
host tools and emulator), or `mixed`. The root crate universe is `mixed`: it holds
the crates that firmware links and the dependencies of Pigweed's tools, and a
lockfile cannot tell them apart. A lockfile without a role, or a role for a
lockfile that no longer exists, fails the check.

Each crate says in its comment which lockfiles list it, with their roles, and a
crate that only lockfiles for tools list says so. The root of a tooling lockfile
has the relationship `BUILD_TOOL_OF` or `DEV_TOOL_OF` to the root of the SBOM,
and not `DEPENDS_ON`, which tells a scanner that it is not part of what the
release ships. A crate that is listed by a `mixed` lockfile may or may not link
into firmware. A role says what a lockfile is for. It does not say what an image
links, and the SBOM has no list of what a firmware image links: that needs the
Bazel build graph, and a release is source only.

The SBOM has the dependency graph of the crates, so that a reader can tell a
direct dependency from a transitive one and see what pulls in a crate. Each
crate has a `DEPENDS_ON` relationship to every crate that its entry in
`Cargo.lock` lists. The root package depends on the first-party packages of the
Cargo workspaces, which are the roots of the four `Cargo.lock` files, on the
Bazel modules and on the pinned dependencies. A first-party package has no
package URL, and its comment names its lockfile. A crate that several lockfiles
list depends on the union of what they list. `Cargo.lock` does not say whether a
dependency is for normal use, build or test, or which features enable it, so all
of them are `DEPENDS_ON`. The module graph of Bazel is not in
`MODULE.bazel.lock`, so the modules and the pins have no dependencies of their
own in the SBOM.

Each package names its supplier. SPDX defines the supplier as the distribution
source of a package, which can differ from whoever wrote it. It is `crates.io`
for a registry crate, the Bazel Central Registry for a module, PyPI for a Python
package, and the owner of the repository for a package from GitHub, such as
`chipsalliance`. The first-party packages are supplied by `OpenPRoT`. A URL in a
cloud storage bucket names no owner, so the script has a short list of buckets
whose owner a maintainer confirmed (`_BUCKET_SUPPLIERS`), which today is the
bucket of the Caliptra FPGA bitstream, managed by the Caliptra team. A package
whose source names no owner and is not on that list has the supplier
`NOASSERTION`, which says that the source is not known. The SBOM names
its author as `Organization: OpenPRoT` and names the tool and its version.
Together with the names, versions, package URLs, relationships and timestamp,
that covers the minimum elements of the NTIA, except for the packages whose
supplier is `NOASSERTION`. The `ntia-conformance-checker` tool reports exactly
those.

Licenses are recorded as `NOASSERTION`. That means the SBOM makes no statement
about the license of a component. It does not mean that the component has no
license.

Dependencies that the lockfiles do not cover are read from where the build
declares them: the git and archive overrides and `http_file` repos in
`MODULE.bazel`, the repos in `third_party/*.bzl`, the Python requirements and
the vendored OpenTitan constants. Each is listed with the commit or hash that
pins it. A registry module that `single_version_override` patches stays a
registry entry, and its package comment names the patch files and their
SHA-256 digests, as it does for a git override.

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

The script also validates the SBOM that it builds, before it writes anything:
the SPDX IDs, the fields and the SHA-256 checksum of each package, the package
URLs, and that the relationships tie every package to the root. A document that
fails is not written. `./pw presubmit` builds and validates the SBOM from the
real lockfiles on every pull request, so a change that would make the release
write an invalid SBOM fails the pull request instead.

## How the workflow protects a release

- It rejects a tag that does not match the pattern above or is not on `main`.
- It builds the archive twice and compares the two, so a tool that makes the
  archive differ between runs fails the release.
- It generates the SBOM with `--download`, so each Bazel module is listed with
  the URL and integrity of its source and not with the registry directory. The
  only network requests are the `source.json` files of the modules, over https,
  and a file is used only if it has the hash that `MODULE.bazel.lock` pins. A
  file that changed, or a download that fails, fails the release.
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
paths. That was one commit, one product and one runner image, so it is not a
guarantee.

A second job in the same workflow makes the SBOM the way the release does, with
`--download`, and again from the cache without the network. Pull request checks
do not use the network, so this job is what notices that the registry or its
files changed in a way that breaks the release.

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
