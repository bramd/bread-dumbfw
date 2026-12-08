// SPDX-License-Identifier: MIT
/* Key tester: PID 1 of a USB-booted image. Prompts for each key on the cells and
 * records the keypad controller's raw scan codes, so the dumb firmware gets a
 * complete key map without vendor files. Also records, read-only, the USB-C switch
 * state the bootloader leaves behind, for the firmware's later device mode.
 *
 * Writes to the stick: dumbfw-keymap.txt (the firmware's format), keytest-log.txt. */
#define _GNU_SOURCE
#include "common.h"
#include <errno.h>
#include <fcntl.h>
#include <linux/i2c-dev.h>
#include <linux/i2c.h>
#include <linux/input.h>
#include <poll.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <unistd.h>

#define LOG STICK "/keytest-log.txt"
#define KEYMAP STICK "/dumbfw-keymap.txt"
#define PROMPT_MS 20000
#define DOT8_SCAN 48 /* the one key leaven documents for the 40-cell braille keyboard */

struct prompt { const char *name; unsigned int code; };
/* HumanWare key codes from BRLTTY's brldefs-hw.h (HW_KEY_*). */
static const struct prompt prompts[] = {
    {"dot1", 2}, {"dot2", 3}, {"dot3", 4}, {"dot4", 5}, {"dot5", 6}, {"dot6", 7},
    {"dot7", 8}, {"dot8", 9}, {"space", 10}, {"space2", 10},
    {"command1", 11}, {"command2", 12}, {"command3", 13},
    {"command4", 14}, {"command5", 15}, {"command6", 16},
    {"thumb previous", 17}, {"thumb left", 18}, {"thumb right", 19}, {"thumb next", 20},
    {"home", 255}, /* the firmware's exit key, not a HumanWare key */
    {"joystick up", 21}, {"joystick down", 22}, {"joystick left", 23},
    {"joystick right", 24}, {"joystick press", 25},
};
#define N_PROMPTS (sizeof prompts / sizeof *prompts)

static int keypad = -1;
static unsigned int code_of_scan[128]; /* 0: not assigned */
static char name_of_scan[128][48];
static int skipped_with_dot8, dot8_scan = -1, events_dropped;
static unsigned int routing_recorded;

/* Collected in RAM and written between prompts: per-event writes to a slow stick
 * could let the evdev buffer overflow during a fast run over the routing keys. */
static char logbuf[262144];
static size_t loglen;

