// SPDX-License-Identifier: MIT
/* The reader's power hardware inside the QEMU VM: plays the battery, the charger, the cable and
 * the time through vm/fake_power.c, and checks what the firmware does with the chips.
 * Usage: hwtest deep-sleep|charging. Both end with the firmware switching the reader off. */
#define _GNU_SOURCE
#include "testing.h"

#define STICK "46f4" /* the USB vendor of QEMU's stick */

#define GAUGE "rt9428"
#define CHARGER "bq25895"
#define PORT "tusb320"
#define CLOCK_CHIP "ds1337"

static int kernel_log, wake = -1;

/* Whether the VM uses the USB devices that come from now on. */
static void trust_new(int on)
{
    char cmd[100];
    snprintf(cmd, sizeof cmd, "for b in /sys/bus/usb/devices/usb*; do echo %d >$b/authorized_default; done", on);
    if (system(cmd))
        printf("trust_new %d failed\n", on);
}

static int hardware(const char *name, int flags)
{
    char path[80];
    snprintf(path, sizeof path, "/sys/devices/platform/fake-power/%s", name);
    return open(path, flags);
}

static void put(const char *file, unsigned int value)
{
    char text[16];
    int n = snprintf(text, sizeof text, "%u", value), fd = hardware(file, O_WRONLY);
    if (write(fd, text, n) != n)
        perror(file);
    close(fd);
}

static int reg(const char *chip, unsigned int at)
{
    unsigned char value;
    int fd = hardware(chip, O_RDONLY), ok = pread(fd, &value, 1, at) == 1;
    close(fd);
    return ok ? value : -1;
}

static void set_reg(const char *chip, unsigned int at, unsigned char value)
{
    int fd = hardware(chip, O_WRONLY);
    if (pwrite(fd, &value, 1, at) != 1)
        perror(chip);
    close(fd);
}

/* Whether these bits of the register get this value within 5 s. */
static int becomes(const char *chip, unsigned int at, int bits, int value)
{
    for (int i = 0; i < 100; i++) {
        if ((reg(chip, at) & bits) == value)
            return 1;
        sleep_ms(50);
    }
    return 0;
}

/* What the firmware or the kernel logs next. */
static void check_logs(const char *text, long timeout_ms, const char *what)
{
    check(logs(kernel_log, text, timeout_ms), what, text);
}

static void check_silent(const char *text, long ms, const char *what)
{
    int log = log_from_now();
    check(!logs(log, text, ms), what, NULL);
    close(log);
}

/* The charger's interrupt line, which the kernel has as a key. */
static void charger_calls(void)
{
    button_is(wake, KEY_BATTERY, 1);
    button_is(wake, KEY_BATTERY, 0);
}

static void set_pull(const char *pull)
{
    int fd = open("/usbc-line", O_WRONLY), n = strlen(pull);
    if (write(fd, pull, n) != n)
        perror("/usbc-line");
    close(fd);
}

/* The USB-C controller's interrupt line. */
static void port_calls(void)
{
    set_pull("pull-down");
    set_pull("pull-up");
}

/* A source at the port: what USB-C offers (0 default, 1 1.5 A, 3 3 A), what the charger found
 * by D+/D- (its status), and the input limit it chose. */
static void plug(int offer, int status, int limit)
{
    set_reg(CHARGER, 0x00, (reg(CHARGER, 0x00) & 0x40) | limit);
    set_reg(CHARGER, 0x0b, status);
    set_reg(PORT, 0x08, offer << 4);
    set_reg(PORT, 0x09, 0x90);
    port_calls();
    charger_calls();
}

static void unplug(void)
{
    set_reg(CHARGER, 0x0b, 0x00);
    set_reg(PORT, 0x08, 0x00);
    set_reg(PORT, 0x09, 0x10);
    port_calls();
    charger_calls();
}

#define WALL_CHARGER 0x74 /* DCP, fast charging, power good */
#define PC 0x34           /* SDP, the same */
#define CHARGE_DONE 0x7c
#define MA(ma) (((ma) - 100) / 50)

static void set_charge(unsigned int raw)
{
    set_reg(GAUGE, 0x04, raw >> 8);
    set_reg(GAUGE, 0x05, raw & 0xff);
    charger_calls(); /* the firmware reads it then */
}

/* Low lets the charger charge. */
static int charging_is(int on)
{
    for (int i = 0; i < 100; i++) {
        char value = 0;
        int fd = open("/charge-off", O_RDONLY);
        ssize_t n = read(fd, &value, 1);
        close(fd);
        if (n == 1 && value == (on ? '0' : '1'))
            return 1;
        sleep_ms(50);
    }
    return 0;
}

