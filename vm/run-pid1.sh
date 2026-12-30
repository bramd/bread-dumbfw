#!/bin/sh
# Runs the firmware as PID 1 with a virtual stick and a simulated Bluetooth chip:
# 1. dirty: settings that turn the braille keyboard off, on a partition that needs recovery.
#    Nothing is switched, so it must come out byte for byte the same. The BRLTTY test.
# 2. switches: switching sound, the keyboard and Bluetooth, saved in stock's file.
# 3. slots: Bluetooth slots and the keys for them.
# 4. phones: pairing and the remembered connection, with two simulated phones.
# 5. failures: a dead chip and a damaged profile partition: nothing is written.
# 6. powercuts: the power failing while settings are saved.
# 7. power: the unattended power test, with steps of 1 or 2 s instead of a minute, without
#    stock's profile partition: default settings.
# 8. hang: a Bluetooth chip that hangs while its firmware is loaded: the rest works, and it reboots.
# 9. deep-sleep: deep sleep, and what wakes it or holds it off.
# 10. charging: the charger, the USB-C port and an empty battery.
# 11. no-usb: no USB controller, and no settings files of stock's: the rest works, and saving makes one.
#    A device paired in stock gets a slot.
# 12. unknown: a model we do not know: back to stock at once.
# Usage: run-pid1.sh WORK_DIR [CASE]: without one, all in turn.
# Each case has a folder of its own, so they can run side by side.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
case ${2:-} in
'') for c in dirty switches slots phones failures powercuts power hang no-usb unknown deep-sleep charging; do sh "$0" "$1" $c || exit 1; done; exit 0 ;;
esac
CASE=$2
WORK=$1/pid1-$CASE
rm -rf "$WORK"
mkdir -p "$WORK"
IMAGES=$1
stick=$WORK/pid1-stick.img
profile=$WORK/pid1-profile.img
tree=$WORK/pid1-profile
config=$tree/userprofile/globalConfig.xml
log=$WORK/pid1-vm.log
saved=$WORK/pid1-dumbfw-log.txt
fail=0
bad() { echo "FAIL: $1"; fail=1; }
want() { grep -qE -- "$1" "$2" || bad "not in the log: $1"; }

make_stick() {
    rm -f "$stick"
    mkfs.vfat -C "$stick" 32768 >/dev/null
    : >"$WORK/marker"
    mcopy -i "$stick" "$WORK/marker" ::boottoprod.cca106dead404bcdbfa2092c5c89ffda
    mcopy -i "$stick" "$HERE/keymap.txt" ::dumbfw-keymap.txt
}
vm() {
    append=$1
    shift
    exec timeout 600 qemu-system-arm -pidfile "$WORK/pid1-qemu.pid" -M virt,highmem=off -cpu cortex-a15 -m 512 -nographic -no-reboot -nic none \
        -rtc base=2026-09-29T12:34:00 \
        -kernel "$IMAGES/vm-kernel/arch/arm/boot/zImage" -initrd "$IMAGES/vm-rootfs.cpio" \
        -append "console=ttyAMA0 rdinit=/pid1-init $append" \
        -drive if=none,id=stick,format=raw,file="$stick" \
        -device qemu-xhci -device usb-storage,drive=stick "$@" </dev/null
}
run() {
    (vm "$@") | tee "$log" || true
    mcopy -o -i "$stick" ::dumbfw-log.txt "$saved" || : >"$saved"
    want 'DUMBFW-TEST RESULT: PASS' "$log"
    want 'keymap /mnt/dumbfw-keymap.txt: 62 keys' "$saved"
    case $1 in slots) want 'dumbfw: shown: power off' "$log" ;; *) want 'dumbfw: shown: starting stock' "$log" ;; esac
    if grep -E 'fakechip: BAD|EXIT-HOLD|POWER-HOLD|still in use|panicked|Oops|BUG:' "$log"; then bad "see above"; fi
}
# ext3 like stock's mke2fs -j.
make_profile() {
    rm -f "$profile"
    mke2fs -q -t ext3 -d "$tree" "$profile" 16M
}
with_profile="-drive if=none,id=profile,format=raw,file=$profile -device virtio-blk-pci,drive=profile"
features() { dumpe2fs -h "$1" 2>/dev/null | grep -i '^filesystem features'; }
# Compares the file on the partition with the original, changed by a sed script.
compare() {
    debugfs -R 'cat /userprofile/globalConfig.xml' "$2" 2>/dev/null >"$WORK/pid1-config.xml"
    sed "$1" "$config" | cmp - "$WORK/pid1-config.xml"
}

