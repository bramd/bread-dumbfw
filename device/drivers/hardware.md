# Recovery hardware interfaces

The drivers and helpers use upstream Linux and the sources in this directory.
See [NOTICE.md](../../NOTICE.md) for their licenses. Vendor firmware and device
trees were used to identify interfaces, not as build inputs.

Recovery boot, keypad, and braille display operation have been tested on NLS
eReader and Mantis Q40. GPIO timing, SPI waveforms, speaker output, and other
hardware revisions still need checks.

The interface details below were recovered from NLS eReader 3.0.1 build 3486:
the recovery kernel, `stm32hw.ko`, and `readEeprom`. You can inspect the same
components from your own reader's firmware with an ARM disassembler.

## Display

The reference DT connects the display to SPI controller `f8008000`, chip 0,
8 MHz, mode 0; PC25 is manually driven chip select, PC9 enables 5 V and PE22
enables 200 V. The new board sources leave PC25 in GPIO mode, outside the
SPI pin group. Upstream spi-atmel does not advertise SPI_NO_CS, so the driver
uses mode 0 and manually drives PC25. Internal controller chip selection has
no pin-mux connection to PC25.

The stock display driver establishes these interface details:

| Operation | Behavior |
| --- | --- |
| Frame layout | HV513 uses one byte per cell and active-low chip select; HV509 uses two bytes per cell and active-high chip select. |
| SPI transfer | Assert GPIO chip select, transmit the complete frame, deassert it. |
| Cell order | Cells shift in reverse order. HV509 places cell data at odd byte offsets, with zero bytes at even offsets. Short writes blank remaining cells. |
| Dot mapping | Input bits 0 through 7 map to wire bits 3, 2, 1, 7, 6, 5, 0, 4. XOR with `0x55` applies the active-low outputs. |
| Enable | Set 5 V high, delay 10 ms, set 200 V high, transmit frame. |
| Shutdown | Transmit blanking data, set 200 V low, delay 10 ms, set 5 V low. |

The new driver exposes `/dev/brailledisplay` and SPI-device attributes reachable
through `/sys/class/misc/brailledisplay/device/`: `nb_cells` is read-only;
`cells_model` accepts exactly `KGS_HV513` or `KGS_HV509`. It starts unconfigured,
with high voltage disabled. PC9's 5 V rail also supplies USB and is kept on by
an always-on, boot-on fixed regulator with explicit active-high polarity.
The original U-Boot board initialization sets PC9 (`5V_EN`) and PC7 (`USB_EN`)
high; its Linux display probe also initializes 5 V high. Display shutdown must
therefore release only its regulator reference, preserving USB power.
Selecting a type sets only the idle chip-select level. The first successful
write enables high voltage. Unknown types and writes longer
than the board's 20 or 40 cells fail. Changing type while powered fails.
SPI errors disable high voltage, wait 10 ms and release the display's 5 V
reference. The shared rail remains on for USB. A failed regulator enable cannot
enable high voltage; cleanup never releases a reference it did not acquire.

`HW_HV509` (EEPROM type 2) remains unsupported. Stock bootloaders fall back to
HV513 for this value, and no type-2 reader has been tested.

## Keypad

The reference DT and module relocations identify I2C controller `f801c000`,
address `0x08`. **Reset is PC1; boot0 is PE23.** The bindings use active-high
descriptors and explicit raw levels.

| Operation | Interface |
| --- | --- |
| Reset | Hold boot0 low; reset high for 10 ms, low for 10 ms, then high for 100 ms. No bootloader mode or firmware upload is needed. |
| Keyboard type | Register 0 high nibble: 0 = 20-cell braille keyboard, 1 = QWERTY, 2 = 40-cell braille keyboard. Other values fail discovery. |
| Firmware version | Register 1. |
| Events | Register 3 gives pending event count. Read register 4 with a combined register-write/repeated-start read, at most 16 bytes. Event bit 7 means pressed; low 7 bits are the scan index. |
| FIFO reset | Controller firmware newer than 4 accepts value 2 in register 2. |
| Scan stop | Controller firmware newer than 5 accepts value 1 in register 2. Any value without bit 0 starts the scan again. |

Only the following scan-to-key facts are retained from the reference keymaps:
20-cell braille scan 38 and 40-cell braille scan 48 are `KEY_BRL_DOT8` (504);
QWERTY scan 95 is `KEY_ENTER` (28). Other nonzero scans become `KEY_UNKNOWN`
(240), allowing the recovery gate to cancel on another key. Scan zero is
reserved and ignored.

