#!/bin/sh
# Runs the firmware as PID 1 with a virtual stick and a simulated Bluetooth chip:
# 1. Without stock's profile partition: default settings, the BRLTTY test.
# 2. With one that turns the braille keyboard off and needs recovery. Nothing is switched,
#    so it must come out byte for byte the same.
# 3. Switching the keyboard, Bluetooth and airplane mode, saved in stock's file.
# 4. A dead chip and a damaged profile partition: nothing is written.
# 5. The power failing while settings are saved.
# Usage: run-pid1.sh WORK_DIR
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=$1
stick=$WORK/pid1-stick.img
profile=$WORK/pid1-profile.img
stock=$WORK/pid1-stock.img
tree=$WORK/pid1-profile
config=$tree/userprofile/globalConfig.xml
log=$WORK/pid1-vm.log
saved=$WORK/pid1-dumbfw-log.txt
fail=0
bad() { echo "FAIL: $1"; fail=1; }
want() { grep -qE -- "$1" "$2" || bad "not in the log: $1"; }

# Made-up firmware for the chip, in the real layout.
python3 -I - "$WORK/pid1-bluetooth.bin" <<'PY'
import struct, sys
d = struct.pack('<4I', 7, 3, 3, 0)
for n in [2048] * 20 + [300]:
    d += struct.pack('<4I', 1, 0x1000, n, 0) + bytes(i * 7 % 256 for i in range(n))
open(sys.argv[1], 'wb').write(d + struct.pack('<4I', 4, 0, 0, 0))
PY

make_stick() {
    rm -f "$stick"
    mkfs.vfat -C "$stick" 32768 >/dev/null
    : >"$WORK/marker"
    mcopy -i "$stick" "$WORK/marker" ::boottoprod.cca106dead404bcdbfa2092c5c89ffda
    { cat "$HERE/keymap.txt"; echo '125 253 airplane mode'; } >"$WORK/pid1-keymap.txt"
    mcopy -i "$stick" "$WORK/pid1-keymap.txt" ::dumbfw-keymap.txt
}
vm() {
    append=$1
    shift
    exec timeout 600 qemu-system-arm -pidfile "$WORK/pid1-qemu.pid" -M virt,highmem=off -cpu cortex-a15 -m 512 -nographic -no-reboot -nic none \
        -rtc base=2026-09-29T12:34:00 \
        -kernel "$WORK/vm-kernel/arch/arm/boot/zImage" -initrd "$WORK/vm-rootfs.cpio" \
        -append "console=ttyAMA0 rdinit=/pid1-init $append" \
        -drive if=none,id=stick,format=raw,file="$stick" \
        -device qemu-xhci -device usb-storage,drive=stick "$@" </dev/null
}
run() {
    (vm "$@") | tee "$log" || true
    mcopy -o -i "$stick" ::dumbfw-log.txt "$saved" || : >"$saved"
    want 'DUMBFW-TEST RESULT: PASS' "$log"
    want 'keymap /mnt/dumbfw-keymap.txt: 63 keys' "$saved"
    want 'dumbfw: shown: rebooting' "$log"
    if grep -E 'fakechip: BAD|EXIT-HOLD|still in use|Oops|BUG:' "$log"; then bad "see above"; fi
}
# ext3 like stock's mke2fs -j.
make_profile() {
    rm -f "$profile"
    mke2fs -q -t ext3 -d "$tree" "$profile" 16M
}
with_profile="-drive if=none,id=profile,format=raw,file=$profile -device virtio-blk-pci,drive=profile"
with_stock="-drive if=none,id=stock,format=raw,file=$stock -device virtio-blk-pci,drive=stock"
features() { dumpe2fs -h "$1" 2>/dev/null | grep -i '^filesystem features'; }
# Compares the file on the partition with the original, changed by a sed script.
compare() {
    debugfs -R 'cat /userprofile/globalConfig.xml' "$2" 2>/dev/null >"$WORK/pid1-config.xml"
    sed "$1" "$config" | cmp - "$WORK/pid1-config.xml"
}

echo "== no profile partition"
make_stick
mcopy -i "$stick" "$WORK/pid1-bluetooth.bin" ::dumbfw-bluetooth.bin
run ''
want 'settings: perkins on' "$saved"

echo "== profile partition with the braille keyboard off"
rm -rf "$tree"
mkdir -p "$tree/userprofile"
cat >"$config" <<'XML'
<?xml version="1.0" encoding="utf-8"?>
<BrailleReaderProfile version="0.4">
	<Setting name="AirplaneMode">false</Setting>
	<Setting name="BluetoothEnabled">true</Setting>
	<Setting name="CursorVisibility">true</Setting>
	<Setting name="DisablePerkinsInTerminal">1</Setting>
	<Setting name="SecondKeyboardLayout"/>
	<Setting name="SleepTimeout">10</Setting>
</BrailleReaderProfile>
XML
# Stock's own oddity kept: an offset that isn't a whole hour.
cat >"$tree/userprofile/userTime.xml" <<'XML'
<?xml version="1.0" encoding="utf-8"?>
<UserTime>
    <GMTLastDate>1788102686</GMTLastDate>
    <Offset>3574</Offset>
    <DST>on</DST>
    <Clock24Hour>true</Clock24Hour>