# The braille keyboard off; Bluetooth on.
make_tree() {
rm -rf "$tree"
mkdir -p "$tree/userprofile"
cat >"$config" <<'XML'
<?xml version="1.0" encoding="utf-8"?>
<BrailleReaderProfile version="0.4">
	<Setting name="AirplaneMode">false</Setting>
	<Setting name="Beep">1</Setting>
	<Setting name="BluetoothEnabled">true</Setting>
	<Setting name="CursorVisibility">true</Setting>
	<Setting name="DisablePerkinsInTerminal">1</Setting>
	<Setting name="SecondKeyboardLayout"/>
	<Setting name="SleepTimeout">10</Setting>
	<Setting name="AutoPowerOffTimeout">30</Setting>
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
}

# Paired in stock: ADDRESS CLASS NAME. The chip's own address is the one fakechip gives.
adapter=wirelessprofile/lib/bluetooth/00:16:A4:33:22:11
pair_in_stock() {
    mkdir -p "$tree/$adapter/$1"
    printf '[LinkKey]\nKey=%032d\nType=4\nPINLength=0\n\n[General]\nName=%s\nClass=%s\nSupportedTechnologies=BR/EDR;\n' 0 "$3" "$2" >"$tree/$adapter/$1/info"
}
# Two devices, never seen; the file as it was when it still had names.
make_slots() {
    pair_in_stock 00:00:5E:00:53:02 0x5a020c phone
    pair_in_stock 00:00:5E:00:53:04 0x2e410c 'Test’s PC (2)'
    pair_in_stock 00:00:5E:00:53:05 0x240404 headphones
    printf 'active bt2\nbt2 00:00:5E:00:53:02 phone\nbt4 00:00:5E:00:53:04 Test’s PC (2)\n' >"$tree/userprofile/dumbfw-slots.txt"
}
saved_slots() {
    debugfs -R 'cat /userprofile/dumbfw-slots.txt' "$profile" 2>/dev/null | grep -v '^#' >"$WORK/pid1-slots.txt"
    printf "$1" | cmp - "$WORK/pid1-slots.txt" || { cat "$WORK/pid1-slots.txt"; bad "not the right slots saved"; }
}
chip_is_off() {
    [ "$(grep 'fakechip: power' "$log" | tail -1 | tr -d '\r')" = 'fakechip: power off' ] || bad "the chip was left on"
}
# Not only said: in the VM the power can't go off, and the firmware logs that.
switched_off() {
    want 'dumbfw: power off failed' "$log"
}
no_names() {
    if grep -aiE '00:00:5E|dumbfw: .*(06:05:04|7{8}|secret|phone|PC \(2)' "$log"; then bad "an address or name in the log"; fi
}

