#!/bin/busybox sh
# Firmware as PID 1, as on the reader: key map from a virtual stick, BRLTTY as the
# host, and the hold-Home exit at the end.
/bin/busybox --install -s /bin
mount -t devtmpfs dev /dev
mount -t proc proc /proc
mount -t sysfs sys /sys
mkdir -p /var/lib/BrlAPI /var/lib/brltty /var/lib/brltty-w
export LD_LIBRARY_PATH=/usr/lib/arm-linux-gnueabihf
echo "== dumbfw PID 1 VM test, kernel $(uname -r)"
# The firmware mounts its own tmpfs on /run, so BRLTTY writes elsewhere.
/usr/bin/brltty -n -e -l info -b hw -d usb: -x no -s no -A auth=none \
    -W /var/lib/brltty-w >/var/lib/brltty.log 2>&1 &
# With a profile disk, its settings have the braille keyboard off,
# Bluetooth on and the time 7174 s from UTC.
perkins=
[ ! -b /dev/vda ] || { ln -s vda /dev/mmcblk0p6; perkins=--perkins-off; }
/usr/bin/hidtest --hold-exit $perkins &
exec /usr/sbin/dumbfw
