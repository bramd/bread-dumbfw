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
static unsigned int boot_marker_arguments;

static int __init bread_boot_marker_arg(char *value)
{
    if (++boot_marker_arguments != 1 ||
        kstrtoul(value, 0, &boot_marker_address))
        boot_marker_address = 0;
    return 1;
}
__setup("boot_type_addr=", bread_boot_marker_arg);

struct bread_reboot {
    void __iomem *marker;
    struct device *dev;
    struct notifier_block notify;
};

static int bread_restart_notify(struct notifier_block *notify,
                                unsigned long event, void *command)
{
    struct bread_reboot *state = container_of(notify, struct bread_reboot, notify);

    if (event == SYS_RESTART) {
        writel(BREAD_RESTART_MARKER, state->marker);
        if (readl(state->marker) != BREAD_RESTART_MARKER)
            dev_err(state->dev, "restart marker did not persist in protected RAM\n");
    }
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
    struct bread_reboot *state;
    struct resource region = { .flags = IORESOURCE_MEM };
    int error;

    if (boot_marker_arguments != 1 ||
        !bread_reboot_address_valid(boot_marker_address, memblock_end_of_DRAM()))
        return dev_err_probe(&pdev->dev, -EINVAL,
                             "boot_type_addr must match excluded protected RAM\n");
    state = devm_kzalloc(&pdev->dev, sizeof(*state), GFP_KERNEL);
    if (!state)
        return -ENOMEM;
    region.start = boot_marker_address;
    region.end = boot_marker_address + sizeof(u32) - 1;
    state->marker = devm_ioremap_resource(&pdev->dev, &region);
    if (IS_ERR(state->marker))
        return PTR_ERR(state->marker);
    state->dev = &pdev->dev;
    state->notify.notifier_call = bread_restart_notify;
    error = devm_register_reboot_notifier(&pdev->dev, &state->notify);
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
