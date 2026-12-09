/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef BREAD_REBOOT_PROTOCOL_H
#define BREAD_REBOOT_PROTOCOL_H

/* Bootloader handoff value; never a flash write or controller command. */
#define BREAD_RESTART_MARKER 0x57acbde2U

static inline int bread_reboot_address_valid(unsigned long address,
                                           unsigned long linux_ram_end)
{
    /* The bootloader excludes its top 4 KiB from Linux on 128/256 MiB boards. */
    return (address == 0x27fff000UL || address == 0x2ffff000UL)
        && address == linux_ram_end;
}

#endif
