"""Packs a reader RAM disk with leaven's cpio/uImage writer.

Usage: pack.py LEAVEN_DIR WORK_DIR INIT_BINARY KEYMAP OUT_FILE
"""
from dataclasses import replace
from pathlib import Path
import sys

leaven, work, init, keymap, out = map(Path, sys.argv[1:6])
sys.path.insert(0, str(leaven / 'build'))
from image_builder import Entry, make_cpio, make_uimage  # noqa: E402

DIR, FILE, EXE, LINK = 0o40755, 0o100644, 0o100755, 0o120777
entries = [Entry(d, DIR, b'') for d in
           ('dev', 'proc', 'sys', 'run', 'tmp', 'mnt', 'etc', 'etc/dumbfw', 'var', 'var/lock',
            'usr', 'usr/sbin')]
entries += [
    Entry('dev/console', 0o020600, b'', rdevmajor=5, rdevminor=1),
    Entry('dev/null', 0o020666, b'', rdevmajor=1, rdevminor=3),
    Entry('init', EXE, init.read_bytes()),
    Entry('usr/sbin/bread-model', EXE, (work / 'bread-model').read_bytes()),
    Entry('usr/sbin/fw_printenv', EXE, (work / 'fw_printenv').read_bytes()),
    Entry('usr/sbin/fw_setenv', LINK, b'fw_printenv'),
    Entry('etc/dumbfw/keymap.txt', FILE, keymap.read_bytes()),
    # Same redundant environment layout as leaven's recovery image.
    Entry('etc/fw_env.config', FILE,
          b'/dev/mmcblk0 0x2000 0x2000 0x200\n/dev/mmcblk0 0x4000 0x2000 0x200\n'),
]
entries = [replace(e, ino=i + 1) for i, e in enumerate(entries)]
# Uncompressed: the image is small, and the kernel skips a decompression step.
out.write_bytes(make_uimage(make_cpio(entries)))
