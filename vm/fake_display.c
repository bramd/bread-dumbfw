// SPDX-License-Identifier: GPL-2.0-only
/* Test double for device/drivers/braille_display.c, for the QEMU harness. Same
 * userspace interface: /dev/brailledisplay takes one dot byte per cell, and the
 * parent device has nb_cells, cells_model and cells_off. Like the real one it refuses
 * writes until cells_model is set. Reading the device returns the last
 * cells written, so a test can check what the firmware sent. Also a BI 40X's EEPROM, without
 * a serial number. */
#include <linux/crc32.h>
#include <linux/fs.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/nvmem-provider.h>
#include <linux/platform_device.h>
#include <linux/uaccess.h>

static unsigned int cells = 40;
module_param(cells, uint, 0444);

static DEFINE_MUTEX(lock);
static unsigned char shown[80];
static bool powered;
static char model[16] = "unconfigured";
static bool configured;
static struct platform_device *pdev;

static ssize_t fake_write(struct file *file, const char __user *buf, size_t count,
                          loff_t *offset)
{
    if (!count)
        return 0;
    if (count > cells)
        return -EMSGSIZE;
    if (!READ_ONCE(configured))
        return -ENODEV;
    mutex_lock(&lock);
    if (copy_from_user(shown, buf, count)) {
        mutex_unlock(&lock);
        return -EFAULT;
    }
    memset(shown + count, 0, cells - count);
    powered = true;
    mutex_unlock(&lock);
    print_hex_dump(KERN_DEBUG, "fake-display: ", DUMP_PREFIX_NONE, 64, 1, shown, cells, false);
    return count;
}

static ssize_t fake_read(struct file *file, char __user *buf, size_t count, loff_t *offset)
{
    ssize_t ret;
    mutex_lock(&lock);
    ret = simple_read_from_buffer(buf, count, offset, shown, cells);
    mutex_unlock(&lock);
    return ret;
}

static const struct file_operations fake_fops = {
    .owner = THIS_MODULE, .write = fake_write, .read = fake_read, .llseek = default_llseek,
};

static struct miscdevice fake_misc = {
    .minor = MISC_DYNAMIC_MINOR, .name = "brailledisplay", .fops = &fake_fops, .mode = 0600,
};

static ssize_t nb_cells_show(struct device *dev, struct device_attribute *attr, char *buf)
{
    return sysfs_emit(buf, "%u\n", cells);
}
static DEVICE_ATTR_RO(nb_cells);

static ssize_t cells_model_show(struct device *dev, struct device_attribute *attr, char *buf)
{
    return sysfs_emit(buf, "%s\n", model);
}

static ssize_t cells_model_store(struct device *dev, struct device_attribute *attr,
                                 const char *buf, size_t count)
{
    if (!sysfs_streq(buf, "KGS_HV513") && !sysfs_streq(buf, "KGS_HV509"))
        return -EINVAL;
    strscpy(model, buf, min(count + 1, sizeof(model)));
    strim(model);
    WRITE_ONCE(configured, true);
    return count;
}
static DEVICE_ATTR_RW(cells_model);

static ssize_t cells_off_show(struct device *dev, struct device_attribute *attr, char *buf)
{
    return sysfs_emit(buf, "%d\n", !powered);
}

static ssize_t cells_off_store(struct device *dev, struct device_attribute *attr,
                               const char *buf, size_t count)
{
    if (!sysfs_streq(buf, "1") && !sysfs_streq(buf, "2"))
        return -EINVAL;
    mutex_lock(&lock);
    memset(shown, 0, sizeof(shown));
    powered = false;
    mutex_unlock(&lock);
    return count;
}
static DEVICE_ATTR_RW(cells_off);

static struct attribute *fake_attrs[] = {
    &dev_attr_nb_cells.attr, &dev_attr_cells_model.attr, &dev_attr_cells_off.attr, NULL,
};
ATTRIBUTE_GROUPS(fake);

/* The record in device/drivers/hardware.md: 40 cells, model 6, cell type 0 (KGS_HV513). */
static unsigned char eeprom[128] = { 0xfe, 0xca, 0xad, 0xbe, 0, 40, 0, 6 };

module_param_named(model, eeprom[7], byte, 0);

static int eeprom_read(void *priv, unsigned int offset, void *val, size_t bytes)
{
    memcpy(val, eeprom + offset, bytes);
    return 0;
}

static int __init fake_init(void)
{
    int ret;
    if (cells != 20 && cells != 40)
        return -EINVAL;
    pdev = platform_device_register_simple("fake-braille-display", -1, NULL, 0);
    if (IS_ERR(pdev))
        return PTR_ERR(pdev);
    ret = sysfs_create_groups(&pdev->dev.kobj, fake_groups);
    if (ret)
        goto unregister;
    *(__le32 *)(eeprom + 60) = cpu_to_le32(crc32_le(~0, eeprom, 60));
    /* Shows up as 0-00500, as on the reader. */
    ret = PTR_ERR_OR_ZERO(devm_nvmem_register(&pdev->dev, &(struct nvmem_config){
        .dev = &pdev->dev, .name = "0-0050", .id = 0, .owner = THIS_MODULE, .read_only = true,
        .size = sizeof(eeprom), .word_size = 1, .stride = 1, .reg_read = eeprom_read,
    }));
    if (ret)
        goto unregister;
    fake_misc.parent = &pdev->dev;
    ret = misc_register(&fake_misc);
    if (ret)
        goto unregister;
    return 0;
unregister:
    platform_device_unregister(pdev);
    return ret;
}
module_init(fake_init);
MODULE_LICENSE("GPL");
