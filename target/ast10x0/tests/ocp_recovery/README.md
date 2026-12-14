# OCP recovery device and recovery flow

A QEMU test image with no orchestrator, holding these apps:

- `flash_server_bin`, the flash server of the `flash_service` test.
- `ocp_device_app`, the serving side: the OCP recovery register file,
  `RamStaging`, a firmware step of the Device, and `RecoverySequence` of the
  agent crate as a Recovery Agent stand-in that reads and writes the registers
  through `dispatch_read` and `dispatch_write` in place of a transport.
- `ocp_flow_app`, the recovery flow: takes the pushed bytes from the device
  app over the `ocp` channel and writes them to CS1 through the flash service.

The device process holds no channel to the flash server, and the flow app has
no dependency on the OCP recovery crates.

The stand-in announces an image. Each take from the flow hands over the bytes
staged since the take before, and the device app steps the stand-in to push the
next chunk when the staging RAM holds no new byte. The flow erases a sector
when the write position enters it and programs the chunk.

After the flow took the last chunk, the next take steps the stand-in to the
end of the sequence. The firmware step reports `RecoveryPending`, the stand-in
writes the activation to `RECOVERY_CTRL`, and the firmware step takes the
activation and reports `RecoverySuccessful`. The device app stops the test on
another outcome, on an activation other than the 1 activation of the code
region, or on an activation of a partial image. The take then answers that the
image is complete, and the flow reads the image back from flash and compares it
with the bytes the stand-in pushed.

```sh
bazelisk test --config=virt_ast10x0 //target/ast10x0/tests/ocp_recovery:ocp_recovery_qemu_test
```

## What the test does not cover

- The stand-in pushes inside the take, so the device app answers no register
  access while the flow is inside a flash call.
- A take finds bytes or the end of the image every time, so no take returns
  empty and `dispatch_write` refuses no push.
- The firmware step of the device app reports `RecoverySuccessful` on the
  activation and boots nothing. The flow verifies no image before the
  activation, reads no status from the device app and resets nothing.
- `INDIRECT_FIFO_STATUS` reads empty after every push, also while the flow has
  not taken the staged bytes.
- `RamStaging` keeps every pushed byte until the test ends, also the bytes
  the flow wrote to flash, so the RAM of the device process bounds
  `REGION_LEN`.