static void logf_stick(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
static void logf_stick(const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(logbuf + loglen, sizeof logbuf - loglen, fmt, ap);
    va_end(ap);
    if (n > 0)
        loglen += (size_t)n < sizeof logbuf - loglen ? (size_t)n : sizeof logbuf - loglen - 1;
}

static void flush_log(void)
{
    if (loglen && append_file(LOG, logbuf, loglen))
        say("writing %s failed: %s", LOG, strerror(errno));
    loglen = 0;
}

/* Next raw key press within timeout_ms: scan code, 0 on timeout. Every raw event
 * goes to the log, whatever the prompt. */
static int next_press(int timeout_ms)
{
    double deadline = now() + timeout_ms / 1000.0;
    for (;;) {
        int left = (int)((deadline - now()) * 1000);
        if (left <= 0)
            return 0;
        struct pollfd p = {keypad, POLLIN, 0};
        if (poll(&p, 1, left) <= 0)
            continue;
        struct input_event ev;
        if (read(keypad, &ev, sizeof ev) != sizeof ev)
            continue;
        if (ev.type == EV_SYN && ev.code == SYN_DROPPED) {
            events_dropped++;
            logf_stick("raw %.3f EVENTS DROPPED by the input buffer\n", now());
        }
        if (ev.type != EV_MSC || ev.code != MSC_SCAN)
            continue;
        unsigned int raw = ev.value & 0xff;
        logf_stick("raw %.3f scan %u %s\n", now(), raw & 0x7f, raw & 0x80 ? "down" : "up");
        if (raw & 0x80)
            return raw & 0x7f;
    }
}

static void show_for(const char *text, int ms)
{
    show(text);
    msleep(ms);
}

static void assign(unsigned int scan, unsigned int code, const char *name)
{
    code_of_scan[scan] = code;
    snprintf(name_of_scan[scan], sizeof name_of_scan[scan], "%s", name);
    logf_stick("map scan %u = %s (code %u)\n", scan, name, code);
}

/* One prompt: the first press of a key not yet assigned. Dot 8 skips any other
 * prompt, so keys the model lacks don't cost the full timeout. */
static void ask(const struct prompt *p)
{
    char text[48];
    snprintf(text, sizeof text, "press %s", p->name);
    show(text);
    double deadline = now() + PROMPT_MS / 1000.0;
    for (;;) {
        int left = (int)((deadline - now()) * 1000);
        int scan = left > 0 ? next_press(left) : 0;
        if (!scan) {
            logf_stick("prompt %s: no key (timeout)\n", p->name);
            show_for("skipped", 600);
            return;
        }
        if (scan == dot8_scan) {
            skipped_with_dot8++;
            logf_stick("prompt %s: skipped with dot 8\n", p->name);
            show_for("skipped", 600);
            return;
        }
        if (code_of_scan[scan]) {
            snprintf(text, sizeof text, "taken by %s", name_of_scan[scan]);
            show_for(text, 1000);
            snprintf(text, sizeof text, "press %s", p->name);
            show(text);
            continue;
        }
        assign(scan, p->code, p->name);
        snprintf(text, sizeof text, "%s %d", p->name, scan);
        show_for(text, 700);
        return;
    }
}

/* Routing keys: pressed left to right, one new scan code per cell, until all cells
 * are done or 20 s pass without a new key. */
static void ask_routing(void)
{
    char text[48];
    show("routing left to right");
    unsigned int done = 0;
    while (done < cells) {
        int scan = next_press(PROMPT_MS);
        if (!scan)
            break;
        if (code_of_scan[scan])
            continue;
        snprintf(text, sizeof text, "routing%u", done + 1);
        assign(scan, 80 + done, text);
        snprintf(text, sizeof text, "r%u %d", done + 1, scan);
        show(text);
        done++;
    }
    routing_recorded = done;
    logf_stick("routing keys recorded: %u of %u\n", done, cells);
}

/* Anything not covered by a prompt (power, home, volume, other keys). */
static void free_run(void)
{
    char text[48];
    show("other keys then wait");
    int n = 0;
    for (;;) {
        int scan = next_press(PROMPT_MS);
        if (!scan)
            break;
        if (code_of_scan[scan] || name_of_scan[scan][0])
            continue;
        snprintf(name_of_scan[scan], sizeof name_of_scan[scan], "other%d", ++n);
        logf_stick("unprompted key %d: scan %d\n", n, scan);
        snprintf(text, sizeof text, "other %d", scan);
        show(text);
    }
}

static void write_keymap(void)
{
    char buf[8192];
    size_t len = snprintf(buf, sizeof buf,
                          "# dumbfw key map written by the key tester\n"
                          "# scan  humanware-code  name (255: home, the exit key)\n");
    /* A lost routing key shifts every later index, so say so in the file itself. */
    if (events_dropped)
        len += snprintf(buf + len, sizeof buf - len,
                        "# WARNING: key events were lost (%d times); run the key tester again\n",
                        events_dropped);
    if (routing_recorded != cells)
        len += snprintf(buf + len, sizeof buf - len,
                        "# WARNING: %u routing keys recorded for %u cells\n", routing_recorded, cells);
    for (int s = 1; s < 128; s++)
        if (code_of_scan[s] && len < sizeof buf)
            len += snprintf(buf + len, sizeof buf - len, "%d %u %s\n", s, code_of_scan[s],
                            name_of_scan[s]);
        else if (name_of_scan[s][0] && len < sizeof buf)
            len += snprintf(buf + len, sizeof buf - len, "# %d unassigned %s\n", s,
                            name_of_scan[s]);
    if (len > sizeof buf)
        len = sizeof buf;
    unlink(KEYMAP);
    if (append_file(KEYMAP, buf, len))
        logf_stick("writing %s failed: %s\n", KEYMAP, strerror(errno));
}

/* Read-only snapshot of the USB-C switching: TUSB320 registers and PIO A/B state
 * through /dev/mem (requesting the lines would turn them into inputs). */
static void capture_usb_state(const char *label)
{
    logf_stick("--- usb state: %s\n", label);
    for (int bus = 0; bus < 8; bus++) {
        char path[96], target[256];
        snprintf(path, sizeof path, "/sys/class/i2c-dev/i2c-%d/device/of_node", bus);
        ssize_t n = readlink(path, target, sizeof target - 1);
        if (n < 0)
            continue;
        target[n] = 0;
        if (!strstr(target, "i2c@f801c000"))
            continue;
        snprintf(path, sizeof path, "/dev/i2c-%d", bus);
        int fd = open(path, O_RDWR | O_CLOEXEC);
        if (fd < 0 || ioctl(fd, I2C_SLAVE, 0x60)) {
            logf_stick("tusb320: cannot open %s: %s\n", path, strerror(errno));
        } else {
            logf_stick("tusb320 regs 0x00-0x0a:");
            for (int reg = 0; reg <= 10; reg++) {
                union i2c_smbus_data data;
                struct i2c_smbus_ioctl_data a = {I2C_SMBUS_READ, reg, I2C_SMBUS_BYTE_DATA, &data};
                if (ioctl(fd, I2C_SMBUS, &a))
                    logf_stick(" --");
                else
                    logf_stick(" %02x", data.byte);
            }
            logf_stick("\n");
        }
        if (fd >= 0)
            close(fd);
    }
    int mem = open("/dev/mem", O_RDONLY | O_SYNC | O_CLOEXEC);
    volatile uint32_t *pio = mem < 0 ? MAP_FAILED :
        mmap(NULL, 4096, PROT_READ, MAP_SHARED, mem, 0xfffff000);
    if (pio == MAP_FAILED) {
        logf_stick("/dev/mem PIO read failed: %s\n", strerror(errno));
    } else {
        static const struct { const char *name; unsigned int off; } regs[] = {
            {"PSR(gpio)", 0x08}, {"OSR(output)", 0x18}, {"ODSR(out value)", 0x38},
            {"PDSR(pin level)", 0x3c}, {"PUSR(pullup off)", 0x68}, {"PPDSR(pulldown off)", 0x98}};
        for (int bank = 0; bank < 2; bank++)
            for (size_t r = 0; r < sizeof regs / sizeof *regs; r++)
                logf_stick("PIO%c %-20s %08x\n", 'A' + bank, regs[r].name,
                           pio[(0x200 + bank * 0x200 + regs[r].off) / 4]);
        logf_stick("(TUSB320 ID = PA0, IRQ = PB15, usbCtrl = PB1, otgCtrl = PB2 in the stock DT)\n");
        munmap((void *)pio, 4096);
    }
    if (mem >= 0)
        close(mem);
    char buf[4096];
    int fd = open("/sys/kernel/debug/gpio", O_RDONLY | O_CLOEXEC);
    ssize_t n = fd < 0 ? -1 : read(fd, buf, sizeof buf);
    if (n > 0) {
        logf_stick("--- /sys/kernel/debug/gpio\n%.*s", (int)n, buf);
    }
    if (fd >= 0)
        close(fd);
}

int main(void)
{
    if (getpid() != 1)
        return 1;
    log_to("keytest", 0);
    reader_init();
    show("keytest");
    int found = 0;
    for (int i = 0; i < 600 && !found; i++) {
        found = !mount_stick();
        if (!found)
            msleep(50);
    }
    if (!found) {
        say("boot stick not found");
        show("err no usb");
        stop_here();
    }
    logf_stick("\n==== keytest run ====\n");
    capture_usb_state("booted from the stick");

    for (int i = 0; i < 100 && keypad < 0; i++) {
        keypad = open_keypad();
        if (keypad < 0)
            msleep(50);
    }
    if (keypad < 0) {
        show("err no keypad");
        say("keypad not found");
    } else {
        /* Dot 8 first: it is the only known key, and it skips prompts afterwards. */
        char text[32];
        show("press dot8");
        int scan = next_press(60000);
        if (scan) {
            assign(scan, 9, "dot8");
            dot8_scan = scan;
            snprintf(text, sizeof text, "dot8 %d", scan);
            show_for(text, 800);
        }
        if (scan != DOT8_SCAN)
            logf_stick("dot 8 is scan %d, leaven documents %d\n", scan, DOT8_SCAN);
        show_for("dot8 skips a key", 2500);
        flush_log();
        for (size_t i = 0; i < N_PROMPTS; i++)
            if (prompts[i].code != 9) {
                ask(&prompts[i]);
                flush_log();
            }
        ask_routing();
        flush_log();
        free_run();
        write_keymap();
        logf_stick("prompts skipped with dot 8: %d\n", skipped_with_dot8);
        if (events_dropped || routing_recorded != cells)
            show_for("warning see log", 4000);
    }
    size_t len;
    const char *text = log_text(&len);
    logf_stick("--- keytest messages\n%.*s", (int)len, text);
    flush_log();
    dump_kernel_log(LOG);
    umount(STICK);
    sync();
    show("done remove usb");
    while (any_usb_disk())
        msleep(200);
    show("rebooting");
    reboot(RB_AUTOBOOT);
    stop_here();
}
