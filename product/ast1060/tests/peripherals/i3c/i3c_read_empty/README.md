# I3C private read with nothing staged

A two-board hardware test on the AST1060 Test Harness (I3C bus 2, HV pads). Device A runs `controller.rs` as the I3C
controller. Device B runs `target.rs` as the I3C target. The runner loads the `:target` image on device B.

The test checks what a private read does when the target has staged no response. After the target gets a dynamic
address, the controller:

1. reads from the target three times with nothing staged;
2. sends the command write `[0xa5, 0x01, 0, 0]`, so the target stages 16 bytes and raises an IBI, then takes the IBI
   and reads the bytes;
3. reads twice more with nothing staged;
4. sends `[0xa5, 0xff, 0, 0]`, which ends the test on both boards.

The target NACKs a read with nothing staged, so every empty read must fail with `I3cError::AddressNack`. The
control read in step 2 must return the 16 staged bytes `0, 1, 2, ...`. Both boards print `TEST_RESULT:PASS` when
their side passes.

The controller logs an `OBSERVE` line for every read, with the length or the driver error code. The codes are listed
at the start of the controller log. The target logs each event it sees, with an `[EVT]` prefix.

```bash
AST1060_TEST_HARNESS_PI_HOST=<user>@<pi-host> bazel test --config=ast1060_test_harness --nocache_test_results \
  --test_output=all --test_timeout=300 \
  //product/ast1060/tests/peripherals/i3c/i3c_read_empty:read_empty_test
```
