# bread-dumbfw: dumb USB and Bluetooth braille firmware for HumanWare/APH readers

A tiny Linux that boots from a USB stick (through HumanWare's own marker file, as leaven does) and turns the reader into a USB
HID braille display, and a Bluetooth one too. It speaks two protocols:

- HumanWare's own HID protocol, which BRLTTY's `hw` driver and NVDA's Brailliant driver
  use for the BI 40X and its siblings.
- The standard HID braille display protocol (usage page 0x41), which VoiceOver and NVDA's
  "Standard HID Braille Display" driver use.

On the reader it only changes `bootinprod` (whether the next start is from the stick), the settings you
switch on the status line, and the devices you pair. Installing it on the reader's own
storage is optional.

What is here:

| Part | What it is | Tested |
|---|---|---|
| `src/bin/dumbfw.rs` | The firmware: USB HID gadget ↔ cells and keys | BI 40X with NVDA over USB (2026-12-08); end to end in QEMU with BRLTTY |
| `src/bin/dumbfw/` | Its parts, a file each: USB, keypad and buttons, connections, Bluetooth, setting the clock, the settings, battery, USB-C port, deep sleep and switching off, stick, eMMC, and the power and deep sleep tests | `cargo test`; in QEMU |
| `src/testers/keytest.rs` | Key tester image: records every key's scan code and writes the firmware's key map | BI 40X (2026-12-08), BI 20X (2026-12-22); in QEMU with a simulated user and USB stick |
| `src/uart.rs`, `src/hci.rs`, `src/bluez.rs` | The chip's serial port, Bluetooth HCI commands, and the kernel's Bluetooth stack without BlueZ's daemon | `cargo test` |
| `src/btchip.rs`, `src/nxp88w8997.rs`, `src/rtl8723ds.rs` | Starting the Bluetooth chip: what all models share, the BI 40X's, and the other models' | `cargo test`; the BI 40X's in QEMU with a simulated chip; BI 40X; BI 20X |
| `src/bthid.rs`, `src/sdp.rs` | The display over Bluetooth: pairing, the service record, the HID channels | `cargo test`; in QEMU with a simulated phone; BI 40X with a PC and an iPhone |
| `src/charging.rs`, `src/bq25895.rs`, `src/bq24075.rs`, `src/tusb320.rs`, `src/cc.rs`, `src/usb3751.rs`, `src/rt9428.rs` | Charging, whichever chips the model has: the two chargers, the USB-C chip, the USB-C offer without that chip, the kind of USB source, and the fuel gauge | `cargo test`; the BI 40X's in QEMU; BI 40X; BI 20X |
| `src/model.rs` | The model and the cells' type, from the EEPROM | `cargo test`; in QEMU |
| `src/settings.rs`, `src/stock_xml.rs`, `src/partition.rs` | Stock's settings, and writing them safely | `cargo test`; in QEMU, with power cuts while saving |
| `src/hosts.rs` | USB and the five Bluetooth slots: which one is active, pairing mode, each one's braille and link key | `cargo test`; in QEMU with two simulated devices |
| `src/messages.rs` | What the firmware itself says on the cells, at most 20 characters, by kind | Checked while building |
| `src/hid.rs` | The HID protocol bytes | `cargo test`: they equal the C version's, and the report descriptor stock's (`src/golden-c.txt`) |
| The rest of `src/` | Shared helpers, keys, status lines, sound, logging: the top of each file says what it is | `cargo test` |
| `vm/` | QEMU test harness (test doubles stay in C) | Runs in a container and CI |
| `device/` | Builds the reader images: the kernel's config, the device trees and the RAM disk | Builds; DTB checked |
| `device/drivers/` | The reader's kernel drivers (display, keypad, restart marker, speaker): from [leaven](device/drivers/README.md), with dumbfw's changes | Builds; BI 40X |

## Build and test

You only need Docker. On Windows, `wslc` does too: it comes with WSL, and the script uses it
when there is no Docker. Run it from Git Bash there. `CONTAINER=...` picks another program
that takes Docker's commands.

```sh
sh scripts/docker.sh all      # everything below, in this order
sh scripts/docker.sh check    # Clippy and the unit tests: seconds, once compiled
sh scripts/docker.sh test     # VM tests only
sh scripts/docker.sh device   # reader images only
```

Building the container takes about 1 minute. The first run after that takes about 15 minutes:
it downloads the kernel, U-Boot and Debian's armhf BRLTTY, and builds two kernels. Later runs
reuse the `dumbfw-work` volume.
The images land in `out/flash-keytest/` and `out/flash-dumbfw/`.

The VM tests run side by side, one QEMU per CPU (change it with `VM_JOBS`), longest first.
Each prints one line; a failing one also prints its output. All output is in `results/` in
the work volume. To run only some, use
`sh scripts/docker.sh test TESTS="pid1-slots dumbfw"`; the names are in `vm/run-all.sh`.

The firmware is Rust: Debian's rustc, static armhf, without NEON, which the reader's
Cortex-A5 lacks. The last C version is tagged `c-final`. `.github/workflows/test.yml` runs
everything in CI, without privileges or KVM.

### What the VM tests prove

- **`vm/run.sh`**:
  - BRLTTY 6.7's `hw` driver (Debian armhf) finds the firmware over USB, using `dummy_hcd` inside one VM.
  - It identifies a BI 40X with 40 cells, taking the count from report 5's size.
  - Cells written through BrlAPI reach the display bit for bit.
  - Dots, space, command, thumb and routing keys and chords arrive as the right HumanWare key codes.
  - A power button press reaches the firmware but not BRLTTY.
  - The connect beep plays on the VM's virtio sound card.
  - As a Mantis: every key, and those that change with Fn, arrive through Linux's own keyboard driver
    while BRLTTY has the braille display. A stopped firmware trips the VM's watchdog (an i6300esb).
- **`vm/run-keytest.sh`**:
  - The key tester runs as PID 1 against a virtual USB stick.
  - A simulated user reads each prompt off the fake cells and presses the key.
  - The key map written to the stick must equal `vm/keymap.txt`.
  - The routing keys are pressed as a fast swipe, about 10 ms per key.
- **`vm/run-pid1.sh`**:
  - The firmware runs as PID 1, as on the reader. It takes its key map from a virtual
    stick, not the built-in BI 40X map, and saves its log there before binding USB.
  - BRLTTY has the display. With perkins off, dots and space stay on the reader.
  - With BRLTTY gone, a host on usbfs speaks the standard protocol as VoiceOver would. It
    sends the identifier, writes cells, reads both reports back, and gets dots, routing,
    thumb and command keys as standard input reports, but no dots with perkins off.
  - The firmware reboots when Home is held for 3 s.
  - Keys switch sound, the keyboard and Bluetooth. The simulated chip really starts and stops, and
    gets its firmware each time, also after a crash. Those settings change in stock's
    file, and Bluetooth on ends airplane mode there.
  - The slots, pairing mode, volume keys and remembered connection work with keys.
  - A simulated phone pairs with a slot, reads the service record and the cell count, writes
    braille and gets keys. It stays connected while USB is in use. After it leaves, a key
    calls it back with the saved link key; after its link times out, the reader calls it
    back. It takes over from an empty slot, but not from USB, and can end the pairing and
    pair again.
  - A second phone pairs with another slot and speaks the standard protocol, as an iPhone.
    The first may not break in, and switching between them works, also quickly. Its link
    times out in the background and the reader calls it back. When it then forgets the
    reader, its slot is emptied. Windows may
    behave differently.
  - A dead chip changes no setting, and a partition marked as damaged is not written to.
  - With an unknown model, it goes back to stock before USB and Bluetooth start.
  - Without a USB controller, the cells show `usb failed` and the rest works.
  - Without stock's settings files, saving a setting makes them.
  - With a chip that hangs during its firmware load, the USB connection, the keys, saving a
    setting and rebooting still work.
  - The VM is killed five times while settings are being saved. Each time the partition is
    sound and holds the old or the new file.
  - Deep sleep comes only with the cells and Bluetooth off, and not with a stick or a charger in.
    Keys and Bluetooth work after it. A sleep that fails isn't tried again for an hour, and the
    reader still switches off in time.
  - A PC that is there from the start takes over from a remembered slot that isn't connected.
  - The charger gets stock's values, also after a reset, and the input limit that the USB-C
    source offers. A chip that doesn't answer for a while does no harm. Charging stops when full,
    a PC isn't taken for a charger, and an empty battery switches the reader off.
  - Not covered: the reader's SDIO controller, serial port, pins and clock, and the radio.

The VM swaps the reader's hardware for test doubles behind the same interfaces:
- `vm/fake_display.c` provides `/dev/brailledisplay` plus `nb_cells` and `cells_model`.
  Like the real driver it refuses writes until the model is set. It also has a BI 40X's EEPROM.
- `vm/fakechip.c` is the BI 40X's Bluetooth chip on its serial port, with the two simulated
  devices, and `vm/fake_sdio.h` its SDIO side, behind the real `/dev/radio` driver.
- `vm/fake_power.c` is its gauge, charger, USB-C controller and clocks, and a deep sleep that
  takes no time. `vm/hwtest.c` plugs in chargers and lets hours pass.
- A `uinput` keypad emits the same `MSC_SCAN` events as the keypad driver.

## On the reader

Copy the contents of one `out/flash-*` folder, and nothing else, to the top level of a
FAT32 stick. With the reader on the main menu, plug the stick in: stock reboots into it.

A kernel crash in the log only has addresses. `System.map` gives the function: the last
one at or below the address. Use the file built with that image; it is never installed.

### 1. Key tester (`out/flash-keytest`)

1. The cells show `keytest`, then `press dot8`. Press dot 8, which skips
   keys from then on.
2. One prompt per key follows: dots, both space bars, `command1` … `command6`, the four
   thumb keys, Home and volume down (not where it is a button instead of a keypad key).
   **Dot 8 skips a key your model doesn't have.** No key for 20 s also skips.
   On a Mantis, Enter takes the place of dot 8, and only some of its keyboard's keys are asked for.
3. `routing dot8 skips`: press every routing key once, from left to right.
   Dot 8, or no key for 20 s, ends the run; the key map is then `dumbfw-keymap-partial.txt`,
   which the firmware doesn't read, so its built-in map stays in use. A Mantis always gets that name.
4. `other keys then wait`: press any key not asked for yet, including power and
   volume (shown as `button …`), then wait 20 s.
5. `done remove usb`: unplug the stick, and the reader reboots to stock.

On the stick:
- `dumbfw-keymap.txt` is the key map. Keep it: the firmware reads it from the stick.
- `keytest-log.txt` holds every raw key event, after a read-only snapshot of the hardware
  taken before the first prompt:
  - to find what uses power with nothing to do: the TUSB320 registers (USB-C switch state),
    the pin registers of all five PIO banks, `/sys/kernel/debug/gpio`, the kernel's clocks
    (`clk_summary`) and supplies (`regulator_summary`), and `/proc/interrupts`;
  - to tell hardware versions apart, under `chip ids`: SoC, cell type, USB-C controller,
    charger, fuel gauge, keypad firmware, codec and eMMC, without serial numbers, plus the
    memory type and the DDR controller's low-power setting as the bootloader left it.

### 2. Firmware (`out/flash-dumbfw`)

The BI 40X's and BI 20X's key maps are built in, recorded on real readers, and the Mantis's,
from stock 2.6. For other models, put `dumbfw-keymap.txt` from the key tester on the stick
too. The map on a stick goes before the built-in one, so don't start another model from it.

**Marker files** on the stick, all empty:

| File | Read | Does | Afterwards |
|---|---|---|---|
| `boottoprod.cca106dead404bcdbfa2092c5c89ffda` | at boot | HumanWare's own marker: stock only starts a stick that has it, and dumbfw doesn't use one without | kept |
| `dumbfw-emmc-install` | at boot from the stick | installs the eMMC boot (below) | deleted once done |
| `dumbfw-emmc-uninstall` | at boot from the stick | removes it | deleted once done |
| `dumbfw-sleep-test` | at boot from the stick | tests deep sleep (Design decisions) | deleted |
| `dumbfw-power-test` | stick plugged in later | the power test (Measuring battery drain) | deleted |
| `dumbfw-hci-trace` | at boot, or plugged in later | the Bluetooth trace, from then until switched off | kept |

1. **Start.** The cells show `starting`, then `log saved` for 3 s: the boot log and `dmesg` are
   in `dumbfw-log.txt`, and the stick can come out. Then the status line appears.
2. **Connect the PC.** The cells show `braille display` until the screen reader sends
   braille. Once the link has held for half a second, the reader plays two rising notes for
   connected and two falling ones for disconnected. Disconnected, the status line returns.
   A charger gives a chord and `charger connected` 3 s after it is plugged in, and a lower
   chord and `charger disconnected` when it is unplugged; a computer only has its USB notes.
3. **Press Home** to switch between the PC and the status line. On the status
   line no key reaches the PC, and the thumb keys go through its four lines: right and next
   forward, left and previous back.
   - `BI 40X    86%   usb   ⡇⣀   ⢾⡱   ⣎⣱   ⢎⡱`: the model; the battery; the connection in use;
     Bluetooth; sound on ⢾⡱ or off ⢾⣀; the braille keyboard on ⣎⣱ or off ⣮⣵; external power.
     On 20 cells there is no model, and the gaps are one cell. The Mantis has no braille
     keyboard, so no symbol or switch for it.
     - The connection: `usb` with a PC, ⣀⣀⣀ without, or `bt1` to `bt5` for a Bluetooth slot.
       ⣿⣿⣿ means that the BI 40X's USB-C port took the wrong role, which shouldn't happen, as
       dumbfw makes it device only.
     - Bluetooth: ⣀⣀ off, ⡇⣀ on, ⡇⢸ this slot has a device but it isn't connected, ⡷⢾
       connected, those two in turn while pairing. At start it is ⣀⣀ until the chip is ready.
     - Power: ⢎⡱ charging, ⣿⣿ plugged in but not charging, mostly because the battery is
       full, ⣀⣀ not plugged in.
   - `2026-09-29   14:51:43`: local date and time, dashes when unknown. You can set it, see below.
   - `Brailliant BI 40X`: the model's full name.
   - `open settings`: a routing key above it opens the settings, see below.

   **Home, volume and power** never reach the PC.
   - Only exact combinations work. With any other key down, the PC is told that all keys are
     up, and no key works until they are.
   - Power is the exception: it always works and never combines.
   - Press Home first. Only with a volume key does either order work.
   - Press dots and space bars last: while one is down, the keypad reports no other keys.
   - With the braille keyboard off, dots and space bars do nothing, unless Home is down.

   **Messages** cover the cells for 3 s.
   - A new one replaces the last of its kind (connections, settings, the charger, what is
     saved, installing and tests) and goes before the others, which all stay 3 s more:
     `log saved, installed`.
   - What the reader is busy with, such as `installing` or `power off`, shows alone until it is
     done.
   - A routing key takes them all away and does nothing else. Home does too, and changes the view.
   - The thumb keys pan what is longer than the cells, and stop at both ends; each press shows
     it for 3 s more.
   - Typing goes on when the braille is under it: dots, space bars and the Mantis's keyboard
     reach the host. Any other key releases them there, and none reaches it until all are up.

   **See details** with a routing key above one of these. They show for
   10 s. A comma at the end means there is another page: the thumb keys go through them as
   through the lines. A routing key goes back to the status line, Home to the
   braille.
   - The model, on the first or third line: its serial number, and the firmware's image on
     the eMMC, or `started from usb`.
   - The battery: its charge and voltage.
   - `usb`: the protocol the host's screen reader uses, `humanware` or `standard`, or `unknown`
     until it has sent something. With no PC, phone or tablet connected, `no host`. For 3 s.
   - `bt1` to `bt5`: the device's name and, while it is connected, its protocol, the signal's
     strength, how clean it comes in (BI 40X only), and how many of the 79 channels are free of
     interference: `GIJS, humanware, -37dB, quality 95%, 74 channels`.
   - The power symbol: `no external power`, or whether it charges and with how much current,
     the kind of power source, its voltage and the input limit. Other models than the BI 40X
     show no current or voltage.

   **Switch something** with the routing key right above its symbol on the first line.
   A message confirms it, and it is saved in stock's settings; `setting not saved`
   means that it works until the reader restarts.
   - Sound: `sound: on` or `sound: off`. Off, the reader makes no sound at all. Volume up held for
     2 s switches it on, volume down off, in both views. The Mantis has no volume buttons.
   - The keyboard: `perkins: on` or `perkins: off`. Home with one
     space bar does the same in both views.
   - Bluetooth: `bluetooth: on` or `bluetooth: off`. Home with volume up
     switches it on, Home with volume down off, in both views; on the Mantis Fn + Backspace and Fn + Enter.
     - Off cuts the chip's power, and a Bluetooth slot in use goes to `usb`.
     - On takes 3 s on the BI 40X, with `bluetooth starting` meanwhile. Until it is ready, switching again
       only gives a message such as `bluetooth starting` or `bluetooth stopping`.
     - If switching it on ends in `bluetooth failed`, that is not saved.
     - Stock's airplane mode keeps it off at the start. Switching it on here also ends that
       in stock's settings.

   **Set the date and time** on the second line, unless it shows dashes.
   - Press a routing key above the year, month, day, hours, minutes or seconds: dots 7 and 8
     show under it.
   - The right and next thumb keys add 1, the left and previous ones take 1 off. A field goes
     round at its end, the years from 2026 to 2037, and the clock runs on.
     A day the month lacks becomes its last day.
   - A routing key above the same field saves it and stops; above another field it saves and
     goes on with that one.
   - A routing key anywhere else, or Home, cancels: `canceled`. When a host connects or leaves,
     you choose another connection or the cells go off, nothing is saved either.

   **Change the settings** with any routing key once they are open: the cells show the new value
   at once, and it is saved. The thumb keys go through the settings as through the lines, and
   Home goes back to the first line.
   - `perkins: on` or `perkins: off`: the braille keyboard. Not on the Mantis.
   - `bluetooth: on` or `bluetooth: off`, with `bluetooth starting` or `bluetooth stopping`
     meanwhile. Off, a slot in use goes to `usb`, and the settings stay open.
   - `slot: bt1` to `slot: bt5` or `slot: usb`: the connection in use. Each press takes the next,
     as volume up does. The settings stay open when it connects.
   - `sound: on` or `sound: off`.
   - `daylight saving: on` or `daylight saving: off`: on, the clock is an hour later.
   - `sleep: 5 min`: when the cells go off. Each press takes the next of 1, 2, 3, 5, 10, 15, 30,
     45 and 60 minutes and `sleep: never`.
   - `power off: 3 h`: how long after that the reader switches off, 1 to 4 hours or
     `power off: never`.
4. **Choose the connection:** USB or one of five Bluetooth slots. Over
   Bluetooth it works like stock's display.
   - **Home with command 1 to 5** goes to `bt1` to `bt5`, **Home with command 6** to `usb`.
     Dots 1 to 6 do the same as the command keys, which the BI 20X doesn't have.
     `bt1: ` and the device's name show for 3 s, or `bt3: empty`, then the braille of that
     device, or the status line if it isn't connected. With Bluetooth off you can still
     choose a slot, but nothing connects until you switch it on.
   - **Volume up and down** go round `bt1` to `bt5` and `usb`, empty slots too, when
     released. The reader only looks for the slot's device once its name has gone after 3 s,
     so going past a slot wakes nothing. Home with a command key looks at once.
   - **To pair, hold Home with command 1 to 5 for 2 s**. `bt4 pairing` shows for 3 s, and
     then the status line with `bt4` and ⡇⢸ and ⡷⢾ in turn. On the PC, add a Bluetooth
     device and choose the model's name (`Brailliant BI 40X`) with the serial number; there is
     no code to compare. `paired: ` and the device's name show for 3 s. Only then does the slot's old
     device, if any, go. Any key or button, or 3 minutes without a device, stops it:
     `pairing stopped`, and the connection from before is back. A long low note says pairing
     has started, and comes back softly every 10 s while it lasts; three falling notes say
     it stopped without a device, also when Bluetooth goes off. With Bluetooth off it only
     says `bluetooth: off`.
   - **To empty the active slot, hold Home with command 6 for 2 s**: `bt1: empty`. Its device
     can't connect until it is paired again. Otherwise `bt1 already empty`, or on USB
     `no slot in use`.
   - **Devices paired in stock** work here too. The first time, while there is no slots file
     yet, the firmware takes over the five most recently connected, the last one in `bt1`;
     the reader still starts on USB. After that each firmware keeps its own keys: a device
     paired in one has to pair again in the other. The PC sees one reader, as both use the
     chip's own address.
   - The reader calls the slot's device when you choose the slot, when Bluetooth goes on, and
     on any key that isn't the reader's own (volume, power, Fn, Home and what is pressed with
     Home, Fn's slot keys, Backspace and Enter), while it isn't connected.
     It tries twice in a row, 5.12 s each (the time to search all frequencies once), then four
     more times with a pause of 5, 10, 15 and 20 s before each, and stops after 82 s. Devices in
     a slot can also call the reader.
   - When a device ends the connection, the reader waits until you press one of those keys
     or change slots: calling could wake a PC that just went to sleep. After a timeout (out of range) it calls the
     device back on its own at once, with a series like that, also in the background.
   - A device that has removed the reader is removed from its slot (`bt2 unpaired by
     host`). Another failed link key check shows `bt2 key check failed`, and then the reader
     waits as above.
   - The reader plays three rising notes when the device in use connects and three falling
     ones when it disconnects. Switching Bluetooth on gives the same high note twice, off
     the same low note twice.
   - Three Bluetooth devices can be connected at a time, besides USB: the one in use, and two
     in the background. Those get no keys, but their braille is kept, so going back to one
     is instant.
   - A device from another slot can connect by itself and then takes over, but not from
     one with a screen reader, nor from a PC on USB that is in use. In that last case it
     connects, and you can go to it.
   - A PC that is plugged in takes over if the slot in use isn't connected, also when it was
     plugged in at the start.
   - The connection in use is remembered when the reader restarts, unless Bluetooth is off
     or stock's airplane mode on: then it starts on USB.

   On the 20-cell models, the key on PE24 does nothing for now.
5. **Press power** to turn the cells off, and again to turn them on. In
   between nothing else wakes them and no key reaches the PC. Holding Home or power still
   works.
   - **The cells also sleep after the time in the settings** (stock's "sleep timeout", rounded
     to the nearest choice; 5 minutes by default): on the status line without a key press, with
     a PC without a key press or new braille. A blinking cursor doesn't count. Any key then
     wakes them and does nothing else. New braille, a charger plugged in or out, and the slot
     in use connecting or disconnecting (also a device that takes over) wake them too.
   - Either way only the cells and their voltage are off; USB stays connected. A stick
     plugged in meanwhile is only noticed once they are on again.
   - **Three minutes after the cells, the reader goes into deep sleep**, as stock does, if
     nothing is plugged in. Bluetooth goes off too, so then only power or a cable wakes it.
   - **After a longer sleep the reader switches off**, also with a PC or phone connected, as
     the battery would drain almost as fast as in use. The time is in the settings (stock's
     "auto power off", 3 hours by default), counted from when the cells went off. Keys and new
     braille start it again, also while power keeps the cells off. It doesn't run while the
     battery charges. With the sleep timeout set to never, only cells turned off with power
     count as asleep. Switching off loses the session's log, unless the stick went in first.
6. **Plug the stick back in** to add what is new in the session's log to `dumbfw-log.txt`. After
   `log saved` the stick can come out again. `log not saved`: it is full or damaged.
7. **Hold Home for 3 s** to leave: the reader reboots to stock. Without a key map that has
   Home for this model, hold dot 8 for 5 s instead: the keypad driver
   knows that key by itself.
8. **Hold power for 2 s** to switch the reader off: two quick low notes say it can be let
   go. Pressing power again starts stock, or dumbfw
   if it is on the eMMC.

The reader also stops by itself:
- If the firmware hangs, the kernel's softdog resets the reader to stock 30 s later. It
  can't catch a kernel hang.
- If it finds neither the keypad nor the buttons within 20 s of boot, it shows `no keys`
  and reboots to stock.
- Below 3% on the fuel gauge itself, read twice (10 s apart) with no cable attached, it
  shows `battery empty` and switches off.

### Measuring battery drain

Without a meter, the fuel gauge is the instrument. Once a minute, and when
the state changes, the firmware logs a line like
`gauge 02=c740 04=54bf asleep=false bt=Some(true) bt_host=true pairing=false attach=0 power=Some(false) test=off`:
the RT9428's raw cell voltage (0x02, 78.125 µV per step) and charge (0x04, 1/256 % per
step), then the state. The gauge has no current reading (0x16, a MAX17048's CRATE, reads
`ffff`), so the results are relative drain rates, not milliamps.

    uv run scripts/drain.py D:/dumbfw-log.txt

This fits a line to each run of samples in one state, and prints %/h, mV/h and hours from
100% to empty per state. Runs under 10 minutes don't count; a state with
only those is listed apart.

**Don't compare states within one session.** The gauge works out the charge from the voltage,
so the rates change with the battery level by more than most loads do: a test that began and
ended in the same state gave -86 and -55 mV/h. Use the power test for that. For real
Bluetooth use, compare normal sessions on battery over the same stretch of charge.

Another line each minute, `wakeups/s`, lists what interrupted the CPU and how often, and the context
switches. It is exact, so it shows changes too small for the voltage, such as a slower
timer. The log holds 1 MiB, days of these lines; what comes after that is lost.
A minute in which Bluetooth came on includes loading the chip's firmware: on the BI 40X about 15,000
interrupts of the radio's SDIO controller (`35:Level`, no handler once loaded) and one DMA
interrupt per piece. Over 60 s that looks like 260/s; after it, the radio is quiet. The power
test's voltages leave out the first 10 s after each switch, and with them the loading.

**Power test:** takes 1 hour and 18 minutes, unattended.

1. Put an empty file named `dumbfw-power-test` on the stick.
2. Charge the reader, then unplug the charger and any PC. Turn Bluetooth off on nearby
   hosts, or one may connect during the test (`bt_host=true`).
3. Plug the stick into the USB-A port while the firmware runs. The cells show
   `power test started`, or `unplug charger first`. Starting deletes the file, so the test
   runs once.
4. **Leave the stick in until the reader switches off.** A stick draws power itself: an idle
   one pulled the voltage down by 11 mV, twice as much as a busy CPU. `drain.py` leaves out
   the minutes in which it was plugged in or out, but the `whole test` line is then no good
   for comparing. Without the stick the reader stays on at the end, and keeps the log until
   the stick comes back.

After 15 minutes for the voltage to settle, the test switches one load at a time off and on
every minute, 10 times on, and logs the voltage each second. A load pulls the voltage down at
once, so comparing each minute on with the minutes off around it cancels the battery's decline:

| Minutes | Load | On | Off |
|---|---|---|---|
| 21 | `cpu` | kept busy | as usual |
| 21 | `cells` | awake | asleep |
| 21 | `bluetooth` | on, without a host | off |

`drain.py` prints per load how far it pulls the voltage down, with the uncertainty and a very
rough share of what the reader draws. A load that is too small to see is marked as such. The
last line, `whole test`, is for comparing two builds: start both from the same charge, with
the same stick.

- The stick gets the log after each load. It also gets `dumbfw-hardware.txt`: the kernel's
  clocks, power supplies and sound chip parts, to find hardware that is on for nothing.
- For a first look, stop after about 40 minutes: the CPU comes first, and its step should be
  the clearest. Holding Home stops the test, by rebooting to stock.
- No setting is saved. Bluetooth goes back to its setting at the end.

## Design decisions

- **FunctionFS, not the kernel's `f_hid`.**
  - BRLTTY and NVDA send cells as SET_REPORT control requests, but BRLTTY also requires
    an OUT endpoint 2. Linux 6.6 `f_hid` stalls SET_REPORT whenever an OUT endpoint exists.
  - FunctionFS handles both in userspace, answers GET_REPORT for the capabilities
    report, and needs no kernel patch.
- **HumanWare's protocol as the drivers read it:**
  - vendor usage page 0x93
  - feature report 1: capabilities, cell count at byte 24
  - input report 4: zero-terminated list of pressed key codes, 46 bytes
  - output report 5: `[5, 1, 0, count, cells…]`, sized 4 + cells, because both drivers take the cell count from it
  - feature report 6: keep-awake, also taken as an output report, as BRLTTY sends it
  - input report 7: powering off
- **The standard protocol** (usage page 0x41, `hid::standard_descriptor`) is a second
  top-level collection in the same report descriptor, with report ID 0x20, as stock's. The
  descriptor is stock's 40-cell one byte for byte (`cargo test`).
  - input: dots 1-8; Space; Pan Left and Right (thumb left and right); D-pad Left and
    Right (thumb previous and next); a Router Key per cell; and the command keys in the
    first of stock's two Screen Reader Controls collections.
  - As in stock 2.6, whose terminal gives each key the bit of its code: C1 to C3 are the
    left controls' D-pad Left, Pan Left and button 0x23, C4 to C6 the right controls'
    D-pad Right, Pan Right and button 0x24. The second collection stays empty. With 40
    cells and VoiceOver on iOS, stock sends two or more command keys at once as dots with
    Space instead; dumbfw doesn't.
  - The same report twice in a row isn't sent, as from a second space bar while the first
    is down: a host might take it for a new press.
  - output: a byte per cell, the 8-dot cell usage 0x04 as stock and Apple use it.
  - feature: the screen reader's identifier, 16 bytes, which VoiceOver sends. Logged only
    (`VoiceOver on iOS`).
- **Which protocol:** both are offered at once, as stock 2.6 does, and the keys go out in the
  one the host last sent a report in, which the log names. NVDA prefers HumanWare's, unless you
  choose its standard driver.
- **The Mantis's keyboard** is an ordinary HID keyboard with stock's descriptor, report ID
  0x10: Ctrl, Shift, Alt and Windows, and up to 8 other keys. Which character a key gives is
  up to the host's layout. Our volume keys follow as report ID 0x11. Over USB it is
  interface 1, IN 3.
- **USB endpoints** IN 1 / OUT 2 on interface 0, matching BRLTTY's "firmware 1.1" entry. The
  VM patches `dummy_hcd` so it can hand out those numbers. The reader's `atmel_usba` gives
  them too: NVDA works on a BI 40X.
- **The USB pull-up follows the cable** (the USB-C chip, or PA5 without one), as the USB
  controller has no VBUS line. Without a cable it is off, so a PC connects anew with each
  cable, and a charger is never taken for a PC.
- **The reader's own USB IDs (1C71) and product names, by model.**
  - The model comes from the EEPROM (`src/model.rs`). If it, or the type of its cells, is unknown or unreadable, the reader goes back to stock.
  - The Mantis, Chameleon, BrailleOne and eReader each get their own PID, as in stock, NVDA
    and BRLTTY. `_HWQT40` gets the Mantis's, which those two know.
- **Keys:** our keypad driver (leaven's, in `device/drivers/`) also emits each raw
  controller event as `MSC_SCAN`.
  - The firmware maps scans to HumanWare codes from a text file, so the key tester's
    output drops in without a rebuild.
  - The driver itself only gives dot 8 a key code, for the way back to stock.
- **Second space bar and Home:** neither protocol gets them as keys of their own. Both space
  bars send Space, held while either is down. Home is code 255 in the key map.
- **Buttons:** power and volume aren't on the keypad controller but on SoC GPIOs. So is
  PE24, `ok` in the stock DT: Home on the Mantis Q40; the BI 20X has no such button.
  Each model's DT (`device/dts/`) has a `gpio-keys` node with the stock DT's pins and pin
  settings. The exception is volume down on the BI 40X: keypad scan 124, code 254 in the
  key map.
- **Connections:** `src/hosts.rs` has the slots, pairing mode and each host's own braille,
  so that switching shows it at once. Only the active host gets keys.
  - The slots and the active one are in `userprofile/dumbfw-slots.txt` on stock's profile
    partition, saved 2 s after a change or before a restart. Stock's own list of devices
    (`wirelessprofile/known_hid_devices.json`) has no slots, and stock drops fields it
    doesn't know. It is only read, as are stock's link keys.
  - A slots file that is there but can't be read is never saved over until the next restart,
    as that would lose every pairing. A failed save is tried again 30 s later and before a
    reboot.
  - Names, addresses and link keys of devices never go to the log.
  - A device's name is only taken once it has connected with its key: anyone can send a name
    with a paired device's address.
- **Status lines:** `src/status.rs` has the text, `Shared` in `dumbfw.rs` decides what is
  on the cells. The cells are written when their content changes, and each second only while
  the clock shows or while pairing.
- **Sleep:** `src/sleep.rs` has the timer and tells new braille from repeats and a
  blinking cursor (one cell going back and forth).
  - Our display driver (`device/drivers/`) has `cells_off`: pins down, then the
    200 V off, the sequence it already uses at shutdown. The next write turns them on.
  - It also turns off the cells' 5 V, unless a stick is in: USB-A uses the same.
  - A wake-up by key swallows the whole chord; holding Home or power still works from sleep.
- **Deep sleep:** `src/bin/dumbfw/shutdown.rs` uses the kernel's suspend to RAM (`ulp0`, as stock uses).
  - The Bluetooth chip loses its power first and gets its firmware again when the cells wake.
  - Power, a charger or a cable wakes it (`device/dts/`), and so does the SoC's clock, at
    least every hour, to check the battery and the time to switch off. That clock needn't
    have the right time. Tried on the BI 40X and a BI 20X.
  - The log has the fuel gauge's values before and after. If the kernel doesn't sleep, the
    firmware tries again an hour later.
  - **Testing it:** put an empty file `dumbfw-sleep-test` on the stick, start dumbfw with
    nothing else plugged in and leave the stick in. After 20 s the kernel tries each part of
    going to sleep, and then sleeps for a minute. The cells show `sleep test ok` or
    `sleep test failed`. The log is saved before each part, so after a hang it ends with the
    one that hung. The watchdog doesn't run in deep sleep, so it can't reset the reader then.
- **Clock:** the BI 40X keeps the time in a DS1337 on I2C, the other models in the SoC's clock
  (right after a restart on a BI 20X), both as in their stock DTs. The kernel sets its own
  time from it at boot, like stock's, and the firmware shows the kernel's. The hardware clock
  is never set and keeps UTC.
  - Local time comes from stock's `userTime.xml`: an offset, plus an hour if the user switched
    daylight saving on. The offset is the time the user once chose minus the clock's, so it
    differs per reader. Stock takes the seconds as 00: 3574 s instead of an hour, say.
  - Without usable values there, as before the user first sets the time, the clock's own time is
    shown.
- **Stock's settings:** `src/settings.rs` reads `globalConfig.xml` and `userTime.xml` from
  `userprofile` on stock's profile partition (`mmcblk0p6`) at boot. If anything can't be
  read, stock's default applies.
  - "Disable perkins in terminal" (`DisablePerkinsInTerminal`): when on, dots 1-8 and both
    space bars are not sent to the host, the same keys stock's 2.6 terminal drops. The
    default sends all keys.
  - `Beep`: when off, the reader makes no sound. The default is on.
  - `BluetoothEnabled` starts the Bluetooth chip, unless `AirplaneMode` is on.
- **Saving settings:** stock formats the profile partition when it fails to mount, so
  `src/partition.rs` is careful with it.
  - The kernel refuses writes to it, except while a setting is saved. A read-only ext4
    mount alone can still write.
  - To save, the partition is mounted for a moment, as stock does, which replays the journal if
    needed. Only the one value changes; a missing value, or a missing or empty file, is made. The
    new file is synced next to the old one and then takes its place, so a power cut leaves one or
    the other (stock empties the file and writes it again). After unmounting it is read back.
  - A file that is cut off or looks different, or a partition ext4 marked as damaged, is
    left alone. Nothing is ever repaired or formatted.
  - It happens in a thread, so keys and braille never wait. A reboot or power-off waits
    for it, at most 5 s.
- **Bluetooth on the BI 20X and the Mantis:** `src/rtl8723ds.rs`.
  - The kernel's driver (`hci_h5`) loads the Realtek RTL8723DS's firmware from linux-firmware
    over the serial port, at 1.5 Mbaud; stock uses 4. The driver itself waits
    0.6 s first: `fix_hci_h5` in `scripts/fetch.sh` makes that 0.25 s, as the chip answers
    132 ms after it goes on (100 starts on a Mantis). It also drops unsent bytes when
    Bluetooth goes off, as closing the port could wait 30 s for them.
  - It gets the port only when Bluetooth goes on, so it doesn't hold up the start.
  - PE25, the datasheet's BT_DIS#, switches it. PB16, stock's `wifibt_en`, stays low:
    Bluetooth works without it.
- **Bluetooth on the BI 40X:** `src/nxp88w8997.rs`, with Laird's firmware 5.5.59.5, which
  `device/build.sh` downloads and puts in the image.
  - Each time Bluetooth goes on, the firmware is loaded over SDIO. That takes 3 s, 2 of which
    the firmware needs to start. If it fails, the power goes off and it is tried once more.
    Off ends the links properly, then cuts the chip's power.
  - Measured (2026-12-10): 20 of 20 starts good, and 1000 of 1000 large packets back undamaged
    at 3,000,000 baud. NXP's Bluetooth-only firmware works too, but takes 23 s to load over the
    serial port.
  - The firmware's WiFi half is sent to deep sleep, with the command Laird's driver sends when
    WiFi is idle, and the SDIO controller is let go of: WiFi is never used.
  - `fix_hci_uart` in `scripts/fetch.sh` repairs a kernel bug that now and then made the chip
    stop answering.
  - `Opcode 0x0c03 failed` in the log when Bluetooth goes off is harmless: the kernel still
    resets the chip after it says that Bluetooth is off, and we cut that short. The obvious fix,
    a reset at the start (`HCI_UART_RESET_ON_INIT`), makes each start 0.7 s slower.
  - On is saved only once the radio is on; off also if switching it off failed.
  - The chip is powered off before every restart, so stock finds it as after a cold start: by
    the firmware, and by `device/radio/radio.c` also after a kernel panic or the watchdog.
- **HID over Bluetooth:** classic Bluetooth only, as stock.
  - `src/sdp.rs` answers service discovery with what stock's record has. The report
    descriptor is the USB one, both protocols, and on the Mantis the keyboard's after it.
  - `src/bthid.rs` runs while the radio is on. The reader is visible and accepts pairing
    only in pairing mode, without a code, as it has no keys for digits. Anyone nearby could
    pair in that time. Otherwise only devices in a slot get a connection, and encrypted.
    With no slot filled the reader stops listening for calls (`no slots: not connectable`).
  - The end of a slot device's link is logged with the chip's reason (`bt1 link ended,
    reason 08 (timeout)`). A link without HID is left to the kernel, which ends it after a
    few seconds.
  - A key the kernel makes outside pairing mode, a debug key, or a pairing that doesn't
    last is refused: the device is disconnected, the kernel gets our keys back (so someone
    using a known device's address can't remove its key) and the address gets no channel
    for 10 s. A key of a kind the kernel doesn't take is left out, not all of them.
  - One SDP channel per device. When four are open, a newcomer only takes the place of one
    that has been quiet for a second, so nobody can cut off another's search.
  - Three devices can be connected at a time, of up to five paired (one per slot). A fourth
    makes one go: one that sits idle before one a screen reader uses, then the one connected
    longest; never the one you chose or the active slot's. The device sent away is refused
    for a minute, so two that call back by themselves don't push each other away in turn.
    Two at a time were tried on a BI 40X with a PC and an iPhone.
  - No device can hold up another: what has to go waits in a queue per channel and goes when
    the device takes it. One that takes nothing for a second (time to renew encryption) is
    dropped. Disconnecting and unpairing don't wait for the device either.
  - A device that connects again while its old connection is still up takes over without a
    sound. A device paired again in another slot moves there: a device is in one slot.
  - Lines that anyone in range can cause (refused connections, ended links, ignored reports)
    are logged once a minute at most, with a count. If the management socket keeps failing,
    the service stops and says so.
  - **Two devices at full speed.** A second link made braille on the first half as fast (a
    write every 68 ms instead of 30). So every link asks the chip for a turn every 10 ms (QoS,
    best effort, 2400 bytes/s) and uses single-slot packets only (DM1, DH1, 2-DH1, 3-DH1; a
    report is under 54 bytes). Asking for 20, 25 or 40 ms changes nothing: L2CAP echo times
    show the chip polls every 10 ms whatever is asked.
  - **The host may lead:** when the reader calls, it allows a role switch; when a host calls,
    it doesn't ask to lead. Links allow role switch and sniff, not hold or park. If the reader
    leads when they connect, 5 s of silence ends the link; otherwise the host decides.
    Stock always asks to lead. That can disturb the host's other Bluetooth connections, as
    confirmed on Windows. The exact cause is unknown, but it doesn't happen when the host
    leads. Battery use and how fast the display responds seem the same in daily use.
  - **Page scan every 1.28 s** for 11.25 ms, as the kernel's defaults, but set by us
    (management command Set Default System Configuration), so the kernel uses them whenever
    it sets page scan. At every 2.56 s an Android phone often reached the reader only after
    a few tries. While pairing it is every 160 ms (Set Fast Connectable): an Android
    phone calls a new device only once, for about 5 s, and failed to pair without it.
  - **BLE is off** (management command Set Low Energy): only classic Bluetooth is used. The
    chip line in the log says so ("ble host off").
  - **Sending power** stays at the chip's default, at most 11 dBm; its power control lowers
    it per link when the other side receives it too strongly. A test build set the maximum
    with vendor command 0xFCEE. The chip rounds it to its own steps (seen: 11, 5, -2, -6,
    -10, -14 and -20 dBm) and refuses more than 11. Lower saves an estimated few tenths of a
    mA per link, as the radio sends only a few percent of the time, and costs margin: at
    -6 dBm links dropped or lagged a few meters away, at -20 dBm they needed resends all the
    time and took up to minutes to come. 5 or -2 dBm could still be tried, set once at start
    and followed by an HCI reset; changed while links are up, links slowed down or stopped
    answering, and Windows dropped another device.
  - **No sniff**, the usual way to save power, in which a link only wakes every so many
    milliseconds. Tried on the connection not in use, it made the link in use go quiet for
    longer than its device allows, as the chip must keep both timetables: a PC that gives up
    after 2 s dropped it within a minute or so, every time, whichever side led the other link.
    The battery showed no gain either. With only one link sniff would likely work.
  - **The log** says per connection who leads and who called, and what the chip reports of
    the link (mode, packets, QoS, quality, channels), soon after it comes and then hourly.
  - **The trace**, only with `dumbfw-hci-trace` on the stick: the kernel then copies every
    packet to a socket that wakes the Bluetooth thread each time, and the chip's report of
    each packet sent wakes it too. The log then also has every channel request and how much
    went in and out per service, and `dumbfw-hci.btsnoop`, written with the log, has every
    packet for Wireshark. Device addresses are replaced by 01:00:00:00:00:00 and so on, keys,
    PINs, passkeys and names are blanked, and data keeps only its headers, so nothing typed or
    read is in it.
  - Link keys are not shared with stock, which keeps its own.
- **Beeps** follow leaven's `unlock-sound.sh` routes and mixer settings, but for the volumes: the RT5640
  speaker on the BI 40X, the DA7213 speaker on the 20-cell speaker models, the piezo
  (PWM channel 3) on the Mantis Q40 and eReader. `src/sound/` drives the speaker through
  ALSA's kernel ioctls, so the image needs no alsa-lib or `aplay`. It calculates the
  marimba-like notes itself; the piezo plays them as plain beeps, and of a chord the top note.
- **Power-off:** stock's kernel powers off by resetting into the bootloader, which writes
  `0xA5000001` to the shutdown controller (`shutdowncmd`), or boots stock in charge mode when
  USB power is present. We write that register directly.
- **Watchdog:** the kernel's softdog, as the bootloader locks the SoC's own off (WDT_MR is
  write-once).
- **Charging:** on every model PA2 low enables it; unset, its pull-up keeps the charger off.
  dumbfw stops at 100% once the charger is done too, and charges again below 95%. Stock
  stops at 100% on the BI 40X (where it starts again is unknown), but the gauge is ahead
  then: stopped with 550 mA still going in, it fell to 94% in 17 minutes.
- **Charger of the BI 40X:** the BQ25895 is kept as stock keeps it: its
  I2C watchdog off, 1984 mA to 4.096 V, set again if the chip lost them.
  - The input limit is what the USB-C source offers (1.5 or 3 A) as the TUSB320 reads it.
    Once the source is good, the chip's Input Current Optimizer finds the most it gives
    without sagging. The ILIM pin still caps the input.
  - A source offering the default leaves the chip's own D+/D- choice, 500 mA at a PC. When the
    offer drops back to it (or the TUSB320 stays unreadable for 10 s) the chip's own limit is
    put back. If the chip keeps resetting the limit, it is set again each minute.
  - The log gets the source, the limits, VBUS and the current into the battery on every
    change and each minute with power.
- **Charger of the other models:** a BQ24075, with pins only.
  - It takes at most 500 mA, for the reader and its battery together, or 1500 mA, its
    maximum, when the USB-C source offers 1.5 or 3 A, or the USB3751 finds a charger, a
    charging port or Apple's 2.1 or 2.4 A charger.
  - Without a USB-C chip, the SoC's ADC measures that offer as the voltage on CC1 and CC2, with
    stock's limits: from 0.25 V 500 mA, from 0.66 V 1.5 A, from 1.23 V 3 A.
  - The USB3751 looks at the data lines by itself when power appears. At 1500 mA the BQ24075
    doesn't back off for a weak charger.
  - PA5 low is a cable, PA4 low is charging, and PA14 pulses when the USB3751 is done. All
    are lines of the wake-up device, so dumbfw reads all this when they change, and each
    minute.
- **Fuel gauge:** the RT9428 is read over `/dev/i2c-0` like a MAX17048 (charge in register
  0x04, in 1/256 %), read only, and scaled by 1.17, as stock shows 100% at a raw
  86%. The whole register is used, so no percent is skipped.
- **Stick first, then USB.** All stick I/O (key map, log) is finished and the
  stick is unmounted before the gadget is bound. The firmware waits up to 15 s for the
  stick; the boot-time tests mounted it 1.9–4.3 s after init.

Known limits:
- What is typed while a USB host reads no reports is lost: it then gets only the latest state.
- Only tested on the BI 40X and a BI 20X, and a little on a Mantis Q40.
- BRLTTY is not tested on a real Linux host.

### The firmware's own keys

`combination` in `src/keys.rs`. The order to press them in, and what other keys do to them, is
under **Home, volume and power** above.

| Keys | Released | Held |
|---|---|---|
| Home | status line or braille | 3 s: back to stock |
| Home + one space bar (not on the Mantis) | Perkins keyboard on or off | |
| Home + command or dot 1 to 5 | slot 1 to 5 | 2 s: pair that slot |
| Home + command or dot 6 | USB | 2 s: empty the active slot |
| Home + volume up | Bluetooth on | 2 s: upgrade from the stick |
| Home + volume down | Bluetooth off | 2 s: restart from the stick |
| Fn + 1 to 6 (Mantis) | as Home + command 1 to 6 | the same |
| Fn + Backspace (Mantis) | Bluetooth on | 2 s: upgrade from the stick |
| Fn + Enter (Mantis) | Bluetooth off | 2 s: restart from the stick |
| Volume up | next connection | 2 s: sound on |
| Volume down | previous connection | 2 s: sound off |
| Power | cells off | 2 s: reader off, whatever else is down |

- What is held acts as soon as its time has passed; the release then does nothing more.
- A key that wakes the cells or stops a pairing does nothing else, and neither do the keys
  pressed along with it. Only the holds of Home alone and power still work then.
- All other keys go to the host as they go down and up.
- On the Mantis, Fn makes some keys another one for the host, as in stock: left, right, up and
  down are Home, End, Page Up and Page Down; F9 to F12 are Insert, Print Screen, Scroll Lock
  and Pause; right Ctrl is the Application key. Not in stock: F1 to F3 are the host's mute,
  volume down and volume up. Press Fn first. Any other key goes there unchanged, also with
  Fn down.

### Boot time

Measured on a BI 40X (2026-12-10) with `initcall_debug`, and with the kernel's own
decompressors run on the reader. The firmware now starts 1.13 s after the kernel,
instead of 1.90 s.

Chosen:
- LZO for the kernel and the RAM disk (see the table below).
- No crypto self-tests: 0.65 s at every boot.
- The codec, keypad and USB host drivers start alongside the rest.
- usb-storage looks at a stick at once instead of after 1 s.
- The codec driver is a module (about 0.3 s, measured without the codec). The RT5640 driver
  waits 400 ms after switching on the codec's supply, as its datasheet asks, and the
  kernel waits for built-in drivers before it starts the firmware. dumbfw loads the
  module in the background at once, and a beep waits up to 3 s for the card. Module
  support makes the kernel 95 KB bigger, the module adds 29 KB to the RAM disk.
- No start-up sound.
- Pseudo terminals, JFS, GPT partitions and SysV IPC are left out.

Reading from the stick and unpacking, in ms (kernel 6.2 MB, RAM disk 2.5 MB):

| Format | Kernel | RAM disk |
|---|---|---|
| gzip | 508 | 217 |
| LZO | 365 | 156 |
| zstd | 764 | 250 |
| xz | 2117 | 774 |
| none | about 400, reading only | 170, reading only |

The reader read 15–24 MB/s from the stick and 16–19 MB/s from the eMMC. LZ4, LZMA and
bzip2 weren't measured: the test unpacked them wrongly. LZ4 may beat LZO slightly, at a
larger size.

Not chosen, for later:
- **A shorter codec wait (up to 0.4 s):** a kernel patch, but against the datasheet.
- **No jitter entropy source (0.35 s):** it tests itself at boot. Bluetooth's ECDH needs
  the kernel's DRBG, which brings it along as a second, independent source of randomness.
  The kernel's own random numbers alone are also safe, but the second source is worth more
  than the time, and leaving it out needs a kernel patch.
- **Not waiting for the stick (about 2.5 s, from the stick only):** the firmware could get
  USB and Bluetooth ready first, and read the key map and write the log in the background.
  Not needed while the reader boots from its eMMC.
- **Leaving out more of the kernel:** what's left gives size, not time.

### Power while in use

Once started, the CPU is busy only a few percent of the time, so what counts is how deeply
it idles and how often it is woken. Suspend is a separate matter (#12).

Chosen:
- **The CPU stops when idle (WFI), and the memory sleeps in the pauses.** The DDR controller
  puts it in power-down after 64 clocks (0.5 µs) without use, and wakes it for the next.
  `let_ram_sleep` in `src/sys.rs` sets this once, at the start. A restart clears it; the
  kernel restores it after deep sleep.
  - Waking takes about 70 to 85 ns, measured on the BI 40X.
  - Not measured yet: the power it saves.
  - Leave `CONFIG_CPU_IDLE` off. On its own it puts the memory in power-down around every idle
    period, without a timeout, and then writes by DMA get lost: in 5 minutes of reading the
    image from the eMMC, 22 of 918 reads had up to 16 bytes of zeros. With this setting
    instead, none of 944.
  - Automatic self-refresh is broken (erratum 59.4.3 in the datasheet).
  - The log has a line an hour with the share of time the CPU is idle, deep sleep left out.
- **The system timer on a TC block**, as in stock's DT. It fires only when a timer is due, so
  the kernel goes tickless when idle (`NO_HZ_IDLE`). The PIT alone ticks every 10 ms, also
  when idle, and is too coarse to measure an idle period.
- **Runtime power management** (`CONFIG_PM`): the I2C, SPI and MMC drivers stop their
  clocks between transfers, and USB suspends an empty stick port.
- **The keypad woken by its interrupt** (PC3, as in stock's DT for all models): 33 wakeups a
  second fewer while no key is used. The controller holds PC3 low while any key is down, and
  a second key doesn't change it (measured on the BI 40X), so the driver polls every 30 ms
  until the line has been high for two rounds.
  - The controller itself draws little: holding it in reset barely changed the drain, so
    its firmware isn't worth changing for power.
- **The BI 40X's USB-C chip and charger on their interrupts** (PB15, PB0, as in stock's
  DT). Both, and the battery, are also read each minute; battery and charger also when the
  status line appears. The other models' cable and charger work the same way (PA5, PA4,
  PA14).
  - The USB-C chip interrupts when it changes. Its interrupt is cleared and checked, as its
    datasheet asks, and its line is read through the GPIO character device.
  - The charger interrupts when it finds a source and sets its own input limit, power comes
    or goes, charging is done or a fault comes. Its line also wakes the reader from deep
    sleep, and a pin can only have one owner, so it is an interrupt key of the wake-up device
    (`device/dts/bread-sama5d3_bi40.dts`).
- **dumbfw makes the BI 40X's USB-C port device only** (TUSB320 register 0x0A, mode UFP), so
  it can't take the host role with a PC's USB-C port, and never powers the port. Sticks go
  into the USB-A port, which is where U-Boot boots from, the log is saved and upgrades are
  read.
  - The mode can only change with nothing attached: as host, the chip lets go of the cable
    for a moment (Rd and Rp off).
  - Before a reboot or power-off, and after a crash, it goes back to its PORT pin with Rd
    and Rp on, as stock finds it after power-on. At a watchdog restart
    `device/usbc/usbc.c` does that. After a kernel panic the chip keeps its registers until
    it loses power, but at the firmware's next start it turns Rd and Rp back on if a crash
    left them off.
- **Unused and outside-driven pins on the BI 40X** (`device/dts/`), from
  the key tester's dump of all five banks: no pull where it worked against a level set
  from outside (PA3, PB2, PC21 pulled up but low; PE2, PE3 pulled down but high), the
  vibrator (PB27) driven low instead of pulled up against its driver, and PC15, which
  floated, pulled up.
- **The main loop** sleeps until an event or its next timer: each second only while the
  clock shows or while pairing, otherwise up to 10 s (the watchdog, 30 s); a quarter of a
  second only while USB or a charger is settling. A stick for the log is noticed through the
  kernel's device messages (uevents), not by looking.
- **The Bluetooth thread** sleeps until its own next timer, or until the firmware wants
  something else (a slot, pairing, a key press). It still looks every quarter of a
  second while channels open or data waits.
- **One beat for the safety nets:** the main loop's 10 s and the Bluetooth thread's look
  in case something was missed fall on whole multiples of 10 s since boot, and the minute's
  reads on one of them, so the CPU wakes once for all of them.
- **The cells' SPI with DMA** (as in the SoC's own DT; stock leaves it out): one interrupt
  per 40-cell frame instead of about 40. With only USB in use, the CPU was woken about half
  as often.
- **Asking the radio chip about links** soon after a link comes, then hourly instead of
  each 10 s: with quiet links that was all the traffic on its serial line.

Not chosen, for later:
- **The fuel gauge on its interrupt** (PA6, in the device trees): a signal at each 1% could
  replace the minute's read, but the charge shown would then skip values.
- **A slower CPU clock:** Linux has no frequency scaling for the SAMA5D3, and the bus
  clock that the peripherals' speeds come from would change with it.
- **Stock's pull-ups on unused pins:** stock's DT lists them but never applies them, and
  lists PC2, the DS1337's alarm, among them. Most pins already have their pull-up from reset.
- **Coalescing cell updates:** each image the host sends is shown as it comes.

## Booting from the reader's own storage

On the BI 40X, BI 20X and Mantis Q40; other models show `not on this model`.

Put an empty file named `dumbfw-emmc-install` on the dumbfw stick and boot it as usual.
The cells show `installing`, then `log saved, installed`, and the file is deleted. From
then on:

- **Power on** shows `starting` on the cells and vibrates for 0.125 s (stock: `Starting`, 0.25 s),
  both from U-Boot, and boots dumbfw from the eMMC in about a second, without a stick.
- **Hold Home** in dumbfw to reboot to stock. Restarts from stock stay in stock.
- **Power + volume up** (power + Home on the Mantis) at power-on still starts HumanWare recovery; plugging in USB
  while off still starts stock's charge mode.
- **Upgrading:** put a dumbfw stick with a newer image in the USB-A port, and in dumbfw
  hold **Home with volume up for 2 s**, pressed in either order (on the Mantis Fn + Backspace, Fn first).
  The cells show `checking`,
  then `upgrading`, then `upgraded: power off`, and the reader turns off: the next power-on
  starts the new image. Without a stick: `no usb`; without a whole image on it:
  `no firmware`; the eMMC is then left alone. On a reader without the eMMC boot this
  installs it.
- **If dumbfw fails to start**, or to set up USB, twice in a row, the image before it is
  started, then stock: four tries in all. A missing or unreadable image takes one try. U-Boot saves the switch
  to the older image itself, so that one stays in use: `old version started`. The log
  counts the failed tries. `boot setup failed`: the count was not reset, so later starts
  can fall back too.
- **Uninstalling:** `dumbfw-emmc-uninstall` on the stick restores `testRecoveryButton`,
  removes the variables and deletes the image folders.

Installing and upgrading go the same way:

1. The image on the stick must match its `SHA256SUMS`, which also lists its files.
2. The folders of images other than the one in use are removed.
3. The new image is copied into a folder of its own on the stock kernel partition
   (`mmc 0:2`, stock's files untouched): `dumbfw-` with the first 8 hex digits of its
   `SHA256SUMS`'s SHA-256. It is checked after a remount, so the eMMC itself is read.
4. One write of the U-Boot environment switches over: `dumbfwdir` to the new folder,
   `dumbfwold` to the one before it, `dumbfwnew` to the new one (to tell a fallback by),
   `dumbfwtries` to 0. U-Boot keeps its environment twice and uses the newest whole copy, so
   a power cut leaves either the old image or the new one, never a mix. The image before stays as fallback until the next upgrade.

What it writes: the image folders, and the U-Boot variables in `src/emmc.rs`: new ones,
and the else branch of `testRecoveryButton` changed from `run bootToOSNormal` to
`run testDumbfw`. It refuses if `testRecoveryButton` is neither stock's value nor ours, and
logs the whole environment before a first install. Each good boot from the eMMC writes the
variables of the image that booted, if they differ, so an upgrade brings its own. If the
environment is ever corrupt, U-Boot's built-in default boots stock.

Older installs have one folder, `dumbfw/`. The next upgrade keeps it as the
fallback, and the one after removes it.

## Decisions and open items

Settled for now:
- Presenting HumanWare's vendor ID and product names is fine.
- Target readers: Brailliant BI 40X, BI 20X and Mantis Q40.
- Hold Home to reboot to stock; hold power to switch off. On the Mantis Q40, Home is the
  button on PE24, as in stock.

Still needed from a real reader:
1. **USB-C switching** (BI 40X, stock `/sys/kernel/debug/gpio`):

   | Line | Stock, PC | Stock, stick | Our kernel (input, read back) |
   |---|---|---|---|
   | PB1 `otgCtrl` | out 1 | out 1 | 1 (pull-up) |
   | PB2 `otgCtrl` | out 0 | out 0 | 0 |
   | PA2 (sysfs) | out 1 | out 0 | 1 (pull-up) |
   | PC7, PC9 (5 V) | out 1 | out 1 | out 1 |

   Our levels already match stock's PC state, and a PC works on the BI 40X (NVDA, Windows)
   without touching them. The port's host side is SoC root port B (a stick shows as `usb 1-2`
   in the boot-time logs) and the device controller uses port A, so an external switch must
   route the connector's data lines.

   Stock 2.6 refuses the host role once with a soft reset of the TUSB320 (register 0x0A bit
   3, twice), which makes it choose again; it takes host the second time. dumbfw makes the port device only instead. The other models
   have no TUSB320.

   Still unexplained: the TUSB320 reported "sink" with a stick in.
2. **Stock USB descriptors:** with stock in USB mode and a data cable to a PC:
   - any OS: `uv run scripts/probe-hid.py` (HID collections, report descriptor,
     capabilities report)
   - endpoints: `lsusb -v -d 1c71:` on Linux, or USBView (Windows SDK) on Windows

## License

MIT (see `LICENSE`), except kernel code, its config and device trees (`device/drivers/`,
`device/radio/`, `device/usbc/`, `device/dts/`, `device/device.config`, `vm/fake_display.c`,
`device/protocol_test.c`, `vm/fake_power.c`, `vm/fake_sdio.h`): GPL, as in each file's SPDX header, but `device/drivers/hardware.md` is MIT. `device/drivers/`, `device/device.config` and the device
trees started as leaven's; see `device/drivers/README.md`. The built dumbfw image also has
Laird's and Realtek's Bluetooth firmware, with their licences next to it. NXP's may not allow
distributing it.
