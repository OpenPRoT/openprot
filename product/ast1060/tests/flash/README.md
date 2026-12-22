# flash

Tests the AST10x0 FMC CS0 and CS1 flash through the flash HAL, without IPC.
The test runs in the kernel with one `Ast10x0FmcFlashDriver` per chip select,
both created from one `FmcController` and wrapped in `BlockingFlash`.
This is the AST10x0 counterpart of `product/caliptra_mcu/tests/flash`.
[`flash_service`](../flash_service/README.md) covers the same flash over IPC.

The test takes the sector and program page from the flash, which the driver
discovers over SFDP, and checks that they are consistent instead of comparing
them with fixed values. Then it erases two sectors, programs data across a
program page boundary, checks that programming only clears bits, and checks
that an erase leaves the next sector unchanged. It also checks that a read
past the end and an unaligned erase are rejected. It runs the same checks on each chip select. It saves both sectors before it
starts and restores them at the end, even if a check
failed, so it leaves the flash as it found it on the EVB. CS0 is the boot flash on the
EVB, so its sectors are the last two of the flash, which the boot image does not
reach. On CS1 they are 1 MiB in.

## Running

QEMU seeds erased 64 MiB images on both chip selects and models a
`w25q512jv`:

```
bazel test --config=ast1060_qemu //product/ast1060/tests/flash:flash_qemu_test
```

EVB hardware, with the boot flash on CS0 and the W25Q512 on CS1. This runs on the AST1060 EVB through
the Pi fixture, so `AST1060_TEST_HARNESS_PI_HOST` must name the Pi host. Without it the
test fails:

```
AST1060_TEST_HARNESS_PI_HOST=<pi_host> bazel test --config=ast1060_test_harness //product/ast1060/tests/flash:flash_evb_test
```

See [`../README.md`](../README.md) for the fixture setup.
