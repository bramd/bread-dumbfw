/* SPDX-License-Identifier: GPL-2.0-only */
/* Independently implemented from observed interface facts; see hardware.md. */
#ifndef BREAD_HARDWARE_PROTOCOL_H
#define BREAD_HARDWARE_PROTOCOL_H

static inline unsigned char bread_wire_cell(unsigned char dots)
{
    return 0x55 ^ (((dots & 1) << 3) | ((dots & 2) << 1) |
                  ((dots & 4) >> 1) | ((dots & 8) << 4) |
                  ((dots & 16) << 2) | (dots & 32) |
                  ((dots & 64) >> 6) | ((dots & 128) >> 3));
}

/* kind 0: HV513, kind 1: HV509. Leftmost cell is shifted last. */
static inline int bread_frame(const unsigned char *src, unsigned int length,
                             unsigned int cells, unsigned int kind,
                             unsigned char *dst, unsigned int capacity)
{
    unsigned int i, stride = kind + 1;
    if ((cells != 20 && cells != 40) || length > cells || kind > 1 ||
        capacity < cells * stride)
        return -1;
    for (i = 0; i < cells * stride; i++)
        dst[i] = 0;
    for (i = 0; i < cells; i++)
        dst[(cells - i) * stride - 1] = bread_wire_cell(i < length ? src[i] : 0);
    return cells * stride;
}

/* Only physical confirmation keys are needed in this recovery environment. */
static inline unsigned int bread_confirm_code(unsigned int model,
                                               unsigned int scan)
{
    if ((model == 0 && scan == 38) || (model == 2 && scan == 48))
        return 504; /* KEY_BRL_DOT8 */
    if (model == 1 && scan == 95)
        return 28;  /* KEY_ENTER */
    return 0;
}

static inline unsigned int bread_event_code(unsigned int model, unsigned int scan)
{
    unsigned int code;
    if (model > 2 || !scan || scan > 127)
        return 0;
    code = bread_confirm_code(model, scan);
    return code ? code : 240; /* KEY_UNKNOWN: another physical key cancels. */
}

/* Bus callbacks return zero on a complete transfer, negative on any error.
 * No events read here may reach input_report_key: they predate opening the gate.
 * The bound also rejects a controller whose FIFO never empties. */
static inline int bread_discard_pending(unsigned int version, void *context,
                                       int (*count)(void *),
                                       int (*read_fifo)(void *, unsigned char *, unsigned int),
                                       int (*reset_fifo)(void *))
{
    unsigned int round;
    unsigned char discarded[16];
    if (version > 4)
        return reset_fifo(context) < 0 ? -1 : 0;
    for (round = 0; round < 16; round++) {
        int pending = count(context);
        if (pending < 0 || pending > 255)
            return -1;
        if (!pending)
            return 0;
        if (read_fifo(context, discarded, pending < 16 ? pending : 16) < 0)
            return -1;
    }
    return -1;
}
#endif
