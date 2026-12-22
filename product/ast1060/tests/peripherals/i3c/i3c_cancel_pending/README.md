# I3C target cancel

Two-device hardware tests on the AST1060 Test Harness (I3C bus 2, HV pads) for `I3cController::target_cancel_response`,
the call a server makes when a staged response is not read in time. Device A runs `target.rs` as the I3C controller and
device B runs `slave_target.rs` as the target. The scenario is chosen at build time, and each one has its own test.

## `sir_test`

The controller rejects the SIRs of the target, without DISEC, and has the target stage a response, so the SIR is
NACKed. The target then cancels the response. The rejected SIR leaves the event enables of the target (`I3CD038`)
cleared, and the cancel does not restore them, because only the controller sets them again, with ENEC. The controller
accepts SIRs again with `enable_ibi`, and the test checks that the target stages, raises its SIR and sends a response
again, with only the queue reset of the cancel in between.

A SIR that the controller neither accepts nor rejects, for example because the controller is off or held in reset, is
not covered.

## `drop_test`

The target stages a response and masks its interrupt. While nothing is dispatched, the controller writes a frame and
reads the staged response. The target then cancels, as a server does when the deadline of a response passes before it
has serviced an interrupt that is already pending. The test checks that the frame still reaches the work queue and that
the read of the response is still reported by `target_take_read_done`. Without the interrupt service running before the
queue reset, the cancel loses both.

The controller logs an `OBSERVE` line for each read. The target logs the event enable register as `slv_event_ctrl` and
ends with a `CHECK` line.

```bash
AST1060_TEST_HARNESS_PI_HOST=<user>@<pi-host> bazel test --config=ast1060_test_harness --nocache_test_results \
  --test_output=all --test_timeout=200 \
  //product/ast1060/tests/peripherals/i3c/i3c_cancel_pending:sir_test \
  //product/ast1060/tests/peripherals/i3c/i3c_cancel_pending:drop_test
```
