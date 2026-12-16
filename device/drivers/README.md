# Reader drivers

From leaven (LibreBraille/leaven, commit `88e2275837e646a3b12d2003575b722e59cfedcc`,
`src/recovery/`), maintained here with dumbfw's changes: raw scan codes and the interrupt
in `braille_keypad.c`, `cells_off`, which also turns the cells' 5 V off unless a stick is in, in `braille_display.c`.

- `*.c`, `*.h`, `Makefile`: GPL-2.0-only (SPDX headers).
- `hardware.md`: MIT, leaven's license in `third_party/leaven/LICENSE`.