case $CASE in
dirty)
echo "== profile partition with the braille keyboard off"
make_tree
make_profile
# Marked as after a power cut: an ordinary read-only mount would write to it.
debugfs -w -R 'set_super_value last_orphan 12' "$profile" 2>/dev/null
debugfs -w -R 'feature needs_recovery' "$profile" >/dev/null 2>&1
features "$profile" | grep -q needs_recovery || bad "test partition is not dirty"
before=$(sha256sum <"$profile")
make_stick
run '' $with_profile
want 'settings: perkins: off' "$saved"
want 'dumbfw: usb: the host speaks the humanware protocol' "$log"
want 'dumbfw: usb: VoiceOver on iOS' "$log"
want 'dumbfw: usb: the host speaks the standard protocol' "$log"
want 'settings: sleep after 10 min, off 30 min later' "$saved"
want 'dumbfw: bluetooth: on after' "$log"
want 'dumbfw: bluetooth: wifi asleep after' "$log"
want 'dumbfw: bluetooth: page scan standard, every 1280 ms' "$log"
want 'dumbfw: bluetooth: ble off' "$log"
want 'dumbfw: bluetooth: no slots: not connectable' "$log"
want 'dumbfw: bluetooth: links: role switch and sniff allowed, lead not asked for, calls for 5120 ms' "$log"
if grep -q 'bluetooth: trace on' "$log"; then bad "a trace without the marker"; fi
[ "$(sha256sum <"$profile")" = "$before" ] || bad "the profile partition was written to"
;;

switches)
echo "== switching"
make_tree
make_profile
debugfs -w -R 'set_inode_field /userprofile/globalConfig.xml uid 1000' "$profile" 2>/dev/null
debugfs -w -R 'set_inode_field /userprofile/globalConfig.xml gid 1001' "$profile" 2>/dev/null
debugfs -w -R 'set_inode_field /userprofile/globalConfig.xml mode 0100640' "$profile" 2>/dev/null
was=$(features "$profile")
make_stick
run switches $with_profile
[ "$(grep -c 'dumbfw: settings: saved' "$log")" = 15 ] || bad "not 15 settings saved"
want 'dumbfw: settings: saved Beep false' "$log"
[ "$(grep -c 'dumbfw: sound: SoundOn ' "$log")" = 1 ] || bad "not one sound: off is silent, and on is not"
# Off cuts the chip's power, so every on loads the firmware; the one
# after the crash takes two attempts. One off isn't in this log: the service gave up because
# the test let the firmware open no files, /dev/kmsg included.
loads=$(grep -c 'fakechip: bluetooth runs' "$log")
offs=$(grep -c 'dumbfw: bluetooth: off, chip off' "$log")
[ "$offs" -ge 3 ] && [ "$loads" = $((offs + 2)) ] || bad "the firmware was loaded $loads times for $offs offs"
chip_is_off
e2fsck -fn "$profile" || bad "the profile partition is damaged"
[ "$(features "$profile")" = "$was" ] || bad "other file system features: $(features "$profile"), was $was"
compare 's/\(Bluetooth.*\)true/\1false/; s/\(Perkins.*\)1/\10/' "$profile" || bad "not the right settings saved"
debugfs -R 'stat /userprofile/globalConfig.xml' "$profile" 2>/dev/null | grep -E 'User: *1000 +Group: *1001 ' || bad "another owner"
debugfs -R 'stat /userprofile/globalConfig.xml' "$profile" 2>/dev/null | grep -E 'Mode: *0640' || bad "other permissions"
debugfs -R 'ls -p /userprofile' "$profile" 2>/dev/null | grep dumbfw && bad "a temporary file is left"
;;

slots)
echo "== slots"
make_tree
make_slots
# Stock's airplane mode keeps Bluetooth off at the start, until it is switched on.
sed -i '/Airplane/s/false/true/' "$config"
make_profile
make_stick
run slots $with_profile
switched_off
chip_is_off
want 'dumbfw: slots: usb active' "$log"
want 'dumbfw: slots: 2 filled, 0 more' "$log"
saved_slots 'active bt5\nbt2 00:00:5E:00:53:02\nbt4 00:00:5E:00:53:04\n'
no_names
# Off at boot; each on loads the firmware, and it ends on.
loads=$(grep -c 'fakechip: bluetooth runs' "$log")
offs=$(grep -c 'dumbfw: bluetooth: off, chip off' "$log")
[ "$offs" -ge 40 ] && [ "$loads" = $((offs + 1)) ] || bad "the firmware was loaded $loads times for $offs offs"
compare '/Airplane/s/true/false/' "$profile" || bad "airplane mode not ended by bluetooth on"
e2fsck -fn "$profile" || bad "the profile partition is damaged"
;;

