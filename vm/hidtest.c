// SPDX-License-Identifier: MIT
/* End-to-end test inside the QEMU VM:
 *   BrlAPI client -> BRLTTY "hw" driver -> USB (dummy_hcd) -> dumbfw -> fake display
 *   uinput keypad -> dumbfw -> USB -> BRLTTY -> BrlAPI driver key codes
 * Prints one line per check and "DUMBFW-TEST RESULT: PASS" or "FAIL". */
#define _GNU_SOURCE
#include <brlapi.h>
#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <linux/uinput.h>
#include <linux/usbdevice_fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define CELLS 40
static int failures, uinput = -1;

static void check(int ok, const char *what, const char *detail)
{
    printf("TEST %-34s %s %s\n", what, ok ? "PASS" : "FAIL", detail ? detail : "");
    fflush(stdout);
    failures += !ok;
}

static void sleep_ms(long ms)
{
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
}

/* Same interface as the patched keypad driver: MSC_SCAN carries the controller's
 * raw event byte, bit 7 set while pressed. */
static int make_keypad(void)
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

/* The reader's gpio-keys node (device/dts/), found by its label. */
static int make_buttons(void)
{
    int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
    if (fd < 0)
        return -1;
    ioctl(fd, UI_SET_EVBIT, EV_KEY);
    ioctl(fd, UI_SET_KEYBIT, KEY_POWER);
    ioctl(fd, UI_SET_KEYBIT, KEY_VOLUMEUP);
    ioctl(fd, UI_SET_KEYBIT, KEY_VOLUMEDOWN);
    struct uinput_setup setup = {.id = {.bustype = BUS_HOST}, .name = "dumbfw-buttons"};
    if (ioctl(fd, UI_DEV_SETUP, &setup) || ioctl(fd, UI_DEV_CREATE)) {
        close(fd);
        return -1;
    }
    return fd;
}

static void emit(int type, int code, int value)
{
    struct input_event ev = {.type = type, .code = code, .value = value};
    if (write(uinput, &ev, sizeof ev) != sizeof ev)
        perror("uinput write");
}

static void scan(unsigned int code, int down)
{
    emit(EV_MSC, MSC_SCAN, code | (down ? 0x80 : 0));
    emit(EV_SYN, SYN_REPORT, 0);
}

static int display_matches(const unsigned char *want, long timeout_ms)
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

/* Cells from Unicode braille and spaces, so the firmware's own table gets checked. */
static void braille(unsigned char *cells, const char *text)
{
    const unsigned char *t = (const unsigned char *)text;
    memset(cells, 0, CELLS);
    for (int i = 0; i < CELLS && *t; i++) {
        if (*t == ' ') {
            t++;
        } else {
            cells[i] = (unsigned char)((t[1] & 3) << 6 | (t[2] & 0x3f));
            t += 3;
        }
    }
}

static int shows(const char *text, long timeout_ms)
{
    unsigned char want[CELLS];
    braille(want, text);
    return display_matches(want, timeout_ms);
}

static void check_shows(const char *text, const char *what)
{
    check(shows(text, 3000), what, NULL);
}

/* A message in letters, digits and spaces. */
static void check_says(const char *text, long timeout_ms)
{
    static const unsigned char letters[] = {
        0x01, 0x03, 0x09, 0x19, 0x11, 0x0b, 0x1b, 0x13, 0x0a, 0x1a, 0x05, 0x07, 0x0d,
        0x1d, 0x15, 0x0f, 0x1f, 0x17, 0x0e, 0x1e, 0x25, 0x27, 0x3a, 0x2d, 0x3d, 0x35};
    static const unsigned char digits[] = {0x34, 0x02, 0x06, 0x12, 0x32, 0x22, 0x16, 0x36, 0x26, 0x14};
    unsigned char want[CELLS] = {0};
    for (int i = 0; text[i]; i++)
        want[i] = text[i] == ' ' ? 0 : isdigit(text[i]) ? digits[text[i] - '0'] : letters[text[i] - 'a'];
    check(display_matches(want, timeout_ms), text, "(message)");
}

/* The clock line for the VM's hardware clock, give or take a second. */
static int shows_clock(void)
{
    static const char *digit[] = {"⠴", "⠂", "⠆", "⠒", "⠲", "⠢", "⠖", "⠶", "⠦", "⠔"};
    for (int try = 0; try < 30; try++) {
        long long utc = 0;
        FILE *f = fopen("/sys/class/rtc/rtc0/since_epoch", "r");
        int ok = f && fscanf(f, "%lld", &utc) == 1;
        if (f)
            fclose(f);
        if (!ok)
            return 0;
        for (int off = -1; off <= 1; off++) {
            time_t t = (time_t)(utc + 7174 + off);
            char ascii[32], text[128] = "";
            strftime(ascii, sizeof ascii, "%Y-%m-%d   %H:%M:%S", gmtime(&t));
            for (char *c = ascii; *c; c++)
                strcat(text, *c == ' ' ? " " : *c == '-' ? "⠤" : *c == ':' ? "⠱" : digit[*c - '0']);
            unsigned char want[CELLS];
            braille(want, text);
            if (display_matches(want, 0))
                return 1;
        }
        sleep_ms(50);
    }
    return 0;
}

/* Next driver key event from BRLTTY: group, number and press/release. */
static int next_key(int *group, int *number, int *press)
{
    brlapi_keyCode_t code;
    int r = brlapi_readKeyWithTimeout(3000, &code);
    if (r <= 0)
        return 0;
    *group = BRLAPI_DRV_KEY_GROUP(code);
    *number = BRLAPI_DRV_KEY_NUMBER(code);
    *press = !!(code & BRLAPI_DRV_KEY_PRESS);
    return 1;
}

static void key_test(const char *name, unsigned int code, int group, int number)
{
    char detail[96];
    int g, n, p;
    scan(code, 1);
    int got = next_key(&g, &n, &p);
    snprintf(detail, sizeof detail, "(scan %u: got %s group %d number %d)", code,
             got ? (p ? "press" : "release") : "nothing", got ? g : -1, got ? n : -1);
    check(got && p && g == group && n == number, name, detail);
    scan(code, 0);
    got = next_key(&g, &n, &p);
    char label[64];
    snprintf(label, sizeof label, "%s release", name);
    check(got && !p && g == group && n == number, label, NULL);
}

static int cells_off(void)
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

/* The firmware runs with --sleep 20. */
static int falls_asleep(void)
{
    for (int i = 0; i < 250; i++) {
        if (cells_off())
            return i > 100; /* not right away either */
        sleep_ms(100);
    }
    return 0;
}

static void tap(unsigned int code, long ms)
{
    scan(code, 1);
    sleep_ms(ms);
    scan(code, 0);
}

/* Takes the reader's USB configuration away or gives it back, as a host does. */
static void set_authorized(int on)
{
    char cmd[200];
    snprintf(cmd, sizeof cmd,
             "for d in /sys/bus/usb/devices/*; do [ \"$(cat $d/idVendor 2>/dev/null)\" != 1c71 ] || echo %d >$d/authorized; done", on);
    if (system(cmd))
        printf("set_authorized %d failed\n", on);
}

static void firmware(const char *signal)
{
    char cmd[64];
    snprintf(cmd, sizeof cmd, "killall -%s dumbfw", signal);
    if (system(cmd))
        printf("%s failed\n", cmd);
}

/* A button pressed (1) or released (0). */
static void button_is(int buttons, int key, int down)
{
    struct input_event ev[] = {{.type = EV_KEY, .code = key, .value = down}, {.type = EV_SYN, .code = SYN_REPORT}};
    if (write(buttons, ev, sizeof ev) != sizeof ev)
        perror("buttons write");
}

/* What happens to keys while the firmware is too busy to read them. */
static void busy_test(int buttons, const unsigned char *dots)
{
    int g, n, p;
    firmware("STOP");
    button_is(buttons, KEY_POWER, 1);
    sleep_ms(1500);
    button_is(buttons, KEY_POWER, 0);
    firmware("CONT");
    sleep_ms(500);
    check(cells_off(), "busy: power for 1.5 s is a short press", NULL);
    button_is(buttons, KEY_POWER, 1);
    button_is(buttons, KEY_POWER, 0);
    check(display_matches(dots, 3000), "busy: and on again", NULL);

    scan(51, 1);
    check(next_key(&g, &n, &p) && p && n == 11, "busy: command 1 held", NULL);
    firmware("STOP");
    scan(51, 0);
    for (int i = 0; i < 100; i++) /* unmapped, and more than the queue holds */
        scan(5, !(i & 1));
    firmware("CONT");
    check(next_key(&g, &n, &p) && !p && n == 11, "busy: a lost release is made up for", NULL);
    key_test("command 1 after lost keys", 51, 0, 11);
}

