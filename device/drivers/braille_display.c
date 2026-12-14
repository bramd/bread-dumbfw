// SPDX-License-Identifier: GPL-2.0-only
/* Minimal byte-per-cell recovery display, independently implemented. */
#include <linux/delay.h>
#include <linux/fs.h>
#include <linux/gpio/consumer.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/regulator/consumer.h>
#include <linux/spi/spi.h>
#include <linux/uaccess.h>
#include "hardware_protocol.h"

struct bread_display {
    struct spi_device *spi;
    struct miscdevice misc;
    struct regulator *supply5v;
    struct gpio_desc *supply200v, *latch;
    struct mutex lock;
    unsigned int cells;
    int kind;
    bool powered;
    /* 5 V also on without the cells, for USB. */
    bool usb5v;
    /* SPI buffers must be DMA-safe, never on the kernel stack. */
    unsigned char frame[80];
};

static void bread_power_off(struct bread_display *d)
{
    if (!d->powered)
        return;
    gpiod_set_raw_value_cansleep(d->supply200v, 0);
    msleep(10);
    /* Release only our reference; the always-on rail also powers USB. */
    regulator_disable(d->supply5v);
    d->powered = false;
}

static int bread_transmit(struct bread_display *d, unsigned int length)
{
    int ret;
    gpiod_set_raw_value_cansleep(d->latch, d->kind);
    ret = spi_write(d->spi, d->frame, length);
    gpiod_set_raw_value_cansleep(d->latch, !d->kind);
    return ret;
}

/* Pins down, then the voltage off. The next write turns it on again. */
static void bread_cells_off(struct bread_display *d)
{
    int length;
    if (!d->powered)
        return;
    length = bread_frame(NULL, 0, d->cells, d->kind, d->frame, sizeof(d->frame));
    if (length > 0)
        bread_transmit(d, length);
    bread_power_off(d);
}

static ssize_t bread_display_write(struct file *file, const char __user *buf,
                                  size_t count, loff_t *offset)
{
    struct bread_display *d = container_of(file->private_data,
                                          struct bread_display, misc);
    unsigned char dots[40];
    int ret, length;
    if (!count)
        return 0;
    if (count > d->cells)
        return -EMSGSIZE;
    if (copy_from_user(dots, buf, count))
        return -EFAULT;
    if (mutex_lock_interruptible(&d->lock))
        return -ERESTARTSYS;
    if (d->kind < 0) {
        ret = -ENODEV;
        goto out;
    }
    length = bread_frame(dots, count, d->cells, d->kind, d->frame,
                         sizeof(d->frame));
    if (length < 0) {
        ret = -EINVAL;
        goto out;
    }
    if (!d->powered) {
        ret = regulator_enable(d->supply5v);
        if (ret)
            goto out;
        msleep(10);
        gpiod_set_raw_value_cansleep(d->supply200v, 1);
        d->powered = true;
        if (!d->usb5v)
            d->usb5v = !regulator_enable(d->supply5v);
    }
    ret = bread_transmit(d, length);
    if (ret)
        bread_power_off(d);
out:
    mutex_unlock(&d->lock);
    return ret ? ret : count;
}

static const struct file_operations bread_display_fops = {
    .owner = THIS_MODULE,
    .write = bread_display_write,
    .llseek = no_llseek,
};

static ssize_t nb_cells_show(struct device *dev, struct device_attribute *attr,
                             char *buf)
{
    struct bread_display *d = dev_get_drvdata(dev);
    return sysfs_emit(buf, "%u\n", d->cells);
}
static DEVICE_ATTR_RO(nb_cells);

static ssize_t cells_model_show(struct device *dev, struct device_attribute *attr,
                                char *buf)
{
    struct bread_display *d = dev_get_drvdata(dev);
    int kind = READ_ONCE(d->kind);
    return sysfs_emit(buf, "%s\n", kind < 0 ? "unconfigured" :
                      kind ? "KGS_HV509" : "KGS_HV513");
}

static ssize_t cells_model_store(struct device *dev, struct device_attribute *attr,
                                 const char *buf, size_t count)
{
    struct bread_display *d = dev_get_drvdata(dev);
    int kind, ret = 0;
    if (sysfs_streq(buf, "KGS_HV513"))
        kind = 0;
    else if (sysfs_streq(buf, "KGS_HV509"))
        kind = 1;
    else
        return -EINVAL;
    mutex_lock(&d->lock);
    if (d->powered && d->kind != kind)
        ret = -EBUSY;
    else {
        d->kind = kind;
        gpiod_set_raw_value_cansleep(d->latch, !kind);
    }
    mutex_unlock(&d->lock);
    return ret ? ret : count;
}
static DEVICE_ATTR_RW(cells_model);