The new driver is woken by its interrupt and polls every 20 ms while keys are
in use. It accepts events only after both I2C messages complete. On open it
resets the FIFO for new firmware, or drains and discards pending events for
old firmware with a strict loop bound. Failed or incomplete transfers give no
keys.

Scans of the Mantis, from the table in stock 2.6's driver. The same driver's table for the
20-cell reader matches a real one. In order, in the US layout:

| Scans | Keys |
| --- | --- |
| 1-40 | routing keys |
| 41-54 | Esc, F1 to F12, Delete |
| 55-68 | grave accent, 1 to 0, minus, equals, Backspace |
| 69-82 | Tab, Q to P, both brackets, backslash |
| 83-95 | Caps Lock, A to L, semicolon, apostrophe, Enter |
| 96-107 | left Shift, Z to M, comma, period, slash, right Shift |
| 108-118 | left Ctrl, Fn, Windows, left Alt, Space, right Alt, right Ctrl, left, up, down and right arrow |
| 119-122 | thumb next, right, left, previous |

## EEPROM

The EEPROM record is 72 bytes at
`/sys/bus/nvmem/devices/0-00500/nvmem`. It has little-endian magic `0xbeadcafe`
at offset 0, format version 0 at byte 4, cell count at byte 5, keyboard type at
byte 6, and model at byte 7.

The CRC accumulator at offset 60 covers bytes 0 through 59: reflected CRC-32
polynomial `0xedb88320`, initial value `0xffffffff`, with no final XOR. The
legacy utility replaces string terminators at bytes 23 and 35 before checking;
`src/model.rs` validates the original bytes and rejects malformed records.

The model values are:

| Value | Model | Cells |
| --- | --- | --- |
| 1 | `_APHBT20` | 20 |
| 2 | `_APHQT40` | 40 |
| 3 | `_HWBT20` | 20 |
| 4 | `_HWQT40` | 40 |
| 5 | `_NLSBR20` | 20 |
| 6 | `_HWBI40` | 40 |
| 7 | `_HWBI20` | 20 |

Cell-type byte 68 is 0 = KGS_HV513, 1 = KGS_HV509, 2 = HW_HV509.
**Byte 68 is outside the legacy checksum.** Truncated records,
unsupported versions, bad checksum or magic, unknown models, and inconsistent
cell counts fail. Unknown controller types, including the unresolved HW_HV509
protocol, leave the cells off.

The tested Mantis (firmware 2.6.0 build 5120) has a valid 72-byte EEPROM record
with model 2, 40 cells and controller byte 0xff. Its working bootloader passes
`cells_model=KGS_HV513`. Vendor U-Boot source defaults out-of-range controller
bytes to HV513 and passes its selected type in the boot arguments. Recovery
accepts the legacy unset value 0xff only after the complete EEPROM validation
and only with exactly one supported `cells_model` token in `/proc/cmdline`.
Missing, duplicate, malformed or unsupported selections fail. Explicit EEPROM
types 0/1 retain precedence; explicit HW_HV509 (2) remains unsupported.

`src/model.rs` does this. It tries the nvmem path above, then the upstream at24 EEPROM
attribute `/sys/bus/i2c/devices/0-0050/eeprom`, and never writes.

## Restart handoff

The saved Mantis environment runs `testIsRebooting` after testing the power
button. `isrebooting` succeeds only when the protected-RAM word is `0x57acbde2`;
otherwise startup checks external power and can call `shutdowncmd`. The GPL
bootloader's `hw_pram.c` computes this word at physical RAM end minus 4 KiB,
passes its address as `boot_type_addr`, and clears it after reading. The GPL
stock reset driver implements the same handoff before resetting the CPU.

The independently implemented `reboot_marker.c` maps only four bytes, accepts
exactly one valid argument, checks the known 128/256 MiB board address against
the end of Linux's RAM map, and writes/readbacks the restart value only on
`SYS_RESTART`. Normal halt/power-off does not set it. Its successful binding
publishes a read-only readiness attribute required by recovery init.

## Validation scope

`tests/test_recovery_hardware.py` compiles the actual portable C helpers. It
checks all 256 dot patterns, both frame layouts, reverse cell order, blank
padding, bounds, key mapping and cancellation, stale FIFO draining/reset,
failed transfers during draining, and valid/malformed EEPROM fixtures without
changing their contents. Kernel compilation is a separate check performed by
the upstream source-build pipeline.