static void sleep_test(int buttons, const char *line1)
{
    int g, n, p;
    unsigned char dots[CELLS];
    memset(dots, 0x2a, sizeof dots);
    brlapi_writeDots(dots);
    int early = 0;
    for (int i = 0; i < 50; i++) { /* new braille every half second keeps it awake */
        dots[i % CELLS] ^= 0xff;
        brlapi_writeDots(dots);
        sleep_ms(500);
        early |= cells_off();
    }
    check(!early, "sleep: new braille keeps awake", NULL);

    int blinks = 0;
    for (; blinks < 60 && !cells_off(); blinks++) {
        dots[7] ^= 0xc0;
        brlapi_writeDots(dots);
        sleep_ms(500);
    }
    check(blinks > 20 && blinks < 60, "sleep: despite a blinking cursor", NULL);
    for (int i = 0; i < 3; i++) { /* odd, so the newest braille differs from what the cells went off with */
        dots[7] ^= 0xc0;
        brlapi_writeDots(dots);
        sleep_ms(500);
    }
    check(cells_off(), "sleep: blinking doesn't wake", NULL);

    scan(51, 1); /* a chord: neither key does more than wake */
    scan(52, 1);
    check(display_matches(dots, 3000) && !cells_off(), "wake: key, newest braille", NULL);
    scan(51, 0);
    scan(52, 0);
    check(!next_key(&g, &n, &p), "wake: the chord is not sent", NULL);
    key_test("command 1 after waking", 51, 0, 11);

    check(falls_asleep(), "sleep: no new braille", NULL);
    memset(dots, 0x33, sizeof dots);
    brlapi_writeDots(dots);
    check(display_matches(dots, 3000), "wake: new braille", NULL);

    check(falls_asleep(), "sleep: again", NULL);
    tap(123, 100);
    check(display_matches(dots, 3000), "wake: home", NULL);
    sleep_ms(1000);
    check(display_matches(dots, 0), "wake: home doesn't switch", NULL);

    tap(123, 100);
    check_shows(line1, "status line before sleeping");
    check(falls_asleep(), "sleep: status line", NULL);
    memset(dots, 0x44, sizeof dots);
    brlapi_writeDots(dots);
    sleep_ms(1500);
    check(cells_off(), "sleep: status ignores braille", NULL);
    struct input_event power[] = {
        {.type = EV_KEY, .code = KEY_POWER, .value = 1}, {.type = EV_SYN, .code = SYN_REPORT},
        {.type = EV_KEY, .code = KEY_POWER, .value = 0}, {.type = EV_SYN, .code = SYN_REPORT}};
    if (write(buttons, power, sizeof power) != sizeof power)
        perror("buttons write");
    check_shows(line1, "wake: power button");
    sleep_ms(500);
    check(!cells_off(), "wake: power doesn't sleep again", NULL);
    tap(123, 100);
    check(display_matches(dots, 3000), "home after waking: newest braille", NULL);
}

/* The first status line, here without a gauge or a charger. */
#define LINE(link, bluetooth, sound, keyboard) "⡃⡊ ⠲⠴⡭   ⠤⠤⠤⠩   " link "   " bluetooth "   " sound "   " keyboard "   ⣀⣀"
#define STATUS(bluetooth, keyboard) LINE("⠥⠎⠃", bluetooth, "⢾⡱", keyboard)
#define SLOT(name, bluetooth, keyboard) LINE(name, bluetooth, "⢾⡱", keyboard)
#define MODEL "⡃⠗⠁⠊⠇⠇⠊⠁⠝⠞ ⡃⡊ ⠲⠴⡭"
/* Routing keys above the first cell of each block. */
#define MODEL_KEY 70
#define BATTERY_KEY 79
#define CONNECTION_KEY 86
#define BLUETOOTH_KEY 92
#define SOUND_KEY 97
#define KEYBOARD_KEY 102
#define CHARGER_KEY 107

/* The profile has Bluetooth on and the keyboard off. Ends with Bluetooth off and the
 * keyboard on. */
/* Takes the keyboard's channel, so that the firmware's service can't. */
static int take_channel(void)
{
    struct {
        unsigned short family, psm;
        unsigned char address[6];
        unsigned short cid;
        unsigned char type;
    } a = {.family = AF_BLUETOOTH, .psm = 17};
    int fd = socket(AF_BLUETOOTH, SOCK_SEQPACKET, 0 /* L2CAP */);
    if (fd < 0 || bind(fd, (struct sockaddr *)&a, sizeof a) || listen(fd, 1))
        printf("take_channel: %s\n", strerror(errno));
    return fd;
}

/* How many files the firmware may have open: with 0 its polls fail, and so does its service's
 * socket. Returns what it was. */
static rlim_t allow_files(rlim_t files)
{
    struct rlimit limit;
    if (prlimit(1, RLIMIT_NOFILE, NULL, &limit))
        printf("prlimit: %s\n", strerror(errno));
    rlim_t was = limit.rlim_cur;
    limit.rlim_cur = files;
    prlimit(1, RLIMIT_NOFILE, &limit, NULL);
    return was;
}

static void switch_test(void)
{
    tap(KEYBOARD_KEY - 1, 50);
    tap(KEYBOARD_KEY + 2, 50);
    tap(BLUETOOTH_KEY - 1, 50);
    tap(BLUETOOTH_KEY + 2, 50);
    sleep_ms(500);
    check_shows(STATUS("⡇⣀", "⣮⣵"), "keys next to the symbols");
    tap(BATTERY_KEY + 3, 50);
    check_says("battery unknown", 2000);
    tap(63, 50); /* a thumb key: there is no other page */
    sleep_ms(4000);
    check_says("battery unknown", 0); /* longer than other messages */
    tap(KEYBOARD_KEY, 50);
    check_shows(STATUS("⡇⣀", "⣮⣵"), "a routing key ends them, and does nothing else");
    tap(CHARGER_KEY + 1, 50);
    check_says("charger unknown", 2000);
    tap(BATTERY_KEY, 50);
    tap(63, 50);
    sleep_ms(500);
    tap(KEYBOARD_KEY, 50); /* nothing on the clock line */
    tap(63, 50);
    check_shows(MODEL, "third line: the model");
    tap(MODEL_KEY, 50);
    check_says("started from a stick", 2000); /* no serial number here */
    tap(MODEL_KEY, 50);
    check_shows(MODEL, "the model after its details");
    tap(63, 50);
    check_shows(STATUS("⡇⣀", "⣮⣵"), "and round to the first line");
    tap(MODEL_KEY + 5, 50);
    check_says("started from a stick", 2000);
    tap(MODEL_KEY, 50);

    tap(SOUND_KEY, 50);
    check_says("sound off", 2000);
    sleep_ms(3500);
    check_shows(LINE("⠥⠎⠃", "⡇⣀", "⢾⣀", "⣮⣵"), "sound off after the message");
    tap(SOUND_KEY + 1, 50);
    check_says("sound on", 2000);
    sleep_ms(3500);
    check_shows(STATUS("⡇⣀", "⣮⣵"), "sound on after the message");

    tap(KEYBOARD_KEY, 50);
    check_says("perkins on", 2000);
    sleep_ms(2000);
    check_says("perkins on", 0);
    sleep_ms(1000);
    check_shows(STATUS("⡇⣀", "⣎⣱"), "keyboard on after the message");
    tap(KEYBOARD_KEY + 1, 50);
    check_says("perkins off", 2000);
    tap(BLUETOOTH_KEY, 50);
    check_shows(STATUS("⡇⣀", "⣮⣵"), "a routing key only takes the message away");
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth off", 5000);
    sleep_ms(3500);
    check_shows(STATUS("⣀⣀", "⣮⣵"), "bluetooth off after the message");
    tap(BLUETOOTH_KEY, 50); /* the firmware is loaded again: quick here */
    check_says("bluetooth on", 2000);
    sleep_ms(3000);
    check_shows(STATUS("⡇⣀", "⣮⣵"), "bluetooth on after the message");

    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth off", 5000);
    int taken = take_channel();
    sleep_ms(3500);
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth failed", 20000);
    sleep_ms(3500);
    check_shows(STATUS("⣀⣀", "⣮⣵"), "no service: bluetooth stays off");
    close(taken);
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth on", 20000);
    sleep_ms(3500);

    rlim_t files = allow_files(0);
    tap(BLUETOOTH_KEY - 1, 50); /* does nothing, but ends the polls that go on */
    check_says("bluetooth failed", 10000);
    allow_files(files);
    sleep_ms(3500);
    check_shows(STATUS("⣀⣀", "⣮⣵"), "the service gave up: bluetooth is off");
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth on", 20000);
    sleep_ms(3500);

    if (system("touch /tmp/fakechip-crash"))
        printf("touch failed\n");
    sleep_ms(1000);
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth off", 30000);
    sleep_ms(3500);
    check_shows(STATUS("⣀⣀", "⣮⣵"), "the chip died while on: it still goes off");
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth on", 20000);
    sleep_ms(3500);

    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth off", 5000);
    if (system("touch /tmp/fakechip-crash"))
        printf("touch failed\n");
    sleep_ms(3500);
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth starting", 20000);
    check_says("bluetooth on", 20000); /* after a crash the firmware is loaded again */
    sleep_ms(3500);
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth off", 5000);
    sleep_ms(3500);
    tap(KEYBOARD_KEY, 50);
    check_says("perkins on", 2000);
    sleep_ms(3500);
    check_shows(STATUS("⣀⣀", "⣎⣱"), "both switched");
}

#define NAME2 "⠏⠓⠕⠝⠑"
#define NAME4 "⡞⠑⠎⠞⠄⠎ ⡏⡉ ⠷⠆⠾"
#define EMPTY "⠑⠍⠏⠞⠽"
#define SAYS(slot, device) slot "⠱ " device
#define BT1 "⠃⠞⠂"
#define BT2 "⠃⠞⠆"
#define BT3 "⠃⠞⠒"
#define BT4 "⠃⠞⠲"
#define BT5 "⠃⠞⠢"
#define BRAILLE_DISPLAY "⠃⠗⠁⠊⠇⠇⠑ ⠙⠊⠎⠏⠇⠁⠽"

/* Home with command key 1 to 6. */
static void home_command(int n, long ms)
{
    scan(123, 1);
    scan(50 + n, 1);
    sleep_ms(ms);
    scan(50 + n, 0);
    scan(123, 0);
}

/* Waits until the firmware's log, from where it was read last, has `text`. */
static int logs(int log, const char *text, long timeout_ms)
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

