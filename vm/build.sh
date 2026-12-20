#!/bin/sh
# Builds the QEMU test kernel and RAM disk in $WORK. Runs in the dumbfw-build container.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
TOP=$HERE/..
LEAVEN=${LEAVEN:-$TOP/third_party/leaven}
WORK=${WORK:-/work}
JOBS=${JOBS:-$(nproc)}
CROSS=arm-linux-gnueabihf-
. "$TOP/scripts/fetch.sh"

# Kernel: its own tree, so the VM-only patches never reach the reader's kernel.
linux=$(fetch_source linux "$WORK/linux-vm" "$WORK/vm-kernel")
fix_hci_uart "$linux"
fake=$linux/drivers/misc/dumbfw-fake
mkdir -p "$fake"
cp "$HERE/fake_display.c" "$HERE/fake_sdio.h" "$TOP/device/radio/radio.c" "$fake/"
printf 'obj-y += fake_display.o radio.o\nCFLAGS_radio.o := -DRADIO_FAKE\n' >"$fake/Makefile"
grep -q dumbfw-fake "$linux/drivers/misc/Makefile" || echo 'obj-y += dumbfw-fake/' >>"$linux/drivers/misc/Makefile"
# dummy_hcd only offers interrupt endpoints as ep5in/ep10in; the hw driver wants IN 1
# and OUT 2. Let its ep1in and ep2out take interrupt transfers too (VM only).
sed -i '/EP_INFO("ep1in-bulk",/{n;s/USB_EP_CAPS_TYPE_BULK,/TYPE_BULK_OR_INT,/}; /EP_INFO("ep2out-bulk",/{n;s/USB_EP_CAPS_TYPE_BULK,/TYPE_BULK_OR_INT,/}' \
    "$linux/drivers/usb/gadget/udc/dummy_hcd.c"
grep -A1 'EP_INFO("ep1in-bulk"' "$linux/drivers/usb/gadget/udc/dummy_hcd.c" | grep -q TYPE_BULK_OR_INT
kmake="make -C $linux O=$WORK/vm-kernel ARCH=arm CROSS_COMPILE=$CROSS"
KCONFIG_ALLCONFIG=$HERE/vm.config $kmake allnoconfig >/dev/null
for option in ARCH_VIRT USB_XHCI_PCI USB_STORAGE USB_DUMMY_HCD USB_CONFIGFS_F_FS INPUT_UINPUT SERIAL_AMBA_PL011_CONSOLE FUTEX UNIX SND_VIRTIO I6300ESB_WDT VIRTIO_BLK EXT4_FS RTC_HCTOSYS RTC_INTF_SYSFS RTC_DRV_PL031 GPIO_SIM GPIO_CDEV BT_HCIUART_H4 THUMB2_KERNEL; do
    grep -q "^CONFIG_$option=y" "$WORK/vm-kernel/.config" || { echo "VM kernel config lost CONFIG_$option" >&2; exit 1; }
done
$kmake -j"$JOBS" zImage >/dev/null

# Userspace: Debian's armhf BRLTTY, our firmware (Rust) and the test client (C).
sh "$HERE/fetch-brltty.sh" "$WORK/armhf"
A=$WORK/armhf
CFLAGS="-std=gnu11 -O2 -Wall -Wextra -Werror -mcpu=cortex-a5 -mfpu=vfpv3-d16 -mfloat-abi=hard"
sh "$TOP/scripts/build-fw.sh"
${CROSS}gcc $CFLAGS -I"$A/usr/include" -o "$WORK/hidtest" "$HERE/hidtest.c" \
    -L"$A/usr/lib/arm-linux-gnueabihf" -Wl,-rpath-link="$A/usr/lib/arm-linux-gnueabihf" -lbrlapi

${CROSS}gcc $CFLAGS -static -o "$WORK/fakechip" "$HERE/fakechip.c"

R=$WORK/vm-rootfs
rm -rf "$R"
mkdir -p "$R"/bin "$R"/sbin "$R"/usr/bin "$R"/usr/sbin "$R"/usr/lib/arm-linux-gnueabihf "$R"/usr/lib/brltty \
    "$R"/dev "$R"/proc "$R"/sys "$R"/run "$R"/tmp "$R"/mnt "$R"/etc/dumbfw "$R"/var/lib
