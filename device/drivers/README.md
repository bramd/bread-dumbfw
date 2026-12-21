# Reader drivers

From leaven (LibreBraille/leaven, commit `88e2275837e646a3b12d2003575b722e59cfedcc`,
`src/recovery/`), maintained here with dumbfw's changes: raw scan codes and the interrupt
in `braille_keypad.c`; in `braille_display.c` the 5 V kept on for USB, and `cells_off` (1: the
cells off, 2: the 5 V too).

- `*.c`, `*.h`, `Makefile`: GPL-2.0-only (SPDX headers).
- `hardware.md`: MIT, leaven's license (`LICENSE` here).

The kernel's config and the device trees (`../device.config`, `../dts/`) started from the
same commit's `src/boards/`. That commit is no longer reachable.