/* A setting is saved: until then the firmware refuses to switch Bluetooth again. */
static int saved(int log)
{
    return logs(log, "settings: saved BluetoothEnabled", 10000);
}

/* The kernel's log from now on. */
static int log_from_now(void)
{
    int log = open("/dev/kmsg", O_RDONLY | O_NONBLOCK);
    lseek(log, 0, SEEK_END);
    return log;
}

static void volume_up_is(int buttons, int down)
{
    button_is(buttons, KEY_VOLUMEUP, down);
}

static void volume_up(int buttons)
{
    volume_up_is(buttons, 1);
    volume_up_is(buttons, 0);
}

/* Home with volume up or down: Bluetooth on or off, in either view. */
static void bluetooth_chord(int buttons, int on)
{
    scan(123, 1);
    sleep_ms(100);
    if (on)
        volume_up(buttons);
    else
        tap(124, 50);
    sleep_ms(100);
    scan(123, 0);
}

/* The braille keyboard: Home with one space bar. */
static void home_space(unsigned int space, long ms)
{
    scan(123, 1);
    scan(space, 1);
    sleep_ms(ms);
    scan(space, 0);
    scan(123, 0);
}

/* The profile has Bluetooth off, the keyboard off, slot 2 active, and devices in slots 2 and
 * 4. No device can connect yet. Ends with slot 5 active and a device in slot 2 only. */
static void phone(const char *does)
{
    char cmd[64];
    snprintf(cmd, sizeof cmd, "touch /tmp/fakechip-%s", does);
    if (system(cmd))
        printf("%s failed\n", cmd);
}

/* The standard braille protocol over USB, as a host without BRLTTY: usbfs, as libusb. */
static int usb_open(void)
{
    char path[64], line[16];
    for (int i = 1; i < 10; i++) {
        snprintf(path, sizeof path, "/sys/bus/usb/devices/%d-1/idVendor", i);
        FILE *f = fopen(path, "r");
        if (!f)
            continue;
        int ours = fgets(line, sizeof line, f) && !strncmp(line, "1c71", 4);
        fclose(f);
        if (!ours)
            continue;
        int bus = 0, dev = 0;
        snprintf(path, sizeof path, "/sys/bus/usb/devices/%d-1/busnum", i);
        if ((f = fopen(path, "r"))) { if (fscanf(f, "%d", &bus) != 1) bus = 0; fclose(f); }
        snprintf(path, sizeof path, "/sys/bus/usb/devices/%d-1/devnum", i);
        if ((f = fopen(path, "r"))) { if (fscanf(f, "%d", &dev) != 1) dev = 0; fclose(f); }
        snprintf(path, sizeof path, "/dev/bus/usb/%03d/%03d", bus, dev);
        int fd = open(path, O_RDWR);
        unsigned int interface = 0;
        struct usbdevfs_ioctl detach = {.ifno = 0, .ioctl_code = USBDEVFS_DISCONNECT}; /* usbhid */
        if (fd >= 0)
            ioctl(fd, USBDEVFS_IOCTL, &detach);
        if (fd >= 0 && ioctl(fd, USBDEVFS_CLAIMINTERFACE, &interface) == 0)
            return fd;
        if (fd >= 0)
            close(fd);
    }
    return -1;
}

static int usb_control(int fd, int type, int request, int value, void *data, int len)
{
    struct usbdevfs_ctrltransfer c = {.bRequestType = type, .bRequest = request, .wValue = value,
                                      .wIndex = 0, .wLength = len, .timeout = 2000, .data = data};
    return ioctl(fd, USBDEVFS_CONTROL, &c);
}

static int usb_interrupt(int fd, int endpoint, void *data, int len, int timeout_ms)
{
    struct usbdevfs_bulktransfer b = {.ep = endpoint, .len = len, .timeout = timeout_ms, .data = data};
    return ioctl(fd, USBDEVFS_BULK, &b);
}

/* Reads input reports until one is `want` (10 bytes), for at most 3 s: the firmware may still
 * have older ones queued. */
static int usb_keys_are(int fd, const unsigned char *want)
{
    unsigned char r[64];
    for (int i = 0; i < 30; i++) {
        int n = usb_interrupt(fd, 0x81, r, sizeof r, 100);
        if (n == 10 && !memcmp(r, want, 10))
            return 1;
    }
    return 0;
}

/* perkins_off: the braille keyboard's keys are not sent, in this protocol either. */
static void standard_usb_test(int perkins_off)
{
    int fd = usb_open();
    check(fd >= 0, "standard: the reader on usbfs", fd < 0 ? strerror(errno) : NULL);
    if (fd < 0)
        return;
    /* As VoiceOver: its identifier first. The firmware only logs it (run.sh checks). */
    unsigned char id[17] = {0x20, 0xd2, 0x11, 0xec, 0x73, 0xae, 0x43, 0x4b, 0x2b,
                            0xa6, 0x91, 0x5f, 0x66, 0x20, 0xb4, 0xdb, 0xf6};
    check(usb_control(fd, 0x21, 0x09, 0x0320, id, sizeof id) == sizeof id, "standard: identifier sent", NULL);
    unsigned char out[1 + CELLS] = {0x20};
    for (int i = 0; i < CELLS; i++)
        out[1 + i] = (unsigned char)(i * 53 + 7);
    check(usb_interrupt(fd, 0x02, out, sizeof out, 2000) == sizeof out, "standard: cells sent", NULL);
    check(display_matches(out + 1, 3000), "standard: cells shown", NULL);
    unsigned char back[64] = {0};
    int n = usb_control(fd, 0xa1, 0x01, 0x0320, back, sizeof back);
    check(n == 17 && back[0] == 0x20, "standard: the feature report can be read", NULL);
    n = usb_control(fd, 0xa1, 0x01, 0x0120, back, sizeof back);
    check(n == 10 && back[0] == 0x20, "standard: the input report can be read", NULL);

    const unsigned char none[10] = {0x20};
    check(usb_keys_are(fd, none), "standard: no keys", NULL);
    const unsigned char dot1 = perkins_off ? 0 : 0x01;
    scan(41, 1); /* dot 1 */
    if (perkins_off) { /* nothing goes out, so ask */
        sleep_ms(300);
        unsigned char now[64] = {0};
        int got = usb_control(fd, 0xa1, 0x01, 0x0120, now, sizeof now);
        check(got == 10 && !memcmp(now, none, 10), "standard: dot 1 is not sent, perkins off", NULL);
    } else {
        check(usb_keys_are(fd, (const unsigned char[10]){0x20, 0x01}), "standard: dot 1", NULL);
    }
    scan(70, 1); /* routing 1 in the VM key map */
    check(usb_keys_are(fd, (const unsigned char[10]){0x20, dot1, 0, 0x01}), "standard: and routing 1", NULL);
    scan(109, 1);
    check(usb_keys_are(fd, (const unsigned char[10]){0x20, dot1, 0, 0x01, 0, 0, 0, 0x80}), "standard: and routing 40", NULL);
    scan(41, 0);
    scan(70, 0);
    scan(109, 0);
    check(usb_keys_are(fd, none), "standard: released", NULL);
    scan(63, 1); /* thumb next: d-pad right */
    check(usb_keys_are(fd, (const unsigned char[10]){0x20, 0, 0x40}), "standard: thumb next is d-pad right", NULL);
    scan(63, 0);
    scan(51, 1); /* command 1: a screen reader control, as stock */
    check(usb_keys_are(fd, (const unsigned char[10]){0x20, 0, 0, 0, 0, 0, 0, 0, 0x01}), "standard: command 1", NULL);
    scan(51, 0);
    check(usb_keys_are(fd, none), "standard: command 1 released", NULL);

    /* A message covers the braille: keys go nowhere, a routing key only takes it away. */
    home_command(6, 100); /* USB again, which it is: only a message, for 3 s */
    sleep_ms(300);
    scan(63, 1);
    sleep_ms(300);
    unsigned char now[64] = {0};
    n = usb_control(fd, 0xa1, 0x01, 0x0120, now, sizeof now);
    check(n == 10 && !memcmp(now, none, 10), "standard: no keys under a message", NULL);
    scan(63, 0);
    tap(70, 50);
    sleep_ms(300);
    n = usb_control(fd, 0xa1, 0x01, 0x0120, now, sizeof now);
    check(n == 10 && !memcmp(now, none, 10), "standard: a routing key only takes the message away", NULL);
    check(display_matches(out + 1, 1000), "standard: and the braille is back", NULL);
    scan(63, 1);
    check(usb_keys_are(fd, (const unsigned char[10]){0x20, 0, 0x40}), "standard: keys go again", NULL);
    scan(63, 0);
    unsigned int interface = 0;
    ioctl(fd, USBDEVFS_RELEASEINTERFACE, &interface);
    close(fd);
}

/* With the simulated phone of fakechip.c: it writes PC on the cells, or the code of a key
 * that is down. */
