#!/bin/busybox sh
# PID 1 of the QEMU test VM: starts the firmware and BRLTTY, runs hidtest, powers off.
/bin/busybox --install -s /bin
mount -t devtmpfs dev /dev
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t tmpfs tmp /run
mount -t tmpfs tmp /tmp
mount -t configfs configfs /sys/kernel/config
mkdir -p /var/lib/BrlAPI /run/brltty /var/lib/brltty
export LD_LIBRARY_PATH=/usr/lib/arm-linux-gnueabihf
echo "== dumbfw VM test, kernel $(uname -r)"
/usr/sbin/dumbfw --keymap /etc/dumbfw/vm-keymap.txt --model _HWBI40 --sleep 20 >/run/dumbfw.log 2>&1 &
# The display refuses writes at first: run.sh checks that this is logged once.
sleep 5
bread-model --cell-type >/sys/class/misc/brailledisplay/device/cells_model
/usr/bin/brltty -n -e -l info -b hw -d usb: -x no -s no -A auth=none \
    -W /run/brltty >/run/brltty.log 2>&1 &
/usr/bin/hidtest --sleep-test
rc=$?
echo "== usb devices"
for d in /sys/bus/usb/devices/*; do
    [ -f "$d/idVendor" ] && echo "$(basename "$d") $(cat "$d/idVendor"):$(cat "$d/idProduct") $(cat "$d/product" 2>/dev/null)"
done
for e in /sys/bus/usb/devices/*:1.0/ep_*; do
    [ -d "$e" ] && echo "$(basename "$e") $(cat "$e/type") $(cat "$e/direction")"
done
echo "== dumbfw log"; cat /run/dumbfw.log
echo "== brltty log"; cat /run/brltty.log
[ $rc = 0 ] || { echo "== dmesg"; dmesg | tail -60; }
sync
# A hung firmware must trip the watchdog; -no-reboot turns the reset into QEMU exiting.
echo "== watchdog: stopping the firmware"
kill -STOP "$(pidof dumbfw)"
sleep 60
echo "WATCHDOG DID NOT FIRE"
poweroff -f
