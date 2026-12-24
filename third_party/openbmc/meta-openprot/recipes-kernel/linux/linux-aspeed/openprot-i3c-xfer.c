// SPDX-License-Identifier: GPL-2.0
/*
 * openprot-i3c-xfer: lets user space send one I3C private transfer to a device
 * that the controller already found (ENTDAA), through a misc device.
 *
 * The kernel has no I3C character device, so a test of the OCP recovery agent
 * on the BMC side needs this. The driver binds to the device whose provisional
 * ID matches the manuf_id and part_id parameters, or, with both 0, to a device
 * whose DCR is the dcr parameter.
 *
 * Each ioctl is one transfer with its own start and stop, so a write followed
 * by a read is two calls (no repeated start).
 */

#include "openprot-i3c-xfer.h"

#include <linux/fs.h>
#include <linux/i3c/device.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/slab.h>
#include <linux/uaccess.h>

static unsigned int manuf_id;
module_param(manuf_id, uint, 0444);
MODULE_PARM_DESC(
    manuf_id, "Manufacturer ID (bits 47:33 of the PID) of the device to bind");

static unsigned int part_id;
module_param(part_id, uint, 0444);
MODULE_PARM_DESC(part_id,
                 "Part ID (bits 31:16 of the PID) of the device to bind");

struct openprot_i3c_xfer_dev {
    struct i3c_device *i3c;
    struct miscdevice misc;
    struct mutex lock;
    char name[32];
};

/* Used when no PID is given: bind to any device with this DCR. */
static unsigned int dcr = 0xcc;
module_param(dcr, uint, 0444);
MODULE_PARM_DESC(
    dcr,
    "Device characteristics register to bind when manuf_id and part_id are 0");

static struct i3c_device_id openprot_i3c_xfer_ids[2];

static long openprot_i3c_xfer_ioctl(struct file *file, unsigned int cmd,
                                    unsigned long arg) {
    struct openprot_i3c_xfer_dev *d =
        container_of(file->private_data, struct openprot_i3c_xfer_dev, misc);
    struct openprot_i3c_xfer req;
    struct i3c_priv_xfer xfer = {};
    void *buf;
    int ret;

    if (cmd != OPENPROT_I3C_IOC_XFER)
        return -ENOTTY;
    if (copy_from_user(&req, (void __user *)arg, sizeof(req)))
        return -EFAULT;
    if (!req.len || req.len > OPENPROT_I3C_XFER_MAX_LEN)
        return -EINVAL;

    /* The buffer has to be DMA-able, so it comes from kmalloc. */
    buf = kzalloc(req.len, GFP_KERNEL);
    if (!buf)
        return -ENOMEM;

    if (!req.rnw && copy_from_user(buf, u64_to_user_ptr(req.data), req.len)) {
        ret = -EFAULT;
        goto out;
    }

    xfer.rnw = req.rnw;
    xfer.len = req.len;
    if (req.rnw)
        xfer.data.in = buf;
    else
        xfer.data.out = buf;

    mutex_lock(&d->lock);
    ret = i3c_device_do_priv_xfers(d->i3c, &xfer, 1);
    mutex_unlock(&d->lock);

    /*
     * Some controller drivers (the DesignWare one) report the length of a
     * read by overwriting len and leave actual_len 0.
     */
    req.actual_len = xfer.actual_len ? xfer.actual_len : (ret ? 0 : xfer.len);
    req.err = xfer.err;

    if (!ret && req.rnw &&
        copy_to_user(u64_to_user_ptr(req.data), buf, req.actual_len))
        ret = -EFAULT;
    /* Report the transfer result even when the transfer failed. */
    if (copy_to_user((void __user *)arg, &req, sizeof(req)) && !ret)
        ret = -EFAULT;
out:
    kfree(buf);
    return ret;
}

static const struct file_operations openprot_i3c_xfer_fops = {
    .owner = THIS_MODULE,
    .unlocked_ioctl = openprot_i3c_xfer_ioctl,
    .compat_ioctl = compat_ptr_ioctl,
};

static int openprot_i3c_xfer_probe(struct i3c_device *i3cdev) {
    struct openprot_i3c_xfer_dev *d;
    int ret;

    d = devm_kzalloc(i3cdev_to_dev(i3cdev), sizeof(*d), GFP_KERNEL);
    if (!d)
        return -ENOMEM;

    d->i3c = i3cdev;
    mutex_init(&d->lock);
    /* dev_name() is "i3c-<bus>-<pid>", which is unique per device. */
    snprintf(d->name, sizeof(d->name), "openprot-%s",
             dev_name(i3cdev_to_dev(i3cdev)));
    d->misc.minor = MISC_DYNAMIC_MINOR;
    d->misc.name = d->name;
    d->misc.fops = &openprot_i3c_xfer_fops;

    ret = misc_register(&d->misc);
    if (ret)
        return ret;

    i3cdev_set_drvdata(i3cdev, d);
    dev_info(i3cdev_to_dev(i3cdev), "private transfers at /dev/%s\n", d->name);
    return 0;
}

static void openprot_i3c_xfer_remove(struct i3c_device *i3cdev) {
    struct openprot_i3c_xfer_dev *d = dev_get_drvdata(i3cdev_to_dev(i3cdev));

    misc_deregister(&d->misc);
}

static struct i3c_driver openprot_i3c_xfer_driver = {
    .driver.name = "openprot-i3c-xfer",
    .id_table = openprot_i3c_xfer_ids,
    .probe = openprot_i3c_xfer_probe,
    .remove = openprot_i3c_xfer_remove,
};

static int __init openprot_i3c_xfer_init(void) {
    /* The id table has to exist before the driver registers; the last entry
     * stays empty. */
    if (manuf_id || part_id)
        openprot_i3c_xfer_ids[0] =
            (struct i3c_device_id)I3C_DEVICE(manuf_id, part_id, NULL);
    else
        openprot_i3c_xfer_ids[0] = (struct i3c_device_id)I3C_CLASS(dcr, NULL);
    return i3c_driver_register(&openprot_i3c_xfer_driver);
}

static void __exit openprot_i3c_xfer_exit(void) {
    i3c_driver_unregister(&openprot_i3c_xfer_driver);
}

module_init(openprot_i3c_xfer_init);
module_exit(openprot_i3c_xfer_exit);

MODULE_DESCRIPTION("Private I3C transfers from user space for OpenPRoT tests");
MODULE_LICENSE("GPL");
