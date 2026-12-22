# Watchdog reset probe (experiment, not for merge)

Shows what an AST1060 on the Test Harness does after a watchdog reset. The runner loads the image into RAM over the
UART bootloader with FWSPICK driven high. The image prints the hardware strap and reset-event registers (`SCU500`,
`SCU510`, `SCU51C`, `SCU074`, `SCU078`), arms watchdog 0 to reset after 500 ms and feeds it never. The log after the
reset shows what the board does next.

One image per reset mode: `probe_soc` (`SocSystem`), `probe_full` (`FullChip`) and `probe_cpu` (`CpuFmcOnly`). The tests are
tagged `hardware` and `manual`, because a reset removes the loaded image, so a pass sentinel can never follow it. A timeout is the
expected outcome, and the log is the result.

```bash
AST1060_EVB_PI_HOST=<user>@<pi-host> bazel test --config=k_ast1060_evb --nocache_test_results \
  --test_output=all --test_timeout=75 --test_tag_filters=hardware \
  //target/ast10x0/tests/peripherals/wdt/wdt_reset_probe:probe_soc_test
```
