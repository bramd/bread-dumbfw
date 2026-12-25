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

/* As leaven maps them. Dot 8 held is the way back to stock where Home is not known. */
static inline unsigned int bread_confirm_code(unsigned int model,
                                               unsigned int scan)
{
    if ((model == 0 && scan == 38) || (model == 2 && scan == 48))
        return 504; /* KEY_BRL_DOT8 */
    if (model == 1 && scan == 95)
        return 28;  /* KEY_ENTER */
    return 0;
}

#endif
