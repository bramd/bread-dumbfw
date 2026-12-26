# SPDX-License-Identifier: MIT
"""Whether the device trees and the RAM disk have what the firmware uses.

    check.py CHECKOUT RAMDISK.spec MODULES_DIR *.dtb"""
import re
import struct
import subprocess
import sys
from pathlib import Path

top, spec, modules, *dtbs = map(Path, sys.argv[1:])
rust = "\n".join(p.read_text(encoding="utf-8") for p in sorted(top.glob("src/**/*.rs")))
drivers = "\n".join(p.read_text(encoding="utf-8") for p in top.glob("device/*/*.c"))
KEY = {name: int(value, 0) for name, value in re.findall(r"const KEY_(\w+): u16 = (\w+);", rust)}
LABEL = dict(re.findall(r'const (BUTTONS|WAKE)_NAME: &str = "([\w-]+)";', rust))
ACTIVE_LOW, FALLING = 1, 2

POWER, VOLUME_UP, OK = ("POWER", "PA8"), ("VOLUMEUP", "PB14"), ("OK", "PE24")
CABLE, CHARGING, KIND = ("CONNECT", "PA5"), ("BATTERY", "PA4"), ("PROG2", "PA14")
BI40_CHIPS, OTHER_CHIPS = {"rtc@68", "dumbfw-radio", "dumbfw-usbc"}, {"adc@f8018000"}
# Of each model: its cells, its buttons, the lines of its chips, which of those wake it from
# deep sleep, devices the others don't have, and the pin groups it has no use for.
MODELS = {
    "bi40": (40, {POWER, VOLUME_UP}, {("BATTERY", "PB0")}, {"POWER", "BATTERY"}, BI40_CHIPS, set()),
    "br20": (20, {POWER, VOLUME_UP, ("VOLUMEDOWN", "PB15"), OK}, {CABLE, CHARGING, KIND}, {"POWER", "CONNECT"}, OTHER_CHIPS, set()),
    "qt40": (40, {POWER, OK}, {CABLE, CHARGING, KIND}, {"POWER", "CONNECT"}, OTHER_CHIPS, {"codec-data-pins"}),
}


def tree(blob):
    """Path -> properties, as bytes."""
    at, strings = struct.unpack(">2I", blob[8:16])
    nodes, path = {}, []
    while True:
        (token,) = struct.unpack_from(">I", blob, at)
        at += 4
        if token == 1:  # a node begins
            end = blob.index(b"\0", at)
            path.append(blob[at:end].decode())
            nodes["/".join(path) or "/"] = {}
            at = end + 4 & ~3
        elif token == 2:
            path.pop()
        elif token == 3:  # a property
            size, name = struct.unpack_from(">2I", blob, at)
            name = blob[strings + name : blob.index(b"\0", strings + name)].decode()
            nodes["/".join(path) or "/"][name] = blob[at + 8 : at + 8 + size]
            at += 8 + size + 3 & ~3
        elif token == 9:
            return nodes


def cells(value):
    return struct.unpack(f">{len(value) // 4}I", value)


def texts(value):
    return value.decode().rstrip("\0").split("\0")


