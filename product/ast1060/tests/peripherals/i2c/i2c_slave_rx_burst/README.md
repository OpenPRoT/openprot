# I2C Slave RX Burst Test

This test reproduces, in isolation, the I2C receive-drop defect first found in
the PLDM firmware-update flow: `services/i2c/server-runtime` keeps only one
received frame per bus, so a frame that arrives before the previous one has
been drained is silently overwritten.

The two AST1060 devices of the Test Harness are wired bus-to-bus on I2C Bus 2. Device A (master) writes
`BURST_LEN` sequence-tagged frames back-to-back with no delay between them.
Device B (slave) runs the same `i2c_server_runtime` code path used by the MCTP
transport and asserts the frames arrive with no gaps in sequence. Either device
prints `TEST_RESULT:PASS` or `TEST_RESULT:FAIL` on its own UART when done.

`bazel test` automates building both images and driving the hardware over SSH
to a Raspberry Pi test fixture. This document explains what that automation is
doing, so the same test can be run by hand — flashing both devices and watching
their UARTs yourself, with no Bazel invocation on the Pi at all.

## Hardware

- The AST1060 Test Harness, with its two devices wired I2C bus-to-bus (Bus 2 on
  each device)
- A Raspberry Pi connected to both devices via:
  - Two USB-to-UART adapters (`/dev/ttyUSB0` for device A, `/dev/ttyUSB1` for device B)
  - GPIO lines for SRST and FWSPICK on each device, per
    [`pi_config.toml`](../../../../test_harness/pi_config.toml)

## 1. Build the images

```
bazelisk build --config=ast1060_test_harness \
    //product/ast1060/tests/peripherals/i2c/i2c_slave_rx_burst:master \
    //product/ast1060/tests/peripherals/i2c/i2c_slave_rx_burst:i2c_slave_rx_burst
```

This produces, under `bazel-bin/product/ast1060/tests/peripherals/i2c/i2c_slave_rx_burst/`:

- `master_test_harness.bin` / `master_test_harness.elf` — device A (the burst master)
- `i2c_slave_rx_burst_test_harness.bin` / `i2c_slave_rx_burst_test_harness.elf` — device B (the i2c_server + slave client)

The `.bin` is what gets uploaded to a device. The `.elf` is only read for its
`pw_tokenizer` tokens, so logs print as words instead of `$<base64>`.

## 2. Copy the images and the uploader onto the Pi

The Pi needs Python 3 and `pyserial` (`pip install pyserial` if not already
present), plus the files that actually talk to the hardware:

```
scp \
    bazel-bin/product/ast1060/tests/peripherals/i2c/i2c_slave_rx_burst/master_test_harness.bin \
    bazel-bin/product/ast1060/tests/peripherals/i2c/i2c_slave_rx_burst/master_test_harness.elf \
    bazel-bin/product/ast1060/tests/peripherals/i2c/i2c_slave_rx_burst/i2c_slave_rx_burst_test_harness.bin \
    bazel-bin/product/ast1060/tests/peripherals/i2c/i2c_slave_rx_burst/i2c_slave_rx_burst_test_harness.elf \
    product/ast1060/test_harness/pi_test_runner.py \
    <pi-user>@<pi-hostname>:~/i2c_slave_rx_burst/
scp -r product/ast1060/test_harness/pw_tokenizer <pi-user>@<pi-hostname>:~/i2c_slave_rx_burst/
```

`pw_tokenizer` is vendored alongside `pi_test_runner.py` so the Pi needs
nothing installed beyond `pyserial`.

## 3. Run it from the Pi

```
ssh <pi-user>@<pi-hostname>
cd ~/i2c_slave_rx_burst
python3 pi_test_runner.py /dev/ttyUSB0 master_test_harness.bin \
    --srst-pin 23 --fwspick-pin 18 \
    --slave-firmware i2c_slave_rx_burst_test_harness.bin \
    --slave-uart-device /dev/ttyUSB1 \
    --slave-srst-pin 25 --slave-fwspick-pin 24 \
    --baudrate 115200 \
    --elf master_test_harness.elf --elf i2c_slave_rx_burst_test_harness.elf
```

The pin numbers and serial ports above are the defaults in
[`pi_config.toml`](../../../../test_harness/pi_config.toml); use your Pi's actual
values if its wiring differs.

Passing `--slave-firmware` puts `pi_test_runner.py` into paired two-device
mode (the same mode `system_image_test`'s `slave_image` attribute drives). It:

1. Flashes device A first (SRST low, drain stale UART bytes, FWSPICK high,
   SRST high; wait for the bootloader's ready byte; upload `master_test_harness.bin`) and
   starts streaming its UART. Device A is flashed first so it is already
   running — and already past its `ARM_DELAY_SPINS` wait for device B to
   boot — rather than joining late and missing the start of the burst.
2. Flashes device B the same way with `i2c_slave_rx_burst_test_harness.bin`, and starts
   streaming its UART.
3. Streams both devices' UART output, interleaved, detokenized against the
   `.elf`s passed to `--elf`, until each device emits `TEST_RESULT:PASS` or
   `TEST_RESULT:FAIL` (or either panics).

The process exits 0 only if both devices reported PASS.

## What `bazel test` does instead

```
bazelisk test --config=ast1060_test_harness \
    --test_env=AST1060_TEST_HARNESS_PI_HOST=<pi-hostname> \
    //product/ast1060/tests/peripherals/i2c/i2c_slave_rx_burst:i2c_slave_rx_burst_test
```

runs the same steps above automatically:

1. Bazel builds `:master` and `:i2c_slave_rx_burst` and symlinks their
   `.bin`/`.elf` outputs next to the test binary.
2. `test_runner.py`, on your workstation, acquires an exclusive lock on the Pi
   (`/tmp/ast1060_evb.lock`) so concurrent runs don't collide, then SCPs the
   firmware and `pi_test_runner.py` over.
3. It invokes `pi_test_runner.py` on the Pi over SSH with the flags shown
   above (derived from `pi_config.toml`) and streams its output back,
   detokenizing on the host side.

Everything in section 3 above is what step 3 here is doing on your behalf.
