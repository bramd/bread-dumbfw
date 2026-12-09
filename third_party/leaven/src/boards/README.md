# Recovery board sources

These small board descriptions are maintained against upstream Linux's
`microchip/sama5d3.dtsi`. They are original source, licensed GPL-2.0-or-later.
Factual pin assignments, addresses, oscillator frequency, memory size, and cell
counts were checked against device trees extracted from the inspected firmware.
No vendor DTB or decompiled vendor source is a build input.

Recovery enables eMMC, USB host storage, the read-only EEPROM interface, the
independent keypad driver, and the independent SPI display driver. Ethernet,
wireless, Bluetooth, controller firmware updates, and NAND are omitted. Recovery
includes PWM piezo support and ALSA speaker drivers; speaker output still needs
reader testing. See [audio support](../../docs/hardware.md#audio).
Only eMMC controller zero is enabled, giving a stable mmcblk0 numbering. The
bootloader's existing PMIC setup is retained through a fixed 3.3V supply
description; recovery does not program the PMIC.

BR20 has 20 cells; QT40 and BI40 have 40. Recovery validates EEPROM before
selecting a controller. An unset controller byte (0xff) requires one explicit
supported `cells_model` boot argument. The device trees do not guess a type.
PC7 enables USB host output; PC9 supplies the shared USB/display 5 V rail.
The fixed regulator keeps that rail on from boot, independently of the display.
PE22 gates display high voltage and stays off until a validated first write;
PC25 is the manual latch/chip-select. The keypad is on I2C2 address 8; EEPROM
is on I2C0 address 0x50. Internal root/profile/data partitions are supplied by
the bootloader's `blkdevparts` argument, so command-line partition support is
required as well as the FAT boot partitions' MBR support.

These descriptions have been compiled with upstream Linux. Boot, keypad and
display operation have been tested on BR20 (NLS eReader) and QT40 (Mantis Q40).
BI40 and other BR20-family readers remain untested. Electrical timing and speaker
output need checks on each hardware revision.
