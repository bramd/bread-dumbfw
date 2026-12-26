/* SPDX-License-Identifier: GPL-2.0-only */
/* The drivers' own sums, on the build machine: scripts/check.sh. */
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "drivers/hardware_protocol.h"
#include "drivers/reboot_protocol.h"

/* The one key that the driver itself reports: dot 8, or Enter on the Mantis, by the key maps. */
static void confirm_key(unsigned int model, const char *keymap)
{
    char line[200], name[40];
    unsigned int scan, code, key, found = 0;
    FILE *file = fopen(keymap, "r");

    assert(file);
    while (fgets(line, sizeof(line), file)) {
        if (sscanf(line, "%u %u %39s", &scan, &code, name) != 3)
            continue;
        key = model == 1 ? (strcmp(name, "enter") ? 0 : 28) : (strcmp(name, "dot8") ? 0 : 504);
        assert(bread_confirm_code(model, scan) == key);
        found += key != 0;
    }
    fclose(file);
    assert(found == 1);
}

int main(void)
{
    static const unsigned char wire_bit[8] = { 3, 2, 1, 7, 6, 5, 0, 4 };
    const unsigned char dots[40] = { 0x01, 0x80 };
    unsigned char out[80];
    int i;

    for (i = 0; i < 8; i++)
        assert(bread_wire_cell(1 << i) == (0x55 ^ 1 << wire_bit[i]));

    /* The first cell goes last; those without braille are blank. */
    assert(bread_frame(dots, 2, 20, 0, out, 80) == 20);
    assert(out[19] == 0x5d && out[18] == 0x45);
    for (i = 0; i < 18; i++)
        assert(out[i] == 0x55);
    assert(bread_frame(dots, 20, 20, 0, out, 20) == 20 && bread_frame(dots, 40, 40, 0, out, 40) == 40);
    /* An HV509 gets a zero before each cell. */
    assert(bread_frame(dots, 2, 40, 1, out, 80) == 80);
    assert(out[79] == 0x5d && out[77] == 0x45 && out[1] == 0x55);
    for (i = 0; i < 80; i += 2)
        assert(out[i] == 0);
    assert(bread_frame(dots, 2, 40, 1, out, 79) == -1);
    assert(bread_frame(dots, 21, 20, 0, out, 80) == -1);
    assert(bread_frame(dots, 2, 30, 0, out, 80) == -1);
    assert(bread_frame(dots, 2, 20, 2, out, 80) == -1);

    confirm_key(0, "device/keymap-bi20.txt");
    confirm_key(1, "device/keymap-qt40.txt");
    confirm_key(2, "device/keymap-bi40.txt");

    /* The marker only goes right after Linux's memory, where the bootloader looks. */
    assert(bread_reboot_address_valid(0x27fff000, 0x27fff000));
    assert(bread_reboot_address_valid(0x2ffff000, 0x2ffff000));
    assert(!bread_reboot_address_valid(0x27fff000, 0x2ffff000));
    assert(!bread_reboot_address_valid(0x2ffff000, 0x27fff000));
    assert(!bread_reboot_address_valid(0x28000000, 0x28000000));
    return 0;
}
