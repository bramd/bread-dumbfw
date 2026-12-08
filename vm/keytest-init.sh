#!/bin/busybox sh
# Key tester VM scenario: a simulated user answers the prompts, the key tester runs
# as PID 1 exactly as on the reader.
/bin/busybox --install -s /bin
mount -t devtmpfs dev /dev
mount -t proc proc /proc
mount -t sysfs sys /sys
echo "== key tester VM test, kernel $(uname -r)"
/usr/bin/fakeuser &
exec /usr/sbin/keytest
