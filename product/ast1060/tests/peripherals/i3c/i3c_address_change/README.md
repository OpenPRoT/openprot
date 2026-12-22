# I3C target address change

Two-device hardware test on the AST1060 Test Harness (I3C bus 2, HV pads) for a target whose dynamic address the controller
changes while the target runs. Device A runs `target.rs` as the I3C controller and device B runs `slave_target.rs` as the
target.

The target joins and gets address 8. It raises an IBI for three exchanges: the controller reads the data the target
staged and writes a frame back. The controller then sends SETNEWDA to move the target to address 9, and the same three
exchanges run again, with the IBIs coming from address 9.

Before each IBI the target checks that `target_dynamic_address` reports the expected address and that
`target_ibi_payload` returns the mandatory data byte `0xae` with the expected PEC, `0x01` at address 8 and `0x2b` at
address 9. The PEC is CRC-8 with polynomial 0x07 over `(address << 1) | 1` and the data byte. The test fixes both values,
so they do not depend on the driver.

SETNEWDA changes the address register without the address assignment status, so the interrupt service reads the register
on every CCC update and reports a new address as an assignment. After the change, the target does not call
`target_on_dynamic_address_assigned` again, as a server built on the I3C facade does not, so the copy of the address in
its configuration stays at 8. The payload has to follow the address the interrupt service latched.

Before its first IBI, and again after the address change, the target waits about a second for the controller to finish
addressing it and to enable its IBIs. An IBI raised sooner fails.

```bash
AST1060_TEST_HARNESS_PI_HOST=<user>@<pi-host> bazel test --config=ast1060_test_harness --nocache_test_results \
  --test_output=all --test_timeout=300 \
  //product/ast1060/tests/peripherals/i3c/i3c_address_change:address_change_test
```
