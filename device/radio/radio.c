// SPDX-License-Identifier: GPL-2.0-only
/* /dev/radio: raw access to the SDIO side of the BI 40X's WiFi/Bluetooth chip
 * (Marvell 88W8997), so firmware can be loaded without a WiFi stack.
 * The probe of the "dumbfw,radio" node also sets the pins and starts the chip's 32 kHz
 * clock; power itself is up to the programs. Except at a restart, a panic's or the
 * watchdog's included: stock expects the chip without firmware, so the power goes off first.
 *
 * The VM test builds this file with RADIO_FAKE, and a simulated chip behind it. */
#include <linux/clk.h>
#include <linux/fs.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/platform_device.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#ifdef RADIO_FAKE
#include "fake_sdio.h"
#else
#include <linux/delay.h>
#include <linux/io.h>
#include <linux/reboot.h>
#include <linux/mmc/card.h>
#include <linux/mmc/host.h>
#include <linux/mmc/sdio_func.h>
#endif

/* Same layout in src/radio.rs. */
struct radio_info {
	__u16 vendor, device;
	__u32 functions, clock_hz, bus_width;
};
struct radio_reg {
	__u32 addr, value;
};
struct radio_block {
	__u32 addr, len;
	__u64 data;
};
#define RADIO_INFO	_IOR('r', 1, struct radio_info)
#define RADIO_READ	_IOWR('r', 2, struct radio_reg)
#define RADIO_WRITE	_IOW('r', 3, struct radio_reg)
#define RADIO_SEND	_IOW('r', 4, struct radio_block)
#define RADIO_RECV	_IOW('r', 5, struct radio_block)

#define BLOCK_SIZE_SDIO	256
#define MAX_SEND	4096

/* The device node stays; without a card, every ioctl gives ENODEV. */
static DEFINE_MUTEX(radio_lock);
static struct sdio_func *radio_func;

static long radio_do(struct sdio_func *func, unsigned int cmd, void __user *arg)
{
	struct radio_info info;
	struct radio_reg reg;
	struct radio_block block;
	void *data;
	int ret = 0;

	switch (cmd) {
	case RADIO_INFO:
		memset(&info, 0, sizeof(info));
		info.vendor = func->vendor;
		info.device = func->device;
		info.functions = func->card->sdio_funcs;
		info.clock_hz = func->card->host->actual_clock ?: func->card->host->ios.clock;
		info.bus_width = 1 << func->card->host->ios.bus_width;
		return copy_to_user(arg, &info, sizeof(info)) ? -EFAULT : 0;
	case RADIO_READ:
	case RADIO_WRITE:
		if (copy_from_user(&reg, arg, sizeof(reg)))
			return -EFAULT;
		sdio_claim_host(func);
		if (cmd == RADIO_READ)
			reg.value = sdio_readb(func, reg.addr, &ret);
		else
			sdio_writeb(func, reg.value, reg.addr, &ret);
		sdio_release_host(func);
		if (!ret && cmd == RADIO_READ && copy_to_user(arg, &reg, sizeof(reg)))
			return -EFAULT;
		return ret;
	case RADIO_SEND:
		if (copy_from_user(&block, arg, sizeof(block)))
			return -EFAULT;
		if (!block.len || block.len > MAX_SEND || block.len % BLOCK_SIZE_SDIO)
			return -EINVAL;
		data = memdup_user(u64_to_user_ptr(block.data), block.len);
		if (IS_ERR(data))
			return PTR_ERR(data);
		sdio_claim_host(func);
		ret = sdio_writesb(func, block.addr, data, block.len);
		sdio_release_host(func);
		kfree(data);
		return ret;
	case RADIO_RECV:
		if (copy_from_user(&block, arg, sizeof(block)))
			return -EFAULT;
		if (!block.len || block.len > MAX_SEND || block.len % BLOCK_SIZE_SDIO)
			return -EINVAL;
		data = kzalloc(block.len, GFP_KERNEL);
		if (!data)
			return -ENOMEM;
		sdio_claim_host(func);
		ret = sdio_readsb(func, data, block.addr, block.len);
		sdio_release_host(func);
		if (!ret && copy_to_user(u64_to_user_ptr(block.data), data, block.len))
			ret = -EFAULT;
		kfree(data);
		return ret;
	}
	return -ENOTTY;
}

