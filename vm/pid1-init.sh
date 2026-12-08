#!/bin/busybox sh
# Firmware as PID 1, as on the reader: key map from a virtual stick, BRLTTY as the
# host, and the hold-dot-8 exit at the end.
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
/usr/bin/hidtest --hold-exit &
exec /usr/sbin/dumbfw
