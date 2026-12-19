// SPDX-License-Identifier: GPL-2.0-only
/* Read the existing keypad controller. No firmware-upload interface. */
#include <linux/delay.h>
#include <linux/gpio/consumer.h>
#include <linux/i2c.h>
#include <linux/interrupt.h>
#include <linux/input.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/workqueue.h>
#include "hardware_protocol.h"

struct bread_keypad {
    struct i2c_client *client;
    struct input_dev *input;
    struct delayed_work poll;
    unsigned int model, version;
    bool running;
    /* The controller pulls PC3 low for as long as any key is down, not just while it
     * has events: a level interrupt would fire without end during a hold. So the
     * interrupt only wakes the driver, which then polls until the keys have been quiet
     * for QUIET_POLLS rounds and turns the interrupt back on and reads once more. A key
     * still down then fires it again at once. Without an interrupt: polled. */
    int irq;
    bool irq_off;      /* turned off by the handler, not yet back on */
    int quiet;         /* polls in a row without events */
    struct mutex lock; /* running against turning the interrupt back on */
};

#define POLL_MS 20
#define QUIET_POLLS 10

/* Returns the number of events the controller said it had. */
static int bread_keypad_read(struct bread_keypad *k)
{
    unsigned char reg = 4, events[16];
    struct i2c_msg messages[] = {
        { .addr = k->client->addr, .len = 1, .buf = &reg },
        { .addr = k->client->addr, .flags = I2C_M_RD, .buf = events },
    };
    int count, ret, i;
    count = i2c_smbus_read_byte_data(k->client, 3);
    if (count > 0) {
        count = min(count, 16);
        messages[1].len = count;
        ret = i2c_transfer(k->client->adapter, messages, ARRAY_SIZE(messages));
        /* A short transfer does not contain trustworthy confirmation events. */
        if (ret == ARRAY_SIZE(messages)) {
            for (i = 0; i < count; i++) {
                unsigned int code = bread_event_code(k->model, events[i] & 0x7f);
                input_event(k->input, EV_MSC, MSC_SCAN, events[i]);
                if (code)
                    input_report_key(k->input, code, !!(events[i] & 0x80));
            }
            input_sync(k->input);
        }
    }
    return count;
}

static void bread_keypad_poll(struct work_struct *work)
{
    struct bread_keypad *k = container_of(to_delayed_work(work),
                                         struct bread_keypad, poll);
    int count = bread_keypad_read(k);
    mutex_lock(&k->lock);
    if (k->running) {
        k->quiet = count > 0 ? 0 : k->quiet + 1;
        if (k->irq <= 0 || k->quiet < QUIET_POLLS) {
            schedule_delayed_work(&k->poll, msecs_to_jiffies(POLL_MS));
        } else {
            k->quiet = 0;
            k->irq_off = false;
            enable_irq(k->irq);
            /* A key let go since the last read left the line high, so nothing fires for
             * it: its release would wait for the next key. */
            bread_keypad_read(k);
        }
    }
    mutex_unlock(&k->lock);
}

/* A key went down: read at once, then poll while keys are in use. */
static irqreturn_t bread_keypad_irq(int irq, void *data)
{
    struct bread_keypad *k = data;
    WRITE_ONCE(k->irq_off, true);
    disable_irq_nosync(irq);
    schedule_delayed_work(&k->poll, 0);
    return IRQ_HANDLED;
}

static int bread_pending_count(void *context)
{
    struct bread_keypad *k = context;
    return i2c_smbus_read_byte_data(k->client, 3);
}

static int bread_discard_read(void *context, unsigned char *data, unsigned int count)
{
    struct bread_keypad *k = context;
    unsigned char reg = 4;
    struct i2c_msg messages[] = {
        { .addr = k->client->addr, .len = 1, .buf = &reg },
        { .addr = k->client->addr, .flags = I2C_M_RD, .len = count, .buf = data },
    };
    int ret = i2c_transfer(k->client->adapter, messages, ARRAY_SIZE(messages));
    return ret == ARRAY_SIZE(messages) ? 0 : -EIO;
}

static int bread_reset_fifo(void *context)
{
    struct bread_keypad *k = context;
    return i2c_smbus_write_byte_data(k->client, 2, 2);
}

static int bread_keypad_open(struct input_dev *input)
{
    struct bread_keypad *k = input_get_drvdata(input);
    if (bread_discard_pending(k->version, k, bread_pending_count,
                              bread_discard_read, bread_reset_fifo))
        return -EIO;
    mutex_lock(&k->lock);
    k->running = true;
    k->quiet = 0;
    mutex_unlock(&k->lock);
    if (k->irq > 0)
        enable_irq(k->irq);
    else
        schedule_delayed_work(&k->poll, 0);
    return 0;
}

