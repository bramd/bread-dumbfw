// SPDX-License-Identifier: MIT
/* Dumb firmware: makes the reader a USB HID braille display speaking HumanWare's
 * HID protocol, as BRLTTY's "hw" driver and NVDA's brailliantB driver expect it.
 *
 * The HID function is implemented in userspace on FunctionFS, not with the kernel's
 * f_hid: both drivers send cells with a SET_REPORT control request and require an
 * OUT endpoint too, and f_hid (6.6) stalls SET_REPORT when an OUT endpoint exists.
 * FunctionFS also lets us answer GET_REPORT for the capabilities report.
 *
 * As PID 1 on the reader it also does the init duties (see reader_init). Run as a
 * normal program (the QEMU test), it only bridges the gadget. */
#define _GNU_SOURCE
#include "common.h"
#include <dirent.h>
#include <endian.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/gpio.h>
#include <linux/i2c-dev.h>
#include <linux/i2c.h>
#include <linux/input.h>
#include <linux/usb/ch9.h>
#include <linux/usb/functionfs.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <unistd.h>

#define GADGET "/sys/kernel/config/usb_gadget/dumbfw"
#define FFS "/dev/ffs-hid"
#define KEYMAP_BUILTIN "/etc/dumbfw/keymap.txt"
#define KEYMAP_STICK STICK "/dumbfw-keymap.txt"
#define CONF_STICK STICK "/dumbfw.conf"
#define LOG_STICK STICK "/dumbfw-log.txt"

/* HumanWare HID report IDs (BRLTTY brldefs-hw.h, NVDA brailliantB.py). */
enum { REP_CAPS = 1, REP_SETTINGS = 2, REP_CONFIG = 3, REP_KEYS = 4, REP_CELLS = 5,
       REP_KEEP_AWAKE = 6, REP_POWERING_OFF = 7 };
#define KEYS_PAYLOAD 45 /* BRLTTY's fixed pressedKeysReportSize for the BI 40X is 46 */
#define CAPS_SIZE 39

static const struct model {
    const char *eeprom; /* bread-model output */
    uint16_t pid;
    const char *product; /* Bluetooth product names NVDA matches; harmless over USB */
} models[] = {
    {"_HWBI40", 0xc131, "Brailliant BI 40X"},
    {"_HWBI20", 0xc141, "Brailliant BI 20X"},
    {"_APHQT40", 0xc111, "APH Mantis Q40"},
    {"_HWQT40", 0xc111, "APH Mantis Q40"}, /* guess: no known PID of its own */
    {"_APHBT20", 0xc101, "APH Chameleon 20"},
    {"_HWBT20", 0xc121, "Humanware BrailleOne"},
    {"_NLSBR20", 0xce01, "NLS eReader Humanware"},
};

static int is_reader; /* PID 1 on real hardware */
static int display_fd = -1;
static unsigned char keymap[128];
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t keys_changed = PTHREAD_COND_INITIALIZER;
static unsigned char pressed[256]; /* scans held, by HumanWare key code (two space bars share 10) */
#define HOME_CODE 255 /* not a HumanWare key: Home is our exit and never reaches the host */
static int home_down;
static double home_since;
static int keys_dirty, host_owns_cells;
static unsigned char cellbuf[40];
static unsigned char report_desc[128];
static size_t report_desc_len;

static void write_cells(const unsigned char *dots, unsigned int n)
{
    if (display_fd >= 0 && write(display_fd, dots, n) != (ssize_t)n)
        say("display write failed: %s", strerror(errno));
}

static void status(const char *text)
{
    pthread_mutex_lock(&lock);
    if (!host_owns_cells)
        show(text);
    pthread_mutex_unlock(&lock);
    say("status: %s", text);
}

/* Lines: "<scan> <humanware code> [name]", code 255 for Home. Unknown scans are
 * reported once and dropped. */