</UserTime>
XML
make_profile
# Marked as after a power cut: an ordinary read-only mount would write to it.
debugfs -w -R 'set_super_value last_orphan 12' "$profile" 2>/dev/null
debugfs -w -R 'feature needs_recovery' "$profile" >/dev/null 2>&1
features "$profile" | grep -q needs_recovery || bad "test partition is not dirty"
before=$(sha256sum <"$profile")
make_stick
mcopy -i "$stick" "$WORK/pid1-bluetooth.bin" ::dumbfw-bluetooth.bin
run '' $with_profile
want 'settings: perkins off' "$saved"
want 'settings: sleep after 10 min' "$saved"
want 'bluetooth: dumbfw-bluetooth.bin, ' "$saved"
want 'dumbfw: bluetooth: on after' "$log"
[ "$(sha256sum <"$profile")" = "$before" ] || bad "the profile partition was written to"

echo "== switching, with the Bluetooth firmware from stock's partition"
make_profile
debugfs -w -R 'set_inode_field /userprofile/globalConfig.xml uid 1000' "$profile" 2>/dev/null
debugfs -w -R 'set_inode_field /userprofile/globalConfig.xml mode 0100640' "$profile" 2>/dev/null
was=$(features "$profile")
rm -rf "$WORK/pid1-stock" "$stock"
mkdir -p "$WORK/pid1-stock/usr/lib/firmware/lrdmwl"
cp "$WORK/pid1-bluetooth.bin" "$WORK/pid1-stock/usr/lib/firmware/lrdmwl/88W8997_ST_sdio_uart_v5.5.41.5.bin"
mke2fs -q -t ext4 -d "$WORK/pid1-stock" "$stock" 16M
before=$(sha256sum <"$stock")
make_stick
run switches $with_profile $with_stock
want "stock's 88W8997_ST_sdio_uart_v5.5.41.5.bin" "$log"
[ "$(sha256sum <"$stock")" = "$before" ] || bad "stock's partition was written to"
[ "$(grep -c 'dumbfw: settings: saved' "$log")" = 8 ] || bad "not 8 settings saved"
[ "$(grep -c 'fakechip: bluetooth runs' "$log")" = 3 ] || bad "the chip did not start 3 times"
[ "$(grep 'fakechip: power' "$log" | tail -1 | tr -d '\r')" = 'fakechip: power off' ] || bad "the chip was left on"
e2fsck -fn "$profile" || bad "the profile partition is damaged"
[ "$(features "$profile")" = "$was" ] || bad "other file system features: $(features "$profile"), was $was"
compare 's/\(Bluetooth.*\)true/\1false/; s/\(Perkins.*\)1/\10/' "$profile" || bad "not the right settings saved"
debugfs -R 'stat /userprofile/globalConfig.xml' "$profile" 2>/dev/null | grep -E 'User: *1000 .*' || bad "another owner"
debugfs -R 'stat /userprofile/globalConfig.xml' "$profile" 2>/dev/null | grep -E 'Mode: *0640' || bad "other permissions"
debugfs -R 'ls -p /userprofile' "$profile" 2>/dev/null | grep dumbfw && bad "a temporary file is left"

echo "== dead chip, damaged profile partition"
make_profile
debugfs -w -R 'set_super_value state 3' "$profile" 2>/dev/null
before=$(sha256sum <"$profile")
make_stick
mcopy -i "$stick" "$WORK/pid1-bluetooth.bin" ::dumbfw-bluetooth.bin
run 'failures dead radio.absent=1' $with_profile
want 'marked as damaged' "$log"
[ "$(sha256sum <"$profile")" = "$before" ] || bad "the damaged partition was written to"

# Rounds go on with the partition as the power cut left it. A killed QEMU keeps what it was
# given to write, in order; a disk that loses its cache is not simulated.
echo "== power cuts while saving"
make_profile
for round in 1 2 3 4 5; do
    make_stick
    : >"$log"
    (vm "saving dead radio.absent=1" $with_profile) >"$log" 2>&1 &
    pid=$!
    for _ in $(seq 1200); do
        [ "$(grep -c 'dumbfw: settings: saved' "$log")" -lt $((round * 2)) ] || break
        sleep 0.1
    done
    sleep "0.$(od -An -N1 -tu1 /dev/urandom | tr -d ' ')"
    kill -KILL "$(cat "$WORK/pid1-qemu.pid")"
    wait $pid || true
    [ "$(grep -c 'dumbfw: settings: saved' "$log")" -ge $((round * 2)) ] || { tail -20 "$log"; bad "round $round: nothing saved"; }
    if grep -E 'not saved|EXT4-fs error' "$log"; then bad "round $round: see above"; fi
    state=$(features "$profile" | grep -o needs_recovery || echo clean)
    cp "$profile" "$WORK/pid1-cut.img"
    e2fsck -fp "$WORK/pid1-cut.img" >"$WORK/pid1-fsck.log" 2>&1 || [ $? = 1 ] || { cat "$WORK/pid1-fsck.log"; bad "round $round: damaged"; }
    compare '' "$WORK/pid1-cut.img" >/dev/null || compare 's/\(Perkins.*\)1/\10/' "$WORK/pid1-cut.img" || bad "round $round: neither the old nor the new file"
    echo "round $round: $(grep -c 'dumbfw: settings: saved' "$log") saved, partition $state"
done

if [ $fail = 0 ]; then echo "PID1 RESULT: PASS"; else echo "PID1 RESULT: FAIL"; exit 1; fi
