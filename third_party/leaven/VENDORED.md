# Vendored from leaven

These files come unchanged from leaven (LibreBraille/leaven, commit
`88e2275837e646a3b12d2003575b722e59cfedcc`), which is no longer reachable.
Only what dumbfw's build uses is kept, under leaven's own paths. dumbfw's changes live in
`device/build.sh` and `device/device.config`, so these files can be diffed against a
future leaven.

| Path | What dumbfw uses it for | License |
|---|---|---|
| `src/recovery/*.c`, `*.h`, `Makefile` | Kernel drivers: braille display, keypad, restart marker, speaker | GPL-2.0-only (SPDX headers) |
| `src/recovery/tools/bread-model.c` | Model from the EEPROM, on the reader image | GPL-2.0-only |
| `src/recovery/hardware.md` | Notes on the hardware behind those drivers | MIT |
| `src/boards/` | Board device trees and the base kernel config | GPL-2.0-or-later (DTs), GPL-2.0-only (config) |
| `tools/ramdisk/` | Packs the reader RAM disk reproducibly | MIT |
| `LICENSE` | leaven's MIT license | |

Trimmed, not byte-identical:
- `sources.lock.json`: only the `linux` and `uboot` entries.
  `scripts/fetch.sh` takes a newer 6.6 kernel than the one pinned there.
- `tools/Cargo.toml` and `tools/Cargo.lock`: the workspace without leaven's `usb-image` tool.