#define PC "⠏⠉"
#define P2 "⠏⠆"
#define PHONE_NAME "⠎⠑⠉⠗⠑⠞ ⠏⠓⠕⠝⠑"
static void phone_test(int buttons)
{
    home_command(1, 2300);
    check_says("bt1 pairing", 1000);
    phone("phone");
    check(shows("⠏⠁⠊⠗⠑⠙⠱ " PHONE_NAME, 5000), "a device pairs: its name", NULL);
    sleep_ms(2000);
    check(shows("⠏⠁⠊⠗⠑⠙⠱ " PHONE_NAME, 0), "for 3 s, though it connects", NULL);
    check_shows(PC, "then its braille");
    scan(61, 1);
    check_shows("⠒", "it gets a key");
    scan(61, 0);
    check_shows(PC, "and its release");
    scan(61, 1);
    check_shows("⠒", "a key held");
    home_command(6, 100);
    check_shows(PC, "home and command 6 with it: released, no switch");
    scan(61, 0);
    home_command(6, 100);
    check_says("usb", 2000);
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "usb while bluetooth stays connected");
    home_command(1, 100);
    check_shows(SAYS(BT1, PHONE_NAME), "back to the slot: the device's name");
    sleep_ms(3500);
    check_shows(PC, "its braille is there");
    tap(123, 100);
    check_shows(SLOT(BT1, "⡷⢾", "⣮⣵"), "connected on the status line");
    tap(CONNECTION_KEY, 50);
    check_shows(PHONE_NAME "⠠ ⠓⠥⠍⠁⠝⠺⠁⠗⠑⠠ ⠤⠲⠆⠙⡃⠠", "its name, protocol and signal");
    tap(63, 50);
    check_shows("⠟⠥⠁⠇⠊⠞⠽ ⠔⠢⠩⠠ ⠢⠢ ⠉⠓⠁⠝⠝⠑⠇⠎", "its quality and channels on the next page");
    tap(CONNECTION_KEY, 50);
    check_shows(SLOT(BT1, "⡷⢾", "⣮⣵"), "back to the status line");
    tap(123, 100);
    check_shows(PC, "and back");

    phone("leave");
    check_shows(SLOT(BT1, "⡇⢸", "⣮⣵"), "the device leaves");
    tap(123, 50); /* Home may be on its way to another slot */
    sleep_ms(12000);
    check_shows(SLOT(BT1, "⡇⢸", "⣮⣵"), "it is left alone");
    tap(51, 50);
    check(shows(PC, 20000), "a key connects again", NULL);
    phone("leave");
    check_shows(SLOT(BT1, "⡇⢸", "⣮⣵"), "the device leaves again");
    home_command(1, 100);
    sleep_ms(3500);
    check(shows(PC, 20000), "its slot chosen again connects too", NULL);
    tap(123, 100);
    check_shows(SLOT(BT1, "⡷⢾", "⣮⣵"), "status line again");
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth off", 5000);
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "bluetooth off: disconnected, usb in use");
    bluetooth_chord(buttons, 1);
    check_says("bluetooth on", 20000);
    sleep_ms(3500);
    home_command(1, 100);
    check(shows(PC, 20000), "bluetooth on, slot 1: connects by itself", NULL);

    home_command(6, 100);
    check_says("usb", 2000);
    phone("leave");
    sleep_ms(3500);
    int log = log_from_now();
    phone("come");
    check_shows(BRAILLE_DISPLAY, "a device connects, but usb is in use");
    home_command(1, 100);
    check_shows(SAYS(BT1, PHONE_NAME), "to that device");
    sleep_ms(3500);
    check_shows(PC, "it was connected already");
    phone("leave");
    home_command(5, 100);
    check_shows(SAYS(BT5, EMPTY), "an empty slot");
    sleep_ms(3500);
    phone("come");
    check_shows(SAYS(BT1, PHONE_NAME), "a device takes over from an idle slot");
    sleep_ms(3500);
    check_shows(PC, "with its braille");

    /* Its link times out: called back by itself, slowly. Ended by the device: not. */
    phone("lost");
    check(logs(log, "bt1 link ended, reason 08 (timeout)", 3000), "a link that times out: its reason logged", NULL);
    check_shows(SLOT(BT1, "⡇⢸", "⣮⣵"), "the device is gone");
    sleep_ms(5000);
    check_shows(SLOT(BT1, "⡇⢸", "⣮⣵"), "not called back at once");
    check(shows(PC, 15000), "called back after 10 s", NULL);
    phone("leave");
    check(logs(log, "bt1 link ended, reason 13 (host ended it)", 3000), "a link the device ends: its reason logged", NULL);
    check_shows(SLOT(BT1, "⡇⢸", "⣮⣵"), "it left"); /* a key from before that doesn't count */
    tap(51, 50);
    check(shows(PC, 10000), "a key connects it", NULL);

    phone("unplug");
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "the device ends the pairing");
    home_command(1, 2300);
    check_says("bt1 pairing", 1000);
    phone("phone");
    check(shows(PC, 10000), "pairs again", NULL);

    /* Paired again in another slot: it moves there, and its old slot is empty. */
    phone("leave");
    home_command(4, 2300);
    check_says("bt4 pairing", 1000);
    phone("phone");
    check(shows(PC, 10000), "pairs again in slot 4", NULL);
    home_command(1, 100);
    sleep_ms(3500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "it left slot 1");
    phone("leave");
    home_command(1, 2300);
    check_says("bt1 pairing", 1000);
    phone("phone");
    check(shows(PC, 10000), "and moves back", NULL);
    home_command(4, 100);
    sleep_ms(3500);
    check_shows(SLOT(BT4, "⡇⣀", "⣮⣵"), "leaving slot 4 empty");
    home_command(1, 100);
    check(shows(PC, 10000), "slot 1 again", NULL);

    home_command(6, 2300);
    check_shows(SAYS(BT1, EMPTY), "home and command 6 held: slot 1 emptied");
    sleep_ms(3500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "still slot 1, its device gone");
    home_command(6, 2300);
    check_says("bt1 already empty", 1000);
    sleep_ms(3500);
    home_command(1, 2300);
    check_says("bt1 pairing", 1000);
    phone("phone");
    check(shows(PC, 10000), "and pairs again", NULL);

    /* The old device stays until another has paired. */
    home_command(1, 2300);
    check_says("bt1 pairing", 1000);
    check(shows(SLOT(BT1, "⡇⢸", "⣮⣵"), 6000), "pairing with a device connected", NULL);
    tap(KEYBOARD_KEY, 50);
    check_says("pairing stopped", 2000);
    check(shows(PC, 5000), "stopped: still the old device", NULL);
    home_command(1, 2300);
    check_says("bt1 pairing", 1000);
    phone("phone2");
    check(shows(P2, 10000), "another device takes its place", NULL);
    check(logs(log, "an unknown device link ended", 3000), "the old one is disconnected", NULL);
    home_command(1, 2300);
    check_says("bt1 pairing", 1000);
    phone("phone");
    check(shows(PC, 10000), "and the first again", NULL);

    /* A second device, one connection at a time. */
    home_command(3, 2300);
    check_says("bt3 pairing", 1000);
    phone("phone2");
    check(shows(P2, 10000), "a second device pairs", NULL);
    phone("come");
    sleep_ms(4000);
    check_shows(P2, "the first may not break in, though it stays connected");
    /* It speaks the standard protocol: thumb left is Pan Left, bit 3 of the second byte. */
    scan(61, 1);
    check_shows("⠀⠈", "a key for the second, in the standard protocol");
    scan(61, 0);
    check_shows(P2, "and its release");
    home_command(1, 100);
    check(shows(PC, 10000), "back to the first, which got no key", NULL);
    home_command(3, 100);
    check(shows(P2, 10000), "and to the second", NULL);
    for (int i = 0; i < 10; i++) { /* quickly, without waiting for a connection */
        home_command(1, 30);
        sleep_ms(i * 20);
        home_command(3, 30);
        sleep_ms(i * 10);
    }
    check(shows(P2, 25000), "quickly to and fro ends at the second", NULL);
    home_command(1, 30);
    check(shows(PC, 25000), "and the first still connects", NULL);

    /* The second's link times out while the first is in use: it comes back in the background. */
    home_command(3, 100);
    check(shows(P2, 10000), "the second again", NULL);
    home_command(1, 100);
    check(shows(PC, 10000), "and the first, the second in the background", NULL);
    phone("lost2");
    check(logs(log, "bt3 link ended, reason 08 (timeout)", 3000), "the second times out", NULL);
    check(logs(log, "bluetooth: bt3 connected", 20000), "it is called back in the background", NULL);
    check_shows(PC, "the first stays in use");

    /* A device that dropped its key: its slot is emptied. */
    phone("forget2");
    phone("leave2");
    home_command(3, 100);
    check(logs(log, "shown: bt3 unpaired by host", 10000), "a device without our key: told", NULL);
    sleep_ms(3500);
    check_shows(SLOT(BT3, "⡇⣀", "⣮⣵"), "and its slot is empty");
    close(log);
    home_command(1, 100);
    check(shows(PC, 10000), "back to the first", NULL);
}

/* Whether nothing comes on USB for half a second. */
static int usb_quiet(int fd)
{
    unsigned char r[64];
    return usb_interrupt(fd, 0x81, r, sizeof r, 500) < 0;
}

static int usb_key_is(int fd, int code)
{
    unsigned char r[64];
    return usb_interrupt(fd, 0x81, r, sizeof r, 2000) > 1 && r[0] == 4 && r[1] == code;
}

/* Whether a report comes with exactly these keys, in this order. */
static int usb_keys_come(int fd, const unsigned char *codes, int count)
{
    unsigned char r[64], want[46] = {4};
    memcpy(want + 1, codes, count);
    for (int i = 0; i < 45; i++) {
        int n = usb_interrupt(fd, 0x81, r, sizeof r, 2000);
        if (n < 0)
            return 0;
        if (n == sizeof want && !memcmp(r, want, sizeof want))
            return 1;
    }
    return 0;
}

static void usb_power(const char *control)
{
    char cmd[260];
    snprintf(cmd, sizeof cmd,
             "for d in /sys/bus/usb/devices/*; do [ \"$(cat $d/idVendor 2>/dev/null)\" != 1c71 ] || { echo 0 >$d/power/autosuspend_delay_ms; echo %s >$d/power/control; }; done", control);
    if (system(cmd))
        printf("usb_power %s failed\n", control);
}

