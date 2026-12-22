#!/usr/bin/env python3
"""Packs the RAM disk with lzop -9, which the reader's kernel unpacks in half the time of
gzip, in a U-Boot header. Usage: ramdisk-lzo.py rootfs.cpio rootfs.cpio.uboot"""
import struct
import subprocess
import sys
import zlib

cpio = open(sys.argv[1], 'rb').read()
lzo = subprocess.run(['lzop', '-9', '-c'], input=cpio, capture_output=True, check=True).stdout
if subprocess.run(['lzop', '-d', '-c'], input=lzo, capture_output=True, check=True).stdout != cpio:
    sys.exit('lzop round trip differs')
# U-Boot's image header: ARM Linux, a RAM disk, for U-Boot not compressed.
header = bytearray(struct.pack('>7I4B32s', 0x27051956, 0, 0, len(lzo), 0, 0, zlib.crc32(lzo), 5, 2, 3, 0, b'NLS user maint v1 - UNTESTED'))
struct.pack_into('>I', header, 4, zlib.crc32(header))
open(sys.argv[2], 'wb').write(header + lzo)
