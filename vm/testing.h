// SPDX-License-Identifier: MIT
/* What the tests in the VM share: the keypad and buttons they press, the cells they read, and
 * the firmware's log. */
#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <linux/uinput.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

#define SOUND_KEY 97

#define CELLS 40
static int failures, uinput = -1;

static inline void check(int ok, const char *what, const char *detail)
{
    printf("TEST %-34s %s %s\n", what, ok ? "PASS" : "FAIL", detail ? detail : "");
    fflush(stdout);
    failures += !ok;
}

static inline void sleep_ms(long ms)
{
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
}

/* Same interface as the patched keypad driver: MSC_SCAN carries the controller's
 * raw event byte, bit 7 set while pressed. */
static inline int make_keypad(void)
{
    int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
    if (fd < 0)
        return -1;
    ioctl(fd, UI_SET_EVBIT, EV_MSC);
    ioctl(fd, UI_SET_MSCBIT, MSC_SCAN);
    ioctl(fd, UI_SET_EVBIT, EV_KEY);
    ioctl(fd, UI_SET_KEYBIT, KEY_UNKNOWN);
    ioctl(fd, UI_SET_KEYBIT, KEY_BRL_DOT8);
    struct uinput_setup setup = {.id = {.bustype = BUS_I2C}, .name = "stm32hw-keypad"};
    if (ioctl(fd, UI_DEV_SETUP, &setup) || ioctl(fd, UI_DEV_CREATE)) {
        close(fd);
        return -1;
    }
    return fd;
}

/* An input device with these keys; the list ends with 0. */
static inline int make_device(const char *name, const int *keys)
{
    int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
    if (fd < 0)
        return -1;
    ioctl(fd, UI_SET_EVBIT, EV_KEY);
    for (; *keys; keys++)
        ioctl(fd, UI_SET_KEYBIT, *keys);
    struct uinput_setup setup = {.id = {.bustype = BUS_HOST}};
    snprintf(setup.name, sizeof setup.name, "%s", name);
    if (ioctl(fd, UI_DEV_SETUP, &setup) || ioctl(fd, UI_DEV_CREATE)) {
        close(fd);
        return -1;
    }
    return fd;
}

/* The reader's gpio-keys node (device/dts/), found by its label. */
static inline int make_buttons(void)
{
    return make_device("dumbfw-buttons", (const int[]){KEY_POWER, KEY_VOLUMEUP, KEY_VOLUMEDOWN, KEY_OK, 0});
}

static inline void emit(int type, int code, int value)
{
    struct input_event ev = {.type = type, .code = code, .value = value};
    if (write(uinput, &ev, sizeof ev) != sizeof ev)
        perror("uinput write");
}

static inline void scan(unsigned int code, int down)
{
    emit(EV_MSC, MSC_SCAN, code | (down ? 0x80 : 0));
    emit(EV_SYN, SYN_REPORT, 0);
}

static inline int display_matches(const unsigned char *want, long timeout_ms)
{
    for (long waited = 0; waited <= timeout_ms; waited += 50) {
        unsigned char got[CELLS];
        int fd = open("/dev/brailledisplay", O_RDONLY);
        ssize_t n = fd < 0 ? -1 : read(fd, got, sizeof got);
        if (fd >= 0)
            close(fd);
        if (n == CELLS && !memcmp(got, want, CELLS))
            return 1;
        sleep_ms(50);
    }
    return 0;
}

/* A message in letters, digits, spaces and commas. */
static inline void check_says(const char *text, long timeout_ms)
{
    static const unsigned char letters[] = {
        0x01, 0x03, 0x09, 0x19, 0x11, 0x0b, 0x1b, 0x13, 0x0a, 0x1a, 0x05, 0x07, 0x0d,
        0x1d, 0x15, 0x0f, 0x1f, 0x17, 0x0e, 0x1e, 0x25, 0x27, 0x3a, 0x2d, 0x3d, 0x35};
    static const unsigned char digits[] = {0x34, 0x02, 0x06, 0x12, 0x32, 0x22, 0x16, 0x36, 0x26, 0x14};
    unsigned char want[CELLS] = {0};
    for (int i = 0; text[i]; i++)
        want[i] = text[i] == ' ' ? 0 : text[i] == ',' ? 0x20 : isdigit(text[i]) ? digits[text[i] - '0'] : letters[text[i] - 'a'];
    check(display_matches(want, timeout_ms), text, "(message)");
}

static inline int cells_off(void)
{
    int off = -1;
    FILE *f = fopen("/sys/class/misc/brailledisplay/device/cells_off", "r");
    if (f) {
        if (fscanf(f, "%d", &off) != 1)
            off = -1;
        fclose(f);
    }
    return off == 1;
}

static inline void tap(unsigned int code, long ms)
{
    scan(code, 1);
    sleep_ms(ms);
    scan(code, 0);
}

/* Lets the VM use the USB devices of a vendor or not, as a host does with one it doesn't trust. */
static inline void set_authorized(const char *vendor, int on)
{
    char cmd[200];
    snprintf(cmd, sizeof cmd,
             "for d in /sys/bus/usb/devices/*; do [ \"$(cat $d/idVendor 2>/dev/null)\" != %s ] || echo %d >$d/authorized; done", vendor, on);
    if (system(cmd))
        printf("set_authorized %s %d failed\n", vendor, on);
}

/* A button pressed (1) or released (0). */
static inline void button_is(int buttons, int key, int down)
{
    struct input_event ev[] = {{.type = EV_KEY, .code = key, .value = down}, {.type = EV_SYN, .code = SYN_REPORT}};
    if (write(buttons, ev, sizeof ev) != sizeof ev)
        perror("buttons write");
}

/* Waits until the firmware's log, from where it was read last, has `text`. */
static inline int logs(int log, const char *text, long timeout_ms)
{
    char line[1024];
    for (long waited = 0; waited <= timeout_ms; waited += 20) {
        ssize_t n;
        while ((n = read(log, line, sizeof line - 1)) >= 0 || errno == EPIPE) {
            line[n < 0 ? 0 : n] = 0;
            if (strstr(line, text))
                return 1;
        }
        sleep_ms(20);
    }
    return 0;
}

/* The kernel's log from now on. */
static inline int log_from_now(void)
{
    int log = open("/dev/kmsg", O_RDONLY | O_NONBLOCK);
    lseek(log, 0, SEEK_END);
    return log;
}
