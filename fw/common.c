// SPDX-License-Identifier: MIT
#define _GNU_SOURCE
#include "common.h"
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/klog.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

unsigned int cells = 20;
static char logbuf[32768];
static size_t loglen;
static const char *log_tag = "dumbfw";
static int log_stderr;

double now(void)
{
    struct timespec t;
    clock_gettime(CLOCK_BOOTTIME, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

void msleep(long ms)
{
    struct timespec t = {ms / 1000, (ms % 1000) * 1000000L};
    while (nanosleep(&t, &t) && errno == EINTR) {}
}

void log_to(const char *tag, int also_stderr)
{
    log_tag = tag;
    log_stderr = also_stderr;
}

/* Goes to a buffer saved on the stick, and to the kernel log for a serial console. */
void say(const char *fmt, ...)
{
    char line[512];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    if (n < 0)
        return;
    if ((size_t)n >= sizeof line)
        n = sizeof line - 1;
    char stamp[24];
    int s = snprintf(stamp, sizeof stamp, "[%8.3f] ", now());
    if (loglen + s + n + 1 < sizeof logbuf) {
        memcpy(logbuf + loglen, stamp, s);
        memcpy(logbuf + loglen + s, line, n);
        loglen += s + n;
        logbuf[loglen++] = '\n';
    }
    int fd = open("/dev/kmsg", O_WRONLY | O_CLOEXEC);
    if (fd >= 0) {
        dprintf(fd, "%s: %s\n", log_tag, line);
        close(fd);
    }
    if (log_stderr)
        fprintf(stderr, "%s: %s\n", log_tag, line);
}

const char *log_text(size_t *len)
{
    *len = loglen;
    return logbuf;
}

int write_file(const char *path, const char *text)
{
    int fd = open(path, O_WRONLY | O_CLOEXEC);
    if (fd < 0)
        return -1;
    ssize_t n = write(fd, text, strlen(text));
    close(fd);
    return n == (ssize_t)strlen(text) ? 0 : -1;
}

int read_file(const char *path, char *buf, size_t size)
{
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0)
        return -1;
    ssize_t n = read(fd, buf, size - 1);
    close(fd);
    if (n < 0)
        return -1;
    buf[n] = 0;
    buf[strcspn(buf, "\n")] = 0;
    return 0;
}

/* North American Computer Braille, lower case only. Bit 0 is dot 1. */
unsigned char nabcc(char c)
{
    static const unsigned char letters[26] = {
        0x01, 0x03, 0x09, 0x19, 0x11, 0x0b, 0x1b, 0x13, 0x0a, 0x1a, 0x05, 0x07, 0x0d,
        0x1d, 0x15, 0x0f, 0x1f, 0x17, 0x0e, 0x1e, 0x25, 0x27, 0x3a, 0x2d, 0x3d, 0x35};
    static const unsigned char digits[10] = {
        0x34, 0x02, 0x06, 0x12, 0x32, 0x22, 0x16, 0x36, 0x26, 0x14};
    if (c >= 'A' && c <= 'Z')
        c += 'a' - 'A';
    if (c >= 'a' && c <= 'z')
        return letters[c - 'a'];
    if (c >= '0' && c <= '9')
        return digits[c - '0'];
    switch (c) {
    case ' ': return 0;
    case '.': return 0x28;
    case '-': return 0x24;
    default: return 0x3f;
    }
}

/* Pads with blanks so shorter text fully replaces what was shown before. */
int show(const char *text)
{
    unsigned char dots[40] = {0};
    unsigned int n = cells < sizeof dots ? cells : sizeof dots;
    for (unsigned int i = 0; text[i] && i < n; i++)
        dots[i] = nabcc(text[i]);
    int fd = open("/dev/brailledisplay", O_WRONLY | O_CLOEXEC);
    if (fd < 0)
        return -1;
    ssize_t r = write(fd, dots, n);
    close(fd);
    return r == (ssize_t)n ? 0 : -1;
}

/* Runs a helper and captures its stdout; 0 only on exit status 0. */
int run(char *out, size_t size, char *const argv[])
{
    int p[2];
    if (pipe2(p, O_CLOEXEC))
        return -1;
    pid_t pid = fork();
    if (pid < 0) {
        close(p[0]);
        close(p[1]);
        return -1;
    }
    if (pid == 0) {
        dup2(p[1], 1);
        execv(argv[0], argv);
        _exit(127);
    }
    close(p[1]);
    size_t len = 0;
    ssize_t n;
    char discard[256];
    while ((n = read(p[0], len + 1 < size ? out + len : discard,
                     len + 1 < size ? size - 1 - len : sizeof discard)) > 0)
        if (len + 1 < size)
            len += n;
    close(p[0]);
    out[len] = 0;
    while (len && out[len - 1] == '\n')
        out[--len] = 0;
    int status;
    while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {}
    return WIFEXITED(status) && WEXITSTATUS(status) == 0 ? 0 : -1;
}

/* Same contract as leaven's clear-bootinprod: only 0 or 1 is expected, and the
 * value is read back after writing. */
int set_bootinprod(const char *value)
{
    char cur[64], ignored[256];
    char *get[] = {"/usr/sbin/fw_printenv", "-n", "bootinprod", NULL};
    char *set[] = {"/usr/sbin/fw_setenv", "bootinprod", (char *)value, NULL};
    if (run(cur, sizeof cur, get)) {
        say("fw_printenv bootinprod failed");
        return -1;
    }
    if (strcmp(cur, "0") && strcmp(cur, "1")) {
        say("unexpected bootinprod=%s; left unchanged", cur);
        return -1;
    }
    if (!strcmp(cur, value))
        return 0;
    if (run(ignored, sizeof ignored, set)) {
        say("fw_setenv bootinprod %s failed", value);
        return -1;
    }
    sync();
    if (run(cur, sizeof cur, get) || strcmp(cur, value)) {
        say("bootinprod did not change to %s", value);
        return -1;
    }
    return 0;
}

/* PID 1 duties on the reader: mounts, cells on, and bootinprod cleared so the next
 * power-on boots stock. Failures are logged; the caller carries on. */
void reader_init(void)
{
    mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
    mount("proc", "/proc", "proc", 0, NULL);
    mount("sysfs", "/sys", "sysfs", 0, NULL);
    mount("tmpfs", "/run", "tmpfs", MS_NOSUID | MS_NODEV, "size=1m");
    mount("tmpfs", "/tmp", "tmpfs", MS_NOSUID | MS_NODEV, "size=4m");
    mount("configfs", "/sys/kernel/config", "configfs", 0, NULL);
    mount("debugfs", "/sys/kernel/debug", "debugfs", 0, NULL);
    say("init started");

    char type[32], text[64];
    char *model[] = {"/usr/sbin/bread-model", "--cell-type", NULL};
    if (run(type, sizeof type, model))
        say("bread-model --cell-type failed; display stays off");
    else if (write_file(DISPLAY_DEV "cells_model", type))
        say("could not set cells_model=%s", type);
    if (!read_file(DISPLAY_DEV "nb_cells", text, sizeof text))
        cells = (unsigned)atoi(text) == 40 ? 40 : 20;
    show("boot");
    say("cells on (type %s, %u cells)", type, cells);

    for (int i = 0; i < 1000 && access("/dev/mmcblk0", F_OK); i++)
        msleep(10);
    if (set_bootinprod("0")) {
        show("err env");
        say("bootinprod NOT cleared: the next power-on may boot the stick again");
        msleep(3000);
    }
    if (read_file("/sys/bus/platform/devices/reboot-marker/ready", text, sizeof text) ||
        strcmp(text, "1"))
        say("reboot marker not ready: a restart may power the reader off instead");
}

/* Mounts the first vfat USB disk carrying the leaven activation marker. */
int mount_stick(void)
{
    char node[32];
    for (char d = 'a'; d <= 'h'; d++)
        for (int part = 0; part <= 4; part++) {
            if (part)
                snprintf(node, sizeof node, "/dev/sd%c%d", d, part);
            else
                snprintf(node, sizeof node, "/dev/sd%c", d);
            if (access(node, F_OK))
                continue;
            if (mount(node, STICK, "vfat", MS_NOSUID | MS_NODEV | MS_NOEXEC, ""))
                continue;
            if (!access(STICK "/" MARKER, F_OK))
                return 0;
            umount(STICK);
        }
    return -1;
}

int any_usb_disk(void)
{
    char node[16];
    for (char d = 'a'; d <= 'h'; d++) {
        snprintf(node, sizeof node, "/dev/sd%c", d);
        if (!access(node, F_OK))
            return 1;
    }
    return 0;
}

int open_keypad(void)
{
    FILE *f = fopen("/proc/bus/input/devices", "re");
    if (!f)
        return -1;
    char line[256];
    int match = 0, event = -1;
    while (fgets(line, sizeof line, f)) {
        if (line[0] == '\n')
            match = 0;
        else if (!strncmp(line, "N: Name=\"" KEYPAD_NAME "\"", 9 + strlen(KEYPAD_NAME) + 1))
            match = 1;
        else if (match && !strncmp(line, "H: Handlers=", 12)) {
            char *e = strstr(line, "event");
            if (e)
                event = atoi(e + 5);
            break;
        }
    }
    fclose(f);
    if (event < 0)
        return -1;
    snprintf(line, sizeof line, "/dev/input/event%d", event);
    return open(line, O_RDONLY | O_CLOEXEC | O_NONBLOCK);
}

int append_file(const char *path, const char *text, size_t len)
{
    int fd = open(path, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0644);
    if (fd < 0)
        return -1;
    int bad = write(fd, text, len) != (ssize_t)len;
    bad |= fsync(fd);
    bad |= close(fd);
    return bad ? -1 : 0;
}

void dump_kernel_log(const char *path)
{
    int size = klogctl(10, NULL, 0); /* SYSLOG_ACTION_SIZE_BUFFER */
    char *kbuf = size > 0 ? malloc(size) : NULL;
    if (!kbuf)
        return;
    int n = klogctl(3, kbuf, size); /* SYSLOG_ACTION_READ_ALL */
    if (n > 0) {
        append_file(path, "--- dmesg\n", 10);
        append_file(path, kbuf, n);
    }
    free(kbuf);
}

void stop_here(void)
{
    for (;;)
        pause();
}
