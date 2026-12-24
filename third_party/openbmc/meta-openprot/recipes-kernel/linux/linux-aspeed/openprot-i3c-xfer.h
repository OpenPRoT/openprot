/* SPDX-License-Identifier: GPL-2.0 WITH Linux-syscall-note */
/*
 * User space interface of openprot-i3c-xfer: one SDR private transfer on an
 * I3C device per ioctl.
 */
#ifndef OPENPROT_THIRD_PARTY_OPENBMC_META_OPENPROT_RECIPES_KERNEL_LINUX_LINUX_ASPEED_OPENPROT_I3C_XFER_H_
#define OPENPROT_THIRD_PARTY_OPENBMC_META_OPENPROT_RECIPES_KERNEL_LINUX_LINUX_ASPEED_OPENPROT_I3C_XFER_H_

#include <linux/ioctl.h>
#include <linux/types.h>

/**
 * struct openprot_i3c_xfer - one private transfer
 * @data: user pointer to the buffer (read into it or write from it)
 * @len: length of the buffer in bytes
 * @rnw: 1 for a read, 0 for a write
 * @actual_len: out, bytes the controller moved (a read can return fewer)
 * @err: out, enum i3c_error_code of the kernel (0 when none, 1 is unknown,
 *	 2 to 7 are M0 to M2 and the NACK codes, see include/linux/i3c/device.h)
 *
 * A failed transfer returns -1 with errno EIO and fills @err.
 */
struct openprot_i3c_xfer {
    __u64 data;
    __u16 len;
    __u8 rnw;
    __u8 pad0;
    __u16 actual_len;
    __u16 pad1;
    __u32 err;
};

#define OPENPROT_I3C_XFER_MAX_LEN 4096

#define OPENPROT_I3C_IOC_MAGIC 0xb3
#define OPENPROT_I3C_IOC_XFER \
    _IOWR(OPENPROT_I3C_IOC_MAGIC, 1, struct openprot_i3c_xfer)

#endif
