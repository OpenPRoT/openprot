# I3C service latency probes (experiment)

Cycle measurements for serving an interrupt and touching registers from the
kernel versus from a userspace process on the AST1060. Motivation: an OCP
Recovery device answers I3C reads from a static register copy, and the
question is whether that belongs in a kernel interrupt handler or in a
userspace service.

Method: timer 8 (`0x7e782080`, IRQ 23) counts down from `RELOAD` at CPU/4 and
raises its IRQ at zero. The first action of the handler (or of the thread that
`object_wait` woke) is to read the live counter, so `RELOAD - counter` is the
hardware-stamped latency. DWT CYCCNT, readable only from the kernel,
calibrates ticks to cycles (4.000 cycles per tick). Cycles to time assume the
configured 200 MHz CPU clock.

| Bazel target | What it measures |
|---|---|
| `timer_probe:timer_probe_test` | kernel `interrupt_table` handler latency (main thread spinning and in WFI), RAM and APB access cost, calibration |
| `timer_probe_user:timer_probe_user_test` | userspace thread woken through an interrupt object, `interrupt_ack` cost, RAM and APB access cost |
| `timer_probe_ipc:timer_probe_ipc_test` | round trip of one register write sent from a client process to a server process that owns the RAM register file |

Run: `AST1060_TEST_HARNESS_PI_HOST=amd@rot-ast-ctrl bazel test --config=ast1060_test_harness --nocache_test_results --test_output=all <target>`

The kernel probe prints plain text; `pw_log` from the kernel main thread did
not reach the UART.
