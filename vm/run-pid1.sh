#!/bin/sh
# Runs the firmware as PID 1 with a virtual stick holding the key map, then checks
# the BRLTTY test, the stick key map override, the stick log and the exit hold. Twice:
# without stock's profile partition (default settings), and with one that turns the
# braille keyboard off and needs recovery, which must come out byte for byte the same.
# Usage: run-pid1.sh WORK_DIR
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=$1
stick=$WORK/pid1-stick.img
profile=$WORK/pid1-profile.img
log=$WORK/pid1-vm.log
fail=0

run() {
    rm -f "$stick"
    mkfs.vfat -C "$stick" 32768 >/dev/null
    : >"$WORK/marker"
    mcopy -i "$stick" "$WORK/marker" ::boottoprod.cca106dead404bcdbfa2092c5c89ffda
    mcopy -i "$stick" "$HERE/keymap.txt" ::dumbfw-keymap.txt
    timeout 600 qemu-system-arm -M virt,highmem=off -cpu cortex-a15 -m 512 -nographic -no-reboot -nic none \
        -rtc base=2026-09-29T12:34:00 \
        -kernel "$WORK/vm-kernel/arch/arm/boot/zImage" -initrd "$WORK/vm-rootfs.cpio" \
        -append "console=ttyAMA0 rdinit=/pid1-init" \
        -drive if=none,id=stick,format=raw,file="$stick" \
        -device qemu-xhci -device usb-storage,drive=stick "$@" </dev/null | tee "$log" || true
    mcopy -o -i "$stick" ::dumbfw-log.txt "$WORK/pid1-dumbfw-log.txt" || : >"$WORK/pid1-dumbfw-log.txt"
    grep -q 'DUMBFW-TEST RESULT: PASS' "$log" || { echo "FAIL: BRLTTY test"; fail=1; }
    grep -q 'keymap /mnt/dumbfw-keymap.txt: 62 keys' "$WORK/pid1-dumbfw-log.txt" || { echo "FAIL: stick key map not used"; fail=1; }
    grep -q 'dumbfw: shown: rebooting' "$log" || { echo "FAIL: hold Home did not reboot"; fail=1; }
}

echo "== no profile partition"
run
grep -q 'settings: perkins on' "$WORK/pid1-dumbfw-log.txt" || { echo "FAIL: not the default settings"; fail=1; }

echo "== profile partition with the braille keyboard off"
rm -rf "$WORK/pid1-profile" "$profile"
mkdir -p "$WORK/pid1-profile/userprofile"
cat >"$WORK/pid1-profile/userprofile/globalConfig.xml" <<'XML'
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
cat >"$WORK/pid1-profile/userprofile/userTime.xml" <<'XML'
<?xml version="1.0" encoding="utf-8"?>
<UserTime>
    <GMTLastDate>1788102686</GMTLastDate>
    <Offset>3574</Offset>
    <DST>on</DST>
    <Clock24Hour>true</Clock24Hour>
</UserTime>
XML
# ext3 like stock's mke2fs -j, then marked as after a power cut: an ordinary read-only
# mount would write to it.
mke2fs -q -t ext3 -d "$WORK/pid1-profile" "$profile" 16M
debugfs -w -R 'set_super_value last_orphan 12' "$profile" 2>/dev/null
debugfs -w -R 'feature needs_recovery' "$profile" >/dev/null 2>&1
dumpe2fs -h "$profile" 2>/dev/null | grep -q needs_recovery || { echo "FAIL: test partition is not dirty"; fail=1; }
before=$(sha256sum <"$profile")
run -drive if=none,id=profile,format=raw,file="$profile" -device virtio-blk-pci,drive=profile
grep -q 'settings: perkins off' "$WORK/pid1-dumbfw-log.txt" || { echo "FAIL: setting not read"; fail=1; }
grep -q 'settings: sleep after 10 min' "$WORK/pid1-dumbfw-log.txt" || { echo "FAIL: sleep setting not read"; fail=1; }
[ "$(sha256sum <"$profile")" = "$before" ] || { echo "FAIL: the profile partition was written to"; fail=1; }

if [ $fail = 0 ]; then echo "PID1 RESULT: PASS"; else echo "PID1 RESULT: FAIL"; exit 1; fi
