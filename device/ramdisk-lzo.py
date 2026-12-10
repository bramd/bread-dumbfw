#!/usr/bin/env python3
"""Repacks leaven's gzip RAM disk image with lzop -9, in place: the reader's kernel
unpacks LZO in half the time. Checks both U-Boot CRCs, and that the LZO unpacks to the
same cpio archive. Usage: ramdisk-lzo.py rootfs.cpio.uboot"""
import gzip
import struct
import subprocess
import sys
import zlib

path = sys.argv[1]
image = open(path, 'rb').read()
header, payload = bytearray(image[:64]), image[64:]
magic, header_crc, _, size, _, _, data_crc = struct.unpack('>7I', header[:28])
check = bytearray(header)
check[4:8] = bytes(4)
if magic != 0x27051956 or zlib.crc32(check) != header_crc or size != len(payload) or zlib.crc32(payload) != data_crc:
    sys.exit(f'{path}: not a valid U-Boot image')
cpio = gzip.decompress(payload)
lzo = bytearray(subprocess.run(['lzop', '-9', '-c'], input=cpio, capture_output=True, check=True).stdout)
# lzop's header holds the file mode and the time even from a pipe: zero them, so the
# image is the same on every build, and redo the header's Adler-32. The layout is in
# lzop's src/lzop.c (version 0x0940 and up, no filter, no extra field).
version, flags = struct.unpack_from('>H', lzo, 9)[0], struct.unpack_from('>I', lzo, 17)[0]
if lzo[:9] != b'\x89LZO\x00\r\n\x1a\n' or version < 0x0940 or flags & 0x1840:
    sys.exit(f'{path}: unexpected lzop header')
name_len = lzo[33]
lzo[21:33] = bytes(12)
struct.pack_into('>I', lzo, 34 + name_len, zlib.adler32(lzo[9:34 + name_len]))
lzo = bytes(lzo)
if subprocess.run(['lzop', '-d', '-c'], input=lzo, capture_output=True, check=True).stdout != cpio:
    sys.exit(f'{path}: lzop round trip differs')
struct.pack_into('>I', header, 12, len(lzo))
struct.pack_into('>I', header, 24, zlib.crc32(lzo))
struct.pack_into('>I', header, 4, 0)
struct.pack_into('>I', header, 4, zlib.crc32(header))
open(path, 'wb').write(bytes(header) + lzo)