static int load_keymap(const char *path)
{
    FILE *f = fopen(path, "re");
    if (!f)
        return -1;
    memset(keymap, 0, sizeof keymap);
    char line[128];
    int n = 0;
    while (fgets(line, sizeof line, f)) {
        unsigned int scan, code;
        if (line[0] == '#' || sscanf(line, "%u %u", &scan, &code) != 2)
            continue;
        if (scan && scan < 128 && code && code < 256) {
            keymap[scan] = code;
            n++;
        }
    }
    fclose(f);
    say("keymap %s: %d keys", path, n);
    return 0;
}

static void build_report_desc(void)
{
    const unsigned char d[] = {
        0x05, 0x93,       /* Usage Page (0x93): NVDA matches the X models on this page */
        0x09, 0x01,       /* Usage (1) */
        0xa1, 0x01,       /* Collection (Application) */
        0x15, 0x00,       /*   Logical Minimum (0) */
        0x26, 0xff, 0x00, /*   Logical Maximum (255) */
        0x75, 0x08,       /*   Report Size (8) */
        0x85, REP_CAPS, 0x09, 0x01, 0x95, CAPS_SIZE - 1, 0xb1, 0x02,   /* Feature */
        0x85, REP_SETTINGS, 0x09, 0x02, 0x95, 0x01, 0xb1, 0x02,        /* Feature */
        0x85, REP_CONFIG, 0x09, 0x03, 0x95, 0x07, 0xb1, 0x02,          /* Feature */
        0x85, REP_KEYS, 0x09, 0x04, 0x95, KEYS_PAYLOAD, 0x81, 0x02,    /* Input */
        /* Output: module, offset, count, cells. Drivers take the cell count from
         * this report's size (ID byte included) minus 4. */
        0x85, REP_CELLS, 0x09, 0x05, 0x95, (unsigned char)(3 + cells), 0x91, 0x02,
        /* BRLTTY sends keep-awake with SET_REPORT(Output), so declare it as one. */
        0x85, REP_KEEP_AWAKE, 0x09, 0x06, 0x95, 0x01, 0x91, 0x02,
        0x85, REP_POWERING_OFF, 0x09, 0x07, 0x95, 0x01, 0x81, 0x02,    /* Input */
        0xc0,
    };
    memcpy(report_desc, d, sizeof d);
    report_desc_len = sizeof d;
}

/* Field layout from BRLTTY's HW_CapabilitiesReport; version digits are ASCII. */
static size_t caps_report(unsigned char *r)
{
    memset(r, 0, CAPS_SIZE);
    r[0] = REP_CAPS;
    memcpy(r + 1, "EN", 2);
    memcpy(r + 3, "0001", 4);
    memcpy(r + 7, "DUMBFW0000000001", 16);
    r[24] = cells;
    return CAPS_SIZE;
}

static size_t keys_report(unsigned char *r)
{
    size_t n = 1;
    memset(r, 0, 1 + KEYS_PAYLOAD);
    r[0] = REP_KEYS;
    for (int code = 1; code < 256 && n < KEYS_PAYLOAD; code++)
        if (pressed[code])
            r[n++] = code;
    return 1 + KEYS_PAYLOAD;
}

static void handle_output(const unsigned char *r, size_t len)
{
    if (len < 1)
        return;
    if (r[0] == REP_CELLS && len >= 4) {
        unsigned int offset = r[2], count = r[3];
        if (offset >= cells)
            return;
        if (count > cells - offset)
            count = cells - offset;
        if (count > len - 4)
            count = len - 4;
        pthread_mutex_lock(&lock);
        memcpy(cellbuf + offset, r + 4, count);
        host_owns_cells = 1;
        write_cells(cellbuf, cells);
        pthread_mutex_unlock(&lock);
    } else if (r[0] != REP_KEEP_AWAKE) {
        say("ignored output report %u (%zu bytes)", r[0], len);
    }
}

