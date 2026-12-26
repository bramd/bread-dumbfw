# Reader drivers

From leaven (LibreBraille/leaven, commit `88e2275837e646a3b12d2003575b722e59cfedcc`,
`src/recovery/`), and changed for dumbfw since. Leaven is no longer online; its
[original files](https://github.com/bramd/bread-dumbfw/tree/fb3ffb9/third_party/leaven) are in our history.

- `*.c`, `*.h`, `Makefile`: GPL-2.0-only (SPDX headers).
- `hardware.md`: MIT, leaven's license (`LICENSE` here).

The kernel's config and the device trees (`../device.config`, `../dts/`) started from the
same leaven commit's `src/boards/`.
