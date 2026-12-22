# SMC Read Test (EVB-only)

This package contains the SMC read path test flow split out from the parent SMC package.

## Targets

- Image: `//product/ast1060/tests/smc/read:smc_read_test`
- Runnable EVB test: `//product/ast1060/tests/smc/read:smc_read_evb_test`
- Panic detector: `//product/ast1060/tests/smc/read:no_panics_test`

## Run on AST1060 EVB

```bash
AST1060_TEST_HARNESS_PI_HOST=<pi-hostname-or-ip> \
  bazel test --config=ast1060_test_harness \
  //product/ast1060/tests/smc/read:smc_read_evb_test
```
