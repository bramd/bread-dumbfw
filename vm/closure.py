"""Prints the shared libraries (paths inside ROOT) that the given ARM ELF files
need, recursively, including the dynamic loader.

Usage: closure.py ROOT ELF...
"""
import os
import subprocess
import sys

root = sys.argv[1]
LIBDIRS = ['/usr/lib/arm-linux-gnueabihf', '/lib/arm-linux-gnueabihf', '/usr/lib', '/lib']


def dynamic(path):
    out = subprocess.run(['arm-linux-gnueabihf-readelf', '-d', '-l', path],
                         capture_output=True, text=True, check=True).stdout
    needed = [line.split('[', 1)[1].split(']', 1)[0] for line in out.splitlines()
              if '(NEEDED)' in line]
    interp = [line.split(':', 1)[1].strip(' ]') for line in out.splitlines()
              if 'Requesting program interpreter' in line]
    return needed, interp


def find(name):
    for d in LIBDIRS:
        p = root + d + '/' + name
        if os.path.exists(p):
            return p
    sys.exit(f'missing library {name}')


seen = set()
todo = list(sys.argv[2:])
while todo:
    path = todo.pop()
    needed, interp = dynamic(path)
    for name in needed:
        lib = find(name)
        if lib not in seen:
            seen.add(lib)
            todo.append(lib)
    for i in interp:
        seen.add(root + i)
for lib in sorted(seen):
    print(lib)
