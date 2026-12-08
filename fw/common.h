// SPDX-License-Identifier: MIT
/* Helpers shared by the dumb firmware and the key tester. */
#ifndef DUMBFW_COMMON_H
#define DUMBFW_COMMON_H
#include <stddef.h>

#define STICK "/mnt"
#define MARKER "boottoprod.cca106dead404bcdbfa2092c5c89ffda"
#define DISPLAY_DEV "/sys/class/misc/brailledisplay/device/"
#define KEYPAD_NAME "stm32hw-keypad"

extern unsigned int cells;

double now(void);
void msleep(long ms);
void log_to(const char *tag, int also_stderr);
void say(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
const char *log_text(size_t *len);
int write_file(const char *path, const char *text);
int read_file(const char *path, char *buf, size_t size);
unsigned char nabcc(char c);
int show(const char *text);
int run(char *out, size_t size, char *const argv[]);
int set_bootinprod(const char *value);
void reader_init(void);
int mount_stick(void);
int any_usb_disk(void);
int open_keypad(void);
int append_file(const char *path, const char *text, size_t len);
void dump_kernel_log(const char *path);
void stop_here(void) __attribute__((noreturn));

#endif
