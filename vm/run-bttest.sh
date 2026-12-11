#!/bin/sh
# Runs the Bluetooth tester in the VM with a simulated chip, then with a dead one and one
# that hangs, and checks its log. Usage: run-bttest.sh WORK_DIR [CASE]: CASE is working, dead
# or hang; without one, all in turn. Each case has a folder of its own.
set -eu
case ${2:-} in
'') for c in working dead hang; do sh "$0" "$1" $c || exit 1; done; exit 0 ;;
esac
CASE=$2
IMAGES=$1
WORK=$1/bttest-$CASE
rm -rf "$WORK"
mkdir -p "$WORK"
stick=$WORK/bttest-stick.img
out=$WORK/bttest-log.txt
fail=0
files=$WORK/bttest-files
rm -rf "$files"
mkdir -p "$files"
# Made-up firmware in the real layout. sdio-c-broken has a block the chip refuses.
python3 -I - "$files" <<'PY'
import struct, sys
def image(address, sizes, combined=False):
    d = struct.pack('<4I', 7, 3, 3, 0) if combined else b''
    for n in sizes:
        d += struct.pack('<4I', 1, address, n, 0) + bytes(i * 7 % 256 for i in range(n))
    return d + struct.pack('<4I', 4, 0, 0, 0)
for name, data in {
    'uart-helper': image(0x48454c50, [256] * 3),
    'uart-a-good': image(0x1000, [2048] * 20 + [300]),
    'sdio-b-good': image(0x1000, [2048] * 20 + [300], True),
    'sdio-c-broken': image(0x1000, [512, 2100, 512]),
    'sdio-d-junk': b'<html>not found</html>',
}.items():
    open(f'{sys.argv[1]}/{name}.bin', 'wb').write(data)
PY

run() {
    rm -f "$stick" "$out"
    mkfs.vfat -C "$stick" 32768 >/dev/null
    : >"$WORK/marker"
    mcopy -i "$stick" "$WORK/marker" ::boottoprod.cca106dead404bcdbfa2092c5c89ffda
    mcopy -s -i "$stick" "$files" ::bttest
    timeout 900 qemu-system-arm -M virt,highmem=off -cpu cortex-a15 -m 512 -nographic -no-reboot -nic none \
        -kernel "$IMAGES/vm-kernel/arch/arm/boot/zImage" -initrd "$IMAGES/vm-bttest.cpio" \
        -append "console=ttyAMA0 rdinit=/init $1" -device i6300esb \
        -drive if=none,id=stick,format=raw,file="$stick" \
        -device qemu-xhci -device usb-storage,drive=stick </dev/null | tr -d '\r' >"$WORK/bttest-vm.log" || true
    mcopy -o -i "$stick" ::bttest-log.txt "$out" || : >"$out"
    if grep -E 'fakechip: BAD|PANIC|Oops|BUG:' "$WORK/bttest-vm.log"; then bad "see above"; fi
    # Every status must fit, and have cells for all its characters.
    if grep -o 'cells: .*' "$out" | grep -vE '^cells: [a-zA-Z0-9 .:%-]{1,40}$'; then bad "statuses above"; fi
}
finished() { grep -q 'BTTEST-VM: done' "$WORK/bttest-vm.log" || bad "the tester did not finish"; }
bad() { echo "FAIL: $1"; fail=1; }
want() { grep -qE -- "$1" "$out" || bad "not in the log: $1"; }

case $CASE in
working)
echo "== working chip"
run bttest_pair=30
finished
grep 'fakechip: ' "$WORK/bttest-vm.log" || true
cat "$out"
want 'power line true, power-down line true'
want 'chip off, 115200 baud, flow control off: nothing'
want 'boot loader messages, first \[Chip\(5041\), Request\(10\)'
want 'strap: bluetooth on the serial port'
want 'sdio-d-junk.bin: not used'
want 'a-good over serial: bluetooth 5.0, lmp subversion 1234, firmware 99 15 5c 10; 3000000 baud, 0 serial errors; 2 classic and 3 LE devices; kernel: 1 connections from 1 devices, 1 at once, 1 times paired, 0 failed'
want 'b-good over sdio: bluetooth 5.0, .* 3000000 baud, 0 serial errors; 2 classic and 3 LE devices; loopback 1000 of 1000 packets of 1021 bytes back, 0 damaged, .* without sdio 0 errors; 20 of 20 restarts ok'
want 'cells: pair: BI40X test [0-9]+ s - 1 paired'
want 'device 1: paired, key P-256'
want 'device 1: signal -42 dBm'
want 'device 1: 100 echoes, 0 lost'
want 'sdp request: 06 00 01 00 0f 35 03 19 11 24'
grep -q 'service answer of 10 bytes, kind 7' "$WORK/bttest-vm.log" || bad "no service answer"
want 'c-broken over sdio: FAILED: ready for data at'
want 'load: done in .* resent: 1, odd_lengths: 0'
want 'cells: done: 2 of 3 work - remove usb'
# The log must not identify the reader or the devices around it.
if grep -iE '11.22.33|33.22.11|01.02.03.04|06.05.04|secret|77.77.77' "$out"; then bad "an address, name or key in the log"; fi
;;

dead)
echo "== dead chip"
run 'dead radio.absent=1'
finished
cat "$out"
want 'cells: 1 of 5 serial: silent'
want 'cells: 2 of 5 sdio: no chip'
want 'a-good over serial: FAILED: no request from the boot loader'
want 'b-good over sdio: FAILED: no chip on sdio'
want 'cells: done: 0 of 3 work - remove usb'
;;

hang)
echo "== chip that hangs during a load over SDIO"
rm "$files"/uart-*
start=$(date +%s)
run 'radio.hang=1'
tail -5 "$out"
# The watchdog resets the VM (-no-reboot ends it), and the log says how far it came.
[ $(($(date +%s) - start)) -lt 600 ] || bad "no watchdog reset"
if grep -q 'BTTEST-VM: done' "$WORK/bttest-vm.log"; then bad "did not hang"; fi
[ "$(tail -1 "$out" | sed 's/^.*\] //')" = 'cells: 3 of 4 b-good load' ] || bad "the log does not end at the load"
;;
*) echo "unknown case $CASE"; exit 2 ;;
esac

[ $fail = 0 ] && echo "BTTEST RESULT ($CASE): PASS" || { echo "BTTEST RESULT ($CASE): FAIL"; exit 1; }
