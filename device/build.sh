#!/bin/sh
# Builds the reader images into out/flash-dumbfw, -keytest and -bttest. Runs in the
# dumbfw-build container.
set -eu
# A fixed version banner: the same code gives the same kernel.
export KBUILD_BUILD_TIMESTAMP=2026-01-01 KBUILD_BUILD_VERSION=1 KBUILD_BUILD_USER=dumbfw KBUILD_BUILD_HOST=dumbfw
HERE=$(cd "$(dirname "$0")" && pwd)
TOP=$HERE/..
WORK=${WORK:-/work}
OUT=$TOP/out
JOBS=${JOBS:-$(nproc)}
CROSS=arm-linux-gnueabihf-
DTBS="bread-sama5d3_br20 bread-sama5d3_qt40 bread-sama5d3_bi40"
. "$TOP/scripts/fetch.sh"

linux=$(fetch_source linux "$WORK/linux-dev" "$WORK/dev-kernel")
fix_hci_uart "$linux"
drivers=$linux/drivers/misc/braille-unlocker
mkdir -p "$drivers"
# The display, keypad, restart marker and speaker.
cp "$HERE"/drivers/*.c "$HERE"/drivers/*.h "$HERE/drivers/Makefile" "$drivers/"
grep -q braille-unlocker "$linux/drivers/misc/Makefile" || echo 'obj-y += braille-unlocker/' >>"$linux/drivers/misc/Makefile"
cp "$HERE"/dts/* "$linux/arch/arm/boot/dts/microchip/"
# The BI 40X's WiFi/Bluetooth chip.
mkdir -p "$linux/drivers/misc/dumbfw-radio"
cp "$HERE/radio/radio.c" "$linux/drivers/misc/dumbfw-radio/"
echo 'obj-y += radio.o' >"$linux/drivers/misc/dumbfw-radio/Makefile"
grep -q dumbfw-radio "$linux/drivers/misc/Makefile" || echo 'obj-y += dumbfw-radio/' >>"$linux/drivers/misc/Makefile"
# The BI 40X's USB-C chip back to its PORT pin when the watchdog restarts.
mkdir -p "$linux/drivers/misc/dumbfw-usbc"
cp "$HERE/usbc/usbc.c" "$linux/drivers/misc/dumbfw-usbc/"
echo 'obj-y += usbc.o' >"$linux/drivers/misc/dumbfw-usbc/Makefile"
grep -q dumbfw-usbc "$linux/drivers/misc/Makefile" || echo 'obj-y += dumbfw-usbc/' >>"$linux/drivers/misc/Makefile"
kmake="make -C $linux O=$WORK/dev-kernel ARCH=arm CROSS_COMPILE=$CROSS KCFLAGS=-mtune=cortex-a5"
KCONFIG_ALLCONFIG=$HERE/device.config $kmake allnoconfig >/dev/null
for option in KEYBOARD_GPIO SOFT_WATCHDOG KERNEL_LZO RD_LZO CRYPTO_MANAGER_DISABLE_TESTS USB_ATMEL_USBA USB_CONFIGFS_F_FS I2C_CHARDEV GPIO_CDEV DEVMEM DEBUG_FS CMDLINE_EXTEND USB_STORAGE VFAT_FS EXT4_FS RTC_HCTOSYS RTC_INTF_SYSFS RTC_DRV_AT91RM9200 RTC_DRV_DS1307 \
    PM_SLEEP PM_SLEEP_DEBUG ATMEL_PM SRAM BT_BREDR BT_LE BT_HCIUART_H4 BT_HCIUART_RTL BT_RTL FW_LOADER SERIAL_ATMEL CRYPTO_AES MMC_ATMELMCI AT_HDMAC THUMB2_KERNEL AT91_ADC; do
    grep -q "^CONFIG_$option=y" "$WORK/dev-kernel/.config" || { echo "kernel config lost CONFIG_$option" >&2; exit 1; }
done
# Power while in use (device.config's last lines).
for option in PM ATMEL_PM ATMEL_CLOCKSOURCE_TCB NO_HZ_IDLE HIGH_RES_TIMERS; do
    grep -q "^CONFIG_$option=y" "$WORK/dev-kernel/.config" || { echo "kernel config lost CONFIG_$option" >&2; exit 1; }
done
codecs="rl6231 rt5640"
for codec in $codecs; do
    grep -q "^CONFIG_SND_SOC_$(echo $codec | tr a-z A-Z)=m" "$WORK/dev-kernel/.config" || { echo "the $codec codec is not a module" >&2; exit 1; }
done
$kmake -j"$JOBS" zImage modules $(for d in $DTBS; do printf 'microchip/%s.dtb ' "$d"; done) >/dev/null
grep -q sama5d3-macb "$WORK/dev-kernel/arch/arm/boot/dts/microchip/bread-sama5d3_bi40.dtb" || { echo "no Ethernet node: deep sleep would only be standby" >&2; exit 1; }
for d in $DTBS; do
    "$WORK/dev-kernel/scripts/dtc/dtc" -q -I dtb -O dts "$WORK/dev-kernel/arch/arm/boot/dts/microchip/$d.dtb" |
        grep -A20 'spi@f8008000 {' | grep -q 'dma-names = "tx\\0rx"' || { echo "$d: the cells' SPI has no DMA" >&2; exit 1; }
done
for codec in $codecs; do
    ${CROSS}strip --strip-debug -o "$WORK/snd-soc-$codec.ko" "$WORK/dev-kernel/sound/soc/codecs/snd-soc-$codec.ko"
done

uboot=$(fetch_source uboot "$WORK/uboot")
if [ ! -x "$WORK/fw_printenv" ]; then
    make -C "$uboot" CROSS_COMPILE=$CROSS sama5d3_xplained_mmc_defconfig >/dev/null
    make -C "$uboot" CROSS_COMPILE=$CROSS -j"$JOBS" envtools 'HOSTCFLAGS=-O2 -static' 'HOSTLDFLAGS=-static' >/dev/null
    cp "$uboot/tools/env/fw_printenv" "$WORK/fw_printenv"
fi

sh "$TOP/scripts/build-fw.sh"
for program in fw_printenv dumbfw-arm keytest-arm bttest-arm; do
    if ${CROSS}readelf -l "$WORK/$program" | grep -q INTERP; then
        echo "$program is dynamically linked" >&2; exit 1
    fi
    ${CROSS}readelf -h "$WORK/$program" | grep -q 'Machine: *ARM$' || { echo "$program is not an ARM binary" >&2; exit 1; }
done

# Laird's firmware for the BI 40X's Bluetooth chip, downloaded from their own release.
# Ezurio's licence allows distribution for use with their products. NXP's, also in the
# release, only does if a register says so, and that register isn't in there.
laird=summit-60-radio-firmware-sdio-uart-12.103.8.3
archive=$WORK/downloads/$laird.tar.bz2
[ -f "$archive" ] || curl -fsSL -o "$archive" "https://github.com/Ezurio/Sterling-60-Release-Packages/releases/download/LRD-REL-12.103.8.3/$laird.tar.bz2"
echo "0770235c1e6b1cc2c9efab213d49f3aa0c6242536cfa1d4936c81df09f0c2cee  $archive" | sha256sum -c --quiet -
rm -rf "$WORK/laird"
mkdir "$WORK/laird"
tar -xf "$archive" -C "$WORK/laird"

# Realtek's firmware for the BI 20X's and the Mantis's Bluetooth chip, version 0xBAB8_07C7.
realtek=$WORK/downloads/realtek-8731ca92
mkdir -p "$realtek"
for f in rtl_bt/rtl8723ds_fw.bin rtl_bt/rtl8723ds_config.bin LICENSES/LICENCE.rtlwifi-firmware.txt; do
    [ -f "$realtek/${f##*/}" ] || curl -fsSL -o "$realtek/${f##*/}" "https://gitlab.com/kernel-firmware/linux-firmware/-/raw/8731ca921dd587957ab9bf262b74a45e30c119ba/$f"
done
(cd "$realtek" && sha256sum -c --quiet -) <<EOF
455f2616f050a377c6410f5d1b2c83737819b4d2a667288913a1fd7a6102f2ed  rtl8723ds_fw.bin
d327455f8bea779c461aab361eaa73fced3e488a6379a01d080fc883e8810213  rtl8723ds_config.bin
a61351665b4f264f6c631364f85b907d8f8f41f8b369533ef4021765f9f3b62e  LICENCE.rtlwifi-firmware.txt
EOF

for image in dumbfw keytest bttest; do
    dir=$OUT/flash-$image
    rm -rf "$dir"
    mkdir -p "$dir"
    # System.map is only for reading crashes: not in SHA256SUMS, so never installed.
    cp "$WORK/dev-kernel/arch/arm/boot/zImage" "$WORK/dev-kernel/System.map" "$dir/"
    for d in $DTBS; do cp "$WORK/dev-kernel/arch/arm/boot/dts/microchip/$d.dtb" "$dir/"; done
    sed "s|@WORK@|$WORK|g; s|@TOP@|$TOP|g; s|@INIT@|$WORK/$image-arm|g" "$HERE/ramdisk.spec" >"$WORK/$image.spec"
    bluetooth=$WORK/laird/lib/firmware/lrdmwl/88W8997_60_sdio_uart_v5.5.59.5.bin
    case $image in
    dumbfw)
        echo "file /etc/dumbfw/bluetooth.bin $bluetooth 0644 0 0" >>"$WORK/$image.spec"
        echo 'dir /lib/modules 0755 0 0' >>"$WORK/$image.spec"
        for codec in $codecs; do echo "file /lib/modules/snd-soc-$codec.ko $WORK/snd-soc-$codec.ko 0644 0 0" >>"$WORK/$image.spec"; done
        ;;
    bttest) mkdir "$dir/bttest" && cp "$bluetooth" "$dir/bttest/sdio-laird-5.5.59.5.bin" ;;
    esac
    if [ $image != keytest ]; then
        printf 'dir /lib/firmware 0755 0 0\ndir /lib/firmware/rtl_bt 0755 0 0\n' >>"$WORK/$image.spec"
        for f in fw config; do echo "file /lib/firmware/rtl_bt/rtl8723ds_$f.bin $realtek/rtl8723ds_$f.bin 0644 0 0" >>"$WORK/$image.spec"; done
        cp "$realtek/LICENCE.rtlwifi-firmware.txt" "$dir/bluetooth-license-realtek.txt"
        for l in ezurio nxp1; do cp "$WORK/laird/LICENSE.$l" "$dir/bluetooth-license-$l.txt"; done
    fi
    "$WORK/dev-kernel/usr/gen_init_cpio" "$WORK/$image.spec" >"$WORK/$image.cpio"
    python3 -I "$HERE/ramdisk-lzo.py" "$WORK/$image.cpio" "$dir/rootfs.cpio.uboot"
    # The activation marker: the stock firmware reboots into a stick that has it.
    : >"$dir/boottoprod.cca106dead404bcdbfa2092c5c89ffda"
    (cd "$dir" && sha256sum zImage rootfs.cpio.uboot ./*.dtb >SHA256SUMS)
    # The version the reader shows once installed.
    sha256sum "$dir/SHA256SUMS" | cut -c1-8 >"$dir/version.txt"
done
ls -l "$OUT"/flash-*