struct hid_class_desc {
    uint8_t bLength, bDescriptorType;
    uint16_t bcdHID;
    uint8_t bCountryCode, bNumDescriptors, bReportType;
    uint16_t wReportLength;
} __attribute__((packed));

struct speed_descs {
    struct usb_interface_descriptor intf;
    struct hid_class_desc hid;
    struct usb_endpoint_descriptor_no_audio in, out;
} __attribute__((packed));

static void fill_speed(struct speed_descs *s, uint8_t interval)
{
    s->intf = (struct usb_interface_descriptor){
        .bLength = sizeof s->intf, .bDescriptorType = USB_DT_INTERFACE,
        .bNumEndpoints = 2, .bInterfaceClass = USB_CLASS_HID, .iInterface = 1};
    s->hid = (struct hid_class_desc){
        .bLength = sizeof s->hid, .bDescriptorType = 0x21, .bcdHID = htole16(0x0111),
        .bNumDescriptors = 1, .bReportType = 0x22,
        .wReportLength = htole16(report_desc_len)};
    /* BRLTTY checks for IN endpoint 1 and OUT endpoint 2 on interface 0. The UDC
     * assigns the numbers; these are requests that match atmel_usba's ep order. */
    s->in = (struct usb_endpoint_descriptor_no_audio){
        .bLength = sizeof s->in, .bDescriptorType = USB_DT_ENDPOINT,
        .bEndpointAddress = 1 | USB_DIR_IN, .bmAttributes = USB_ENDPOINT_XFER_INT,
        .wMaxPacketSize = htole16(64), .bInterval = interval};
    s->out = s->in;
    s->out.bEndpointAddress = 2 | USB_DIR_OUT;
}

static int write_ffs_descriptors(int ep0)
{
    struct {
        struct usb_functionfs_descs_head_v2 head;
        uint32_t fs_count, hs_count;
        struct speed_descs fs, hs;
    } __attribute__((packed)) d;
    memset(&d, 0, sizeof d);
    d.head.magic = htole32(FUNCTIONFS_DESCRIPTORS_MAGIC_V2);
    d.head.length = htole32(sizeof d);
    d.head.flags = htole32(FUNCTIONFS_HAS_FS_DESC | FUNCTIONFS_HAS_HS_DESC);
    d.fs_count = d.hs_count = htole32(4);
    fill_speed(&d.fs, 1); /* 1 ms */
    fill_speed(&d.hs, 4); /* 2^(4-1) * 125 us = 1 ms */
    struct {
        struct usb_functionfs_strings_head head;
        uint16_t lang;
        char str[sizeof "HID Braille"];
    } __attribute__((packed)) s = {
        .head = {.magic = htole32(FUNCTIONFS_STRINGS_MAGIC), .length = htole32(sizeof s),
                 .str_count = htole32(1), .lang_count = htole32(1)},
        .lang = htole16(0x0409), .str = "HID Braille"};
    if (write(ep0, &d, sizeof d) != sizeof d || write(ep0, &s, sizeof s) != sizeof s) {
        say("FunctionFS descriptors rejected: %s", strerror(errno));
        return -1;
    }
    return 0;
}

static int put(const char *dir, const char *name, const char *value)
{
    char path[256];
    snprintf(path, sizeof path, "%s/%s", dir, name);
    if (write_file(path, value)) {
        say("cannot write %s: %s", path, strerror(errno));
        return -1;
    }
    return 0;
}

