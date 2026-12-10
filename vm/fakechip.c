// SPDX-License-Identifier: MIT
/* Simulated 88W8997 for the Bluetooth tester's VM test: its serial port as a pty
 * (linked to /dev/ttyS1), with the boot loader first and Bluetooth after a firmware load
 * over serial, or over SDIO (vm/fake_sdio.h). Power comes from a gpio-sim line. Like the
 * real chip it is deaf at the wrong speed, and it makes a few errors on purpose. Once
 * visible, a simulated phone connects, pairs, and asks for services. When the file CRASH
 * appears, the running chip is deaf until its power has been off.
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
#define CRASH "/tmp/fakechip-crash"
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
static unsigned char packet[2048];
static unsigned packet_len;
static unsigned char name[248];
static bool loopback, phone, pairing;
static unsigned phone_cid; /* the kernel's end of the service discovery channel */
#define HANDLE 1
#define PHONE_CID 0x40
static const unsigned char someone[6] = {1, 2, 3, 4, 5, 6};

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
    loopback = phone = pairing = false;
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

/* An L2CAP packet from the phone. */
static void phone_sends(unsigned cid, const void *data, unsigned len)
{
    unsigned char p[300] = {2, HANDLE, 0x20, len + 4, (len + 4) >> 8, len, len >> 8, cid, cid >> 8};
    memcpy(p + 9, data, len);
    transmit(p, len + 9);
}

static void phone_signals(unsigned char code, unsigned char ident, const void *data, unsigned len)
{
    unsigned char p[260] = {code, ident, len, len >> 8};
    memcpy(p + 4, data, len);
    phone_sends(1, p, len + 4);
}

/* What the kernel sends to the phone: p is an L2CAP packet. */
static void phone_gets(const unsigned char *p, unsigned len)
{
    /* Service search for HID, all attributes. */
    static const unsigned char sdp[] = {6, 0, 1, 0, 15, 0x35, 3, 0x19, 0x11, 0x24, 0xff, 0xff,
                                        0x35, 5, 0x0a, 0, 0, 0xff, 0xff, 0};
    unsigned cid = p[2] | p[3] << 8;
    const unsigned char *s = p + 4, *d = p + 8;
    if (cid == PHONE_CID) {
        say("service answer of %u bytes, kind %u", len - 4, s[0]);
        return;
    }
    if (cid != 1 || len < 8)
        return;
    unsigned n = s[2] | s[3] << 8;
    switch (s[0]) {
    case 0x03: /* connection response */
        if (!(d[4] | d[5]))
            phone_cid = d[0] | d[1] << 8;
        break;
    case 0x04: /* configuration request: agreed, and ours */
        phone_signals(0x05, s[1], (unsigned char[]){phone_cid, phone_cid >> 8, 0, 0, 0, 0}, 6);
        phone_signals(0x04, 9, (unsigned char[]){phone_cid, phone_cid >> 8, 0, 0}, 4);
        break;
    case 0x05:
        phone_sends(phone_cid, sdp, sizeof sdp);
        break;
    case 0x08: /* echo */
        phone_signals(0x09, s[1], d, n);
        break;
    case 0x0a: /* information: no features; only the signalling channel */
        phone_signals(0x0b, s[1], (unsigned char[12]){d[0], 0, 0, 0, d[0] == 3 ? 2 : 0}, d[0] == 3 ? 12 : 8);
        break;
    }
}

static void acl_data(const unsigned char *p, unsigned len)
{
    if (loopback) {
        transmit(p, len);
        return;
    }
    event(0x13, (unsigned char[]){1, HANDLE, 0, 1, 0}, 5); /* buffer free */
    if (phone && len >= 9)
        phone_gets(p + 5, len - 5);
}