def check(dtb):
    model = dtb.stem.split("_")[1]
    cell_count, buttons, lines, wakes, chips, unused = MODELS[model]
    nodes = tree(dtb.read_bytes())
    phandles = {cells(p["phandle"])[0]: path for path, p in nodes.items() if "phandle" in p}
    banks = {f"{0xfffff200 + 0x200 * i:x}": f"P{chr(65 + i)}" for i in range(5)}

    def enabled(path):
        parts = path.split("/")
        above = ["/".join(parts[:i]) or "/" for i in range(1, len(parts) + 1)]
        return all(nodes[p].get("status", b"okay\0") == b"okay\0" for p in above)

    def named(name):
        return [path for path in nodes if path.endswith("/" + name) and enabled(path)]

    def pin(phandle, number):
        return banks[phandles[phandle].split("@")[-1]] + str(number)

    def keys(node):
        found = {}
        for path, p in nodes.items():
            if path.startswith(f"/{node}/"):
                code = cells(p["linux,code"])[0]
                chip, number, how = cells(p.get("gpios") or p["interrupts-extended"])
                assert how == (ACTIVE_LOW if "gpios" in p else FALLING), path
                found[code] = pin(chip, number)
                if "wakeup-source" in p:
                    waking.add(code)
        return found

    waking = set()
    codes = lambda wanted: {KEY[name]: where for name, where in wanted}
    assert keys("dumbfw-buttons") == codes(buttons), "buttons"
    gauge = {148: "PA6"}  # not used yet
    assert keys("dumbfw-wake") == codes(lines) | gauge, "lines"
    assert waking == {KEY[name] for name in wakes}, f"woken by {waking}"
    for node, name in (("/dumbfw-buttons", "BUTTONS"), ("/dumbfw-wake", "WAKE")):
        assert enabled(node) and texts(nodes[node]["compatible"]) == ["gpio-keys"] and texts(nodes[node]["label"]) == [LABEL[name]], node
    (display,) = named("display@0")
    assert cells(nodes[display]["cell-count"]) == (cell_count,), "cells"
    assert b"tx\0rx\0" in [nodes[p].get("dma-names") for p in named("spi@f8008000")], "the cells' SPI has no DMA"
    assert any("sama5d3-macb" in p.get("compatible", b"").decode() for p in nodes.values()), "no Ethernet node: deep sleep would only be standby"

    for name in {"reboot-marker", "rtc@fffffeb0", "eeprom@50", *chips, *re.findall(r'"(i2c@[0-9a-f]+)"', rust)}:
        assert named(name), f"no {name}"
    alias = {name: texts(value)[0] for name, value in nodes["/aliases"].items()}
    assert alias["serial1"].endswith("/serial@f001c000") and enabled(alias["serial1"])
    assert model != "bi40" or alias["rtc1"].endswith("/rtc@fffffeb0")

    # Our own devices have a driver, but the port that the firmware binds itself.
    for path, p in nodes.items():
        for name in texts(p.get("compatible", b"")):
            if path != "/" and name.startswith(("dumbfw,", "braille-unlocker,")) and name != "dumbfw,bluetooth-port":
                assert f'"{name}"' in drivers, f"no driver for {name}"

    # A board's list of pin groups replaces that of the file it includes.
    groups = {g for path, p in nodes.items() if enabled(path) for g in cells(p.get("pinctrl-0", b""))}
    users = {}
    for group in groups:
        for bank, number, _, _ in zip(*[iter(cells(nodes[phandles[group]]["atmel,pins"]))] * 4):
            users.setdefault((bank, number), []).append(phandles[group])
    twice = [paths for paths in users.values() if len(paths) > 1]
    assert not twice, f"pins used twice: {twice}"
    ours = {path for path in nodes if re.search(r"/pinctrl@\w+/(dumbfw|dumbfw-radio|recovery)/", path)}
    left = {path.split("/")[-1] for path in ours - {phandles[g] for g in groups}}
    assert left == unused, f"pin groups not used: {left}"


def check_ramdisk():
    has = {line.split()[1] for line in spec.read_text().splitlines() if re.match("(dir|nod|file|slink) ", line)}
    opened = set(re.findall(r'"(/(?:etc/dumbfw|lib/modules|usr/sbin)/[^"]+)"', rust))
    realtek = {f"/lib/firmware/rtl_bt/rtl8723ds_{f}.bin" for f in ("fw", "config")}
    mounts = set(re.findall(r'sys::mount\("\w+", "(/\w+)"', rust))
    assert "/tmp" in mounts
    missing = (opened | realtek | mounts | {"/emmc", "/mnt", "/var/lock", "/etc/fw_env.config"}) - has
    assert not missing, f"not in the RAM disk: {missing}"
    loaded = []
    for module in re.findall(r'"/lib/modules/([\w-]+)\.ko"', rust):
        needs = subprocess.run(["modinfo", "-F", "depends", modules / f"{module}.ko"], check=True, capture_output=True, text=True).stdout
        assert set(filter(None, needs.strip().split(","))) <= set(loaded), f"{module} needs {needs}"
        loaded.append(module)
    assert loaded


assert {dtb.stem.split("_")[1] for dtb in dtbs} == set(MODELS)
for dtb in dtbs:
    try:
        check(dtb)
    except AssertionError as e:
        raise SystemExit(f"{dtb.name}: {e}")
check_ramdisk()
