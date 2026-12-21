# openprot-spdm-alloc

Fixed-size buffers for the allocator of an SPDM platform.

The SPDM stack (`spdm-stack`) takes its buffers from the SPDM platform through
`SpdmPalAlloc` and `ApiAlloc`. This crate gives an SPDM platform those buffers
without a heap. The Bazel target `//services/spdm/alloc:spdm_alloc` builds
the crate `openprot_spdm_alloc`.

| Type | Use |
| --- | --- |
| `Pool<SLOTS, SIZE>` | Scratch buffers for `ApiAlloc::alloc` and `SpdmPalAlloc::alloc_bytes`. `take` borrows a free slot, which is free again when the `SlotBuf` is dropped. `take_from` copies a `LargeBuf` into a slot, for `large_buf_into_bytes`. |
| `LargeBuf<SIZE>` | A response buffer that holds its bytes inline, for `alloc_large_buf`. |
| `Inline<T>` | A value held inline, for `alloc_persistent`. |
| `Never<T>` | An allocation that cannot be made, for an entry point that the SPDM platform does not support. |

A `Pool` is not `Sync`. Errors are `spdm_errors` codes: `OUT_OF_MEMORY`
when a request is larger than a slot or no slot is free, and `INVARIANT`
when `take_from` asks for more bytes than the `LargeBuf` holds.

Host tests: `bazel test //services/spdm/alloc:spdm_alloc_test`.