/* The firmware runs with --sleep 5. */
static void cells_go_off(void)
{
    put("jump", 6);
    check_logs("cells: asleep", 12000, "the cells go off");
}

/* It runs with --off 7200. */
static void deep_sleep_test(int buttons)
{
    check_logs("bluetooth: on after", 60000, "bluetooth at the start");
    check(reg(CLOCK_CHIP, 0x0e) == 0x04, "the clock chip's output is off", NULL);
    cells_go_off();
    put("jump", 180);
    check_silent("deep sleep", 20000, "no deep sleep with a stick in");
    trust_new(0); /* QEMU's stick comes back after each sleep */
    set_authorized(STICK, 0);
    check_logs("bluetooth: off, chip off", 15000, "asleep: first without bluetooth");
    check_logs("fake-power: deep sleep, alarm in 3600 s", 5000, "asleep: at most an hour");
    put("wake_after", 100);
    check_logs("slept Ok(3600", 5000, "an hour passed");
    check(cells_off(), "asleep: the cells stay off", NULL);
    check_logs("slept Ok(100", 25000, "asleep again soon, woken before the alarm");

    tap(123, 50);
    check_logs("cells: awake", 3000, "a key wakes the cells");
    check(!cells_off(), "awake: the cells are on", NULL);
    check_logs("bluetooth: on after", 30000, "awake: bluetooth is back");
    tap(SOUND_KEY, 50);
    check_says("sound off", 3000);
    button_is(buttons, KEY_POWER, 1);
    button_is(buttons, KEY_POWER, 0);
    check_logs("cells: asleep", 3000, "power turns the cells off");
    button_is(buttons, KEY_POWER, 1);
    button_is(buttons, KEY_POWER, 0);
    check_logs("cells: awake", 3000, "and on");

    plug(3, WALL_CHARGER, MA(3250));
    check_logs("external power on", 5000, "a charger");
    check_logs("shown: charger connected", 6000, "its message");
    set_authorized(STICK, 1);
    check_logs("shown: log saved", 20000, "a stick gets the log");
    set_authorized(STICK, 0);
    cells_go_off();
    put("jump", 180);
    check_silent("deep sleep", 20000, "no deep sleep with a charger in");
    put("jump", 3600);
    charger_calls();
    sleep_ms(1000);
    put("jump", 3700);
    check_silent("no activity", 20000, "not switched off while charging");
    unplug();
    check_logs("external power off", 5000, "the charger is gone");
    check_logs("cells: awake", 3000, "that wakes the cells");
    check_logs("shown: charger disconnected", 5000, "its message");

    put("no_sleep", 1);
    cells_go_off();
    put("jump", 180);
    check_logs("slept Err", 25000, "the kernel can't sleep");
    check_logs("bluetooth: on after", 30000, "bluetooth is back at once");
    check_silent("deep sleep", 20000, "not tried again soon");
    put("jump", 3600);
    check_logs("fake-power: deep sleep, alarm in 33", 25000, "again after an hour");
    check_logs("no activity since the cells went off", 5000, "the alarm is in time to switch off");
}