static int setup_gadget(const struct model *m, int *ep0_out)
{
    char hex[16];
    mkdir(GADGET, 0755);
    mkdir(GADGET "/strings/0x409", 0755);
    mkdir(GADGET "/configs/c.1", 0755);
    mkdir(GADGET "/configs/c.1/strings/0x409", 0755);
    mkdir(GADGET "/functions/ffs.hid", 0755);
    snprintf(hex, sizeof hex, "0x%04x", m->pid);
    if (put(GADGET, "idVendor", "0x1c71") || put(GADGET, "idProduct", hex) ||
        put(GADGET, "bcdDevice", "0x0100") || put(GADGET, "bcdUSB", "0x0200") ||
        put(GADGET "/strings/0x409", "manufacturer", "Humanware") ||
        put(GADGET "/strings/0x409", "product", m->product) ||
        put(GADGET "/strings/0x409", "serialnumber", "DUMBFW0000000001") ||
        put(GADGET "/configs/c.1", "MaxPower", "500") ||
        put(GADGET "/configs/c.1/strings/0x409", "configuration", "HID"))
        return -1;
    if (symlink(GADGET "/functions/ffs.hid", GADGET "/configs/c.1/ffs.hid") && errno != EEXIST) {
        say("cannot link function: %s", strerror(errno));
        return -1;
    }
    mkdir(FFS, 0755);
    if (mount("hid", FFS, "functionfs", 0, NULL) && errno != EBUSY) {
        say("cannot mount functionfs: %s", strerror(errno));
        return -1;
    }
    int ep0 = open(FFS "/ep0", O_RDWR | O_CLOEXEC);
    if (ep0 < 0 || write_ffs_descriptors(ep0))
        return -1;
    DIR *d = opendir("/sys/class/udc");
    struct dirent *e;
    char udc[256] = "";
    while (d && (e = readdir(d)))
        if (e->d_name[0] != '.') {
            snprintf(udc, sizeof udc, "%s", e->d_name);
            break;
        }
    if (d)
        closedir(d);
    if (!*udc || put(GADGET, "UDC", udc)) {
        say("no USB device controller to bind");
        return -1;
    }
    say("gadget %04x:%04x \"%s\" bound to %s", 0x1c71, m->pid, m->product, udc);
    *ep0_out = ep0;
    return 0;
}

static void ep0_reply(int ep0, const struct usb_ctrlrequest *c, const void *data, size_t len)
{
    size_t max = le16toh(c->wLength);
    if (write(ep0, data, len < max ? len : max) < 0)
        say("ep0 reply failed: %s", strerror(errno));
}

/* FunctionFS stalls when the data stage is driven the wrong way. */
static void ep0_stall(int ep0, const struct usb_ctrlrequest *c)
{
    char dummy;
    if (c->bRequestType & USB_DIR_IN)
        (void)!read(ep0, &dummy, 0);
    else
        (void)!write(ep0, &dummy, 0);
}

static void handle_setup(int ep0, const struct usb_ctrlrequest *c)
{
    unsigned int value = le16toh(c->wValue), len = le16toh(c->wLength);
    unsigned char buf[256];
    switch (c->bRequestType << 8 | c->bRequest) {
    case (USB_DIR_IN | USB_RECIP_INTERFACE) << 8 | USB_REQ_GET_DESCRIPTOR:
        if (value >> 8 == 0x22) {
            ep0_reply(ep0, c, report_desc, report_desc_len);
            return;
        }
        break;
    case (USB_DIR_IN | USB_TYPE_CLASS | USB_RECIP_INTERFACE) << 8 | 0x01: /* GET_REPORT */
        if (value == (3 << 8 | REP_CAPS)) {
            ep0_reply(ep0, c, buf, caps_report(buf));
            return;
        }
        if (value == (1 << 8 | REP_KEYS)) {
            pthread_mutex_lock(&lock);
            size_t n = keys_report(buf);
            pthread_mutex_unlock(&lock);
            ep0_reply(ep0, c, buf, n);
            return;
        }
        say("GET_REPORT 0x%04x not supported", value);
        break;
    case (USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE) << 8 | 0x09: /* SET_REPORT */
        if (len <= sizeof buf) {
            ssize_t n = read(ep0, buf, len);
            if (n > 0)
                handle_output(buf, n);
            return;
        }
        break;
    case (USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE) << 8 | 0x0a: /* SET_IDLE */
    case (USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE) << 8 | 0x0b: /* SET_PROTOCOL */
        (void)!read(ep0, buf, 0);
        return;
    }
    ep0_stall(ep0, c);
}