/* Whether the bus gets there. The firmware logs it only now and then. */
static int usb_power_is(const char *status)
{
    char cmd[200];
    snprintf(cmd, sizeof cmd,
             "for d in /sys/bus/usb/devices/*; do [ \"$(cat $d/idVendor 2>/dev/null)\" != 1c71 ] || [ $(cat $d/power/runtime_status) = %s ] || exit 1; done", status);
    for (int i = 0; i < 50; i++, sleep_ms(100))
        if (system(cmd) == 0)
            return 1;
    return 0;
}

/* Starts and ends on USB. The PC there hears nothing while a slot is active. */
static void usb_keys_test(void)
{
    int fd = usb_open();
    check(fd >= 0, "usb keys: the reader on usbfs", fd < 0 ? strerror(errno) : NULL);
    if (fd < 0)
        return;
    while (!usb_quiet(fd)) {}
    scan(53, 1); /* command 3, before Home */
    check(usb_key_is(fd, 13), "usb keys: command 3", NULL);
    scan(123, 1);
    check(usb_key_is(fd, 0), "usb keys: home releases it", NULL);
    tap(61, 50);
    scan(123, 0);
    tap(62, 50);
    scan(53, 0);
    check(usb_quiet(fd), "usb keys: nothing more until all are up", NULL);
    check_shows(BRAILLE_DISPLAY, "usb keys: and no switch");
    scan(63, 1);
    check(usb_key_is(fd, 20), "usb keys: a thumb key", NULL);
    scan(124, 1);
    check(usb_key_is(fd, 0), "usb keys: volume down releases it", NULL);
    scan(124, 0);
    scan(63, 0);
    check(usb_quiet(fd), "usb keys: and nothing more", NULL);
    check_shows(BRAILLE_DISPLAY, "usb keys: and no switch by volume");
    scan(123, 1);
    scan(56, 1);
    scan(123, 0);
    check_says("usb", 2000);
    sleep_ms(3500);
    tap(63, 50);
    check(usb_quiet(fd), "usb keys: home up first: nothing until command 6 is up", NULL);
    scan(56, 0);
    scan(63, 1);
    check(usb_key_is(fd, 20), "usb keys: then they work", NULL);
    scan(63, 0);
    check(usb_key_is(fd, 0), "usb keys: and are released", NULL);
    home_command(6, 100);
    check_says("usb", 2000);
    scan(61, 1);
    sleep_ms(3500);
    scan(63, 1);
    check(usb_quiet(fd), "usb keys: nothing along with a key from during a message", NULL);
    scan(61, 0);
    scan(63, 0);
    scan(74, 1); /* one finger on two routing keys: 5 and 6 */
    scan(75, 1);
    check(usb_keys_come(fd, (const unsigned char[]){84, 85}, 2), "usb keys: two routing keys side by side", NULL);
    scan(74, 0);
    check(usb_keys_come(fd, (const unsigned char[]){85}, 1), "usb keys: the first released", NULL);
    scan(75, 0);
    check(usb_key_is(fd, 0), "usb keys: and the second", NULL);
    scan(99, 1); /* two hands: 30, then 3 */
    scan(72, 1);
    check(usb_keys_come(fd, (const unsigned char[]){82, 109}, 2), "usb keys: two routing keys far apart", NULL);
    scan(72, 0);
    check(usb_keys_come(fd, (const unsigned char[]){109}, 1), "usb keys: the last one released first", NULL);
    scan(99, 0);
    check(usb_key_is(fd, 0), "usb keys: and the other", NULL);
    scan(70, 1);
    check(usb_key_is(fd, 80), "usb keys: a routing key", NULL);
    scan(63, 1);
    check(usb_keys_come(fd, (const unsigned char[]){20, 80}, 2), "usb keys: with a thumb key", NULL);
    scan(123, 1);
    check(usb_key_is(fd, 0), "usb keys: home releases both", NULL);
    scan(123, 0);
    scan(63, 0);
    tap(71, 50);
    scan(70, 0);
    check(usb_quiet(fd), "usb keys: no other routing key until all are up", NULL);
    scan(123, 1);
    tap(70, 50);
    scan(123, 0);
    check(usb_quiet(fd), "usb keys: home and a routing key: nothing", NULL);
    check_shows(BRAILLE_DISPLAY, "usb keys: nor the status line");
    home_command(6, 100);
    check_says("usb", 2000);
    scan(70, 1);
    check(shows(BRAILLE_DISPLAY, 1000), "usb keys: a routing key takes the message away", NULL);
    scan(63, 1);
    check(usb_quiet(fd), "usb keys: and nothing along with it", NULL);
    scan(63, 0);
    scan(70, 0);
    scan(41, 1); /* dot 1: the keyboard is off */
    scan(63, 1);
    check(usb_key_is(fd, 20), "usb keys: a dot doesn't count with the keyboard off", NULL);
    scan(63, 0);
    check(usb_key_is(fd, 0), "usb keys: nor for the release", NULL);
    tap(123, 100);
    check_shows(STATUS("⡇⣀", "⣮⣵"), "usb keys: nor for home");
    tap(123, 100);
    check_shows(BRAILLE_DISPLAY, "usb keys: and back");
    scan(41, 0);
    while (!usb_quiet(fd)) {}
    home_command(3, 100);
    check_shows(SAYS(BT3, EMPTY), "usb keys: to slot 3");
    tap(123, 100);
    tap(123, 100);
    home_command(1, 100);
    check(usb_quiet(fd), "usb keys: nothing for a slot's views", NULL);
    home_command(6, 100);
    check_says("usb", 2000);
    sleep_ms(3500);
    while (!usb_quiet(fd)) {}
    scan(61, 1);
    check(usb_key_is(fd, 18), "usb keys: one held while the bus sleeps", NULL);
    unsigned int interface = 0;
    ioctl(fd, USBDEVFS_RELEASEINTERFACE, &interface);
    close(fd);

    int log = log_from_now();
    usb_power("auto");
    check(logs(log, "usb: bus suspended", 5000), "usb keys: the host suspends the bus", NULL);
    scan(61, 0);
    tap(63, 50);
    usb_power("on");
    check(logs(log, "usb: bus resumed", 5000), "usb keys: and resumes it", NULL);
    close(log);
    if ((fd = usb_open()) < 0)
        return check(0, "usb keys: the reader on usbfs again", strerror(errno));
    check(usb_key_is(fd, 0), "usb keys: its release comes after", NULL);
    check(usb_quiet(fd), "usb keys: a key meanwhile is dropped", NULL);
    scan(63, 1);
    check(usb_key_is(fd, 20), "usb keys: the next one comes", NULL);
    scan(63, 0);
    check(usb_key_is(fd, 0), "usb keys: and its release", NULL);

    /* Held when the bus goes to sleep, and another slot chosen before it wakes. */
    scan(61, 1);
    check(usb_key_is(fd, 18), "usb keys: held again", NULL);
    ioctl(fd, USBDEVFS_RELEASEINTERFACE, &interface);
    close(fd);
    usb_power("auto");
    check(usb_power_is("suspended"), "usb keys: the bus sleeps again", NULL);
    scan(61, 0);
    home_command(3, 100);
    check_shows(SAYS(BT3, EMPTY), "usb keys: to slot 3 meanwhile");
    usb_power("on");
    check(usb_power_is("active"), "usb keys: and wakes", NULL);
    if ((fd = usb_open()) < 0)
        return check(0, "usb keys: the reader on usbfs once more", strerror(errno));
    check(usb_key_is(fd, 0), "usb keys: the release comes on a slot too", NULL);
    check(usb_quiet(fd), "usb keys: and nothing more", NULL);
    ioctl(fd, USBDEVFS_RELEASEINTERFACE, &interface);
    close(fd);
    home_command(6, 100);
    check_says("usb", 2000);
    sleep_ms(3500);
}