static void bread_keypad_close(struct input_dev *input)
{
    struct bread_keypad *k = input_get_drvdata(input);
    mutex_lock(&k->lock);
    k->running = false;
    mutex_unlock(&k->lock);
    /* Off once more than open turned it on: undo the handler's own turning off. */
    if (k->irq > 0)
        disable_irq(k->irq);
    cancel_delayed_work_sync(&k->poll);
    if (k->irq > 0 && READ_ONCE(k->irq_off)) {
        WRITE_ONCE(k->irq_off, false);
        enable_irq(k->irq);
    }
    /* Stop scanning, as stock does for its sleep. Emptying the FIFO on open starts it again. */
    if (k->version > 5)
        i2c_smbus_write_byte_data(k->client, 2, 1);
}

static int bread_keypad_probe(struct i2c_client *client)
{
    struct gpio_desc *boot0, *reset;
    struct bread_keypad *k;
    int ret;
    if (!i2c_check_functionality(client->adapter,
                                I2C_FUNC_I2C | I2C_FUNC_SMBUS_BYTE_DATA))
        return -EOPNOTSUPP;
    k = devm_kzalloc(&client->dev, sizeof(*k), GFP_KERNEL);
    if (!k)
        return -ENOMEM;
    k->client = client;
    k->input = devm_input_allocate_device(&client->dev);
    if (!k->input)
        return -ENOMEM;
    boot0 = devm_gpiod_get(&client->dev, "boot0", GPIOD_OUT_LOW);
    if (IS_ERR(boot0))
        return PTR_ERR(boot0);
    reset = devm_gpiod_get(&client->dev, "reset", GPIOD_OUT_HIGH);
    if (IS_ERR(reset))
        return PTR_ERR(reset);
    if (gpiod_is_active_low(boot0) || gpiod_is_active_low(reset))
        return -EINVAL;
    msleep(10);
    gpiod_set_raw_value_cansleep(reset, 0);
    msleep(10);
    gpiod_set_raw_value_cansleep(reset, 1);
    msleep(100);
    ret = i2c_smbus_read_byte_data(client, 0);
    if (ret < 0)
        return ret;
    k->model = (ret >> 4) & 15;
    if (k->model > 2)
        return -ENODEV;
    ret = i2c_smbus_read_byte_data(client, 1);
    if (ret < 0)
        return ret;
    k->version = ret;
    k->input->name = "stm32hw-keypad";
    k->input->id.bustype = BUS_I2C;
    k->input->open = bread_keypad_open;
    k->input->close = bread_keypad_close;
    input_set_drvdata(k->input, k);
    INIT_DELAYED_WORK(&k->poll, bread_keypad_poll);
    mutex_init(&k->lock);
    /* Off until the input device is opened; the trigger comes from the device tree. */
    k->irq = client->irq;
    if (k->irq > 0) {
        ret = devm_request_irq(&client->dev, k->irq, bread_keypad_irq,
                               IRQF_NO_AUTOEN, "stm32hw-keypad", k);
        if (ret)
            return ret;
    }
    dev_info(&client->dev, "keypad %s\n", k->irq > 0 ? "woken by its interrupt, polled while keys are in use" : "polled every 20 ms");
    input_set_capability(k->input, EV_KEY,
                         k->model == 1 ? KEY_ENTER : KEY_BRL_DOT8);
    input_set_capability(k->input, EV_KEY, KEY_UNKNOWN);
    input_set_capability(k->input, EV_MSC, MSC_SCAN);
    return input_register_device(k->input);
}

static const struct of_device_id bread_keypad_match[] = {
    { .compatible = "braille-unlocker,keypad" }, {}
};
MODULE_DEVICE_TABLE(of, bread_keypad_match);
static const struct i2c_device_id bread_keypad_ids[] = {
    { "bread-keypad", 0 }, {}
};
MODULE_DEVICE_TABLE(i2c, bread_keypad_ids);
static struct i2c_driver bread_keypad_driver = {
    .driver = { .name = "bread-keypad", .of_match_table = bread_keypad_match,
                .suppress_bind_attrs = true },
    .probe = bread_keypad_probe,
    .id_table = bread_keypad_ids,
};
module_i2c_driver(bread_keypad_driver);
MODULE_LICENSE("GPL");
