# Coding Style

This document describes the coding style used by this project.
All of the formatters can be invoked by the `pw` utility script in the root of
the project:

```
$ ./pw format
```

## Rust

This project follows the standard [Rust Style
Guide](https://doc.rust-lang.org/style-guide/) for Rust code.  Formatting is
done with `rustfmt` using the
[`rustfmt.toml`](https://pigweed.googlesource.com/pigweed/pigweed/+/refs/heads/main/rustfmt.toml)
from the upstream [Pigweed](https://pigweed.googlesource.com/pigweed/pigweed) repository.

Beyond formatting, openprot is embedded, security-critical firmware and review
enforces the following constraints. See
[`.github/copilot-instructions.md`](https://github.com/OpenPRoT/openprot/blob/main/.github/copilot-instructions.md)
for the full list.

- **`no_std` only.** No heap types (`Vec`, `String`, `HashMap`, `Box`). Use
  fixed-size arrays and `heapless` collections.
- **Panic-free.** No `unwrap`, `expect`, `panic!`, or direct `[]` indexing in
  production paths. Prefer `get()`, pattern matching, or returning
  `Result` / `Option`.
- **Checked arithmetic.** Use `checked_*` / `saturating_*` / `wrapping_*` rather
  than bare `+`, `-`, `*` on integers where overflow is possible.
- **Volatile MMIO.** Register access uses `read_volatile` / `write_volatile`
  and must go through HAL traits rather than touching registers directly.
- **`unsafe` blocks require `// SAFETY:` comments** that explain why the
  invariants hold.
- **Constant-time crypto.** Use [`subtle`] for comparing secrets, and
  [`zeroize`] to bound the lifetime of secret material in memory.

[`subtle`]: https://docs.rs/subtle
[`zeroize`]: https://docs.rs/zeroize

Reviewers also check the conventions in the sections below. They apply to the
lines a change adds or edits.

### Named values

A literal in a check, a length, an offset, a match arm or a call argument gets
a name: a constant, an enum variant or a function in the crate that defines
the meaning of the value. Where the value follows from other values, the code
derives it, for example `2 * CAPACITY + 2`, and a comment of 1 line states
what the formula counts. A literal stays only where a name would repeat it,
such as an index into an array of 2 elements that the same line declares. A
sentinel, such as `0` for an absent value, becomes an `Option` or a named
constant. A value from a spec table appears as a literal in the check that
pins the constant, as [One source for each value](#one-source-for-each-value)
describes.

### One source for each value

Write each value, mapping and rule once, and derive every other use from it:

- Derive the conversion between an enum and its discriminant, for example
  with zerocopy `TryFromBytes`, instead of a `match` that repeats each
  discriminant.
- Take a field offset from `core::mem::offset_of!`.
- Build a mask from the shift of the field.
- Explain a rule in 1 doc comment and link to that comment from the others.

Where 2 copies have to stay, a comment names the copy that holds the truth,
and a `const _: () = assert!(...)` or a test checks the other copy against
it. A constant and the spec table it comes from are such a pair: the
assertion states the value from the spec as a literal, because a test that
compares the constant with itself passes for a wrong value.

### Checks at compile time

Prefer a check that the compiler makes over a check at run time: an enum over
an integer with a set of valid values, `bitflags` over a mask built by hand, a
fixed-size array over a slice with a length check, and
`const _: () = assert!(...)` over a test when both sides are constants.

An integer with a meaning, such as a register field, an index, a count with a
bound, or the raw value that an error reports, gets a newtype. The compiler
then rejects a value from another source. A newtype such as
`UndefinedRecoveryState` lets `ResponseError` implement
`From<UndefinedRecoveryState>`. A `From<u8>` impl would convert every `u8` into
`ResponseError`. Keep the field private when only 1 function may build the
value.

```rust
// No: the caller cannot tell this `u8` from any other `u8`.
pub fn state(&self) -> Result<RecoveryState, u8>

// Yes: only `state` builds an `UndefinedRecoveryState`.
pub fn state(&self) -> Result<RecoveryState, UndefinedRecoveryState>
```

### Error conversion

When an error type converts to another error type the same way at every call
site, write `impl From<Source> for Target` once, next to the types, and
convert with `?` at the call sites. When the crate defines the source enum,
match the source variants arm by arm, without `_ =>`. `#[non_exhaustive]` has
no effect inside the defining crate, so an added variant makes the `match`
fail to compile until the impl has an arm for the variant.
`From<WireError> for ProtocolError` in `services/ocp-recovery/api/src/error.rs`
follows this rule.

```rust
// No: every call site repeats the mapping, and `|_|` drops the variant.
let bytes = DeviceReset::from_wire(bytes).map_err(|_| ProtocolError::LengthWriteError)?;

// Yes, once, next to the types.
impl From<WireError> for ProtocolError {
    fn from(e: WireError) -> Self {
        match e {
            WireError::UnknownCommand(_)
            | WireError::WriteToReadOnly(_)
            | WireError::NotServedInState(_) => Self::UnsupportedCommand,
            WireError::LengthMismatch { .. } => Self::LengthWriteError,
            WireError::UnsupportedParameter { .. } => Self::UnsupportedParameter,
        }
    }
}
```

Use `map_err` when the target error needs data that only the call site has.
`core::array::TryFromSliceError` carries no command and no length, so a
`LengthMismatch { command, got }` takes both values from the call site. Write
`map_err(...)` rather than `.ok().ok_or(...)`, which goes through an `Option`
to replace the error.

### Documented errors

A public function that returns `Result` has an `# Errors` section in the doc
comment. The section names each error the function returns and the input that
produces it: 1 or 2 cases as prose, 3 or more as a list. A function that passes
on the errors of a callee with `?` links to the callee and documents only the
errors the function adds to those of the callee. [API Contract
Review](api-contract-review.md) covers what an error tells the caller, such as
whether a retry can succeed.

### Readable code

A construct that a reader has to stop and decode, such as a const generic
that carries an `offset_of!`, gets a comment of 1 line that says what the
construct does, or the author replaces the construct with a simpler form.

### Names

Where a specification names a field, a command or an operation, the
identifier uses the word of the spec, so a reader can search the spec for it.
OCP Recovery calls a write to `INDIRECT_FIFO_DATA` a transfer, so identifiers
for that write say transfer, as in `transfer_bytes`.

A test name states the case and the expected result. It names an error by the
variant, such as `length_mismatch`.

## Python

This project follows [PEP8](https://peps.python.org/pep-0008/) for Python code.
Formatting is done with the `black` formatter.

## Starlark (bazel build system)

This project follows the standard [bzl style
guide](https://bazel.build/rules/bzl-style) for Starlark code.
Formatting is done with the `buildifier` tool.

## C / C++

This project follows the [Google C++ Style Guide] for C and C++ code, with the
following exceptions:
- Indent is 4 spaces instead of 2.
- Function names should use `snake_case` instead of `PascalCase`.
- In pointer declarations, the asterisk is attached to the variable name (`int
  *foo`) instead of the type name (`int* foo`).

Formatting is done with `clang-format`.
