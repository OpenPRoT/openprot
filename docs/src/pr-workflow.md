# Pull Request Workflow

This page lists the steps a change goes through between a branch and a merged
pull request.

[Contributing](contributing.md) and
[Development Process](development-process.md) define what the project requires:
the CLA, the RFC process for large changes, and fork-and-PR. CI runs
`./pw presubmit`, `./pw ci`, and `./pw build caliptra_fpga_build` on every pull
request ([Usage](usage.md) describes them), and the `main` ruleset requires
linear history.

The rest of this page describes how the maintainers who wrote it work. Several
steps assume that an AI coding agent drafted part of the change.

## Steps

1. [Scope the change](#scope-the-change).
2. [Create a branch](#create-a-branch) from current `main`.
3. Write the code and its tests, then [run the tests](#run-the-tests). A change
   to code that runs on VeeR also runs the
   [FPGA tests](#veer-tests-on-the-fpga).
4. [Check the API contract](#check-the-api-contract) of new or changed public
   Rust APIs.
5. [Check for pass-through methods](#check-for-pass-through-methods).
6. [Edit the prose](#edit-the-prose) in the change.
7. [Commit](#commit).
8. [Run presubmit](#run-presubmit).
9. [Review the diff locally](#review-the-diff-locally) before anything is
   pushed.
10. [Push and open the pull request](#push-and-open-the-pull-request).
11. [Respond to review](#respond-to-review).

## Scope the change

- Decide whether the change is small or large.
  [Development Process](development-process.md) defines both. A large change
  needs an approved RFC before its first pull request.
- Keep a pull request under about 500 lines of code. Split a larger feature
  into several pull requests.
- Make the minimum change the task needs. If nearby code looks fragile and
  still works, leave it as it is and mention it in the pull request or file an
  issue.

## Create a branch

The commands on this page assume that the remote `upstream` is
`OpenPRoT/openprot` and that `origin` is your fork.

```bash
git fetch upstream
```

```bash
git checkout --no-track -b my-change upstream/main
```

`--no-track` creates the branch without a tracking branch. Without the flag,
the new branch tracks `upstream/main`. If your git config sets `push.default`
to `upstream` (or `tracking`, its old name), a push of such a branch goes to
`main`.

## Run the tests

- Run `bazel test` on the targets the change touches. [Usage](usage.md) has the
  tag filters for wildcard runs.
- `./pw ci` runs what the CI `Test and Build` job runs: the host tests, QEMU
  and Caliptra emulator tests, and wildcard build.
- Add tests for the error paths of the change as well as the success path.
- A commit that fixes a bug adds a test that fails on the parent commit and
  passes with the fix. Run the test on the parent commit to see it fail.
- Firmware code is panic-free; see [Coding Style](coding-style.md). When adding
  a system image, add a `rust_binary_no_panics_test` for it in the same
  `BUILD.bazel`. `product/caliptra_mcu/tests/flash/BUILD.bazel` has an example.

### VeeR tests on the FPGA

Each test under `product/caliptra_mcu/tests/` has an `_emulator` and an `_fpga` target.
`./pw ci` runs the `_emulator` targets, and `./pw build caliptra_fpga_build`
builds the FPGA images. CI has no board, so an `_fpga` test runs only when
someone runs it by hand on a VCK190 board.

Run both targets for a change to code that runs on VeeR: drivers, services,
`system.json5` files, the pinned Caliptra versions or the bitstream. Run the
`_emulator` target first. It is faster and needs no hardware.

```bash
bazel test //product/caliptra_mcu/tests/flash:flash_test_emulator
```

```bash
bazel test --config=caliptra_mcu_fpga --test_output=streamed //product/caliptra_mcu/tests/flash:flash_test_fpga
```

[`product/caliptra_mcu/fpga/README.md`](https://github.com/OpenPRoT/openprot/blob/main/product/caliptra_mcu/fpga/README.md)
describes the board setup and how to write these tests.

A pass on the emulator does not show that a service's memory mappings are
complete or that isolation holds. The emulator's CPU model does not fault a
user-mode access to an address that no PMP entry covers. A service whose
`system.json5` lacks a memory mapping can pass on the emulator and take an
exception on the board. Run the `_fpga` target before stating either.

State in the pull request which of the `_emulator` and `_fpga` targets were
run. If no board was available, state that the FPGA tests were not run.

## Check the API contract

Review each new or changed public Rust API by its contract, using
[API Contract Review](api-contract-review.md). The author does this before
asking for review.

- For each API, check preconditions, success guarantees, failure semantics,
  error and retry semantics, concurrency and ownership, and invariants.
- For `no_std` code, also check for panics on untrusted input, what bounds
  every wait, and buffer sizing.
- Label each finding blocking, recommended or optional, and give an example of
  how a caller could misuse the API.
- Fix blocking and recommended findings in the same change. Report optional
  findings without applying them.

## Check for pass-through methods

Look in the change for a method or trait implementation whose body only calls
another method with the same arguments. A method like that does no work of its
own, and a reader has to follow one more call to find the code that does.

- Remove a forwarding method that adds no check and no conversion and has the
  same contract as the method it calls. Call the inner method directly, or
  move its body into the method that is kept.
- Keep a forwarding method that adds one of those. A method that checks a
  range before the access adds a check. A safe method that wraps an `unsafe`
  one with a known-good range has a narrower contract.

## Edit the prose

This step applies to code comments, doc comments, pages under `docs/`, commit
messages and pull request descriptions.

- Write short, plain and accurate sentences. Leave out hype, filler and
  sentences written to surprise the reader.
- State what something is. Avoid "it is X, not Y" framing.
- A comment states what the code does not show: why the code does what it
  does, the side effects, and the spec section that a value or a rule comes
  from. A comment does not restate the code.
- A comment describes the code as it is. It does not mention earlier versions,
  the current commit or the pull request. The reason for a change goes in the
  commit message.
- Check a statement about the hardware against the RTL of the pinned Caliptra
  revision before writing it in a comment or doc, and state only what was
  checked.
- Design pages under `docs/src/design/` describe the hardware, the design and
  the behavior. They do not list what the tests cover. Coverage goes in the
  test sources and the commit message.
- Docs for a HAL trait state what the trait permits and what a caller can rely
  on. They do not say what an implementation should do, and they do not use
  "always" or "never" for something that only some implementations do.
- Write "MLDSA" (`Mldsa87` in Rust), without a hyphen, to match "ECDSA".

Prose that a model drafted is also edited for phrasing that marks it as
model-written: a sentence built to deliver a reveal, a paragraph that ends on a
maxim, a list padded to three items. The maintainers who wrote this page use an
agent skill named `declauding` for this. The skill rewrites those
constructions, then compares the rewrite with the draft and reports any number,
name or claim that the edit dropped or added. Run it on the comments and docs
in the diff, the commit message and the pull request description.

## Commit

Pull requests are merged by rebase. Squash merging is off and the `main`
ruleset requires linear history, so each commit on the branch lands on `main`
unchanged.

- Give each commit one topic and a message that can be read on its own.
- The subject line is `area: Summary`, where `area` is the directory or
  component the change is in, for example
  `caliptra: Bump caliptra-mcu-sw to 56adb3ec`.
- The body is a few lines, wrapped at about 72 columns, that say what changed,
  why, and how it was verified. A description of how the code works goes in
  the code's comments and docs.
- Credit an AI tool with an `Assisted-by:` trailer of the form
  `<tool>:<model-id>`. `Co-Authored-By:` is for people.

  ```
  Assisted-by: Claude:claude-fable-5-2
  ```

- Squash a fix for an earlier commit on the branch into that commit.

## Run presubmit

```bash
./pw presubmit
```

Presubmit runs the format check, the repository's presubmit checks and clippy.
`./pw format` applies the formatters.

Run presubmit after committing. The format check looks at files that differ
from the branch's tracking branch, or from `HEAD~1` when the branch has none,
as a branch created with `--no-track` does. It does not see untracked files, so
a new file is not checked until it is added to git. CI checks every file.

On a branch with several commits and no tracking branch, the check misses the
files of the earlier commits. Run the formatters on those files by name:

```bash
bazel run //:format -- path/to/file.rs path/to/BUILD.bazel
```

## Review the diff locally

The author reads the whole diff before it is pushed. When an agent wrote the
change, this is the point where the author reviews the agent's work.

[difit](https://github.com/yoshiko-pg/difit) serves a diff as a local web page
with line comments. It needs Node.js.

```bash
npx difit @ upstream/main
```

The first argument is the commit to review (`@` is `HEAD`), and the second is
the commit or branch to compare it with.

Options:

- `--host 0.0.0.0` makes the page reachable from another machine. Anyone on the
  network can then read the diff.
- `--keep-alive` keeps the server and its comment threads after the browser
  tab closes.

Comments are stored per commit. Restart difit after amending or rebasing.

While the server runs, it returns the comment threads as JSON at
`/api/comments-json` on the same port. An agent can read them there, fix what
they ask for and report back on each one.

## Push and open the pull request

Rebase on `main`, then rerun presubmit and the tests if the rebase brought in
changes:

```bash
git fetch upstream
```

```bash
git rebase upstream/main
```

Push to your fork with an explicit refspec. Run the dry run first and check
that its `->` line reads `my-change -> my-change`:

```bash
git push --dry-run origin refs/heads/my-change:refs/heads/my-change
```

```bash
git push origin refs/heads/my-change:refs/heads/my-change
```

Do not push to a branch of the fork that mirrors an upstream branch, such as
`main` or a release branch. Those branches stay identical to upstream.

Open the pull request against `main` of `OpenPRoT/openprot`. The description:

- Starts from the commit message, or from the commit messages together when the
  branch has several. Two short paragraphs are usually enough.
- Has each paragraph on one line. GitHub renders a single newline in a
  description as a line break, so a body wrapped at 72 columns shows ragged
  lines.
- Puts crate, type, method, register, target and path names in backticks.
- Links the issue, for example `Fixes #932`.
- Has a small table when the change is about measurements, such as sizes or
  run times.
- Has a short list of what was run to verify the change, with the `_emulator`
  and `_fpga` targets named.
- Has no footer that credits an AI tool. The commit trailer is the credit.

Notes for reviewers and long change lists stay out of the description.

## Respond to review

- Fix a review comment in the commit the fix belongs to, then rebase the
  commits above it.
- Resolve a conflict with `main` by rebasing. Do not merge `main` into the
  branch.
- Rerun `./pw presubmit` and the affected tests.
- Push the rewritten branch with `--force-with-lease` and the same explicit
  refspec.
- Reply to each review comment.

## Conventions from past reviews

Reviewers have asked for these in firmware code. They apply while writing the
code in step 3. They are not in [Coding Style](coding-style.md).

- Fixed-size data that crosses a 32-bit-wide interface, such as the Caliptra
  mailbox, is stored as `[u32; N]`. A size that is not a multiple of 4 bytes is
  padded up to one, and the padding is documented. The type gives byte views,
  such as `AsRef<[u8]>`, for callers that need them.
- A driver method that takes a caller-chosen address or length and can crash
  or hang the system when it is wrong is an `unsafe fn`. Safe methods wrap
  known-good address ranges and check each length against the size of the
  range.
- The HAL defines only the cryptographically strong form of a security
  primitive. For example, it has `CryptoRng` and no trait for a weaker random
  number generator.