static void *out_thread(void *arg)
{
    (void)arg;
    int fd = open(FFS "/ep2", O_RDWR | O_CLOEXEC);
    unsigned char buf[64];
    for (;;) {
        ssize_t n = fd < 0 ? -1 : read(fd, buf, sizeof buf);
        if (n > 0)
            handle_output(buf, n);
        else
            msleep(100); /* endpoint not enabled: host not configured yet */
    }
    return NULL;
}

/* Sends the latest key state whenever it changes. Writes block until the host
 * polls, so they live here and not in the main loop. */
static void *in_thread(void *arg)
{
    (void)arg;
    int fd = open(FFS "/ep1", O_RDWR | O_CLOEXEC);
    unsigned char r[1 + KEYS_PAYLOAD];
    for (;;) {
        pthread_mutex_lock(&lock);
        while (!keys_dirty)
            pthread_cond_wait(&keys_changed, &lock);
        keys_dirty = 0;
        size_t n = keys_report(r);
        pthread_mutex_unlock(&lock);
        if (fd < 0 || write(fd, r, n) != (ssize_t)n) {
            msleep(100);
            pthread_mutex_lock(&lock);
            keys_dirty = 1; /* retry once the host is there */
            pthread_mutex_unlock(&lock);
        }
    }
    return NULL;
}

static void handle_scan(unsigned int raw)
{
    static unsigned char reported[128];
    static unsigned char scan_down[128];
    unsigned int scan = raw & 0x7f, down = !!(raw & 0x80);
    unsigned int code = keymap[scan];
    if (!code) {
        if (!reported[scan]++)
            say("unmapped scan code %u", scan);
        return;
    }
    if (scan_down[scan] == down)
        return;
    scan_down[scan] = down;
    if (code == HOME_CODE) {
        home_down = down;
        home_since = now();
        return;
    }
    pthread_mutex_lock(&lock);
    if (down ? pressed[code]++ == 0 : --pressed[code] == 0) {
        keys_dirty = 1;
        pthread_cond_signal(&keys_changed);
    }
    pthread_mutex_unlock(&lock);
}

/* TUSB320 USB-C controller (I2C2, 0x60): register 9 bits 7:6 say which side we are. */
static int tusb_fd = -1;

static void tusb_open(void)
{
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
        tusb_fd = open(path, O_RDWR | O_CLOEXEC);
        if (tusb_fd >= 0 && ioctl(tusb_fd, I2C_SLAVE, 0x60)) {
            close(tusb_fd);
            tusb_fd = -1;
        }
        return;
    }
}

static int tusb_attached(void)
{
    if (tusb_fd < 0)
        return -1;
    union i2c_smbus_data data;
    struct i2c_smbus_ioctl_data args = {I2C_SMBUS_READ, 9, I2C_SMBUS_BYTE_DATA, &data};
    if (ioctl(tusb_fd, I2C_SMBUS, &args))
        return -1;
    return data.byte >> 6 & 3;
}

/* Opt-in USB-C switch lines from dumbfw.conf: "usb_device_gpio <chip label> <line> <0|1>".
 * Applied only once the TUSB320 reports that a host (PC) is attached. Off by default:
 * the polarity of the reader's switch lines is not known yet. */
struct mux_line { char chip[32]; unsigned int line, value; };
static struct mux_line mux[4];
static int n_mux, mux_applied;

static void load_conf(const char *path)
{
    FILE *f = fopen(path, "re");
    if (!f)
        return;
    char line[160];
    while (fgets(line, sizeof line, f) && n_mux < 4) {
        struct mux_line *m = &mux[n_mux];
        if (sscanf(line, "usb_device_gpio %31s %u %u", m->chip, &m->line, &m->value) == 3 &&
            m->value <= 1) {
            say("config: usb_device_gpio %s %u %u", m->chip, m->line, m->value);
            n_mux++;
        }
    }
    fclose(f);
}

