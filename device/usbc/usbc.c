// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * At a restart, the BI 40X's USB-C chip (TUSB320, I2C 0x60) back to its PORT pin with Rd and
 * Rp on, as after power-on: it keeps its registers until it loses power. The firmware does
 * this itself at a normal stop; this covers the watchdog restarting a hung firmware. The
 * address isn't claimed: the firmware uses i2c-dev.
 */
#include <linux/delay.h>
#include <linux/i2c.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/reboot.h>

#define USBC_TUSB320	0x60
#define USBC_REG_STATUS	0x09	/* bits 7:6: attached state */
#define USBC_REG_CONTROL	0x0a	/* bits 5:4: mode, 1 = UFP (device only), 0 = PORT pin */
#define USBC_MODE_MASK	0x30
#define USBC_MODE_UFP	0x10
#define USBC_REG_TERMINATION	0x45	/* bit 2: Rd and Rp off */
#define USBC_DISABLE_RD_RP	0x04

struct usbc {
	struct i2c_adapter *bus;
	struct notifier_block notify;
};

static int usbc_read(struct usbc *u, u8 reg)
{
	union i2c_smbus_data d;
	int r = i2c_smbus_xfer(u->bus, USBC_TUSB320, 0, I2C_SMBUS_READ, reg, I2C_SMBUS_BYTE_DATA, &d);

	return r < 0 ? r : d.byte;
}

static int usbc_write(struct usbc *u, u8 reg, u8 value)
{
	union i2c_smbus_data d = { .byte = value };

	return i2c_smbus_xfer(u->bus, USBC_TUSB320, 0, I2C_SMBUS_WRITE, reg, I2C_SMBUS_BYTE_DATA, &d);
}

/* A failed read counts as unattached: nothing to wait for. */
static bool usbc_attached(struct usbc *u)
{
	int s = usbc_read(u, USBC_REG_STATUS);

	return s > 0 && s >> 6;
}

static int usbc_notify(struct notifier_block *nb, unsigned long event, void *cmd)
{
	struct usbc *u = container_of(nb, struct usbc, notify);
	int control = usbc_read(u, USBC_REG_CONTROL), t = usbc_read(u, USBC_REG_TERMINATION), i;

	if (control >= 0 && (control & USBC_MODE_MASK) == USBC_MODE_UFP) {
		/* The mode only changes while unattached: let go of a cable first. */
		if (t >= 0 && usbc_attached(u) &&
		    !usbc_write(u, USBC_REG_TERMINATION, t | USBC_DISABLE_RD_RP))
			for (i = 0; i < 20 && usbc_attached(u); i++)
				msleep(50);
		usbc_write(u, USBC_REG_CONTROL, control & 0xc0);
	}
	t = usbc_read(u, USBC_REG_TERMINATION);
	if (t >= 0)
		usbc_write(u, USBC_REG_TERMINATION, t & ~USBC_DISABLE_RD_RP);
	return NOTIFY_DONE;
}

static int usbc_probe(struct platform_device *pdev)
{
	struct device_node *np = of_parse_phandle(pdev->dev.of_node, "i2c-bus", 0);
	struct usbc *u = devm_kzalloc(&pdev->dev, sizeof(*u), GFP_KERNEL);
	int ret;

	if (!np)
		return dev_err_probe(&pdev->dev, -EINVAL, "no i2c-bus\n");
	if (!u) {
		of_node_put(np);
		return -ENOMEM;
	}
	u->bus = of_get_i2c_adapter_by_node(np);
	of_node_put(np);
	if (!u->bus)
		return -EPROBE_DEFER;
	u->notify.notifier_call = usbc_notify;
	ret = devm_register_reboot_notifier(&pdev->dev, &u->notify);
	if (ret)
		i2c_put_adapter(u->bus);
	return ret;
}

static const struct of_device_id usbc_match[] = {
	{ .compatible = "dumbfw,usbc" },
	{ }
};

static struct platform_driver usbc_driver = {
	.probe = usbc_probe,
	.driver = { .name = "dumbfw-usbc", .of_match_table = usbc_match },
};
builtin_platform_driver(usbc_driver);
MODULE_LICENSE("GPL");
