# Rust API Contract Review

Review public Rust APIs for defects that could cause callers to use them
incorrectly or handle their outcomes unsafely.

Apply the relevant Rust API Guidelines when evaluating API design. Also check
for caller-facing contract defects that the guidelines do not explicitly
address.

## Review Scope

Review public APIs, their documentation, and the implementation needed to
verify their contracts.

Focus on:

1. **Input requirements**
   - Are input constraints and size limits clear?
   - Can invalid input cause panics, silent truncation, or unexpected behavior?
2. **Success and failure guarantees**
   - Does success guarantee complete and valid results?
   - Can failure leave caller-owned buffers or shared state partially modified?
   - Can callers determine what remains valid after failure?
3. **Error semantics**
   - Do errors preserve information callers need?
   - Can callers distinguish failures requiring different actions, such as
     retrying, aborting, or recovering?
4. **Blocking behavior**
   - Can an operation wait indefinitely?
   - Can untrusted input or a continuously active peer prevent completion?
   - Are timeout and cancellation guarantees clear?
5. **Safety and ownership**
   - Are safety requirements and ownership constraints explicit?
   - Does the implementation uphold the documented guarantees?
   - Are concurrency requirements clear where the type system does not already
     express them?
   - Does the API enforce its invariants (for example "X only after Y"), or
     rely on callers to call in the right order?

## What Constitutes a Finding

Report a finding when at least one condition applies:

1. **Contract violation**: The implementation contradicts a documented API
   guarantee.
2. **Unsafe or incorrect behavior**: Valid or reasonably foreseeable inputs can
   cause unintended panics, silent data loss, invalid state, or security
   failures.
3. **Missing contract**: An unspecified behavior creates a concrete risk for
   callers, such as relying on a buffer that may be partially modified after an
   error.
4. **Insufficient error information**: Callers must distinguish failure
   conditions to act correctly, but the API does not provide enough
   information.
5. **Guideline violation**: The API deviates from an applicable Rust API
   Guideline without a justified reason and with a demonstrable caller-facing
   consequence.

Do not treat every guideline deviation as a defect. Explain why the deviation
matters.

## Repository-Specific Considerations

For `no_std`, embedded, and kernel code:

- Check for panics reachable through untrusted input, including indexing,
  `copy_from_slice`, and `RefCell::borrow_mut`.
- Check whether waits have appropriate bounds or cancellation mechanisms.
- Check whether buffer size requirements are explicit.
- Check whether protocol inputs are validated before use.
- Respect architectural boundaries: transport layers report transport facts;
  protocol layers make protocol decisions.

These are areas to inspect, not automatic findings.

## Evidence Requirements

Every finding must include:

- **Location**: The affected API and relevant code.
- **Problem**: The violated guarantee, applicable guideline, or missing
  contract.
- **Consequence**: A concrete scenario showing how a caller could encounter the
  problem.
- **Correction**: The smallest reasonable change that addresses the issue.
- **Evidence**: A test, or the quoted code, that shows the behavior. Where a
  test is practical, write it and run it before reporting the finding.

When citing a Rust API Guideline, identify the specific guideline by name or
identifier.

Classify findings as:

- **Blocking**: A demonstrated correctness, safety, security, or serious
  compatibility defect. Demonstrated means a test or quoted code shows it.
- **Recommended**: A concrete contract problem that should be corrected but does
  not justify blocking the change.
- **Optional**: A nonessential improvement. Do not include optional suggestions
  in the findings unless requested.

## Review Discipline

- Separate implementation defects from documentation gaps.
- Do not assume undocumented guarantees.
- Do not request documentation for self-evident behavior.
- Do not report speculative problems without a plausible failure scenario.
- Do not duplicate findings.
- Do not recommend new abstractions without a demonstrated need.
- Do not turn implementation details into API guarantees unless callers need to
  rely on them.
- Prefer the smallest correction that resolves the problem.
- If no actionable findings exist, say so explicitly.

## Output Format

For each finding:

**[Blocking | Recommended] Short description**

**Location:** `path/to/file.rs:line`

**Problem:** Explain the contract defect.

**Consequence:** Describe a concrete caller scenario.

**Correction:** Recommend the smallest reasonable fix.

**Evidence:** The test or quoted code that shows the behavior.

**Guideline:** Include the relevant Rust API Guideline identifier when applicable.

Do not produce checklist commentary for APIs without findings.