static ssize_t cells_off_show(struct device *dev, struct device_attribute *attr,
                              char *buf)
{
    struct bread_display *d = dev_get_drvdata(dev);
    return sysfs_emit(buf, "%d\n", !READ_ONCE(d->powered));
}

static ssize_t cells_off_store(struct device *dev, struct device_attribute *attr,
                               const char *buf, size_t count)
{
    struct bread_display *d = dev_get_drvdata(dev);
    /* 2: the 5 V too, which USB then misses until the next write. */
    bool all = sysfs_streq(buf, "2");
    if (!all && !sysfs_streq(buf, "1"))
        return -EINVAL;
    mutex_lock(&d->lock);
    bread_cells_off(d);
    if (all && d->usb5v) {
        regulator_disable(d->supply5v);
        d->usb5v = false;
    }
    mutex_unlock(&d->lock);
    return count;
}
static DEVICE_ATTR_RW(cells_off);

static struct attribute *bread_display_attrs[] = {
    &dev_attr_nb_cells.attr,
    &dev_attr_cells_model.attr,
    &dev_attr_cells_off.attr,
    NULL,
};
ATTRIBUTE_GROUPS(bread_display);

static void bread_display_cleanup(void *arg)
{
    struct bread_display *d = arg;
    misc_deregister(&d->misc);
    bread_power_off(d);
}

static int bread_display_probe(struct spi_device *spi)
{
    struct bread_display *d;
    int ret;
    d = devm_kzalloc(&spi->dev, sizeof(*d), GFP_KERNEL);
    if (!d)
        return -ENOMEM;
    d->spi = spi;
    d->kind = -1;
    mutex_init(&d->lock);
    ret = device_property_read_u32(&spi->dev, "cell-count", &d->cells);
    if (ret || (d->cells != 20 && d->cells != 40))
        return -EINVAL;
    d->supply200v = devm_gpiod_get(&spi->dev, "supply200v", GPIOD_OUT_LOW);
    if (IS_ERR(d->supply200v))
        return PTR_ERR(d->supply200v);
    /* A missing shared supply is an error, never a dummy regulator. */
    d->supply5v = devm_regulator_get_optional(&spi->dev, "vdd5v");
    if (IS_ERR(d->supply5v))
        return PTR_ERR(d->supply5v);
    d->latch = devm_gpiod_get(&spi->dev, "latch", GPIOD_OUT_LOW);
    if (IS_ERR(d->latch))
        return PTR_ERR(d->latch);
    /* Raw GPIO levels are part of this board binding. Reject inverted DTs. */
    if (gpiod_is_active_low(d->supply200v) || gpiod_is_active_low(d->latch))
        return -EINVAL;
    /* PC25 stays muxed as GPIO in our board DTS. The SPI controller's
     * internal native CS can toggle, but is not connected to that pad. */
    spi->mode = SPI_MODE_0;
    spi->bits_per_word = 8;
    ret = spi_setup(spi);
    if (ret)
        return ret;
    spi_set_drvdata(spi, d);
    d->misc.minor = MISC_DYNAMIC_MINOR;
    d->misc.name = "brailledisplay";
    d->misc.fops = &bread_display_fops;
    d->misc.parent = &spi->dev;
    d->misc.mode = 0600;
    ret = misc_register(&d->misc);
    if (ret)
        return ret;
    ret = devm_add_action_or_reset(&spi->dev, bread_display_cleanup, d);
    if (ret)
        return ret;
    ret = devm_device_add_groups(&spi->dev, bread_display_groups);
    if (ret)
        return ret;
    ret = regulator_enable(d->supply5v);
    d->usb5v = !ret;
    return ret;
}

static void bread_display_shutdown(struct spi_device *spi)
{
    struct bread_display *d = spi_get_drvdata(spi);
    mutex_lock(&d->lock);
    bread_cells_off(d);
    mutex_unlock(&d->lock);
}

static const struct of_device_id bread_display_match[] = {
    { .compatible = "braille-unlocker,display" }, {}
};
MODULE_DEVICE_TABLE(of, bread_display_match);
static const struct spi_device_id bread_display_ids[] = {
    { "display", 0 }, {}
};
MODULE_DEVICE_TABLE(spi, bread_display_ids);
static struct spi_driver bread_display_driver = {
    .driver = { .name = "bread-display", .of_match_table = bread_display_match,
                .suppress_bind_attrs = true },
    .probe = bread_display_probe,
    .shutdown = bread_display_shutdown,
    .id_table = bread_display_ids,
};
module_spi_driver(bread_display_driver);
MODULE_LICENSE("GPL");
