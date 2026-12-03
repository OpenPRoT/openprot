# API Contract Review

Review public Rust APIs by their contract, not only their implementation. Past
reviews found problems that were gaps in the contract rather than bugs in the
code: a buffer size requirement nothing stated, so an oversized message was
silently truncated; nothing saying what bounds a wait, so a chatty peer could
hold it open; nothing saying which errors are permanent and which are
transient, so callers could not tell whether to retry or stop the service.

The [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/) are the
baseline for public APIs. This checklist adds the questions they do not ask.
Several overlap with them: C-FAILURE (errors, panics and safety documented),
C-VALIDATE (arguments validated) and C-GOOD-ERR (meaningful error types).

## Checklist

For each public API, ask:

1. **Preconditions**: what must callers guarantee? Are invalid inputs handled
   explicitly?
2. **Success guarantees**: what does success promise? Are outputs complete and
   valid?
3. **Failure semantics**: what state may have changed before the failure? Are
   output buffers valid after an error? Can there be partial side effects?
4. **Error semantics**: do errors say what failed? Are retry rules defined? Are
   permanent and transient failures distinguished?
5. **Concurrency and ownership**: does shared access imply concurrent access?
   Are synchronization needs and lifetimes explicit?
6. **Invariants**: what must always hold, and is it enforced or only
   documented?

## Additions for this repository

- **`no_std` and kernel code**: no panics on untrusted input (indexing,
  `copy_from_slice`, `RefCell::borrow_mut`). State what bounds every wait. State
  buffer sizing in the doc.
- **Layering**: say which layer owns the decision, for example the transport
  reports sizes and the protocol layer answers.
- **Security boundaries**: input from the wire is untrusted. Say where it is
  validated.

## Conduct of the review

- Separate correctness issues from documentation gaps.
- Do not assume guarantees that are not written down.
- Prefer explicit contracts over behavior that depends on the implementation.
- Do not add abstractions only to paper over a documentation gap.
- Give a concrete example of how a caller could misuse the API.
- Label each finding blocking, recommended, or optional.