static void apply_mux(void)
{
    for (int i = 0; i < n_mux; i++) {
        int done = 0;
        for (int c = 0; c < 16 && !done; c++) {
            char path[32];
            snprintf(path, sizeof path, "/dev/gpiochip%d", c);
            int fd = open(path, O_RDWR | O_CLOEXEC);
            if (fd < 0)
                continue;
            struct gpiochip_info info;
            if (!ioctl(fd, GPIO_GET_CHIPINFO_IOCTL, &info) && !strcmp(info.label, mux[i].chip)) {
                struct gpio_v2_line_request req;
                memset(&req, 0, sizeof req);
                req.offsets[0] = mux[i].line;
                req.num_lines = 1;
                snprintf(req.consumer, sizeof req.consumer, "dumbfw");
                req.config.flags = GPIO_V2_LINE_FLAG_OUTPUT;
                req.config.num_attrs = 1;
                req.config.attrs[0].attr.id = GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES;
                req.config.attrs[0].attr.values = mux[i].value;
                req.config.attrs[0].mask = 1;
                /* The request fd stays open, so the line keeps its value. */
                done = !ioctl(fd, GPIO_V2_GET_LINE_IOCTL, &req);
            }
            close(fd);
        }
        say("usb_device_gpio %s %u = %u: %s", mux[i].chip, mux[i].line, mux[i].value,
            done ? "set" : "FAILED");
    }
}

static const struct model *pick_model(const char *forced)
{
    char name[32] = "";
    if (forced)
        snprintf(name, sizeof name, "%s", forced);
    else {
        char *argv[] = {"/usr/sbin/bread-model", NULL};
        if (run(name, sizeof name, argv))
            say("bread-model failed; choosing the model by cell count");
    }
    for (size_t i = 0; i < sizeof models / sizeof *models; i++)
        if (!strcmp(name, models[i].eeprom))
            return &models[i];
    return &models[cells == 40 ? 0 : 1];
}

static void save_stick_log(void)
{
    size_t len;
    const char *text = log_text(&len);
    append_file(LOG_STICK, "\n==== dumbfw boot ====\n", 23);
    append_file(LOG_STICK, text, len);
    dump_kernel_log(LOG_STICK);
}

