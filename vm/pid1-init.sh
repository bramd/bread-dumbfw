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
# The Bluetooth chip, simulated, with its power lines as in bttest-init.sh.
mkdir -p /dev/pts
mount -t devpts devpts /dev/pts
mount -t configfs configfs /sys/kernel/config
sim=/sys/kernel/config/gpio-sim/reader
for label in fffff400.gpio fffffa00.gpio; do
    mkdir -p "$sim/$label"
    echo 32 >"$sim/$label/num_lines"
    echo $label >"$sim/$label/label"
done
echo 1 >"$sim/live"
/usr/bin/fakechip "/sys/devices/platform/$(cat $sim/dev_name)/$(cat $sim/fffff400.gpio/chip_name)/sim_gpio16/value" \
    $(grep -o dead /proc/cmdline || echo later) &
while [ ! -e /dev/ttyS1 ]; do sleep 1; done
# The power test on its own: no host, and it ends by switching off.
if grep -q -- --power-test /proc/cmdline; then
    /usr/bin/hidtest --keys-only &
    exec /usr/sbin/dumbfw "$@"
fi
# Nothing is pressed, and BRLTTY shows the same braille all the time.
if grep -q autooff /proc/cmdline; then
    /usr/bin/brltty -n -e -l info -b hw -d usb: -x no -s no -A auth=none \
        -W /var/lib/brltty-w >/var/lib/brltty.log 2>&1 &
    /usr/bin/hidtest --keys-only &
    exec /usr/sbin/dumbfw --sleep 15 --off 20
fi
mode=$(grep -oE 'switches|failures|saving|slots' /proc/cmdline) && {
    ln -s vda /dev/mmcblk0p6
    /usr/bin/hidtest --hold-exit --$mode &
    exec /usr/sbin/dumbfw
}
# The firmware mounts its own tmpfs on /run, so BRLTTY writes elsewhere.
/usr/bin/brltty -n -e -l info -b hw -d usb: -x no -s no -A auth=none \
    -W /var/lib/brltty-w >/var/lib/brltty.log 2>&1 &
# With a profile disk, its settings have the braille keyboard off,
# Bluetooth on and the time 7174 s from UTC.
perkins=
[ ! -b /dev/vda ] || { ln -s vda /dev/mmcblk0p6; perkins=--perkins-off; }
/usr/bin/hidtest --hold-exit $perkins &
exec /usr/sbin/dumbfw
