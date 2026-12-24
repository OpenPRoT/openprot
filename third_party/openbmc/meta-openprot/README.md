# meta-openprot

A Yocto layer and a build script that make an OpenBMC image for QEMU `ast2600-evb` that can drive an I3C target, such as the OpenPRoT OCP recovery Device, so that OpenPRoT firmware can be tested against OpenBMC without hardware.

## What the layer changes

The OpenBMC kernel for `evb-ast2600` has the I3C controller off and no way to start a private I3C transfer from user space. The layer changes `linux-aspeed` as follows. The OpenBMC kernel has `CONFIG_MODULES` off, so everything is built in.

- `i3c.cfg` turns on `CONFIG_I3C`, `CONFIG_DW_I3C_MASTER`, `CONFIG_AST2600_I3C_MASTER` and `CONFIG_OPENPROT_I3C_XFER`.
- `0001-ARM-dts-aspeed-evb-ast2600-Enable-I3C-bus-0.patch` enables `&i3c0` in `aspeed-ast2600-evb.dts`. `aspeed-g6.dtsi` defines `i3c0` to `i3c4`, all disabled.
- `0002-i3c-Add-openprot-i3c-xfer.patch` and `openprot-i3c-xfer.{c,h}` add a driver for private transfers, because the kernel has no I3C character device. It creates `/dev/openprot-<bus>-<pid>` for the device whose provisional ID matches the kernel command line parameters `openprot_i3c_xfer.manuf_id` and `openprot_i3c_xfer.part_id`. When both are 0, it binds the device whose DCR is `openprot_i3c_xfer.dcr` (default `0xcc`). `ioctl(OPENPROT_I3C_IOC_XFER)` sends one SDR private transfer; the structure is in the header. A failed transfer returns `EIO` with the kernel's I3C error code in `err`.
- `openprot-i3c-tool` installs `i3c-xfer`, which uses the ioctl.

## Build

```console
third_party/openbmc/build_image.sh
```

The script fetches the OpenBMC commit it pins into `${XDG_CACHE_HOME:-$HOME/.cache}/openprot/openbmc`, adds this layer to the `evb-ast2600` build, and runs `bitbake core-image-minimal`. `OPENBMC_DIR` and `OPENBMC_COMMIT` change the directory and the commit. The build needs about 45 GB of disk and took about 1 hour 15 minutes on 16 cores, and OpenBMC's host prerequisites apply. The image is `build/evb-ast2600/tmp/deploy/images/evb-ast2600/core-image-minimal-evb-ast2600.static.mtd`.

The script sets three things in `conf/local.conf`. They are for a test image that runs on QEMU only:

- `ALLOW_INSECURE_SIGNING = "1"` signs the image with the public key of the OpenBMC tree. It has to be in `local.conf`, because an environment variable does not reach the recipe.
- `EXTRA_IMAGE_FEATURES` gives root an empty password and logs in on the serial console by itself.
- `IMAGE_INSTALL:append` installs `i3c-xfer`.

A kernel patch in this layer needs an `Upstream-Status:` line, or `do_patch` fails its QA check.

## Run

QEMU boots the image with:

```console
qemu-system-arm -M ast2600-evb -nographic -snapshot \
  -drive file=core-image-minimal-evb-ast2600.static.mtd,format=raw,if=mtd -nic user
```

`-snapshot` keeps the image file unchanged. Stock QEMU boots the image but has nothing on the I3C bus. The QEMU of `third_party/qemu` (`@qemu_arm_i3c//:qemu-system-arm`) has `i3c-proxy-target`, which carries bus 0 to the `i3c-socket` of another QEMU process that runs the target:

```console
-device i3c-proxy-target,bus=dw.i3c.0,remote=127.0.0.1:15555,remote-address=9,provisional-id=0x1234abcd0000,dcr=0xcc,bcr=0x00
```

`remote-address` has to equal the dynamic address Linux assigns, which is 9 for the first device, and the `assign-address` of the `i3c-socket`, because the PEC covers the address. In the image, `i3c-xfer` sends one transfer or reads an OCP Recovery register:

```console
i3c-xfer /dev/openprot-0-1234abcd0000 ocp 9 0x22   # PROT_CAP, with the PEC checked
i3c-xfer /dev/openprot-0-1234abcd0000 w 2293       # one private write, hex bytes
i3c-xfer /dev/openprot-0-1234abcd0000 r 255        # one private read
```

## Limits

- A write followed by a read is two transfers with a stop between them.
- The Linux I3C core refuses a read longer than the max read length the device reports, so `i3c-xfer` reads 255 bytes.
- The driver binds one device per boot.
- The image has not run on hardware.