static void charging_test(void)
{
    /* The charger is set up as stock does, and the port made device only. */
    static const struct { int at, bits, value; } stock[] = {
        {0x00, 0x40, 0x40}, {0x03, 0x0e, 0x06}, {0x04, 0x7f, 31}, {0x05, 0xff, 0x01},
        {0x06, 0xfc, 0x40}, {0x07, 0x30, 0x00}, {0x08, 0x03, 0x03}, {0x0a, 0xf0, 0x70}};
    check_logs("ready", 60000, "started");
    for (int again = 0; again < 2; again++) {
        int ok = 1;
        for (size_t i = 0; i < sizeof stock / sizeof *stock; i++)
            ok &= becomes(CHARGER, stock[i].at, stock[i].bits, stock[i].value);
        check(ok, again ? "charger: set again after a reset" : "charger: stock's values", NULL);
        /* A reset: all of them lost, the watchdog on. */
        for (size_t i = 0; !again && i < sizeof stock / sizeof *stock; i++)
            set_reg(CHARGER, stock[i].at, reg(CHARGER, stock[i].at) ^ stock[i].bits);
        charger_calls();
    }
    check(becomes(PORT, 0x0a, 0x30, 0x10), "port: device only", NULL);
    check(charging_is(1), "75%: may charge", NULL);

    /* The VM's host stays away: it is a wall charger. */
    plug(3, WALL_CHARGER, MA(500));
    check(becomes(CHARGER, 0x00, 0x3f, MA(3000)), "3 A offered: 3 A", NULL);
    check_logs("fake-power: the charger's optimizer runs", 5000, "the optimizer");
    check_says("charger connected", 6000);
    set_reg(CHARGER, 0x00, 0x40 | MA(500));
    charger_calls();
    check(becomes(CHARGER, 0x00, 0x3f, MA(3000)), "3 A again when the chip lowers it", NULL);
    set_reg(PORT, 0x08, 0x10);
    port_calls();
    check(becomes(CHARGER, 0x00, 0x3f, MA(1500)), "1.5 A offered: 1.5 A", NULL);

    put("broken", 0x60);
    port_calls();
    sleep_ms(3000);
    check(reg(CHARGER, 0x00) == (0x40 | MA(1500)), "port silent for a moment: 1.5 A stays", NULL);
    put("jump", 11);
    charger_calls(); /* or at the minute's read */
    check(logs(kernel_log, "USB-C offer unreadable", 15000) && becomes(CHARGER, 0x00, 0x3f, MA(500)), "silent for long: the chip's own limit", NULL);
    put("broken", 0);
    port_calls();
    check(becomes(CHARGER, 0x00, 0x3f, MA(1500)), "port back: 1.5 A", NULL);
    put("broken", 0x6a);
    charger_calls();
    check_logs("charger: unreadable", 5000, "charger silent");
    put("broken", 0);
    set_reg(CHARGER, 0x00, 0x40 | MA(500));
    charger_calls();
    check(becomes(CHARGER, 0x00, 0x3f, MA(1500)), "charger back: 1.5 A", NULL);

    set_charge(0x5700);
    check_logs("battery 100%", 5000, "100%");
    sleep_ms(1000);
    check(charging_is(1), "100% by the gauge, but not by the charger: goes on", NULL);
    set_reg(CHARGER, 0x0b, CHARGE_DONE);
    charger_calls();
    check_logs("charger: charge done", 5000, "the charger is done");
    charger_calls(); /* the firmware goes by its previous read of the charger, so at the next */
    check(charging_is(0), "stops", NULL);
    set_reg(CHARGER, 0x0b, WALL_CHARGER & ~0x18);
    set_charge(0x5300);
    check_logs("battery 97%", 5000, "97%");
    sleep_ms(1000);
    check(charging_is(0), "97%: not yet", NULL);
    set_charge(0x5000);
    check(charging_is(1), "94%: charges again", NULL);

    unplug();
    check(becomes(CHARGER, 0x00, 0x3f, MA(500)), "unplugged: the chip's own limit", NULL);
    check_says("charger disconnected", 5000);

    /* A PC that is a source too, and makes the reader the host. */
    trust_new(1);
    sleep_ms(3500);
    set_reg(PORT, 0x0a, 0x00);
    set_reg(PORT, 0x09, 0x50);
    port_calls();
    check(becomes(PORT, 0x0a, 0x30, 0x10) && becomes(PORT, 0x45, 0x04, 0), "as host: lets go, and device only", NULL);
    int since = log_from_now();
    set_reg(CHARGER, 0x0b, PC);
    port_calls();
    charger_calls();
    check_logs("cable: attached state 2", 5000, "now as device");
    check_logs("usb connected", 10000, "the PC");
    sleep_ms(4000);
    unplug();
    check_logs("usb disconnected", 5000, "the PC is gone");
    sleep_ms(3000);
    check(!logs(since, "shown: charger", 0), "a PC is not a charger", NULL);
    close(since);

    since = log_from_now();
    set_charge(0x0200);
    check(!logs(since, "battery empty", 8000), "empty: read again first", NULL);
    close(since);
    check_logs("shown: battery empty", 8000, "empty: switches off");
}

int main(int argc, char **argv)
{
    kernel_log = log_from_now();
    uinput = make_keypad();
    int buttons = make_buttons();
    wake = make_device("dumbfw-wake", (const int[]){KEY_BATTERY, 0});
    check(uinput >= 0 && buttons >= 0 && wake >= 0, "keypad, buttons and interrupts", NULL);
    if (argc == 2 && !strcmp(argv[1], "deep-sleep"))
        deep_sleep_test(buttons);
    else
        charging_test();
    printf("DUMBFW-TEST RESULT: %s\n", failures ? "FAIL" : "PASS");
    fflush(stdout);
    pause(); /* the firmware switches off */
}