static void slots_test(int buttons)
{
    unsigned char on[CELLS], off[CELLS];
    /* Slot 2 is remembered, but with Bluetooth off its device can't come. */
    check(shows(BRAILLE_DISPLAY, 60000), "bluetooth off: the PC there from the start takes over", NULL);
    /* A slot leaves Bluetooth off, and pairing needs it on. */
    home_command(2, 100);
    sleep_ms(3500);
    check_shows(SLOT(BT2, "⣀⣀", "⣮⣵"), "slot 2 again, bluetooth stays off");
    home_command(2, 2300);
    check_says("bluetooth off", 1000);
    sleep_ms(3500);
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth starting", 5000);
    check(shows(SLOT(BT2, "⡇⢸", "⣮⣵"), 20000), "slot 2, bluetooth switched on", NULL);

    volume_up(buttons);
    check(shows(SAYS(BT3, EMPTY), 5000), "volume up: the empty slot 3 too", NULL);
    volume_up(buttons);
    check_shows(SAYS(BT4, NAME4), "volume up: slot 4");
    button_is(buttons, KEY_VOLUMEDOWN, 1);
    check(!shows(SAYS(BT3, EMPTY), 500), "volume down as a button: not when pressed", NULL);
    button_is(buttons, KEY_VOLUMEDOWN, 0);
    check_shows(SAYS(BT3, EMPTY), "but when released");
    volume_up(buttons);
    check_shows(SAYS(BT4, NAME4), "volume up: slot 4 again");
    sleep_ms(2000);
    check(shows(SAYS(BT4, NAME4), 0), "for 3 s", NULL);
    sleep_ms(1500);
    check_shows(SLOT(BT4, "⡇⢸", "⣮⣵"), "slot 4: a device, not connected");
    tap(CONNECTION_KEY, 50);
    check_shows(NAME4, "routing key: its name");
    sleep_ms(3500);
    check_shows(NAME4, "for longer than a message");
    tap(CONNECTION_KEY, 50);
    check_shows(SLOT(BT4, "⡇⢸", "⣮⣵"), "slot 4 after its name");
    tap(CONNECTION_KEY + 2, 50);
    check_shows(NAME4, "the last of the three routing keys");

    /* Quickly: the kernel used to lose a command now and then. */
    braille(on, "⠃⠇⠥⠑⠞⠕⠕⠞⠓ ⠕⠝");
    braille(off, "⠃⠇⠥⠑⠞⠕⠕⠞⠓ ⠕⠋⠋");
    int switched = 0;
    int log = log_from_now();
    /* Off goes to usb, whose PC has the routing keys. */
    for (int i = 0; i < 40; i++) {
        bluetooth_chord(buttons, 0);
        switched += display_matches(off, 3000) && saved(log);
        bluetooth_chord(buttons, 1);
        switched += display_matches(on, 3000) && saved(log);
    }
    close(log);
    check(switched == 80, "bluetooth off and on 40 times", NULL);
    home_command(4, 100);
    sleep_ms(3500);

    volume_up(buttons);
    check_shows(SAYS(BT5, EMPTY), "volume up: slot 5");
    volume_up(buttons);
    check_says("usb", 2000);
    sleep_ms(3000);
    check_shows(BRAILLE_DISPLAY, "usb: connected");
    tap(123, 100);
    check_shows(STATUS("⡇⣀", "⣮⣵"), "usb: status line");
    tap(CONNECTION_KEY, 50);
    check_says("unknown", 2000);
    sleep_ms(3000);
    check_shows(STATUS("⡇⣀", "⣮⣵"), "that shows for 3 s");
    volume_up(buttons);
    check_shows(SAYS(BT1, EMPTY), "volume up: round to slot 1");
    volume_up(buttons);
    check_shows(SAYS(BT2, NAME2), "and slot 2");
    tap(124, 50);
    check_shows(SAYS(BT1, EMPTY), "volume down: slot 1");
    tap(124, 50);
    check_says("usb", 2000);
    tap(124, 50);
    check_shows(SAYS(BT5, EMPTY), "volume down: round to slot 5");
    tap(124, 50);
    check_shows(SAYS(BT4, NAME4), "volume down: slot 4");
    bluetooth_chord(buttons, 0);
    check_says("bluetooth off", 5000);
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "home and volume down: bluetooth off, usb");
    bluetooth_chord(buttons, 0);
    check_says("bluetooth off", 1000); /* it already was */
    sleep_ms(3500);
    scan(123, 1);
    scan(51, 1);
    check_says("bluetooth off", 4000); /* with the keys still down */
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "home and command 1 held: said once");
    scan(51, 0);
    scan(123, 0);
    sleep_ms(500);
    check_shows(BRAILLE_DISPLAY, "and nothing more when released");
    volume_up_is(buttons, 1);
    sleep_ms(100);
    scan(123, 1);
    sleep_ms(1500);
    volume_up_is(buttons, 0);
    scan(123, 0);
    check_says("bluetooth on", 5000);
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "volume up before home: on, still usb");

    home_command(3, 100);
    check_shows(SAYS(BT3, EMPTY), "home and command 3");
    sleep_ms(3500);
    check_shows(SLOT(BT3, "⡇⣀", "⣮⣵"), "slot 3: empty");
    home_command(6, 100);
    check_says("usb", 2000);
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "home and command 6: usb");
    home_command(6, 2300);
    check_says("no slot in use", 1000);
    sleep_ms(3500);
    usb_keys_test();
    home_space(49, 3500);
    check_says("perkins on", 2000);
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "home and space, however long: home does nothing else");
    home_command(3, 2300);
    check_says("bt3 pairing", 1000);
    tap(41, 50);
    check_says("pairing stopped", 2000); /* by a dot, with the keyboard on */
    sleep_ms(3500);
    home_command(6, 100);
    check_says("usb", 2000);
    sleep_ms(3500);
    home_space(50, 100);
    check_says("perkins off", 2000);
    sleep_ms(500);
    home_command(1, 1500);
    check_shows(SAYS(BT1, EMPTY), "held for 1.5 s: slot 1");
    scan(123, 1);
    scan(52, 1);
    scan(53, 1);
    sleep_ms(100);
    scan(53, 0);
    scan(52, 0);
    scan(123, 0);
    sleep_ms(3500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "two command keys do nothing");
    scan(123, 1);
    scan(53, 1);
    scan(43, 1);
    sleep_ms(100);
    scan(43, 0);
    scan(53, 0);
    scan(123, 0);
    sleep_ms(500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "home, command 3 and dot 3 do nothing");
    home_command(3, 2300);
    check_says("bt3 pairing", 1000);
    tap(41, 50);
    sleep_ms(3500);
    check_shows(SLOT(BT3, "⡇⢸", "⣮⣵"), "a dot with the keyboard off doesn't stop it");
    tap(51, 50);
    check_says("pairing stopped", 2000);
    sleep_ms(3500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "pairing stopped: back to slot 1");
    scan(51, 1);
    scan(123, 1);
    sleep_ms(3500);
    scan(123, 0);
    scan(51, 0);
    home_command(1, 100);
    sleep_ms(3500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "home held with another key: no reboot");
    /* A key or button pressed while Home is held stops the exit too. */
    scan(123, 1);
    sleep_ms(300);
    tap(51, 50);
    sleep_ms(3500);
    scan(123, 0);
    sleep_ms(500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "a key pressed while home is held: no reboot");
    scan(123, 1);
    sleep_ms(300);
    volume_up(buttons);
    sleep_ms(3500);
    scan(123, 0);
    sleep_ms(500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "volume up while home is held: no reboot, and no slot step");
    /* Home with volume up held: the upgrade, which needs firmware on the stick. */
    scan(123, 1);
    sleep_ms(300);
    volume_up_is(buttons, 1);
    check_says("no firmware", 5000);
    volume_up_is(buttons, 0);
    scan(123, 0);
    sleep_ms(3500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "home and volume up held: no firmware on the stick, no reboot");
    /* The same with volume up first. */
    volume_up_is(buttons, 1);
    sleep_ms(300);
    scan(123, 1);
    check_says("no firmware", 5000);
    scan(123, 0);
    volume_up_is(buttons, 0);
    sleep_ms(3500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "volume up and home held: the upgrade too, no slot step");

    set_authorized(0);
    sleep_ms(1500);
    check_shows(SLOT(BT1, "⡇⣀", "⣮⣵"), "slot 1: usb leaves");
    set_authorized(1);
    check_says("usb", 5000);
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "usb took over from an idle slot");

    scan(123, 1);
    scan(54, 1);
    check_says("bt4 pairing", 5000);
    sleep_ms(3500);
    check_shows(SLOT(BT4, "⡇⢸", "⣮⣵"), "command 4 held: pairing");
    scan(54, 0);
    scan(123, 0);
    set_authorized(0);
    sleep_ms(1500);
    set_authorized(1);
    sleep_ms(1500);
    check_shows(SLOT(BT4, "⡷⢾", "⣮⣵"), "pairing goes on");
    tap(KEYBOARD_KEY, 50);
    check_says("pairing stopped", 2000);
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "back to usb, and the key did nothing else");
    home_command(5, 2300);
    check_says("bt5 pairing", 1000);
    check(shows(SLOT(BT5, "⡇⢸", "⣮⣵"), 5000), "pairing slot 5", NULL);
    volume_up(buttons);
    check_says("pairing stopped", 2000);
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "volume only stops pairing");
    scan(124, 1);
    check_says("sound off", 4000); /* with the key still down */
    scan(124, 0);
    sleep_ms(100);
    volume_up_is(buttons, 1);
    check_says("sound on", 4000);
    volume_up_is(buttons, 0);
    sleep_ms(3500);
    check_shows(BRAILLE_DISPLAY, "volume held: no slot step");
    phone_test(buttons);
    home_command(5, 100);
    check_shows(SAYS(BT5, EMPTY), "back to slot 5");

    home_command(2, 100);
    sleep_ms(500);
    home_command(5, 100); /* saved though the reader restarts right away */
    check_shows(SAYS(BT5, EMPTY), "slot 5");
}

/* A dead chip, and a profile partition marked as damaged. */
static void failure_test(void)
{
    check_shows(STATUS("⣀⣀", "⣮⣵"), "dead chip: bluetooth off");
    tap(BLUETOOTH_KEY, 50);
    check_says("bluetooth starting", 2000);
    check_says("bluetooth failed", 30000);
    sleep_ms(3500);
    tap(KEYBOARD_KEY, 50);
    check_says("setting not saved", 5000);
    sleep_ms(3000);
    check_shows(STATUS("⣀⣀", "⣎⣱"), "not saved, but switched");
    home_command(2, 100);
    sleep_ms(3500);
    check_shows(SLOT(BT2, "⣀⣀", "⣎⣱"), "dead chip: slot 2, bluetooth off");
}

/* The Bluetooth chip hangs while it starts, and never lets go. */
static void hang_test(void)
{
    tap(KEYBOARD_KEY, 50);
    check_says("perkins on", 5000);
    sleep_ms(3500);
    tap(123, 100);
    check_shows("⠃⠗⠁⠊⠇⠇⠑ ⠙⠊⠎⠏⠇⠁⠽", "hanging chip: back to the braille display");
}

