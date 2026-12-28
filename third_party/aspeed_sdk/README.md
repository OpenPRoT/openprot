# ASPEED SDK image for QEMU `ast2600-evb`

`@aspeed_sdk_ast2600//:image-bmc` is the flash image of an OpenBMC build for QEMU `ast2600-evb`: the QEMU test image `ast2600-default-image.tar.gz` of release v11.01 of [`AspeedTech-BMC/openbmc`](https://github.com/AspeedTech-BMC/openbmc/releases/tag/v11.01), 42 MiB, with the SHA-256 that `extensions.bzl` pins. The QEMU functional tests for `ast2600-evb` pin the same file. Only the targets that name the repository fetch it. ASPEED hosts the file and this repository does not ship it.

The image has an I3C controller driver, `CONFIG_I3CDEV` and `i3ctransfer` (kernel 6.18.3-v00.08.01), so Linux in the image can start a private I3C transfer to a target, such as the OCP recovery Device, with no change to the image.

## Run

```console
qemu-system-arm -M ast2600-evb -nographic -snapshot \
  -drive file=image-bmc,format=raw,if=mtd -nic user
```

`-snapshot` keeps the image file unchanged. The console login is `root` with the password `0penBmc`. Stock QEMU has nothing on the I3C bus. The QEMU of `third_party/qemu` has `i3c-proxy-target`, which carries one bus to the `i3c-socket` of another QEMU process that runs the target:

```console
-device i3c-proxy-target,bus=dw.i3c.5,remote=127.0.0.1:15555,remote-address=9,provisional-id=0x1234abcd0000,dcr=0x00,bcr=0x00
```

- **Bus 5:** the device tree of the image describes a multiplexer, SPD devices or I2C devices on buses 0 to 3, makes bus 4 a target, and leaves bus 5 as a primary with no children. The proxy did not enumerate on buses 0 and 2.
- **DCR 0:** `i3cdev` creates `/dev/bus/i3c/<bus>-<pid>` for a device that no driver has bound. With DCR `0xcc` the I3C MCTP driver of the image binds the device and creates `/dev/i3c-mctp-0` instead.
- **Address:** `remote-address` has to equal the dynamic address Linux assigns, which is 9 for the first device, and the `assign-address` of the `i3c-socket`, because the PEC covers the address.

In the image, a private write and a private read of the OCP Recovery `PROT_CAP` register:

```console
i3ctransfer -d /dev/bus/i3c/5-1234abcd0000 -w 0x22,0x93
i3ctransfer -d /dev/bus/i3c/5-1234abcd0000 -r 18
```

The write is the command code `0x22` and its PEC `0x93` for address 9, and the read returns the `PROT_CAP` frame (`OCP RECV`, version 1.1). A write followed by a read is two calls, with a stop between them.

## Limits

- It runs on QEMU only, and this was checked with one register read.
- The image is ASPEED's fork of OpenBMC and not `openbmc/openbmc`.
- ASPEED publishes the small `*-image.tar.gz` file for v11.01 and v11.03 only. The other releases have the full `*-obmc.tar.gz` files of about 1 GiB. To change the release, change the URL and the SHA-256 in `extensions.bzl`.
