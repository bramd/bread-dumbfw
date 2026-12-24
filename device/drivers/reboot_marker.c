// SPDX-License-Identifier: GPL-2.0-only
/* Original, bounded implementation of the reader bootloader's RAM handoff. */
#include <linux/init.h>
#include <linux/io.h>
#include <linux/memblock.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/reboot.h>
#include "reboot_protocol.h"

static unsigned long boot_marker_address;

static int __init bread_boot_marker_arg(char *value)
{
    return !kstrtoul(value, 0, &boot_marker_address);
}
__setup("boot_type_addr=", bread_boot_marker_arg);

/* A restart handler, as a panic runs no reboot notifiers. */
static int bread_mark_restart(struct sys_off_data *data)
{
    writel(BREAD_RESTART_MARKER, data->cb_data);
    readl(data->cb_data); /* in RAM before the reset */
    return NOTIFY_DONE;
}

static ssize_t ready_show(struct device *dev, struct device_attribute *attr, char *buf)
{
    return sysfs_emit(buf, "1\n");
}
static DEVICE_ATTR_RO(ready);
static struct attribute *bread_reboot_attrs[] = { &dev_attr_ready.attr, NULL };
ATTRIBUTE_GROUPS(bread_reboot);

static int __init bread_reboot_probe(struct platform_device *pdev)
{
    void __iomem *marker;
    struct resource region = { .flags = IORESOURCE_MEM };
    int error;

    if (!bread_reboot_address_valid(boot_marker_address, memblock_end_of_DRAM()))
        return dev_err_probe(&pdev->dev, -EINVAL,
                             "boot_type_addr must match excluded protected RAM\n");
    region.start = boot_marker_address;
    region.end = boot_marker_address + sizeof(u32) - 1;
    marker = devm_ioremap_resource(&pdev->dev, &region);
    if (IS_ERR(marker))
        return PTR_ERR(marker);
    /* Before the radio's (200) and the SoC's reset (192); each needs its own priority. */
    error = devm_register_sys_off_handler(&pdev->dev, SYS_OFF_MODE_RESTART, 201,
                                          bread_mark_restart, marker);
    if (error)
        return error;
    dev_info(&pdev->dev, "restart handoff ready at %#lx\n", boot_marker_address);
    return 0;
}

static const struct of_device_id bread_reboot_match[] = {
    { .compatible = "braille-unlocker,reboot-marker" }, { }
};
static struct platform_driver bread_reboot_driver = {
    .driver = {
        .name = "braille-unlocker-reboot",
        .of_match_table = bread_reboot_match,
        .dev_groups = bread_reboot_groups,
    },
};
/* Probe once during init, while the early memory map remains available. */
module_platform_driver_probe(bread_reboot_driver, bread_reboot_probe);
MODULE_LICENSE("GPL");