static long radio_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	long ret = -ENODEV;

	mutex_lock(&radio_lock);
	if (radio_func)
		ret = radio_do(radio_func, cmd, (void __user *)arg);
	mutex_unlock(&radio_lock);
	return ret;
}

static const struct file_operations radio_fops = {
	.owner = THIS_MODULE,
	.unlocked_ioctl = radio_ioctl,
};

static struct miscdevice radio_misc = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "radio",
	.fops = &radio_fops,
	.mode = 0600,
};

#ifdef RADIO_FAKE
static int __init radio_init(void)
{
	radio_func = fake_absent ? NULL : &fake_func;
	return misc_register(&radio_misc);
}
#else
static int radio_sdio_probe(struct sdio_func *func, const struct sdio_device_id *id)
{
	int ret;

	dev_info(&func->dev, "function %d: %04x:%04x\n", func->num, func->vendor, func->device);
	if (func->num != 1)
		return -ENODEV;
	sdio_claim_host(func);
	ret = sdio_enable_func(func);
	if (!ret) {
		ret = sdio_set_block_size(func, BLOCK_SIZE_SDIO);
		if (ret)
			sdio_disable_func(func);
	}
	sdio_release_host(func);
	if (ret) {
		dev_err(&func->dev, "cannot enable function 1: %d\n", ret);
		return ret;
	}
	mutex_lock(&radio_lock);
	radio_func = func;
	mutex_unlock(&radio_lock);
	return 0;
}

static void radio_sdio_remove(struct sdio_func *func)
{
	mutex_lock(&radio_lock);
	radio_func = NULL;
	mutex_unlock(&radio_lock);
	sdio_claim_host(func);
	sdio_disable_func(func);
	sdio_release_host(func);
}

static const struct sdio_device_id radio_ids[] = {
	{ SDIO_DEVICE(0x02df, SDIO_ANY_ID) },	/* Marvell */
	{}
};

static struct sdio_driver radio_sdio_driver = {
	.name = "dumbfw-radio",
	.id_table = radio_ids,
	.probe = radio_sdio_probe,
	.remove = radio_sdio_remove,
};

/* PB16, the chip's power, high = on: PIOB's clear output data register. Written directly,
 * as the line belongs to a program; after the reset its pull-up powers the chip again. */
#define PIOB_CODR	0xfffff434
#define RADIO_POWER	BIT(16)

static int radio_cut_power(struct sys_off_data *data)
{
	writel(RADIO_POWER, data->cb_data);
	mdelay(100);	/* 10 ms was enough in 4 of 4 restarts */
	return NOTIFY_DONE;
}

static int radio_probe(struct platform_device *pdev)
{
	struct clk *clk = devm_clk_get_enabled(&pdev->dev, NULL);
	void __iomem *codr;
	int ret;

	if (IS_ERR(clk))
		return dev_err_probe(&pdev->dev, PTR_ERR(clk), "no sleep clock\n");
	dev_info(&pdev->dev, "sleep clock at %lu Hz\n", clk_get_rate(clk));
	codr = devm_ioremap(&pdev->dev, PIOB_CODR, 4);
	if (!codr)
		return -ENOMEM;
	/* Before the SoC's own reset handler, which has priority 192. */
	ret = devm_register_sys_off_handler(&pdev->dev, SYS_OFF_MODE_RESTART, 200, radio_cut_power, codr);
	if (ret)
		return dev_err_probe(&pdev->dev, ret, "no restart handler\n");
	return 0;
}

static const struct of_device_id radio_of_match[] = {
	{ .compatible = "dumbfw,radio" },
	{}
};

static struct platform_driver radio_driver = {
	.probe = radio_probe,
	.driver = { .name = "dumbfw-radio", .of_match_table = radio_of_match },
};

static int __init radio_init(void)
{
	int ret = misc_register(&radio_misc);

	if (!ret)
		ret = platform_driver_register(&radio_driver);
	if (!ret)
		ret = sdio_register_driver(&radio_sdio_driver);
	return ret;
}
#endif
device_initcall(radio_init);