static int has_arg(int argc, char **argv, const char *name)
{
    for (int i = 1; i < argc; i++)
        if (!strcmp(argv[i], name))
            return 1;
    return 0;
}

/* The Mantis's keyboard, as the host's own driver sees it. */
static int host_keyboard(void)
{
    for (int i = 0; i < 100; i++) {
        char path[32], name[128] = "";
        unsigned char keys[KEY_MAX / 8 + 1] = {0};
        snprintf(path, sizeof path, "/dev/input/event%d", i % 10);
        int fd = open(path, O_RDONLY | O_NONBLOCK);
        if (fd >= 0) {
            ioctl(fd, EVIOCGNAME(sizeof name), name);
            ioctl(fd, EVIOCGBIT(EV_KEY, sizeof keys), keys);
            if (strstr(name, "Mantis") && keys[KEY_A / 8] >> KEY_A % 8 & 1)
                return fd;
            close(fd);
        }
        sleep_ms(100);
    }
    return -1;
}

/* Whether the keyboard's next event, within 2 s, is this key going down or up. */
static int host_key(int kbd, int key, int down)
{
    struct input_event ev;
    for (int i = 0; i < 200;) {
        if (read(kbd, &ev, sizeof ev) != sizeof ev) {
            sleep_ms(10);
            i++;
        } else if (ev.type == EV_KEY && ev.value != 2) { /* 2: repeated by the host */
            return ev.code == key && ev.value == down;
        }
    }
    return 0;
}

/* The whole keyboard through the host's driver, with BRLTTY on the braille display. */
static void mantis_test(void)
{
    static const int keys[] = { /* from scan 41, as device/keymap-qt40.txt */
        KEY_ESC, KEY_F1, KEY_F2, KEY_F3, KEY_F4, KEY_F5, KEY_F6, KEY_F7, KEY_F8, KEY_F9, KEY_F10, KEY_F11, KEY_F12, KEY_DELETE,
        KEY_GRAVE, KEY_1, KEY_2, KEY_3, KEY_4, KEY_5, KEY_6, KEY_7, KEY_8, KEY_9, KEY_0, KEY_MINUS, KEY_EQUAL, KEY_BACKSPACE,
        KEY_TAB, KEY_Q, KEY_W, KEY_E, KEY_R, KEY_T, KEY_Y, KEY_U, KEY_I, KEY_O, KEY_P, KEY_LEFTBRACE, KEY_RIGHTBRACE, KEY_BACKSLASH,
        KEY_CAPSLOCK, KEY_A, KEY_S, KEY_D, KEY_F, KEY_G, KEY_H, KEY_J, KEY_K, KEY_L, KEY_SEMICOLON, KEY_APOSTROPHE, KEY_ENTER,
        KEY_LEFTSHIFT, KEY_Z, KEY_X, KEY_C, KEY_V, KEY_B, KEY_N, KEY_M, KEY_COMMA, KEY_DOT, KEY_SLASH, KEY_RIGHTSHIFT,
        KEY_LEFTCTRL, 0 /* Fn */, KEY_LEFTMETA, KEY_LEFTALT, KEY_SPACE, KEY_RIGHTALT, KEY_RIGHTCTRL,
        KEY_LEFT, KEY_UP, KEY_DOWN, KEY_RIGHT};
    static const int with_fn[][2] = {{115, KEY_HOME}, {116, KEY_PAGEUP}, {117, KEY_PAGEDOWN}, {118, KEY_END},
        {50, KEY_INSERT}, {51, KEY_SYSRQ}, {52, KEY_SCROLLLOCK}, {53, KEY_PAUSE}, {114, KEY_COMPOSE},
        {42, KEY_MUTE}, {43, KEY_VOLUMEDOWN}, {44, KEY_VOLUMEUP}};
    enum { A = 84, FN = 109, THUMB_LEFT = 121 };
    char detail[32];
    int kbd = host_keyboard(), g, n, p;
    check(kbd >= 0, "mantis: a keyboard on the host", NULL);
    if (kbd < 0)
        return;
    for (int i = 0; i < (int)(sizeof keys / sizeof *keys); i++) {
        if (!keys[i])
            continue;
        scan(41 + i, 1);
        int ok = host_key(kbd, keys[i], 1);
        scan(41 + i, 0);
        ok = host_key(kbd, keys[i], 0) && ok;
        snprintf(detail, sizeof detail, "(scan %d)", 41 + i);
        if (!ok)
            check(0, "mantis: key", detail);
    }
    check(!next_key(&g, &n, &p), "mantis: they don't go to BRLTTY", NULL);

    scan(A, 1);
    check(host_key(kbd, KEY_A, 1), "mantis: a held", NULL);
    key_test("mantis: thumb left meanwhile", THUMB_LEFT, 0, 18);
    key_test("mantis: routing 40 meanwhile", 40, 1, 39);
    scan(A, 0);
    check(host_key(kbd, KEY_A, 0), "mantis: a released", NULL);

    scan(FN, 1);
    for (int i = 0; i < (int)(sizeof with_fn / sizeof *with_fn); i++) {
        scan(with_fn[i][0], 1);
        int ok = host_key(kbd, with_fn[i][1], 1);
        scan(with_fn[i][0], 0);
        snprintf(detail, sizeof detail, "(scan %d)", with_fn[i][0]);
        check(host_key(kbd, with_fn[i][1], 0) && ok, "mantis: a key with fn", detail);
    }
    scan(FN, 0);

    int ok = 1;
    for (int i = 0; i < 9; i++) { /* a to l, faster than anyone types */
        scan(A + i, 1);
        scan(A + i, 0);
    }
    for (int i = 0; i < 9; i++)
        ok = host_key(kbd, keys[A + i - 41], 1) && host_key(kbd, keys[A + i - 41], 0) && ok;
    check(ok, "mantis: fast typing arrives in order", NULL);
    close(kbd);
}