phones)
echo "== phones"
make_tree
mkdir -p "$tree/wirelessprofile"
echo '{"devices" : []}' >"$tree/wirelessprofile/known_hid_devices.json"
# Not paired in stock any more: nothing ever is there.
printf 'active bt2\nbt2 00:00:5E:00:53:02\n' >"$tree/userprofile/dumbfw-slots.txt"
make_profile
make_stick
mcopy -i "$stick" "$WORK/marker" ::dumbfw-hci-trace
run phones $with_profile
want 'dumbfw: bluetooth: trace on' "$log"
want 'dumbfw: slots: bt2 active' "$log"
saved_slots 'active bt1\nbt1 06:05:04:03:02:01\n'
# The second phone, and what was emptied or unpaired, are gone in stock too.
[ "$(debugfs -R "ls -p /$adapter" "$profile" 2>/dev/null | cut -d / -f 6 | grep -c :)" = 1 ] || bad "not one device paired in stock"
debugfs -R "cat /$adapter/06:05:04:03:02:01/info" "$profile" 2>/dev/null | diff - /dev/fd/3 3<<END || bad "not the right pairing in stock"
[General]
SupportedTechnologies=BR/EDR;
Class=0x5a020c
Name=secret phone

[LinkKey]
PINLength=0
Type=7
Key=77777777777777777777777777777777
END
# Stock itself takes out what is unpaired.
debugfs -R 'cat /wirelessprofile/known_hid_devices.json' "$profile" 2>/dev/null | diff - /dev/fd/3 3<<END || bad "not the right list of hosts in stock"
{"devices" : [{"macAddress":"06:05:04:03:02:02"},{"macAddress":"06:05:04:03:02:01"}]}
END
no_names
# Two connections at a time: the first stays connected in the background while the
# second is in use.
want 'dumbfw: bluetooth: bt1 connected' "$log"
want 'fakechip: 39 bytes of capabilities, 40 cells' "$log"
want 'dumbfw: sound: PairingStarted' "$log"
want 'dumbfw: sound: PairingEnded' "$log"
# Fast while pairing, and slow again after.
grep -a 'fakechip: page scan every' "$log" | grep -A1 -m1 'every 160 ms' | tail -1 | grep -q 'every 1280 ms' ||
    bad "page scan not fast while pairing, then slow again"
# All that sets how links behave, ours and the kernel's, for each phone (01, 02). Left out:
# names, questions, and what doesn't concern links.
grep -aoE 'fakechip: command [0-9a-f]{4}: [0-9a-f ]+' "$log" | cut -d ' ' -f 3- |
    grep -vE '^(0809|080c|0c(01|0d|12|13|1a|24|27|2d|36|3a|45|52|56|63|7a)):' >"$WORK/pid1-settings.txt"
sort -u "$WORK/pid1-settings.txt" | diff - /dev/fd/3 3<<END || bad "the chip got other link settings"
0405: 01 02 03 04 05 06 18 cc 02 00 00 00 01
0405: 02 02 03 04 05 06 18 cc 02 00 00 00 01
0409: 01 02 03 04 05 06 01
0409: 02 02 03 04 05 06 01
040f: 01 00 18 33
040f: 02 00 18 33
0807: 01 00 00 01 60 09 00 00 00 00 00 00 10 27 00 00 ff ff ff ff
0807: 02 00 00 01 60 09 00 00 00 00 00 00 10 27 00 00 ff ff ff ff
080f: 05 00
080f: 07 00
0c16: 00 7d
0c18: 00 20
0c1c: 00 01 12 00
0c1c: 00 08 12 00
0c37: 01 00 40 1f
0c37: 02 00 40 1f
0c47: 00
0c47: 01
END
# The kernel's own link policy comes first, ours stays.
[ "$(grep '^080f' "$WORK/pid1-settings.txt" | tail -1)" = '080f: 05 00' ] || bad "not our link policy"
[ "$(grep -c '^0c37' "$WORK/pid1-settings.txt")" = "$(grep -cE 'connected( again)? \(we lead' "$log")" ] ||
    bad "silence set on other links than those we lead"
