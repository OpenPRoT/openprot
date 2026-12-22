# SMC DMA IRQ Test (EVB-only)

This package contains the SMC DMA IRQ test flow split out from the parent SMC package.

## Targets

- Image: `//product/ast1060/tests/smc/dma_irq:smc_irq_test`
- Runnable EVB test: `//product/ast1060/tests/smc/dma_irq:smc_irq_evb_test`
- Panic detector: `//product/ast1060/tests/smc/dma_irq:no_panics_test`

## Run on AST1060 EVB

```bash
AST1060_TEST_HARNESS_PI_HOST=<pi-hostname-or-ip> \
  bazel test --config=ast1060_test_harness \
  //product/ast1060/tests/smc/dma_irq:smc_irq_evb_test
```