static void hci_command(unsigned opcode, const unsigned char *p, unsigned len)
{
    static const unsigned char zeros[64];
    static const unsigned char features[8] = {0xff, 0xfe, 0x8f, 0xfe, 0xdb, 0xff, 0x7b, 0x87};
    unsigned char e[256] = {0};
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
    case 0x0406:
        command_status(opcode, 0);
        event(0x05, (unsigned char[]){0, HANDLE, 0, 0x16}, 4);
        phone = false;
        break;
    case 0x0409: /* accept */
        command_status(opcode, 0);
        event(0x03, (unsigned char[]){0, HANDLE, 0, 1, 2, 3, 4, 5, 6, 1, 0}, 11);
        phone = true;
        break;
    case 0x0419: /* the phone's name; then it starts pairing */
        command_status(opcode, 0);
        memcpy(e + 1, someone, 6);
        memcpy(e + 7, "secret phone", 12);
        event(0x07, e, 255);
        if (pairing)
            break;
        pairing = true;
        event(0x32, (unsigned char[]){1, 2, 3, 4, 5, 6, 1, 0, 2}, 9);
        event(0x31, someone, 6);
        break;
    case 0x041b:
        command_status(opcode, 0);
        e[1] = HANDLE;
        memcpy(e + 3, features, 8);
        event(0x0b, e, 11);
        break;
    case 0x041c: /* more of the phone's features: simple pairing and secure connections */
        command_status(opcode, 0);
        event(0x23, (unsigned char[]){0, HANDLE, 0, 1, 2, 9, 0, 0, 0, 0, 0, 0, 0}, 13);
        break;
    case 0x042b:
        say("pairing, io capability %u", p[6]);
        complete(opcode, someone, 6);
        event(0x33, (unsigned char[]){1, 2, 3, 4, 5, 6, 0x40, 0xe2, 1, 0}, 10);
        break;
    case 0x042c: /* confirmed: paired, encrypted, and the phone asks for services */
        complete(opcode, someone, 6);
        event(0x36, (unsigned char[]){0, 1, 2, 3, 4, 5, 6}, 7);
        memcpy(e, someone, 6);
        memset(e + 6, 0x77, 16);
        e[22] = 7;
        event(0x18, e, 23);
        event(0x08, (unsigned char[]){0, HANDLE, 0, 2}, 4);
        phone_signals(0x02, 1, (unsigned char[]){1, 0, PHONE_CID, 0}, 4);
        break;
    case 0x0c2d:
        complete(opcode, (unsigned char[]){HANDLE, 0, 4}, 3);
        break;
    case 0x1405:
        complete(opcode, (unsigned char[]){HANDLE, 0, (unsigned char)-42}, 3);
        break;
    case 0x1408:
        complete(opcode, (unsigned char[]){HANDLE, 0, 16}, 3);
        break;
    case 0x1802: /* loopback: a connection with itself */
        loopback = p[0];
        complete(opcode, zeros, 0);
        if (loopback)
            event(0x03, (unsigned char[]){0, HANDLE, 0, 0, 0, 0, 0, 0, 0, 1, 0}, 11);
        break;
    case 0x0c13:
        memcpy(name, p, len < sizeof name ? len : sizeof name);
        complete(opcode, zeros, 0);
        break;
    case 0x0c14:
        complete(opcode, name, sizeof name);
        break;
    case 0x0c1a: /* connectable: the phone connects */
        complete(opcode, zeros, 0);
        if (p[0] & 2 && !phone)
            event(0x04, (unsigned char[]){1, 2, 3, 4, 5, 6, 0x0c, 2, 0x5a, 1}, 10);
        break;
    case 0x1002: { /* as the real chip with Laird's firmware */
        static const unsigned char commands[64] = {
            0xff, 0xff, 0xff, 0x03, 0xce, 0xff, 0xef, 0xff, 0xff, 0xff, 0xef, 0x1f, 0xf2, 0x0f,
            0xe8, 0xfe, 0x3f, 0xf7, 0x8f, 0xff, 0x1c, 0x00, 0x04, 0x00, 0x61, 0xf7, 0xff, 0xff,
            0x7f, 0xfe, 0x23, 0xf5, 0xff, 0xff, 0xff, 0xff, 0x01, 0x00, 0x00, 0x00, 0x00, 0x08};
        complete(opcode, commands, sizeof commands);
        break;
    }
    case 0x1001:
        complete(opcode, (unsigned char[]){9, 0x21, 0x43, 9, 72, 0, 0x34, 0x12}, 8);
        break;
    case 0x1003:
        complete(opcode, features, 8);
        break;
    case 0x1004: { /* more features, as the real chip */
        unsigned char r[10] = {p[0], 2};
        if (!p[0])
            memcpy(r + 2, features, 8);
        if (p[0] == 2)
            memcpy(r + 2, "\x75\x0b", 2);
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
    if (!packet_len && b != 1 && b != 2) {
        say("BAD: byte %02x outside a packet", b);
        return;
    }
    packet[packet_len++] = b;
    if (packet[0] == 2) {
        unsigned len = packet_len < 5 ? sizeof packet : 5u + (packet[3] | packet[4] << 8);
        if (packet_len == len || packet_len == sizeof packet) {
            packet_len = 0;
            acl_data(packet, len);
        }
    } else if (packet_len >= 4 && packet_len == 4u + packet[3]) {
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
    bool crashed = false;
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
            crashed = false;
            say("power off");
        } else if (power && state == OFF) {
            say("power on");
            usleep(20000);
            start_boot(false);
        }
        if (state == BOOT && pieces == 0 && sdio_running())
            start_bluetooth(B3000000, "sdio");
        if (state == RUN && !unlink(CRASH)) {
            crashed = true;
            say("crashed");
        }
        if (crashed || host_speed() != speed)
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
