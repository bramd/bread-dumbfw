// SPDX-License-Identifier: MIT
/* Simulated user for the key tester VM test: reads the prompt off the fake cells,
 * presses the matching key on a uinput keypad (scan codes from vm/keymap.txt), and
 * powers the VM off once the tester says it is done. */
#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/input.h>
#include <linux/uinput.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/reboot.h>
#include <time.h>
#include <unistd.h>

static int uinput = -1;

static const struct { const char *prompt; unsigned int scan; } answers[] = {
    {"press dot1", 41}, {"press dot2", 42}, {"press dot3", 43}, {"press dot4", 44},
    {"press dot5", 45}, {"press dot6", 46}, {"press dot7", 47}, {"press dot8", 48},
    {"press space", 49}, {"press command1", 51}, {"press command2", 52},
    {"press command3", 53}, {"press command4", 54}, {"press command5", 55},
    {"press command6", 56}, {"press thumb previous", 60}, {"press thumb left", 61},
    {"press thumb right", 62}, {"press thumb next", 63},
    {"press space2", 50}, {"press home", 123}, {"press volume down", 124},
};

static void sleep_ms(long ms)
{
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
}

static void emit(int type, int code, int value)
{
    struct input_event ev = {.type = type, .code = code, .value = value};
    if (write(uinput, &ev, sizeof ev) != sizeof ev)
        perror("uinput write");
}

static void press(unsigned int scan)
{
    printf("fakeuser: press scan %u\n", scan);
    fflush(stdout);
    emit(EV_MSC, MSC_SCAN, scan | 0x80);
    emit(EV_SYN, SYN_REPORT, 0);
    sleep_ms(80);
    emit(EV_MSC, MSC_SCAN, scan);
    emit(EV_SYN, SYN_REPORT, 0);
}

/* Reverse of the firmware's NABCC subset: letters, digits, space, dash, period. */
static char decode(unsigned char d)
{
    static const unsigned char letters[26] = {
        0x01, 0x03, 0x09, 0x19, 0x11, 0x0b, 0x1b, 0x13, 0x0a, 0x1a, 0x05, 0x07, 0x0d,
        0x1d, 0x15, 0x0f, 0x1f, 0x17, 0x0e, 0x1e, 0x25, 0x27, 0x3a, 0x2d, 0x3d, 0x35};
    static const unsigned char digits[10] = {
        0x34, 0x02, 0x06, 0x12, 0x32, 0x22, 0x16, 0x36, 0x26, 0x14};
    if (!d)
        return ' ';
    for (int i = 0; i < 26; i++)
        if (letters[i] == d)
            return 'a' + i;
    for (int i = 0; i < 10; i++)
        if (digits[i] == d)
            return '0' + i;
    return d == 0x24 ? '-' : d == 0x28 ? '.' : '?';
}

static void read_cells(char *text, size_t size)
{
    unsigned char dots[40];
    int fd = open("/dev/brailledisplay", O_RDONLY);
    ssize_t n = fd < 0 ? 0 : read(fd, dots, sizeof dots);
    if (fd >= 0)
        close(fd);
    size_t i = 0;
    for (; i < (size_t)n && i + 1 < size; i++)
        text[i] = decode(dots[i]);
    while (i && text[i - 1] == ' ')
        i--;
    text[i] = 0;
}

int main(void)
{
    uinput = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
    if (uinput < 0)
        return 1;
    ioctl(uinput, UI_SET_EVBIT, EV_MSC);
    ioctl(uinput, UI_SET_MSCBIT, MSC_SCAN);
    ioctl(uinput, UI_SET_EVBIT, EV_KEY);
    ioctl(uinput, UI_SET_KEYBIT, KEY_UNKNOWN);
    struct uinput_setup setup = {.id = {.bustype = BUS_I2C}, .name = "stm32hw-keypad"};
    if (ioctl(uinput, UI_DEV_SETUP, &setup) || ioctl(uinput, UI_DEV_CREATE))
        return 1;
    char last[64] = "", text[64];
    for (int idle = 0; idle < 1200; idle++) { /* 2 minutes without a new prompt */
        sleep_ms(100);
        read_cells(text, sizeof text);
        if (!strcmp(text, last))
            continue;
        idle = 0;
        snprintf(last, sizeof last, "%s", text);
        printf("fakeuser: cells \"%s\"\n", text);
        fflush(stdout);
        if (!strcmp(text, "done remove usb")) {
            printf("KEYTEST-VM: done\n");
            fflush(stdout);
            sync();
            reboot(RB_POWER_OFF);
        }
        if (!strcmp(text, "routing left to right dot8 skips")) {
            sleep_ms(300);
            for (unsigned int i = 0; i < 40; i++) {
                /* A fast run across the keys: about 10 ms per key, as with a finger swipe. */
                emit(EV_MSC, MSC_SCAN, (70 + i) | 0x80);
                emit(EV_SYN, SYN_REPORT, 0);
                sleep_ms(5);
                emit(EV_MSC, MSC_SCAN, 70 + i);
                emit(EV_SYN, SYN_REPORT, 0);
                sleep_ms(5);
            }
            continue;
        }
        if (!strncmp(text, "press joystick", 14)) {
            sleep_ms(300);
            press(48); /* this keypad has no joystick: dot 8 skips */
            continue;
        }
        for (size_t i = 0; i < sizeof answers / sizeof *answers; i++)
            if (!strcmp(text, answers[i].prompt)) {
                sleep_ms(300);
                press(answers[i].scan);
            }
    }
    printf("KEYTEST-VM: fakeuser gave up waiting\n");
    reboot(RB_POWER_OFF);
    return 1;
}
