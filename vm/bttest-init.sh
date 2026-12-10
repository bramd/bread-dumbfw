#!/bin/busybox sh
# Bluetooth tester VM scenario: a simulated chip, the tester as PID 1 as on the reader.
/bin/busybox --install -s /bin
mount -t devtmpfs dev /dev
mkdir -p /dev/pts
mount -t devpts devpts /dev/pts
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t configfs configfs /sys/kernel/config
echo "== Bluetooth tester VM test, kernel $(uname -r)"
# The two power lines, on GPIO chips with the reader's labels.
sim=/sys/kernel/config/gpio-sim/reader
for label in fffff400.gpio fffffa00.gpio; do
    mkdir -p "$sim/$label"
    echo 32 >"$sim/$label/num_lines"
    echo $label >"$sim/$label/label"
done
echo 1 >"$sim/live"
power=/sys/devices/platform/$(cat $sim/dev_name)/$(cat $sim/fffff400.gpio/chip_name)/sim_gpio16/value
/usr/bin/fakechip "$power" $(grep -o dead /proc/cmdline) &
while [ ! -e /dev/ttyS1 ]; do sleep 1; done
# The tester waits for the stick to go; the VM is done then.
(until dmesg | grep -q 'bttest: cells: done'; do sleep 1; done; sleep 4; echo "BTTEST-VM: done"; poweroff -f) &
exec /usr/sbin/bttest
