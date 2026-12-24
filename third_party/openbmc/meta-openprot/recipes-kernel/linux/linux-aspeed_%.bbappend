# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0
#
# Turns on the I3C controller of the AST2600 and adds a driver for private I3C
# transfers from user space, so that the QEMU test can drive an I3C target (the
# AST1060 eRoT) from the BMC side. The OpenBMC kernel has no module support, so
# the driver is built in and its parameters come from the kernel command line
# (openprot_i3c_xfer.manuf_id=, openprot_i3c_xfer.part_id=).

FILESEXTRAPATHS:prepend := "${THISDIR}/linux-aspeed:"
SRC_URI += " \
    file://i3c.cfg \
    file://0001-ARM-dts-aspeed-evb-ast2600-Enable-I3C-bus-0.patch \
    file://0002-i3c-Add-openprot-i3c-xfer.patch \
    file://openprot-i3c-xfer.c \
    file://openprot-i3c-xfer.h \
"

do_configure:prepend() {
    install -m 0644 ${UNPACKDIR}/openprot-i3c-xfer.c ${UNPACKDIR}/openprot-i3c-xfer.h ${S}/drivers/i3c/
}
