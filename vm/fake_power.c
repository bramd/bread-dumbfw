// SPDX-License-Identifier: GPL-2.0-only
/* The BI 40X's power hardware, for the QEMU harness, with fake_power.on=1: the fuel gauge, the
 * charger, the USB-C controller and the clock chip on two I2C buses, the SoC's clock with its
 * alarm, and a deep sleep that takes no time.
 *
 * vm/hwtest.c plays the hardware through /sys/devices/platform/fake-power:
 * - rt9428, bq25895, tusb320, ds1337: the chip's registers, one byte each
 * - broken: the I2C address of a chip that doesn't answer, or 0
 * - wake_after: the next deep sleep ends after so many seconds, or by the alarm if that is sooner
 * - no_sleep: 1 makes the kernel's next suspend fail
 * - jump: this many seconds pass at once */
#include <linux/i2c.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/rtc.h>
#include <linux/suspend.h>
#include <linux/timekeeping.h>

static bool on;
module_param(on, bool, 0444);

static struct platform_device *power, *soc_clock;
static unsigned long broken, wake_after = ULONG_MAX, no_sleep;

struct chip {
    u8 regs[256];
    void (*write)(struct chip *chip, u8 reg, u8 value);
};

static void plain_write(struct chip *chip, u8 reg, u8 value)
{
    chip->regs[reg] = value;
}

/* What starts something reads 0 again at once; status and measurements can't be written. */
static void bq25895_write(struct chip *chip, u8 reg, u8 value)
{
    if (reg == 0x09 && value & 0x80)
        pr_info("fake-power: the charger's optimizer runs\n");
    if (reg <= 0x0a || reg == 0x0d)
        chip->regs[reg] = value & ~(reg == 0x02 ? 0x82 : reg == 0x03 ? 0x40 : reg == 0x09 ? 0x83 : 0);
}

/* The mode only changes without a cable, and without Rd and Rp the chip sees none. */
static void tusb320_write(struct chip *chip, u8 reg, u8 value)
{
    static u8 cable;
    u8 *r = chip->regs;
    bool off = value & 0x04, was_off = r[0x45] & 0x04;

    if (reg == 0x09)
        r[0x09] &= ~(value & 0x10);
    if (reg == 0x0a && !(r[0x09] & 0xc0))
        r[0x0a] = value;
    if (reg != 0x45)
        return;
    r[0x45] = value;
    if (off && !was_off) {
        cable = r[0x09] & 0xc0;
        r[0x09] = 0x10;
    } else if (!off && was_off) {
        r[0x09] = (cable && (r[0x0a] & 0x30) == 0x10 ? 0x80 : cable) | 0x10;
    }
}

static struct chip rt9428 = {
    .regs = { [0x02] = 0xbe, 0x00, 0x40, 0x00 }, /* 3.8 V, 75% */
    .write = plain_write,
};
static struct chip bq25895 = { /* after a reset */
    .regs = { 0x48, 0x05, 0x3d, 0x3a, 0x20, 0x13, 0x5e, 0x9d, 0x03, 0x44, 0x93, [0x0d] = 0x12, [0x14] = 0x39 },
    .write = bq25895_write,
};
static struct chip tusb320 = { .regs = "023BSUT", .write = tusb320_write };
static struct chip ds1337 = { .regs = { [0x0e] = 0x18 }, .write = plain_write };

static struct chip *chip_at(int bus, u16 addr)
{
    if (bus)
        return addr == 0x60 ? &tusb320 : NULL;
    return addr == 0x36 ? &rt9428 : addr == 0x6a ? &bq25895 : addr == 0x68 ? &ds1337 : NULL;
}

static int bus_xfer(struct i2c_adapter *bus, u16 addr, unsigned short flags, char rw, u8 reg,
                    int size, union i2c_smbus_data *data)
{
    struct chip *chip = chip_at((long)bus->algo_data, addr);

    if (!chip || addr == broken)
        return -ENXIO;
    if (size == I2C_SMBUS_BYTE_DATA && rw == I2C_SMBUS_WRITE)
        chip->write(chip, reg, data->byte);
    else if (size == I2C_SMBUS_BYTE_DATA)
        data->byte = chip->regs[reg];
    else if (size == I2C_SMBUS_WORD_DATA && rw == I2C_SMBUS_READ)
        data->word = chip->regs[reg] | chip->regs[(u8)(reg + 1)] << 8;
    else
        return -EOPNOTSUPP;
    if (chip == &bq25895 && reg == 0x0c)
        chip->regs[reg] = 0; /* faults are told once */
    return 0;
}

static u32 bus_functions(struct i2c_adapter *bus)
{
    return I2C_FUNC_SMBUS_BYTE_DATA | I2C_FUNC_SMBUS_WORD_DATA;
}

static const struct i2c_algorithm bus_algorithm = { .smbus_xfer = bus_xfer, .functionality = bus_functions };
static struct i2c_adapter buses[] = {
    { .owner = THIS_MODULE, .algo = &bus_algorithm, .name = "i2c@f0014000", .algo_data = (void *)0 },
    { .owner = THIS_MODULE, .algo = &bus_algorithm, .name = "i2c@f801c000", .algo_data = (void *)1 },
};

/* The firmware finds a bus by its name in the device tree. */
static int add_bus(struct i2c_adapter *bus)
{
    struct kobject *node = kobject_create_and_add(bus->name, &power->dev.kobj);
    int ret;

    if (!node)
        return -ENOMEM;
    bus->dev.parent = &power->dev;
    ret = i2c_add_adapter(bus);
    return ret ? ret : sysfs_create_link(&bus->dev.kobj, node, "of_node");
}

