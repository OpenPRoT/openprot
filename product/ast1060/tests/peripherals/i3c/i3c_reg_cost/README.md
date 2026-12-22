# i3c_reg_cost

Kernel-only hardware test that counts the CPU cycles (DWT CYCCNT) the AST1060
I3C target spends on the register accesses it needs to answer a read. The
driver brings up I3C bus 2 as a target, and the test then times accesses to
the real I3C2 block with the bus idle:

- interrupt status read,
- RX FIFO word read,
- TX FIFO word write,
- command push,
- staging a response of 4, 16 and 32 bytes (TX words plus the command push).

Each case runs 64 times from cleared TX and command queues, and the test prints
the minimum, mean and maximum cycles of one run. The line `empty_batch` is the
cost of the two DWT reads around a run (3 cycles).

The test takes no I3C interrupt (its `i3c2_irq` handler does nothing) and needs
no second device, so it measures register cost and not interrupt latency. For
that, see `tests/latency/`.

Run: `bazel test --config=ast1060_test_harness //product/ast1060/tests/peripherals/i3c/i3c_reg_cost:i3c_reg_cost_test`
