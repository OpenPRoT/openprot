# Licensed under the Apache-2.0 license
# SPDX-License-Identifier: Apache-2.0

SUMMARY = "Private I3C transfers and OCP Recovery reads through openprot-i3c-xfer"
LICENSE = "Apache-2.0"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/Apache-2.0;md5=89aea4e17d99a7cacdbeed46a0096b10"

# The ioctl header is shared with the kernel driver.
FILESEXTRAPATHS:prepend := "${THISDIR}/../../recipes-kernel/linux/linux-aspeed:"

SRC_URI = " \
    file://i3c-xfer.c \
    file://openprot-i3c-xfer.h \
"

S = "${UNPACKDIR}"

do_compile() {
    ${CC} ${CFLAGS} ${LDFLAGS} -I${S} -o i3c-xfer ${S}/i3c-xfer.c
}

do_install() {
    install -d ${D}${bindir}
    install -m 0755 i3c-xfer ${D}${bindir}/i3c-xfer
}
