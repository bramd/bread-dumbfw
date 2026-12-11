/* SPDX-License-Identifier: GPL-2.0-only */
/* Simulated SDIO side of an 88W8997 in its boot loader, for device/radio/radio.c in the
 * VM test. Takes a firmware image block by block, as the chip asks for it, and reports
 * one checksum error on the way. vm/fakechip.c resets it through FAKE_RESET. */
#include <linux/delay.h>
#include <linux/string.h>
#include <linux/types.h>
#include <asm/unaligned.h>

#define FAKE_RESET 0xfffff

/* No chip on the bus; or one whose data transfers never end. */
static bool fake_absent, fake_hang;
module_param_named(absent, fake_absent, bool, 0444);
module_param_named(hang, fake_hang, bool, 0444);

struct fake_host {
	u32 actual_clock;
	struct { u32 clock, bus_width; } ios;
};
struct fake_card {
	u32 sdio_funcs;
	struct fake_host *host;
};
struct sdio_func {
	u16 vendor, device;
	struct fake_card *card;
};

static struct fake_host fake_host = { .actual_clock = 33000000, .ios = { .bus_width = 2 } };
static struct fake_card fake_card = { .sdio_funcs = 2, .host = &fake_host };
static struct sdio_func fake_func = { .vendor = 0x02df, .device = 0x9141, .card = &fake_card };

static u8 fake_regs[256];
static u32 fake_want = 16, fake_chunks;
static bool fake_payload, fake_done, fake_bad, fake_erred;

static void sdio_claim_host(struct sdio_func *f) { }
static void sdio_release_host(struct sdio_func *f) { }

static u8 sdio_readb(struct sdio_func *f, u32 addr, int *err)
{
	*err = addr > 0xff ? -EIO : 0;
	if (*err)
		return 0xff;
	switch (addr) {
	case 0x5c: return fake_bad ? 0 : 0x09;		/* I/O ready, ready for a block */
	case 0xf8: return (fake_want & 0xff) | fake_erred;
	case 0xf9: return fake_want >> 8;
	case 0xe8: return fake_done ? 0xdc : 0;
	case 0xe9: return fake_done ? 0xfe : 0;
	}
	return fake_regs[addr];
}

static void sdio_writeb(struct sdio_func *f, u8 value, u32 addr, int *err)
{
	*err = 0;
	if (addr == FAKE_RESET) {
		memset(fake_regs, 0, sizeof(fake_regs));
		fake_want = 16;
		fake_chunks = 0;
		fake_payload = fake_done = fake_bad = fake_erred = false;
	} else if (addr > 0xff) {
		*err = -EIO;
	} else {
		fake_regs[addr] = value;
	}
}

static int sdio_writesb(struct sdio_func *f, u32 addr, void *data, int len)
{
	u32 cmd = get_unaligned_le32(data), size = get_unaligned_le32(data + 8);

	while (fake_hang)
		msleep(1000);
	if (addr != 0x10000 || fake_done || fake_bad || len < fake_want)
		return -EIO;
	if (++fake_chunks == 5 && !fake_erred) {
		fake_erred = true;	/* ask for the same block again */
		return 0;
	}
	fake_erred = false;
	if (fake_payload) {
		fake_payload = false;
		fake_want = 16;
	} else if (cmd == 4) {
		fake_done = true;
	} else if (cmd == 7 || (cmd == 6 && !size)) {
		;	/* headers without a payload in real images */
	} else if (cmd == 1 && size && size <= 2048) {
		fake_payload = true;
		fake_want = size;
	} else {
		fake_bad = true;
	}
	return 0;
}
