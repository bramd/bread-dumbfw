#!/bin/sh
# Boots the test VM and returns 0 only if hidtest passed. Usage: run.sh WORK_DIR [mantis]
set -eu
WORK=$1
log=$WORK/vm-test${2:+-$2}.log
timeout 600 qemu-system-arm -M virt,highmem=off -cpu cortex-a15 -m 512 -nographic -no-reboot -nic none \
    -audiodev none,id=snd0 -device virtio-sound-pci,audiodev=snd0 -device i6300esb \
    -kernel "$WORK/vm-kernel/arch/arm/boot/zImage" -initrd "$WORK/vm-rootfs.cpio" \
    -append "console=ttyAMA0 rdinit=/init ${2:-}" </dev/null | tee "$log" || true
grep -q 'DUMBFW-TEST RESULT: PASS' "$log"
if [ "${2:-}" = mantis ]; then # the watchdog is tested here: this run is the shorter one
    grep -q 'dumbfw: watchdog on' "$log" || { echo "FAIL: firmware did not open the watchdog"; exit 1; }
    grep -q '== watchdog: stopping the firmware' "$log" && ! grep -q 'WATCHDOG DID NOT FIRE' "$log" || { echo "FAIL: watchdog did not reset a hung firmware"; exit 1; }
    exit 0
fi
grep -q 'dumbfw: button power' "$log" || { echo "FAIL: power button not seen by the firmware"; exit 1; }
grep -q 'dumbfw: button volume down' "$log" || { echo "FAIL: volume down not seen by the firmware"; exit 1; }
grep -q 'dumbfw: sound: UsbConnected played' "$log" || { echo "FAIL: connect beep missing"; exit 1; }
[ "$(sed '/^== dumbfw log/,/^== brltty log/!d' "$log" | grep -c 'display write failed')" = 1 ] || { echo "FAIL: a refused display write must be logged once"; exit 1; }
