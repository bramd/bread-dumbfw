#!/bin/sh
# Runs the key tester in the VM with a virtual stick, then checks the key map it
# wrote against vm/keymap.txt. Usage: run-keytest.sh WORK_DIR
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=$1
stick=$WORK/keytest-stick.img
log=$WORK/keytest-vm.log
rm -f "$stick"
mkfs.vfat -C "$stick" 32768 >/dev/null
: >"$WORK/keytest-marker"
mcopy -i "$stick" "$WORK/keytest-marker" ::boottoprod.cca106dead404bcdbfa2092c5c89ffda
timeout 600 qemu-system-arm -M virt,highmem=off -cpu cortex-a15 -m 512 -nographic -no-reboot -nic none \
    -kernel "$WORK/vm-kernel/arch/arm/boot/zImage" -initrd "$WORK/vm-keytest.cpio" \
    -append "console=ttyAMA0 rdinit=/init" \
    -drive if=none,id=stick,format=raw,file="$stick" \
    -device qemu-xhci -device usb-storage,drive=stick </dev/null | tee "$log" || true
grep -q 'KEYTEST-VM: done' "$log" || { echo "KEYTEST RESULT: FAIL (tester did not finish)"; exit 1; }
mcopy -o -i "$stick" ::dumbfw-keymap.txt "$WORK/keytest-keymap.txt"
mcopy -o -i "$stick" ::keytest-log.txt "$WORK/keytest-log.txt"
grep -q '^--- chip ids' "$WORK/keytest-log.txt" || { echo "KEYTEST RESULT: FAIL (no chip ids in the log)"; exit 1; }
# From the first key to the last part.
grep -q '^raw .* scan 48 down' "$WORK/keytest-log.txt" && grep -q '^--- dmesg' "$WORK/keytest-log.txt" ||
    { echo "KEYTEST RESULT: FAIL (the log is not complete)"; exit 1; }
grep -q '^# 120 .*other1' "$WORK/keytest-keymap.txt" || { echo "KEYTEST RESULT: FAIL (a key without a prompt is lost)"; exit 1; }
! grep '^# WARNING' "$WORK/keytest-keymap.txt" || { echo "KEYTEST RESULT: FAIL (see above)"; exit 1; }
echo "== key map written by the tester"
cat "$WORK/keytest-keymap.txt"
pairs() { grep -v '^#' "$1" | awk 'NF >= 2 { print $1, $2 }' | sort; }
if [ "$(pairs "$WORK/keytest-keymap.txt")" = "$(pairs "$HERE/keymap.txt")" ]; then
    echo "KEYTEST RESULT: PASS"
else
    echo "== expected"; pairs "$HERE/keymap.txt"
    echo "KEYTEST RESULT: FAIL (key map differs)"
    exit 1
fi
