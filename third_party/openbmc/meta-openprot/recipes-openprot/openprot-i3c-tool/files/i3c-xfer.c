// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0
//
// Sends private I3C transfers through /dev/openprot-i3c-*:
//   i3c-xfer <dev> w <hex bytes>          one private write
//   i3c-xfer <dev> r <max length>         one private read, prints hex
//   i3c-xfer <dev> ocp <da> <cmd>         OCP Recovery read of a command code:
//                                         write the select with PEC, read the
//                                         reply, check the PEC, print the
//                                         payload
// <da> is the dynamic address of the device (it is part of the PEC).
// A NACK prints "err=<kernel I3C error code>" and exits 2.

#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#include "openprot-i3c-xfer.h"

static uint8_t crc8(const uint8_t *p, size_t n, uint8_t crc) {
    while (n--) {
        crc ^= *p++;
        for (int i = 0; i < 8; i++)
            crc = (crc & 0x80) ? (crc << 1) ^ 0x07 : crc << 1;
    }
    return crc;
}

static int xfer(int fd, int rnw, uint8_t *buf, unsigned len, unsigned *actual) {
    struct openprot_i3c_xfer x = {
        .data = (uintptr_t)buf, .len = len, .rnw = rnw};
    int ret = ioctl(fd, OPENPROT_I3C_IOC_XFER, &x);

    if (actual)
        *actual = x.actual_len;
    if (ret) {
        printf("%s failed: err=%u\n", rnw ? "read" : "write", x.err);
        return 2;
    }
    return 0;
}

static void hex(const uint8_t *p, unsigned n) {
    for (unsigned i = 0; i < n; i++)
        printf("%02x", p[i]);
    printf("\n");
}

int main(int argc, char **argv) {
    uint8_t buf[OPENPROT_I3C_XFER_MAX_LEN];
    unsigned actual = 0;
    int fd, ret;

    if (argc < 4) {
        fprintf(stderr, "usage: %s <dev> w <hex> | r <len> | ocp <da> <cmd>\n",
                argv[0]);
        return 1;
    }
    fd = open(argv[1], O_RDWR);
    if (fd < 0) {
        perror(argv[1]);
        return 1;
    }

    if (!strcmp(argv[2], "w")) {
        unsigned n = strlen(argv[3]) / 2;

        for (unsigned i = 0; i < n; i++)
            buf[i] = strtoul((char[]){argv[3][2 * i], argv[3][2 * i + 1], 0},
                             NULL, 16);
        return xfer(fd, 0, buf, n, NULL);
    }
    if (!strcmp(argv[2], "r")) {
        ret = xfer(fd, 1, buf, strtoul(argv[3], NULL, 0), &actual);
        if (!ret)
            hex(buf, actual);
        return ret;
    }
    if (!strcmp(argv[2], "ocp") && argc >= 5) {
        uint8_t da = strtoul(argv[3], NULL, 0),
                sel[2] = {strtoul(argv[4], NULL, 0), 0};
        uint8_t addr_w = da << 1, addr_r = (da << 1) | 1;
        unsigned len;

        sel[1] = crc8(sel, 1, crc8(&addr_w, 1, 0));
        ret = xfer(fd, 0, sel, 2, NULL);
        if (ret)
            return ret;
        ret = xfer(fd, 1, buf, 255,
                   &actual); /* below the MRL the device reports (256) */
        if (ret)
            return ret;
        if (actual < 3) {
            printf("short reply: %u bytes\n", actual);
            return 2;
        }
        len = buf[0] | (buf[1] << 8);
        if (len + 3 > actual) {
            printf("length %u does not fit %u bytes\n", len, actual);
            return 2;
        }
        if (buf[2 + len] != crc8(buf, 2 + len, crc8(&addr_r, 1, 0))) {
            printf("bad PEC %02x\n", buf[2 + len]);
            return 2;
        }
        hex(buf + 2, len);
        return 0;
    }
    fprintf(stderr, "unknown command\n");
    return 1;
}
