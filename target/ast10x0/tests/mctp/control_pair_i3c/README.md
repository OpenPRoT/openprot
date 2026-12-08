# MCTP control pair over I3C

`mctp_control_pair_i3c_test` runs the MCTP control responder on two physical
AST1060 devices of the Test Harness, connected over I3C bus 2 (HV pads). It is
the I3C counterpart of [`tests/mctp/control_pair`](../control_pair/README.md),
which does the same over I2C, and it holds both transports to the same eight
cases and the same expected replies. Both devices end the run with a
`TEST_RESULT` sentinel, so the test passes or fails on its own.

## Roles

| Device | Image | Role | Identity |
|---|---|---|---|
| A | `mctp_control_responder_i3c_image` (userspace) | I3C target running the MCTP stack and the control responder | EID 8, dynamic address 8 |
| B | `mctp_control_controller_i3c_image` (kernel only) | I3C controller and bus owner, playing the BMC | EID 9 |

Device A runs three processes, as `tests/mctp/server` does over I2C:

- `i3c_server_main.rs` owns the I3C controller block and runs the shared
  `i3c_server_runtime`. Before the loop starts it raises Hot-Join until B assigns
  a dynamic address, waits a second for B to finish addressing, and permits
  SIRs.
- `mctp_server_main.rs` carries MCTP over I3C (DSP0233) through
  [`services/mctp/transport-i3c`](../../../../services/mctp/transport-i3c) and the
  i3c server.
- the control responder is the app of `control_pair`, static at EID 8.

Device B has no MCTP server. `controller_target.rs` brings up the controller as
`tests/peripherals/i3c/i3c_irq` does, answers A's Hot-Join, builds each request
packet by hand (a DSP0236 header, the message type, and the control message),
and frames it with the PEC. A replies the DSP0233 way: it stages the reply and
raises an IBI, and B reads it with a private read. B checks the PEC, then the
header fields, then every byte of the control message. The packet sequence bits
are not compared: a one-packet message may start at any sequence number.

The backend that lets A's server drive the AST10x0 controller is
[`target/ast10x0/backend/i3c`](../../../backend/i3c), which implements the
`I3cTarget` facade over the driver in
[`target/ast10x0/peripherals/i3c`](../../../peripherals/i3c).

## What it checks

The eight cases of `control_pair`: Get Endpoint ID, Get MCTP Version Support for
the base and control protocols and for an unlisted type, Get Message Type
Support, the unsupported Get Endpoint UUID, a Set Endpoint ID with the illegal
null EID, and a closing Get Endpoint ID (instance ID `0x1f`) on which A ends its
run. A successful Set Endpoint ID is not covered, for the reason given there.

## Prerequisites

Two AST1060 devices wired I3C bus-to-bus on bus 2, the same wiring
`tests/peripherals/i3c/i3c_irq` needs, and the Pi fixture of
[`tests/mctp/server`](../server/README.md). The pins come from the unchanged
[`evb_config.toml`](../../../harness/evb_config.toml).

## Running

```sh
AST1060_EVB_PI_HOST=<user>@<pi-host> bazel test --config=k_ast1060_evb \
  //target/ast10x0/tests/mctp/control_pair_i3c:mctp_control_pair_i3c_test
```

The target carries the `hardware` tag and the default `moderate` timeout of 300
s. A run takes about 75 to 105 s. Add `--nocache_test_results` when a result
must come from the board, because bazel otherwise returns a cached pass. The
test is incompatible with QEMU, which does not model I3C.

## Timing

The runner uploads B's image first and A's after it, then reads both UARTs.
B's image is small and A's is larger, so B boots first and waits for A's
Hot-Join, which is the order `i3c_irq` needs: the controller is up before the
target joins. B waits up to 0x8000_0000 idle spins for it. A spin takes about a
microsecond, so that is far longer than the test timeout, which is what ends a
run in which A never joins.

The first request is not answered at once. It reaches A as soon as A's server
loop starts, before the control app has registered its listener, and an MCTP
endpoint drops a message nobody listens for. B waits about three seconds
(`REPLY_WAIT_SPINS`) and sends it again. The log of a good run shows
`case 0: no reply to attempt 0` followed by `case 0: ok`.

## Limits

- The driver delivers at most 64 bytes of one private write to the target
  (`IBI_MWR_DATA_MAX`) and truncates the rest, so that is A's `max_recv_len`.
  The cases here are far smaller.
- A advertises `max_send_len` 128, above the 69 bytes the MCTP binding needs. The
  depth of the hardware transmit queue behind that figure has not been measured;
  the control replies are under 40 bytes.
- The driver does not detect a revoked address, so the backend never reports
  `AddressLost`.
- B is a scripted harness in the kernel, not an MCTP stack. It shows the
  responder answers these requests over I3C; it does not show that a Linux
  `mctpd` would be satisfied.

## Shared code this test changed

- `HardwareTarget` in the I3C driver gained a non-blocking send
  (`target_pending_read_stage`) and `target_cancel_pending`, and the interrupt
  service sets a latch when the controller reads a staged response
  (`take_target_read_done`). The blocking path is the same code as before,
  split in two.
- `I3cTarget` in `hal/blocking` gained a default method, `has_pending_events`,
  and `i3c_server_runtime` calls `on_interrupt` again while a target says more
  is waiting, and once at startup. The default is `false`, so a target that does
  not override it behaves as before.
- [`tests/peripherals/i3c/i3c_user_target`](../../peripherals/i3c/i3c_user_target)
  is the smaller test that first ran the driver as a userspace process, against
  the `i3c_irq` controller image.

## Reading a run

A passing log shows B's `case N: ok` lines and A's `control request N answered`
lines, then `TEST_RESULT:PASS` from each device. A refused reply logs
`case N: reply refused, reason R` with the bytes received: reason 1 is a frame
too short, 2 a bad PEC, 3 a header mismatch, 4 a payload mismatch.