# Bluetooth off: the chip can't tell the links ended.
want 'dumbfw: bluetooth: bt1 disconnected' "$log"
want 'dumbfw: bluetooth: bt3 key check failed, status 06 \(key missing\)' "$log"
want 'dumbfw: bt3: VoiceOver on iOS' "$log"
want 'dumbfw: bt3: the host speaks the standard protocol' "$log"
want 'dumbfw: bt1: the host speaks the humanware protocol' "$log"
want 'dumbfw: settings: saved BluetoothEnabled false' "$log"
want 'dumbfw: settings: saved BluetoothEnabled true' "$log"
compare '' "$profile" || bad "other settings than at the start"
chip_is_off
e2fsck -fn "$profile" || bad "the profile partition is damaged"
# After a restart it is still paired.
again=$WORK/pid1-again.txt
: >"$again"
(vm phones $with_profile) >"$again" 2>&1 &
pid=$!
for _ in $(seq 600); do
    ! grep -q 'dumbfw: bluetooth: hid ready' "$again" || break
    sleep 0.1
done
kill -KILL "$(cat "$WORK/pid1-qemu.pid")"
wait $pid || true
want 'dumbfw: slots: 1 filled, 0 more' "$again"
want 'dumbfw: slots: bt1 active' "$again"
want 'dumbfw: bluetooth: hid ready, 1 devices known' "$again"
;;

failures)
echo "== dead chip, damaged profile partition"
make_tree
make_profile
debugfs -w -R 'set_super_value state 3' "$profile" 2>/dev/null
before=$(sha256sum <"$profile")
make_stick
run 'failures dead radio.absent=1' $with_profile
want 'marked as damaged' "$log"
if grep -E 'settings: (saved )?BluetoothEnabled' "$log"; then bad "a dead chip changed a setting"; fi
[ "$(sha256sum <"$profile")" = "$before" ] || bad "the damaged partition was written to"
;;

hang)
echo "== chip that hangs during its firmware load"
make_tree
make_profile
make_stick
run 'hang radio.hang=1' $with_profile
want 'fakechip: power on' "$log"
want 'dumbfw: settings: saved' "$log"
if grep -q 'bluetooth: on after\|bluetooth: attempt' "$log"; then bad "the chip did not hang"; fi
chip_is_off
;;

