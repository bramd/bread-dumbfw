#!/bin/sh
# Boots the test VM and returns 0 only if hidtest passed. Usage: run.sh WORK_DIR
set -eu
WORK=$1
log=$WORK/vm-test.log
timeout 600 qemu-system-arm -M virt,highmem=off -cpu cortex-a15 -m 512 -nographic -no-reboot -nic none \
    -kernel "$WORK/vm-kernel/arch/arm/boot/zImage" -initrd "$WORK/vm-rootfs.cpio" \
    -append "console=ttyAMA0 rdinit=/init" </dev/null | tee "$log" || true
grep -q 'DUMBFW-TEST RESULT: PASS' "$log"
grep -q 'dumbfw: status: power' "$log" || { echo "FAIL: power button not seen by the firmware"; exit 1; }