int main(int argc, char **argv)
{
    int perkins_off = has_arg(argc, argv, "--perkins-off");
    uinput = make_keypad();
    check(uinput >= 0, "uinput keypad created", strerror(errno));
    int buttons = make_buttons();
    check(buttons >= 0, "uinput buttons created", strerror(errno));

    while (has_arg(argc, argv, "--keys-only")) /* until the firmware switches off */
        pause();
    if (has_arg(argc, argv, "--slots")) {
        slots_test(buttons);
        goto done;
    }
    int switches = has_arg(argc, argv, "--switches");
    if (switches || has_arg(argc, argv, "--failures") || has_arg(argc, argv, "--hang") || has_arg(argc, argv, "--saving")) {
        /* Without BRLTTY: connected, so Home switches to the status. */
        check(shows("⠃⠗⠁⠊⠇⠇⠑ ⠙⠊⠎⠏⠇⠁⠽", 60000), "connected", NULL);
        sleep_ms(12000); /* the chip starts, or fails twice */
        tap(123, 100);
        sleep_ms(500);
        while (has_arg(argc, argv, "--saving")) { /* until the power fails */
            tap(KEYBOARD_KEY, 20);
            sleep_ms(130);
        }
        if (switches)
            switch_test();
        else if (has_arg(argc, argv, "--hang"))
            hang_test();
        else
            failure_test();
        goto done;
    }

    int fd = -1;
    for (int i = 0; i < 120 && fd < 0; i++) {
        brlapi_connectionSettings_t s = {.auth = "none", .host = NULL};
        fd = brlapi_openConnection(&s, &s);
        if (fd < 0)
            sleep_ms(500);
    }
    check(fd >= 0, "BrlAPI connection", fd < 0 ? brlapi_strerror(&brlapi_error) : NULL);
    if (fd < 0)
        goto done;

    /* BRLTTY only talks to us once it has found the display. */
    unsigned int x = 0, y = 0;
    char detail[64], driver[32] = "";
    for (int i = 0; i < 120; i++) {
        brlapi_getDriverName(driver, sizeof driver);
        if (!brlapi_getDisplaySize(&x, &y) && x > 0 && !strcmp(driver, "HumanWare"))
            break;
        sleep_ms(500);
    }
    snprintf(detail, sizeof detail, "(driver %s, %ux%u)", driver, x, y);
    check(x == CELLS && y == 1, "display size from report 5", detail);

    int tty = 0; /* the "no" screen driver is virtual terminal 0 */
    /* BRLTTY resets the USB device after probing it and restarts the driver, so
     * the driver name can briefly be NoBraille. */
    int entered = 0;
    for (int i = 0; i < 40 && !entered; i++) {
        entered = brlapi_enterTtyModeWithPath(&tty, 1, "HumanWare") >= 0;
        if (!entered)
            sleep_ms(250);
    }
    check(entered, "enter tty mode with hw key codes", entered ? NULL : brlapi_strerror(&brlapi_error));
    if (!entered)
        goto done;
    brlapi_acceptAllKeys();

    unsigned char dots[CELLS];
    for (int i = 0; i < CELLS; i++)
        dots[i] = (unsigned char)(i * 37 + 11); /* every bit in several cells */
    brlapi_writeDots(dots);
    check(display_matches(dots, 5000), "cells: 40 distinct patterns", NULL);
    memset(dots, 0xff, sizeof dots);
    dots[0] = 0x01;
    dots[CELLS - 1] = 0x80;
    brlapi_writeDots(dots);
    check(display_matches(dots, 5000), "cells: full and edge cells", NULL);
    if (has_arg(argc, argv, "--mantis")) {
        mantis_test();
        goto done;
    }

    /* VM keymap (vm/keymap.txt): scans to HumanWare codes. */
    int g1, n1, p1, g2, n2, p2;
    if (perkins_off) {
        /* Dots 1-8 and both space bars; the keys after this must still arrive. */
        for (unsigned int code = 41; code <= 50; code++) {
            scan(code, 1);
            scan(code, 0);
        }
        check(!next_key(&g1, &n1, &p1), "perkins off: dots and space are not sent", NULL);
    } else {
        key_test("dot 1", 41, 0, 2);
        key_test("dot 8", 48, 0, 9);
        key_test("space", 49, 0, 10);
    }
    key_test("command 1", 51, 0, 11);
    key_test("thumb left", 61, 0, 18);
    key_test("routing 1", 70, 1, 0);
    key_test("routing 40", 109, 1, 39);

    if (perkins_off)
        goto reader_keys;

    /* Chord: two keys held together reach BRLTTY as two presses. */
    scan(41, 1);
    scan(42, 1);
    int ok = next_key(&g1, &n1, &p1) && next_key(&g2, &n2, &p2) && p1 && p2 &&
             g1 == 0 && g2 == 0 && ((n1 == 2 && n2 == 3) || (n1 == 3 && n2 == 2));
    check(ok, "chord dot 1 + dot 2", NULL);
    scan(41, 0);
    scan(42, 0);
    while (next_key(&g1, &n1, &p1)) {}

    /* Both space bars send Space: releasing one while the other is held keeps it pressed. */
    scan(49, 1);
    ok = next_key(&g1, &n1, &p1) && p1 && n1 == 10;
    scan(50, 1);
    scan(49, 0);
    ok = ok && !next_key(&g1, &n1, &p1);
    scan(50, 0);
    ok = ok && next_key(&g1, &n1, &p1) && !p1 && n1 == 10;
    check(ok, "two space bars share Space", NULL);
    while (next_key(&g1, &n1, &p1)) {}

reader_keys:;
    /* Home, never sent to the host, switches to the status line and back. No battery
     * here. The Bluetooth and keyboard blocks follow the settings. */
    const char *line1 = perkins_off ? STATUS("⡇⣀", "⣮⣵") : STATUS("⣀⣀", "⣎⣱");
    scan(61, 1);
    check(next_key(&g1, &n1, &p1) && p1 && n1 == 18, "thumb key held", NULL);
    tap(123, 100);
    check(next_key(&g1, &n1, &p1) && !p1 && n1 == 18, "home releases it", NULL);
    check(!shows(line1, 500), "and does nothing else", NULL);
    scan(61, 0);
    tap(123, 100);
    check_shows(line1, "home: status line");
    memset(dots, 0x55, sizeof dots);
    brlapi_writeDots(dots);
    tap(52, 50);
    tap(76, 50); /* a routing key above no symbol */
    check(!next_key(&g1, &n1, &p1), "status: keys are not sent", NULL);
    check_shows(line1, "status: stays over new braille");
    tap(CONNECTION_KEY, 50);
    check_says("humanware", 2000); /* BRLTTY's protocol */
    tap(CONNECTION_KEY, 50);
    check_shows(line1, "status: the protocol taken away");
    tap(63, 50);
    if (perkins_off) {
        check(shows_clock(), "thumb key: date and time", NULL);
        sleep_ms(3000);
        check(shows_clock(), "the clock runs", NULL);
    } else {
        check_shows("⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤   ⠤⠤⠱⠤⠤⠱⠤⠤", "thumb key: unknown date and time");
    }
    tap(62, 50);
    check_shows(MODEL, "another thumb key: the model");
    tap(63, 50);
    check_shows(line1, "and round to the first line");
    tap(60, 50);
    sleep_ms(500);
    tap(123, 100);
    check(display_matches(dots, 3000), "home: newest braille", NULL);
    tap(123, 100);
    check_shows(line1, "home: first line again");
    tap(123, 100);
    check(display_matches(dots, 3000), "home: back to the host", NULL);
    tap(123, 100);
    check_shows(line1, "home: first line");
    tap(123, 2500);
    check(display_matches(dots, 3000), "home for 2.5 s is a short one", NULL);
    check(!next_key(&g1, &n1, &p1), "home and thumb keys are not sent", NULL);
    key_test("command 1 after the status", 51, 0, 11);

    /* The BI 40X's volume down is on the keypad: run.sh checks the firmware's log for it. */
    scan(124, 1);
    scan(124, 0);
    check(!next_key(&g1, &n1, &p1), "volume down is not sent", NULL);
    /* To bt5 with Bluetooth, empty slot or not; without, there is nothing else to go to. */
    home_command(6, 100);
    check_says("usb", 2000);
    if (has_arg(argc, argv, "--sleep-test")) {
        home_command(1, 100);
        check_says("no bluetooth yet", 2000);
        check(!next_key(&g1, &n1, &p1), "home and command 1 are not sent", NULL);
        sleep_ms(3000);
        key_test("command 1 without home", 51, 0, 11);
    }

    scan(5, 1); /* not in the keymap: firmware drops it */
    scan(5, 0);
    check(!next_key(&g1, &n1, &p1), "unmapped scan is dropped", NULL);

    scan(61, 1);
    check(next_key(&g1, &n1, &p1) && p1 && n1 == 18, "thumb key held again", NULL);
    button_is(buttons, KEY_POWER, 1);
    check(next_key(&g1, &n1, &p1) && !p1 && n1 == 18, "power releases it", NULL);
    button_is(buttons, KEY_POWER, 0);
    for (int i = 0; i < 30 && !cells_off(); i++)
        sleep_ms(100);
    check(cells_off(), "and still turns the cells off", NULL);
    button_is(buttons, KEY_POWER, 1);
    button_is(buttons, KEY_POWER, 0);
    check(display_matches(dots, 3000), "and on", NULL);
    tap(51, 50);
    check(!next_key(&g1, &n1, &p1), "no key works until all are up", NULL);
    scan(61, 0);
    key_test("command 1 once they are", 51, 0, 11);

    /* Power stays on the reader: run.sh checks the firmware's log for it. */
    struct input_event power[] = {
        {.type = EV_KEY, .code = KEY_POWER, .value = 1}, {.type = EV_SYN, .code = SYN_REPORT},
        {.type = EV_KEY, .code = KEY_POWER, .value = 0}, {.type = EV_SYN, .code = SYN_REPORT}};
    if (write(buttons, power, sizeof power) != sizeof power)
        perror("buttons write");
    check(!next_key(&g1, &n1, &p1), "power button is not sent", NULL);
    check(cells_off(), "power: cells sleep at once", NULL);
    tap(51, 50);
    tap(123, 100);
    memset(dots, 0x66, sizeof dots);
    brlapi_writeDots(dots);
    check(!next_key(&g1, &n1, &p1), "cells off: keys are not sent", NULL);
    check(cells_off(), "cells off: keys and braille don't wake", NULL);
    if (write(buttons, power, sizeof power) != sizeof power)
        perror("buttons write");
    check(display_matches(dots, 3000), "power again: the newest braille", NULL);
    key_test("command 1 after power", 51, 0, 11);
    if (write(buttons, power, 2 * sizeof power[0]) != 2 * sizeof power[0])
        perror("buttons write");
    sleep_ms(1500);
    if (write(buttons, power + 2, 2 * sizeof power[0]) != 2 * sizeof power[0])
        perror("buttons write");
    sleep_ms(500);
    check(cells_off(), "power for 1.5 s is a short press", NULL);
    button_is(buttons, KEY_POWER, 1);
    button_is(buttons, KEY_POWER, 0);
    check(display_matches(dots, 3000), "and on again", NULL);
    int sleep_on = has_arg(argc, argv, "--sleep-test");
    if (sleep_on) {
        busy_test(buttons, dots);
        sleep_test(buttons, line1);
    }

    brlapi_leaveTtyMode();
    brlapi_closeConnection();

    /* Without a screen reader: a host that goes and comes back. */
    if (system("killall brltty"))
        printf("killall brltty failed\n");
    sleep_ms(2000);
    if (!sleep_on) /* asleep, the cells would show nothing and keys only wake them */
        standard_usb_test(perkins_off);
    if (sleep_on) {
        for (int i = 0; i < 250 && !cells_off(); i++)
            sleep_ms(100);
        check(cells_off(), "sleep: before disconnecting", NULL);
    }
    set_authorized(0);
    check_shows(perkins_off ? SLOT("⣀⣀⣀", "⡇⣀", "⣮⣵") : SLOT("⣀⣀⣀", "⣀⣀", "⣎⣱"), "disconnected: status line");
    if (sleep_on)
        check(falls_asleep(), "sleep: before connecting", NULL);
    else {
        tap(CONNECTION_KEY, 50);
        check_says("no host", 2000);
        tap(61, 50);
    }
    sleep_ms(500);
    set_authorized(1);
    check_shows("⠃⠗⠁⠊⠇⠇⠑ ⠙⠊⠎⠏⠇⠁⠽", "connected: braille display");
done:
    printf("DUMBFW-TEST RESULT: %s (%d failures)\n", failures ? "FAIL" : "PASS", failures);
    fflush(stdout);
    if (has_arg(argc, argv, "--slots")) {
        /* Power held switches off, also with other keys down. The VM ends. */
        scan(61, 1);
        scan(123, 1);
        button_is(buttons, KEY_POWER, 1);
        sleep_ms(8000);
        printf("POWER-HOLD: firmware did not switch off\n");
        fflush(stdout);
    } else if (has_arg(argc, argv, "--hold-exit")) {
        /* The firmware's exit: Home held for 3 s. The VM ends when the firmware reboots. */
        scan(123, 1);
        sleep_ms(8000);
        printf("EXIT-HOLD: firmware did not reboot\n");
        fflush(stdout);
    }
    return failures ? 1 : 0;
}
