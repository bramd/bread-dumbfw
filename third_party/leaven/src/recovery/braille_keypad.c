// SPDX-License-Identifier: GPL-2.0-only
/* Read the existing keypad controller. No firmware-upload interface. */
#include <linux/delay.h>
#include <linux/gpio/consumer.h>
#include <linux/i2c.h>
#include <linux/input.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/workqueue.h>
#include "hardware_protocol.h"

struct bread_keypad {
    struct i2c_client *client;
    struct input_dev *input;
    struct delayed_work poll;
    unsigned int model, version;
    bool running;
};

static void bread_keypad_poll(struct work_struct *work)
{
    struct bread_keypad *k = container_of(to_delayed_work(work),
                                         struct bread_keypad, poll);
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
                if (code)
                    input_report_key(k->input, code, !!(events[i] & 0x80));
            }
            input_sync(k->input);
        }
    }
    if (READ_ONCE(k->running))
        schedule_delayed_work(&k->poll, msecs_to_jiffies(20));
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
    WRITE_ONCE(k->running, true);
    schedule_delayed_work(&k->poll, 0);
    return 0;
}

static void bread_keypad_close(struct input_dev *input)
{
    struct bread_keypad *k = input_get_drvdata(input);
    WRITE_ONCE(k->running, false);
    cancel_delayed_work_sync(&k->poll);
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
    input_set_capability(k->input, EV_KEY,
                         k->model == 1 ? KEY_ENTER : KEY_BRL_DOT8);
    input_set_capability(k->input, EV_KEY, KEY_UNKNOWN);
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
