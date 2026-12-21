/* SPDX-License-Identifier: GPL-2.0-only */
/* Read-only EEPROM identification. Never issues I2C writes or changes flags. */
#include <stdio.h>
#include <stdint.h>
#include <string.h>

static uint32_t le32(const unsigned char *p)
{
    return (uint32_t)p[0] | (uint32_t)p[1] << 8 |
           (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}

static int valid(const unsigned char *data)
{
    uint32_t crc = 0xffffffffU;
    unsigned int i, bit, expected;
    if (le32(data) != 0xbeadcafeU || data[4] != 0 ||
        data[7] < 1 || data[7] > 7)
        return 0;
    expected = data[7] == 2 || data[7] == 4 || data[7] == 6 ? 40 : 20;
    if (data[5] != expected)
        return 0;
    for (i = 0; i < 60; i++) {
        crc ^= data[i];
        for (bit = 0; bit < 8; bit++)
            crc = (crc >> 1) ^ ((crc & 1) ? 0xedb88320U : 0);
    }
    return crc == le32(data + 60);
}

static int bootloader_cell_type(const char *path)
{
    char command[4097], *token;
    size_t size;
    int extra, bad, kind = -1;
    FILE *file = fopen(path, "rb");
    if (!file)
        return -1;
    size = fread(command, 1, sizeof(command) - 1, file);
    extra = fgetc(file);
    bad = ferror(file) || extra != EOF || memchr(command, '\0', size) != NULL;
    if (fclose(file))
        bad = 1;
    if (bad)
        return -1;
    command[size] = '\0';
    /* Accept simple complete tokens only, never quoted or split values. */
    if (strchr(command, '"') || strchr(command, '\''))
        return -1;
    for (token = strtok(command, " \t\r\n\v\f"); token;
         token = strtok(NULL, " \t\r\n\v\f")) {
        if (strlen(token) > 255)
            return -1;
        if (strncmp(token, "cells_model=", 12) != 0)
            continue;
        if (kind != -1)
            return -1;
        if (strcmp(token, "cells_model=KGS_HV513") == 0)
            kind = 0;
        else if (strcmp(token, "cells_model=KGS_HV509") == 0)
            kind = 1;
        else
            return -1;
    }
    return kind;
}

int main(int argc, char **argv)
{
    static const char *const names[] = {
        "", "_APHBT20", "_APHQT40", "_HWBT20", "_HWQT40", "_NLSBR20",
        "_HWBI40", "_HWBI20"
    };
    static const char *const controllers[] = { "KGS_HV513", "KGS_HV509" };
    const char *path = NULL, *cmdline = NULL;
    unsigned char data[72];
    int cells = 0, i;
    FILE *file;
    for (i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--cell-type") == 0 && !cells)
            cells = 1;
        else if (strcmp(argv[i], "--cmdline") == 0 && !cmdline &&
                 i + 1 < argc && argv[i + 1][0] && argv[i + 1][0] != '-')
            cmdline = argv[++i];
        else if (argv[i][0] != '-' && !path)
            path = argv[i];
        else {
            fputs("usage: bread-model [--cell-type] [--cmdline PATH] [EEPROM_PATH]\n", stderr);
            return 2;
        }
    }
    file = fopen(path ? path : "/sys/bus/nvmem/devices/0-00500/nvmem", "rb");
    if (!file && !path)
        file = fopen("/sys/bus/i2c/devices/0-0050/eeprom", "rb");
    if (!file) {
        perror("bread-model: EEPROM");
        return 1;
    }
    i = fread(data, 1, sizeof(data), file) == sizeof(data);
    if (fclose(file) || !i || !valid(data)) {
        fputs("bread-model: invalid or unsupported EEPROM record\n", stderr);
        return 1;
    }
    if (cells) {
        int kind = data[68];
        /* Byte 68 is outside the CRC. Only the legacy unset value may use
         * the supported controller selection passed by the bootloader. */
        if (kind == 255) {
            kind = bootloader_cell_type(cmdline ? cmdline : "/proc/cmdline");
            if (kind < 0) {
                fputs("bread-model: EEPROM controller 0xff requires one supported bootloader cells_model token\n", stderr);
                return 1;
            }
            fprintf(stderr, "bread-model: EEPROM controller 0xff; using bootloader cells_model=%s\n",
                    controllers[kind]);
        } else if (kind > 1) {
            fputs("bread-model: unsupported display controller\n", stderr);
            return 1;
        }
        puts(controllers[kind]);
    } else {
        puts(names[data[7]]);
    }
    return 0;
}