no-usb)
echo "== no USB controller, no settings files"
make_tree
rm "$tree"/userprofile/*.xml
pair_in_stock 00:00:5E:00:53:02 0x5a020c phone
make_profile
make_stick
run 'no-usb dummy_hcd.num=0' $with_profile
want 'no USB device controller' "$saved"
want 'dumbfw: bluetooth: on after' "$log"
printf '%s\n' '<?xml version="1.0" encoding="utf-8"?>' '<BrailleReaderProfile version="0.4">' \
    '	<Setting name="DisablePerkinsInTerminal">true</Setting>' '	<Setting name="BluetoothEnabled">true</Setting>' '</BrailleReaderProfile>' >"$config"
compare '' "$profile" || bad "not the right settings file made"
saved_slots 'active usb\nbt1 00:00:5E:00:53:02\n'
no_names
debugfs -R 'stat /userprofile/globalConfig.xml' "$profile" 2>/dev/null >"$WORK/pid1-stat.txt"
want 'Mode: *0600' "$WORK/pid1-stat.txt"
want 'User: *0 +Group: *0 ' "$WORK/pid1-stat.txt"
printf '%s\n' '<?xml version="1.0" encoding="utf-8"?>' '<UserTime>' '    <Offset>3600</Offset>' '    <DST>off</DST>' '</UserTime>' >"$WORK/pid1-time.xml"
debugfs -R 'cat /userprofile/userTime.xml' "$profile" 2>/dev/null | cmp - "$WORK/pid1-time.xml" || bad "not the right time file made"
;;

powercuts)

# Rounds go on with the partition as the power cut left it. A killed QEMU keeps what it was
# given to write, in order; a disk that loses its cache is not simulated.
echo "== power cuts while saving"
make_tree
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
;;
power)
echo "== unattended power test"
make_stick
(vm '-- --power-test 1') | tee "$log" || true
mcopy -o -i "$stick" ::dumbfw-log.txt "$saved" || : >"$saved"
for load in cpu cells bluetooth; do
    [ "$(grep -cE "^\[.*\] volts load=$load on=true" "$saved" | tr -d '\r')" -ge 10 ] || bad "$load: not 10 times on"
done
want '^\[.*cpu load: [0-9.]+% of the CPU was free' "$saved"
want '^\[.*wakeups/s over .*switches=' "$saved"
want '^\[.*power test: done' "$saved"
want 'settings: perkins: on' "$saved"
want 'dumbfw: shown: power test done' "$log"
switched_off
[ "$(grep -c 'dumbfw: cells: asleep' "$log")" -ge 10 ] || bad "the cells were not switched"
[ "$(grep -c 'fakechip: power on' "$log")" -ge 5 ] || bad "bluetooth was not switched"
want '^==== dumbfw power test \(continued\) ====' "$saved"
[ -z "$(grep -E '^\[.*\] (volts|gauge) ' "$saved" | sort | uniq -d)" ] || bad "the log repeats itself"
mdir -b -i "$stick" :: | grep -q dumbfw-hardware.txt || bad "no hardware state"
if grep -E 'Oops|BUG:|panicked' "$log"; then bad "see above"; fi
;;

unknown)
echo "== an unknown model"
make_stick
(vm fake_display.model=8) | tee "$log" || true
want 'dumbfw: unknown model .*back to stock' "$log"
want 'reboot: Restarting system' "$log"
if grep -E 'dumbfw: (gadget|usb|.*bluetooth)|Oops|BUG:|panicked' "$log"; then bad "see above"; fi
;;

deep-sleep|charging)
echo "== $CASE"
make_tree
make_profile
make_stick
(vm "$CASE fake_power.on=1" $with_profile) | tee "$log" || true
mcopy -o -i "$stick" ::dumbfw-log.txt "$saved" || : >"$saved"
want 'DUMBFW-TEST RESULT: PASS' "$log"
if grep -E 'BAD|Oops|BUG:|panicked' "$log"; then bad "see above"; fi
want 'dumbfw: shown: (power off|battery empty)' "$log"
want 'dumbfw: USB-C: back to its PORT pin: Ok' "$log"
switched_off
if [ $CASE = deep-sleep ]; then
    want 'deep sleep: gauge .*slept Ok' "$saved"
    # The kernel sleeps only without the cells and the Bluetooth chip, which stays off between
    # the first two.
    tr -d '\r' <"$log" | awk '/^\[.*cells: asleep/ {cells = 0} /^\[.*cells: awake/ {cells = 1}
        /^fakechip: power on/ {chip = 1; starts++} /^fakechip: power off/ {chip = 0}
        /^\[.*fake-power: deep sleep/ {n++; if (cells || chip || n == 2 && starts) wrong++; starts = 0}
        END {exit !(n == 4 && !wrong)}' || bad "not four times asleep with all off"
fi
;;
*) echo "unknown case $CASE"; exit 2 ;;
esac

if [ $fail = 0 ]; then echo "PID1 RESULT ($CASE): PASS"; else echo "PID1 RESULT ($CASE): FAIL"; exit 1; fi