ln -s usr/lib "$R/lib"
cp "$A/bin/busybox" "$R/bin/busybox"
cp "$A/usr/bin/brltty" "$R/usr/bin/"
cp "$A/usr/lib/brltty/libbrlttybhw.so" "$R/usr/lib/brltty/"
cp -r "$A/etc/brltty" "$R/etc/"
cp "$WORK/dumbfw-arm" "$R/usr/sbin/dumbfw"
cp "$WORK/hidtest" "$WORK/fakechip" "$R/usr/bin/"
cp "$HERE/keymap.txt" "$R/etc/dumbfw/vm-keymap.txt"
# The reader default (BI 40X): the PID 1 scenario must get its map from the stick.
cp "$TOP/device/keymap.txt" "$R/etc/dumbfw/keymap.txt"
cp "$HERE/bread-model.sh" "$R/usr/sbin/bread-model"
chmod 755 "$R/usr/sbin/bread-model"
# Made-up firmware for the simulated Bluetooth chip, in the real layout.
python3 -I - "$R/etc/dumbfw/bluetooth.bin" <<'PY'
import struct, sys
d = struct.pack('<4I', 7, 3, 3, 0)
for n in [2048] * 20 + [300]:
    d += struct.pack('<4I', 1, 0x1000, n, 0) + bytes(i * 7 % 256 for i in range(n))
open(sys.argv[1], 'wb').write(d + struct.pack('<4I', 4, 0, 0, 0))
PY
cp "$HERE/pid1-init.sh" "$R/pid1-init"
chmod 755 "$R/pid1-init"
cp "$HERE/init.sh" "$R/init"
chmod 755 "$R/init"
for lib in $(python3 -I "$HERE/closure.py" "$A" "$R/usr/bin/brltty" "$R/usr/lib/brltty/libbrlttybhw.so" "$R/usr/bin/hidtest"); do
    cp -L "$lib" "$R/usr/lib/arm-linux-gnueabihf/$(basename "$lib")"
done
cp -L "$A/lib/ld-linux-armhf.so.3" "$R/usr/lib/ld-linux-armhf.so.3"
mknod -m 600 "$R/dev/console" c 5 1
mknod -m 666 "$R/dev/null" c 1 3
(cd "$R" && find . | cpio -o -H newc --quiet) >"$WORK/vm-rootfs.cpio"
ls -l "$WORK/vm-kernel/arch/arm/boot/zImage" "$WORK/vm-rootfs.cpio"

# Key tester scenario: the reader's keytest as PID 1, plus the simulated user.
${CROSS}gcc $CFLAGS -static -o "$WORK/fakeuser" "$HERE/fakeuser.c"
K=$WORK/vm-keytest-rootfs
rm -rf "$K"
mkdir -p "$K"/bin "$K"/usr/bin "$K"/usr/sbin "$K"/dev "$K"/proc "$K"/sys "$K"/run "$K"/tmp "$K"/mnt
cp "$A/bin/busybox" "$K/bin/busybox"
cp "$WORK/keytest-arm" "$K/usr/sbin/keytest"
cp "$WORK/fakeuser" "$K/usr/bin/"
cp "$HERE/bread-model.sh" "$K/usr/sbin/bread-model"
chmod 755 "$K/usr/sbin/bread-model"
cp "$HERE/keytest-init.sh" "$K/init"
chmod 755 "$K/init"
mknod -m 600 "$K/dev/console" c 5 1
mknod -m 666 "$K/dev/null" c 1 3
(cd "$K" && find . | cpio -o -H newc --quiet) >"$WORK/vm-keytest.cpio"

# Bluetooth tester scenario: the reader's bttest as PID 1, plus the simulated chip.
B=$WORK/vm-bttest-rootfs
rm -rf "$B"
mkdir -p "$B"/bin "$B"/usr/bin "$B"/usr/sbin "$B"/dev "$B"/proc "$B"/sys "$B"/run "$B"/tmp "$B"/mnt
cp "$A/bin/busybox" "$B/bin/busybox"
cp "$WORK/bttest-arm" "$B/usr/sbin/bttest"
cp "$WORK/fakechip" "$B/usr/bin/"
cp "$HERE/bread-model.sh" "$B/usr/sbin/bread-model"
chmod 755 "$B/usr/sbin/bread-model"
cp "$HERE/bttest-init.sh" "$B/init"
chmod 755 "$B/init"
mknod -m 600 "$B/dev/console" c 5 1
mknod -m 666 "$B/dev/null" c 1 3
(cd "$B" && find . | cpio -o -H newc --quiet) >"$WORK/vm-bttest.cpio"
