// SPDX-License-Identifier: MIT
/* Simulated 88W8997 for the Bluetooth tester's VM test: its serial port as a pty
 * (linked to /dev/ttyS1), with the boot loader first and Bluetooth after a firmware load
 * over serial, or over SDIO (vm/fake_sdio.h). Power comes from a gpio-sim line. Like the
 * real chip it is deaf at the wrong speed, and it makes a few errors on purpose.
 * Usage: fakechip POWER_VALUE_FILE [dead] */
#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/ioctl.h>
#include <linux/types.h>
#include <poll.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

struct radio_reg { __u32 addr, value; };
#define RADIO_READ _IOWR('r', 2, struct radio_reg)
#define RADIO_WRITE _IOW('r', 3, struct radio_reg)
#define FAKE_RESET 0xfffff
#define HELPER_PAYLOAD 256 /* the most in a helper block; firmware has larger ones */

enum { OFF, BOOT, RUN } state;
static int port, radio;
static speed_t speed;
static bool dead;

/* Boot loader. */
static unsigned want, got, pieces;
static bool acked, payload, helper, helper_loaded, erred;
static unsigned char piece[4096];
static long long asked_at;

/* Bluetooth. */
static unsigned char packet[512];
static unsigned packet_len;
static unsigned char name[248];

static long long now_ms(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000LL + t.tv_nsec / 1000000;
}

static void say(const char *format, ...)
{
    va_list args;
    va_start(args, format);
    printf("fakechip: ");
    vprintf(format, args);
    printf("\n");
    va_end(args);
    fflush(stdout);
}

static speed_t host_speed(void)
{
    struct termios t;
    return tcgetattr(port, &t) ? 0 : cfgetospeed(&t);
}

static void transmit(const void *data, unsigned len)
{
    if (host_speed() != speed)
        return;
    while (len) {
        ssize_t n = write(port, data, len);
        if (n <= 0)
            return;
        data = (const char *)data + n;
        len -= n;
    }
}

static void ask(unsigned len)
{
    unsigned char m[5] = {0xa5, len, len >> 8, ~len, ~len >> 8};
    transmit(m, sizeof m);
    asked_at = now_ms();
    acked = false;
    got = 0;
}

static void start_boot(bool with_helper)
{
    state = BOOT;
    speed = with_helper ? B3000000 : B115200;
    helper_loaded = with_helper;
    want = 16;
    pieces = 0;
    payload = erred = false;
    helper = !with_helper;
    if (!with_helper)
        transmit("\xaa\x41\x50\xbe\xaf", 5);
    ask(16);
}

static void start_bluetooth(speed_t at, const char *how)
{
    state = RUN;
    speed = at;
    packet_len = 0;
    say("bluetooth runs, loaded over %s", how);
}

static void boot_byte(unsigned char b)
{
    if (!acked) {
        if (b != 0x5a) {
            say("BAD: %02x instead of an ACK", b);
            return;
        }
        acked = true;
        if (want)
            return;
        say("load over serial complete, %u pieces", pieces);
        if (helper) {
            usleep(30000);
            start_boot(true);
        } else {
            start_bluetooth(B115200, helper_loaded ? "serial with helper" : "serial without helper");
        }
        return;
    }
    piece[got++] = b;
    if (got < want)
        return;
    if (++pieces == 4 && !erred) {
        erred = true; /* a checksum error: the same piece again */
        ask(want | 1);
        return;
    }
    if (payload) {
        payload = false;
        want = 16;
    } else {
        unsigned header[4];
        memcpy(header, piece, 16);
        if (header[0] == 1 && header[2] && header[2] <= sizeof piece) {
            helper &= header[2] <= HELPER_PAYLOAD;
            payload = true;
            want = header[2];
        } else if (header[0] == 4) {
            want = 0;
        } else {
            say("BAD: header %x %x %x", header[0], header[1], header[2]);
        }
    }
    ask(want);
}

static void event(unsigned char code, const void *data, unsigned len)
{
    unsigned char e[258] = {4, code, len};
    memcpy(e + 3, data, len);
    transmit(e, len + 3);
}

static void complete(unsigned opcode, const void *data, unsigned len)
{
    unsigned char e[255] = {1, opcode, opcode >> 8, 0};
    memcpy(e + 4, data, len);
    event(0x0e, e, len + 4);
}

static void command_status(unsigned opcode, unsigned char status)
{
    event(0x0f, (unsigned char[]){status, 1, opcode, opcode >> 8}, 4);
}

