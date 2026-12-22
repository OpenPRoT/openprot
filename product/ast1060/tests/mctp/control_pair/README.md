# MCTP control pair hardware test

`mctp_control_pair_test` runs the MCTP control responder against a requester on
two physical AST1060 devices of the Test Harness, connected over I2C bus 2. The
requester plays the bus owner a BMC would be: it sends MCTP control requests
(message type `0x00`) and checks every byte of each reply. Both devices end the
run with a `TEST_RESULT` sentinel, so the test passes or fails on its own.

[`tests/mctp/control`](../control/README.md) holds the responder image for a
real BMC and has no pass or fail result. This test is the two-board check of
that responder without a BMC.

## Roles

| Device | Image | Role | EID | I2C address |
|---|---|---|---|---|
| A | `mctp_control_responder_image` | MCTP control responder, static EID | 8 | `0x10` |
| B | `mctp_control_requester_image` | Control requester, the bus owner | 9 | `0x42` |

Both images reuse the I2C and MCTP server apps of
[`tests/mctp/server`](../server/README.md), so the addresses and EIDs above are
the ones that test uses. Only the third app of each image differs:
`responder_main.rs` on A and `requester_main.rs` on B.

## What it checks

B sends eight requests to EID 8 and compares each reply with literal expected
bytes (DSP0236 1.3.1 clause and table numbers are in `requester_main.rs`). Byte
0 of a request carries the instance ID, which the reply repeats, so each case
uses its own number.

| Case | Request | Expected reply |
|---|---|---|
| 0 | Get Endpoint ID | EID 8, simple endpoint, EID type 10b (static, matches) |
| 1 | Get MCTP Version Support, base (`0xff`) | the four base specification versions |
| 2 | Get MCTP Version Support, control (`0x00`) | the same four versions |
| 3 | Get Message Type Support | a count of 0, because the image carries no upper-layer service |
| 4 | Get MCTP Version Support, SPDM (`0x05`), which is not listed | `0x80`, message type not supported |
| 5 | Get Endpoint UUID, not implemented | `ERROR_UNSUPPORTED_CMD` under its own command code |
| 6 | Set Endpoint ID with the null EID, which is illegal | `ERROR_INVALID_DATA` |
| 7 | Get Endpoint ID again, instance ID `0x1f` (the closing request) | EID 8 still held after case 6 |

A answers each request and ends its own run once it has answered the closing
request. B passes when all eight replies match.

A successful Set Endpoint ID is not covered. It moves A's EID off the EID the
request was sent to, and the test does not yet establish that the reply, which
then carries a different source EID, matches the request.

## Prerequisites

Two AST1060 devices wired I2C bus-to-bus (bus 2) on the Test Harness, and the
Pi fixture of [`tests/mctp/server`](../server/README.md), including its
key-based SSH setup. The pins come from the unchanged
[`pi_config.toml`](../../../test_harness/pi_config.toml).

## Running

```sh
AST1060_TEST_HARNESS_PI_HOST=<user>@<pi-host> bazel test --config=ast1060_test_harness \
  //product/ast1060/tests/mctp/control_pair:mctp_control_pair_test
```

The target carries the `hardware` tag and the default `moderate` timeout of 300
s. A run takes about 150 to 170 s. Add `--nocache_test_results` when a result
must come from the board, because bazel otherwise returns a cached pass.

The test is incompatible with QEMU, which offers no I2C peer.

## Timing

The runner uploads B's image first and A's after it, and starts reading both
UARTs only once both uploads are done. Each 528 KB upload takes about a minute,
and A answers roughly 110 s after B starts. Three things follow:

- B waits `STARTUP_DELAY_MS` (45 s) and then retries each case once a second, up
  to `MAX_ATTEMPTS` (105), a window of about 150 s. A request sent while A is
  absent fails with an I2C NACK and the retry covers it.
- A shorter window ends before A boots. B then reports `FAIL` before the runner
  is reading, and A reports `FAIL` after `IDLE_LIMIT_TICKS` (120) seconds
  without a request.
- The runner keeps only the first few KB of what B printed before it began
  reading, so the log of a failed run can start mid-line. The firmware logs of
  both devices are interleaved in the test log.

Both devices must print a sentinel. The paired runner passes only when both do
and otherwise waits for the timeout.

## Reading a run

A passing log shows B's `case N: ok` lines and A's `control request N answered`
lines, then `TEST_RESULT:PASS` from each device. A device that fails logs why
first: `case N: reply differs` is followed by the expected and the received
bytes, and `case N: no reply` means the retries ran out.

The userspace log macro takes its arguments as casts, such as `n as u32` for an
integer and `s as &str` for a string, and rejects a bare variable.
