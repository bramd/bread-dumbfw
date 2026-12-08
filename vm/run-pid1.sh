#!/bin/sh
# Runs the firmware as PID 1 with a virtual stick holding the key map, then checks
# the BRLTTY test, the stick key map override, the stick log and the exit hold.
# Usage: run-pid1.sh WORK_DIR
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=$1
stick=$WORK/pid1-stick.img
log=$WORK/pid1-vm.log
rm -f "$stick"
mkfs.vfat -C "$stick" 32768 >/dev/null
: >"$WORK/marker"
mcopy -i "$stick" "$WORK/marker" ::boottoprod.cca106dead404bcdbfa2092c5c89ffda
mcopy -i "$stick" "$HERE/keymap.txt" ::dumbfw-keymap.txt
timeout 600 qemu-system-arm -M virt,highmem=off -cpu cortex-a15 -m 512 -nographic -no-reboot -nic none \
    -kernel "$WORK/vm-kernel/arch/arm/boot/zImage" -initrd "$WORK/vm-rootfs.cpio" \
    -append "console=ttyAMA0 rdinit=/pid1-init" \
    -drive if=none,id=stick,format=raw,file="$stick" \
    -device qemu-xhci -device usb-storage,drive=stick </dev/null | tee "$log" || true
mcopy -o -i "$stick" ::dumbfw-log.txt "$WORK/pid1-dumbfw-log.txt" || : >"$WORK/pid1-dumbfw-log.txt"
fail=0
grep -q 'DUMBFW-TEST RESULT: PASS' "$log" || { echo "FAIL: BRLTTY test"; fail=1; }
grep -q 'keymap /mnt/dumbfw-keymap.txt: 59 keys' "$WORK/pid1-dumbfw-log.txt" || { echo "FAIL: stick key map not used"; fail=1; }
grep -q 'dumbfw: status: rebooting' "$log" || { echo "FAIL: hold dot 8 did not reboot"; fail=1; }
if [ $fail = 0 ]; then echo "PID1 RESULT: PASS"; else echo "PID1 RESULT: FAIL"; exit 1; fi