static time64_t alarm;
static unsigned long alarm_in; /* when it was set, as going to sleep takes no time here */
static bool alarm_on;

static time64_t clock_now(void)
{
    return mktime64(2026, 9, 29, 12, 34, 0) + ktime_get_boottime_seconds();
}

static int clock_read(struct device *dev, struct rtc_time *tm)
{
    rtc_time64_to_tm(clock_now(), tm);
    return 0;
}

static int clock_read_alarm(struct device *dev, struct rtc_wkalrm *a)
{
    rtc_time64_to_tm(alarm, &a->time);
    a->enabled = alarm_on;
    return 0;
}

static int clock_set_alarm(struct device *dev, struct rtc_wkalrm *a)
{
    alarm = rtc_tm_to_time64(&a->time);
    alarm_in = alarm - clock_now();
    alarm_on = a->enabled;
    return 0;
}

static int clock_enable_alarm(struct device *dev, unsigned int enabled)
{
    alarm_on = enabled;
    return 0;
}

static const struct rtc_class_ops clock_ops = {
    .read_time = clock_read, .read_alarm = clock_read_alarm, .set_alarm = clock_set_alarm,
    .alarm_irq_enable = clock_enable_alarm,
};

static unsigned long asleep_for;

static void pass(unsigned long seconds)
{
    struct timespec64 t = { .tv_sec = seconds };

    if (seconds)
        timekeeping_inject_sleeptime64(&t);
}

static int sleep_begin(suspend_state_t state)
{
    if (!alarm_on)
        pr_err("fake-power: BAD: asleep without an alarm\n");
    asleep_for = no_sleep ? 0 : min(wake_after, alarm_in);
    pr_info("fake-power: deep sleep, alarm in %lu s\n", alarm_in);
    return 0;
}

/* As the reader: its USB controller needs a clock to wake it, and then it can't sleep. */
static struct device *udc;

static int sleep_enter(suspend_state_t state)
{
    return no_sleep || udc && device_may_wakeup(udc) ? -EBUSY : 0;
}

static void sleep_end(void)
{
    pass(asleep_for);
    wake_after = ULONG_MAX;
    no_sleep = 0;
}

static const struct platform_suspend_ops sleep_ops = {
    .valid = suspend_valid_only_mem, .begin = sleep_begin, .enter = sleep_enter, .end = sleep_end,
};

static ssize_t regs_read(struct file *f, struct kobject *k, struct bin_attribute *a, char *buf, loff_t at, size_t n)
{
    memcpy(buf, ((struct chip *)a->private)->regs + at, n);
    return n;
}

static ssize_t regs_write(struct file *f, struct kobject *k, struct bin_attribute *a, char *buf, loff_t at, size_t n)
{
    memcpy(((struct chip *)a->private)->regs + at, buf, n);
    return n;
}

#define CHIP(chip) static struct bin_attribute chip##_attr = { \
    .attr = { .name = #chip, .mode = 0600 }, .size = 256, .private = &chip, .read = regs_read, .write = regs_write }
CHIP(rt9428);
CHIP(bq25895);
CHIP(tusb320);
CHIP(ds1337);

static ssize_t jump_store(struct device *dev, struct device_attribute *attr, const char *buf, size_t count)
{
    unsigned int seconds;
    int ret = kstrtouint(buf, 0, &seconds);

    if (ret)
        return ret;
    pass(seconds);
    return count;
}
static DEVICE_ATTR_WO(jump);

static DEVICE_ULONG_ATTR(broken, 0200, broken);
static DEVICE_ULONG_ATTR(wake_after, 0200, wake_after);
static DEVICE_ULONG_ATTR(no_sleep, 0200, no_sleep);

static struct bin_attribute *chip_attrs[] = { &rt9428_attr, &bq25895_attr, &tusb320_attr, &ds1337_attr, NULL };
static struct attribute *power_attrs[] = {
    &dev_attr_broken.attr.attr, &dev_attr_wake_after.attr.attr, &dev_attr_no_sleep.attr.attr, &dev_attr_jump.attr, NULL,
};
static const struct attribute_group power_group = { .attrs = power_attrs, .bin_attrs = chip_attrs };

static int __init fake_power_init(void)
{
    int ret;

    if (!on)
        return 0;
    power = platform_device_register_simple("fake-power", -1, NULL, 0);
    soc_clock = platform_device_register_simple("fffffeb0.rtc", -1, NULL, 0);
    if (IS_ERR(power) || IS_ERR(soc_clock))
        return -ENODEV;
    ret = sysfs_create_group(&power->dev.kobj, &power_group);
    for (int i = 0; !ret && i < ARRAY_SIZE(buses); i++)
        ret = add_bus(&buses[i]);
    if (ret)
        return ret;
    device_init_wakeup(&soc_clock->dev, true);
    ret = PTR_ERR_OR_ZERO(devm_rtc_device_register(&soc_clock->dev, "fake", &clock_ops, THIS_MODULE));
    /* The firmware turns the wake-up of the reader's USB controller off. */
    udc = bus_find_device_by_name(&platform_bus_type, NULL, "dummy_udc.0");
    if (udc)
        device_init_wakeup(udc, true);
    suspend_set_ops(&sleep_ops);
    return ret;
}
/* After QEMU's clock, which stays rtc0. */
late_initcall(fake_power_init);
MODULE_LICENSE("GPL");
