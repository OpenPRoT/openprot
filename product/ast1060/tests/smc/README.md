# AST1060 SMC Test Package

This package is now a compatibility layer and shared helper location.

## Current organization

Active SMC test flows are split into dedicated subpackages:

- `//product/ast1060/tests/smc/read`
- `//product/ast1060/tests/smc/dma_irq`

The parent package (`//product/ast1060/tests/smc`) keeps only:

- Compatibility aliases:
  - `smc_read_test`
  - `smc_read_evb_test`
  - `smc_irq_test`
  - `smc_irq_evb_test`
- Shared debug helper export: `target_debug.rs`

## Canonical targets

Use these subpackage labels as canonical:

- Read flow image: `//product/ast1060/tests/smc/read:smc_read_test`
- Read flow runnable Test Harness test: `//product/ast1060/tests/smc/read:smc_read_evb_test`
- DMA IRQ flow image: `//product/ast1060/tests/smc/dma_irq:smc_irq_test`
- DMA IRQ flow runnable Test Harness test: `//product/ast1060/tests/smc/dma_irq:smc_irq_evb_test`

Legacy compatibility aliases in this package resolve to the same targets.

## Run on the Test Harness

Read flow:

```bash
AST1060_TEST_HARNESS_PI_HOST=<pi-hostname-or-ip> \
  bazel test --config=ast1060_test_harness \
  //product/ast1060/tests/smc/read:smc_read_evb_test
```

DMA IRQ flow:

```bash
AST1060_TEST_HARNESS_PI_HOST=<pi-hostname-or-ip> \
  bazel test --config=ast1060_test_harness \
  //product/ast1060/tests/smc/dma_irq:smc_irq_evb_test
```

Both flows are hardware-only by design.