static void hci_command(unsigned opcode, const unsigned char *p, unsigned len)
{
    static const unsigned char zeros[64];
    static const unsigned char features[8] = {0xff, 0xfe, 0x8f, 0xfe, 0xdb, 0xff, 0x7b, 0x87};
    static const unsigned char someone[6] = {1, 2, 3, 4, 5, 6};
    switch (opcode) {
    case 0x0401: { /* inquiry: two devices, one of them twice */
        unsigned char r[15] = {1, 1, 2, 3, 4, 5, 6, 1, 0, 0, 0, 0, 0, 0, (unsigned char)-70};
        command_status(opcode, 0);
        event(0x22, r, 15);
        r[14] = -50;
        event(0x22, r, 15);
        r[1] = 9;
        event(0x22, r, 15);
        usleep(200000);
        event(0x01, zeros, 1);
        break;
    }
    case 0x0409: { /* accept: connected, then a link key wanted */
        unsigned char c[11] = {0, 1, 0, 1, 2, 3, 4, 5, 6, 1, 0};
        command_status(opcode, 0);
        event(0x03, c, 11);
        event(0x17, someone, 6);
        break;
    }
    case 0x040c:
        complete(opcode, someone, 6);
        transmit("\x02\x01\x20\x03\x00" "abc", 8); /* some data */
        event(0x05, (unsigned char[]){0, 1, 0, 0x13}, 4);
        break;
    case 0x0c13:
        memcpy(name, p, len < sizeof name ? len : sizeof name);
        complete(opcode, zeros, 0);
        break;
    case 0x0c14:
        complete(opcode, name, sizeof name);
        break;
    case 0x0c1a: /* visible: somebody connects */
        complete(opcode, zeros, 0);
        if (p[0] == 3 && !strcmp((char *)name, "BI40X test"))
            event(0x04, (unsigned char[]){1, 2, 3, 4, 5, 6, 0, 0, 0, 1}, 10);
        break;
    case 0x1001:
        complete(opcode, (unsigned char[]){9, 0x21, 0x43, 9, 72, 0, 0x34, 0x12}, 8);
        break;
    case 0x1003:
        complete(opcode, features, 8);
        break;
    case 0x1004: { /* more features: none, two pages */
        unsigned char r[10] = {p[0], 1};
        if (!p[0])
            memcpy(r + 2, features, 8);
        complete(opcode, r, sizeof r);
        break;
    }
    case 0x1005:
        complete(opcode, (unsigned char[]){0xfd, 3, 60, 7, 0, 12, 0}, 7);
        break;
    case 0x1009:
        complete(opcode, (unsigned char[]){0x11, 0x22, 0x33, 0xa4, 0x16, 0x00}, 6);
        break;
    case 0x2002:
        complete(opcode, (unsigned char[]){251, 0, 5}, 3);
        break;
    case 0x200c:
        complete(opcode, zeros, 0);
        if (p[0]) {
            unsigned char r[14] = {2, 1, 0, 0, 7, 7, 7, 7, 7, 7, 1, 0, (unsigned char)-80, 0};
            for (int i = 0; i < 3; i++) {
                r[4] = i;
                event(0x3e, r, 13);
            }
        }
        break;
    case 0xfc09:
        complete(opcode, zeros, 0);
        usleep(20000);
        speed = B3000000;
        say("speed set, %u", p[0] | p[1] << 8 | p[2] << 16);
        break;
    case 0xfc0f:
        complete(opcode, (unsigned char[]){0x99, 0x15, 0x5c, 0x10}, 4);
        break;
    default:
        /* Success and zeros, longer than any answer needs. */
        complete(opcode, zeros, sizeof zeros);
    }
}

static void bluetooth_byte(unsigned char b)
{
    if (!packet_len && b != 1) {
        say("BAD: byte %02x outside a command", b);
        return;
    }
    packet[packet_len++] = b;
    if (packet_len >= 4 && packet_len == 4u + packet[3]) {
        packet_len = 0;
        hci_command(packet[1] | packet[2] << 8, packet + 4, packet[3]);
    }
}

static bool sdio_running(void)
{
    struct radio_reg low = {0xe8, 0}, high = {0xe9, 0};
    return radio >= 0 && !ioctl(radio, RADIO_READ, &low) && !ioctl(radio, RADIO_READ, &high) &&
           low.value == 0xdc && high.value == 0xfe;
}

static bool powered(const char *path)
{
    char v = '0';
    int fd = open(path, O_RDONLY);
    if (fd < 0 || read(fd, &v, 1) != 1)
        say("BAD: cannot read %s", path);
    close(fd);
    return v == '1';
}

int main(int argc, char **argv)
{
    if (argc < 2)
        return 2;
    dead = argc > 2;
    port = posix_openpt(O_RDWR | O_NOCTTY);
    if (port < 0 || grantpt(port) || unlockpt(port)) {
        perror("fakechip: pty");
        return 1;
    }
    char *slave = ptsname(port);
    /* Held open, so the tester closing the port is no hangup. */
    if (open(slave, O_RDWR | O_NOCTTY) < 0 || symlink(slave, "/dev/ttyS1")) {
        perror("fakechip: /dev/ttyS1");
        return 1;
    }
    radio = open("/dev/radio", O_RDONLY);
    say("ready on %s%s", slave, dead ? ", dead" : "");
    for (;;) {
        struct pollfd p = {.fd = port, .events = POLLIN};
        poll(&p, 1, 5);
        unsigned char buf[4096];
        ssize_t n = p.revents & POLLIN ? read(port, buf, sizeof buf) : 0;
        if (dead)
            continue;
        bool power = powered(argv[1]);
        if (!power && state != OFF) {
            struct radio_reg reset = {FAKE_RESET, 0};
            ioctl(radio, RADIO_WRITE, &reset);
            state = OFF;
            say("power off");
        } else if (power && state == OFF) {
            say("power on");
            usleep(20000);
            start_boot(false);
        }
        if (state == BOOT && pieces == 0 && sdio_running())
            start_bluetooth(B3000000, "sdio");
        if (host_speed() != speed)
            continue;
        for (ssize_t i = 0; i < n && state != OFF; i++) {
            if (state == BOOT)
                boot_byte(buf[i]);
            else
                bluetooth_byte(buf[i]);
        }
        if (state == BOOT && !acked && now_ms() - asked_at > 100)
            ask(want | (erred && pieces == 4));
    }
}