int main(int argc, char **argv)
{
    const char *keymap_path = KEYMAP_BUILTIN, *forced_model = NULL;
    is_reader = getpid() == 1;
    log_to("dumbfw", !is_reader);
    for (int i = 1; i + 1 < argc; i += 2) {
        if (!strcmp(argv[i], "--keymap"))
            keymap_path = argv[i + 1];
        else if (!strcmp(argv[i], "--model"))
            forced_model = argv[i + 1];
    }
    if (is_reader)
        reader_init();
    char text[64];
    if (!read_file(DISPLAY_DEV "nb_cells", text, sizeof text))
        cells = (unsigned)atoi(text) == 40 ? 40 : 20;
    display_fd = open("/dev/brailledisplay", O_WRONLY | O_CLOEXEC);

    /* All stick I/O happens before the gadget is bound, so nothing on the USB side
     * changes while the stick is mounted. The boot-time tests saw the stick mounted
     * 1.9-4.3 s after init starts. */
    int have_stick = 0;
    if (is_reader) {
        // shortcut: waits up to 15 s for a stick; a dual-boot from eMMC needs its own source for the key map.
        for (int i = 0; i < 300 && !have_stick; i++) {
            have_stick = !mount_stick();
            if (!have_stick)
                msleep(50);
        }
        if (have_stick) {
            if (!access(KEYMAP_STICK, F_OK))
                keymap_path = KEYMAP_STICK;
            load_conf(CONF_STICK);
        } else {
            say("no stick with the leaven marker: built-in key map, no log saved");
        }
    }
    if (load_keymap(keymap_path))
        say("no keymap at %s: keys are not reported", keymap_path);
    build_report_desc();
    const struct model *m = pick_model(forced_model);
    if (have_stick) {
        save_stick_log();
        umount(STICK);
        sync();
    }

    int ep0 = -1;
    if (setup_gadget(m, &ep0)) {
        status("err usb");
        stop_here();
    }
    pthread_t t;
    pthread_create(&t, NULL, out_thread, NULL);
    pthread_create(&t, NULL, in_thread, NULL);
    if (is_reader)
        tusb_open();
    status(have_stick ? "ready unplug usb" : "ready");

    int keypad = -1, last_attach = -2, confirm_down = 0;
    double confirm_since = 0, last_poll = 0;
    for (;;) {
        struct pollfd p[2] = {{ep0, POLLIN, 0}, {keypad, POLLIN, 0}};
        poll(p, 2, 250);
        if (p[0].revents & POLLIN) {
            struct usb_functionfs_event ev[4];
            ssize_t n = read(ep0, ev, sizeof ev);
            for (ssize_t i = 0; n > 0 && i < n / (ssize_t)sizeof *ev; i++) {
                switch (ev[i].type) {
                case FUNCTIONFS_SETUP:
                    handle_setup(ep0, &ev[i].u.setup);
                    break;
                case FUNCTIONFS_ENABLE:
                    status("usb connected");
                    pthread_mutex_lock(&lock);
                    keys_dirty = 1; /* host sees the current state, even if empty */
                    pthread_cond_signal(&keys_changed);
                    pthread_mutex_unlock(&lock);
                    break;
                case FUNCTIONFS_DISABLE:
                    pthread_mutex_lock(&lock);
                    host_owns_cells = 0;
                    pthread_mutex_unlock(&lock);
                    status("usb disconnected");
                    break;
                }
            }
        }
        if (keypad >= 0 && p[1].revents & (POLLERR | POLLHUP)) {
            close(keypad);
            keypad = -1;
        }
        if (keypad >= 0 && p[1].revents & POLLIN) {
            struct input_event ev[16];
            ssize_t n = read(keypad, ev, sizeof ev);
            for (ssize_t i = 0; n > 0 && i < n / (ssize_t)sizeof *ev; i++) {
                if (ev[i].type == EV_MSC && ev[i].code == MSC_SCAN)
                    handle_scan(ev[i].value);
                /* leaven's own mapping of the confirm key, independent of our key map */
                if (ev[i].type == EV_KEY && (ev[i].code == KEY_BRL_DOT8 || ev[i].code == KEY_ENTER)) {
                    confirm_down = ev[i].value != 0;
                    confirm_since = now();
                }
            }
        }
        /* Exit: hold Home for 2 s to reboot to stock, as Home returns to the stock menu.
         * Dot 8 (Enter on QWERTY models) held 5 s also works without a key map. */
        if (is_reader && ((home_down && now() - home_since >= 2) ||
                          (confirm_down && now() - confirm_since >= 5))) {
            pthread_mutex_lock(&lock);
            host_owns_cells = 0;
            pthread_mutex_unlock(&lock);
            status("rebooting");
            sync();
            reboot(RB_AUTOBOOT);
        }
        if (now() - last_poll < 1)
            continue;
        last_poll = now();
        if (keypad < 0 && (keypad = open_keypad()) >= 0)
            say("keypad opened");
        if (is_reader) {
            int a = tusb_attached();
            if (a != last_attach) {
                say("TUSB320 attached state %d (0 none, 1 we are host, 2 we are device)", a);
                if (last_attach != -2 && a >= 0) {
                    static const char *const text[] = {
                        "nothing attached", "usb device attached", "usb host attached",
                        "usb accessory"};
                    status(text[a]);
                }
                last_attach = a;
                if (a == 2 && n_mux && !mux_applied) {
                    apply_mux();
                    mux_applied = 1;
                }
            }
        }
    }
}
