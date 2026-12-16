# bread-dumbfw: dumb USB and Bluetooth braille firmware for HumanWare/APH readers

A tiny Linux that boots from a USB stick (leaven's path) and turns the reader into
a USB HID braille display, and on the BI 40X a Bluetooth one too. It speaks HumanWare's own HID protocol, the one BRLTTY's
`hw` driver and NVDA's Brailliant driver use for the BI 40X and its siblings, and the
standard HID braille display protocol (usage page 0x41) that VoiceOver and NVDA's
"Standard HID Braille Display" driver use.
Nothing is written to the reader except clearing `bootinprod`, as leaven does, the
settings you switch on the status line, and the devices you pair.

What is here:

| Part | What it is | Tested |
|---|---|---|
| `src/bin/dumbfw.rs` | The firmware: USB HID gadget ↔ cells and keys | BI 40X with NVDA over USB (2026-12-08); end to end in QEMU with BRLTTY |
| `src/bin/keytest.rs` | Key tester image: records every key's scan code and writes the firmware's key map | BI 40X (2026-12-08); in QEMU with a simulated user and USB stick |
| `src/bin/bttest.rs` | Bluetooth tester image for the BI 40X: starts the WiFi/Bluetooth chip in every known way and logs what works | BI 40X (2026-12-10): NXP, Laird and stock firmware all start, with Laird's 20 of 20 restarts, and a device paired; in QEMU with a simulated chip |
| `src/radio.rs`, `src/hci.rs`, `src/bluez.rs` | The chip's serial port and SDIO, firmware loading, Bluetooth HCI commands, and the kernel's Bluetooth stack without BlueZ's daemon | `cargo test`, with simulated boot loaders that make errors |
| `src/bluetooth.rs` | Bluetooth on and off in the firmware: power, firmware, kernel stack | In QEMU with a simulated chip |
| `src/bthid.rs`, `src/sdp.rs` | The display over Bluetooth: pairing, the service record, the HID channels | `cargo test`; in QEMU with a simulated phone; BI 40X with a PC and an iPhone |
| `src/suspend.rs` | Deep sleep and waking by the clock | `cargo test` for the alarm time; the rest only on a reader |
| `src/settings.rs`, `src/partition.rs` | Stock's settings, and writing them safely | `cargo test`; in QEMU, with power cuts while saving |
| `src/hosts.rs` | USB and the five Bluetooth slots: which one is active, pairing mode, each one's braille and link key | `cargo test`; in QEMU with two simulated devices |
| `src/lib.rs`, `src/hid.rs`, `src/sys.rs` | Shared helpers, the HID protocol bytes, kernel interfaces | `cargo test`: protocol bytes equal the C version's, and the report descriptor stock's (`src/golden-c.txt`) |
| `vm/` | QEMU test harness (test doubles stay in C) | Runs in Docker and CI |
| `device/` | Builds the reader images from leaven's kernel and boards | Builds; DTB checked |
| `device/drivers/` | The reader's kernel drivers (display, keypad, restart marker, speaker): leaven's, with dumbfw's changes | Builds; BI 40X |
| `third_party/leaven/` | The other parts of [leaven](https://github.com/LibreBraille/leaven) the build uses, unchanged (see its `VENDORED.md`) | |

## Build and test

Needs only Docker; the leaven parts are in `third_party/leaven/`. To build against
another leaven checkout, set `LEAVEN=/path/to/leaven` inside the container.

```sh
sh scripts/docker.sh all      # VM tests, then the reader images
sh scripts/docker.sh test     # VM tests only
sh scripts/docker.sh device   # reader images only
```

The first run downloads the kernel, U-Boot and Debian's armhf BRLTTY, and builds two
kernels: about 15 minutes. Later runs reuse the `dumbfw-work` Docker volume.
Outputs: `out/flash-keytest/`, `out/flash-dumbfw/` and `out/flash-bttest/`.

The VM tests run side by side, one QEMU per CPU (`VM_JOBS` to change it), longest first;
each prints one line, and a failing one its output (all of it is in `results/` in the work
volume). Some only: `sh scripts/docker.sh test TESTS="pid1-slots dumbfw"`; the names are in
`vm/run-all.sh`.

The firmware is Rust (Debian's rustc, static armhf, no NEON: the reader's Cortex-A5 lacks it). The
last C version is tagged `c-final`. `.github/workflows/test.yml` runs everything in CI.
Nothing in it needs privileges or KVM.

### What the VM tests prove

- **`vm/run.sh`**:
  - BRLTTY 6.7's `hw` driver (Debian armhf) finds the firmware over USB, using `dummy_hcd` inside one VM.
  - It identifies a BI 40X with 40 cells, taking the count from report 5's size.
  - Cells written through BrlAPI reach the display bit for bit.
  - Dots, space, command, thumb and routing keys and chords arrive as the right HumanWare key codes.
- **`vm/run-keytest.sh`**:
  - The key tester runs as PID 1 against a virtual USB stick.
  - A simulated user reads each prompt off the fake cells and presses the key.
  - The key map written to the stick must equal `vm/keymap.txt`.
  - The routing keys are pressed as a fast swipe, about 10 ms per key.
- **`vm/run-pid1.sh`**:
  - The firmware runs as PID 1, as on the reader.
  - It takes its key map from a virtual stick, not the built-in BI 40X map.
  - It saves its log to the stick before binding USB.
  - It passes the BRLTTY test. Then, with BRLTTY gone, a host on usbfs speaks the standard
    protocol as VoiceOver would: it sends the identifier, writes cells, reads both reports
    back, and gets dots, routing, thumb and command keys as standard input reports; with
    perkins off no dots. Then the firmware reboots when Home is held for 2 s.
  - The keyboard, Bluetooth and airplane mode are switched with keys. The simulated chip
    really starts and stops, its firmware is loaded once, and again after it crashes, and
    stock's file changes in those settings only.
  - The slots, pairing mode, volume keys and remembered connection work with keys.
  - A simulated phone pairs with a slot, reads the service record and the cell count, writes
    braille and gets keys. It stays connected while USB is in use. After it left, a key
    connects to it again with the saved link key. It connects by itself and takes over from
    an empty slot, but not from USB. It can end the pairing and pair again.
    A second one pairs with another slot and speaks the standard protocol, as an iPhone:
    its identifier, cells and keys go that way. The first may not break in, and going from
    one to the other works, also quickly. Windows may behave differently.
  - A dead chip changes no setting, and a partition marked as damaged is not written to.
  - Five times the VM is killed while settings are being saved. Each time the partition is
    sound and holds the old or the new file.
- **`vm/run-bttest.sh`**:
  - The Bluetooth tester runs as PID 1 against a simulated chip (`vm/fakechip.c` for the
    serial port, `vm/fake_sdio.h` behind the real `/dev/radio` driver).
  - The chip loads firmware over serial and SDIO, reports checksum errors, refuses a
    broken file, and passes to the kernel's own Bluetooth stack.
  - A simulated phone connects, pairs, asks for services and answers echoes. No address,
    name or key may be in the log.
  - With a dead chip the tester still finishes, and says so. If the chip hangs, the
    watchdog resets the reader, and the log on the stick ends at that step.
  - Not covered: the reader's SDIO controller, serial port, pins and clock, and the radio.
- **`vm/run.sh`** also checks that a power button press reaches the firmware but not
  BRLTTY, that the connect beep plays on the VM's virtio sound card, and that a
  stopped firmware trips the VM's watchdog (an i6300esb).

The VM swaps the reader's hardware for test doubles behind the same interfaces:
- `vm/fake_display.c` provides `/dev/brailledisplay` plus `nb_cells` and `cells_model`.
  Like the real driver it refuses writes until the model is set (`vm/bread-model.sh`).
- A `uinput` keypad emits the same `MSC_SCAN` events as the patched keypad driver.

## On the reader

Copy one `out/flash-*` folder's contents to the top level of a FAT32 stick, and
nothing else. With the reader on the main menu, plug the stick in: stock reboots
into it, as with leaven and the boot-time tests.

### 1. Key tester (`out/flash-keytest`)

1. The cells show `keytest`, then `press dot8`. Press dot 8, the one key whose code
   leaven documents.
2. One prompt per key: dots, both space bars, `command1` … `command6`, the four thumb
   keys, Home, volume down (on the keypad only on the BI 40X) and the joystick.
   **Dot 8 skips a key your model doesn't have.** No key for 20 s also skips.
3. `routing left to right dot8 skips`: press every routing key once, from left to right.
   Dot 8 skips the whole run; the key map is then `dumbfw-keymap-partial.txt`, which the
   firmware doesn't read, so its built-in map stays in use.
4. `other keys then wait`: press any key not asked for yet, including power, volume
   and OK (shown as `button …`), then wait 20 s.
5. `done remove usb`: unplug the stick, and the reader reboots to stock.

On the stick:
- `dumbfw-keymap.txt` is the key map. Keep it: the firmware reads it from the stick.
- `keytest-log.txt` holds every raw key event, plus a read-only snapshot of the hardware:
  the TUSB320 registers (USB-C switch state), the pin registers of all five PIO banks (for the
  unused-pin check), `/sys/kernel/debug/gpio`, the kernel's clocks (`clk_summary`) and
  supplies (`regulator_summary`), and `/proc/interrupts`: what still uses power with
  nothing to do.
  Its `chip ids` section tells hardware versions apart: SoC, cell type, USB-C
  controller, charger, fuel gauge, keypad firmware, codec and eMMC, without serial
  numbers, plus the memory type and the DDR controller's low-power setting as the
  bootloader left it. It is written before the first prompt.

### 2. Firmware (`out/flash-dumbfw`)

The built-in key map is the BI 40X one, recorded on a real reader. For other models,
put `dumbfw-keymap.txt` from the key tester on the stick too.

1. The cells show `boot`, then `log saved` for 3 s: the boot log
   and `dmesg` are in `dumbfw-log.txt` on the stick, which can come out. Then the
   status line appears.
2. Connect the PC. The cells show `braille display` until the screen reader sends
   braille. Once the link has held for half a second, the reader beeps rising for
   connected and falling for disconnected. Disconnected, the status line returns. The USB
   controller has no VBUS line, so it follows the USB-C chip: without a cable its pull-up
   is off, and a PC connects anew with each cable; a charger is never taken for one.
3. **Press Home** (under 1 s) to switch between the PC and the status line. On the status
   line no key reaches the PC, and any thumb key switches between its two lines:
   - `BI 40X  usb ⠤   86%  ⢎⡱  ⣎⣱`: the model; the connection in use; Bluetooth; the
     battery; ⢎⡱ while charging; the braille keyboard on ⣎⣱ or off ⣮⣵. On 20 cells the
     names and gaps are shorter.
     - The connection: `usb` with a PC, ⠤⠤⠤ without, ⠿⠿⠿ if the USB-C port took the wrong
       role, or `bt1` to `bt5` for a Bluetooth slot. On the BI 40X the USB-C port is
       device only, so the wrong role shouldn't happen; on other models, host without a
       USB device for 1 s makes the USB-C chip choose again, up to five times per cable
       (`USB-C: host without a device` in the log).
     - Bluetooth: ⠤ off, ⣤ on, ⣶ this slot has a device but it isn't connected, ⣿
       connected, ⣉ pairing.
   - `2026-09-29  14:51:43`: local date and time, dashes when unknown.
   **Switch something** with the routing key right above its symbol on the first line.
   A message confirms it for 3 s, and it is saved in stock's settings. While any message
   is shown, a routing key only takes it away, and other keys go nowhere, not to the host.
   - The keyboard (either of its two cells): `perkins on` or `perkins off`. Home with one
     space bar, under 1 s, does the same in both views.
   - Bluetooth, on the BI 40X: `bluetooth on` or `bluetooth off`. Off, the chip loses its
     power, as if Bluetooth was never on, and a Bluetooth slot in use goes to `usb`; on
     again, it needs 3 s, with `bluetooth starting` meanwhile. After `bluetooth failed`
     nothing is saved. In airplane mode it stays off: `airplane mode is on`.
     Home with volume down does the same in both views, when released within 3 s. While
     Bluetooth is still starting or stopping, also just after the reader starts, it only
     gets a message such as `bluetooth starting` or `bluetooth stopping`.

   `unsaved` after a message means that it works until the reader restarts.

   **Airplane mode:** press Home and both space bars together, under 1 s:
   `airplane mode on` or `airplane mode off`; on goes to `usb` like Bluetooth off. This
   works in both views. Press Home first:
   a space bar that is down before it has already been sent to the PC. Airplane mode off
   brings Bluetooth back if it was on, with `bluetooth on` as the second message.

   When the reader starts with Bluetooth on, there is no message: its symbol is ⠤ until the
   chip is ready.
4. **Choose the connection:** USB or one of five Bluetooth slots (BI 40X only). Over
   Bluetooth it works like stock's display. Both protocols are offered at once, as stock
   2.6 does, and the keys go out in the one the host last sent a report in: the log says
   which (`bt1: the host speaks the standard braille protocol`). A VoiceOver host also
   says which it is (`VoiceOver on iOS`); that is only logged. Windows with NVDA keeps
   using HumanWare's protocol, as NVDA prefers it, unless you choose NVDA's standard
   driver.
   - **Home with command 1 to 5** goes to `bt1` to `bt5`, **Home with command 6** to `usb`.
     `bt1: ` and the device's name show for 3 s, or `bt3: empty`, then the
     braille of that device, or the status line if it isn't connected. Bluetooth stays as it
     is: with it off the slots and their names show, but nothing connects until you switch
     it on (its cell on the status line, or Home with volume down), and pairing says
     `bluetooth off`.
   - On the status line, a routing key above `bt1` to `bt5` shows the device's name for 3 s.
   - **Volume up and down** go round `bt1` to `bt5` and `usb`, empty slots too, when
     released. The reader
     only looks for the slot's device once its name has gone after 3 s, so going past a
     slot to get to another wakes nothing. Home with a command key looks at once.
   - **Hold Home with command 1 to 5 for 3 s** to pair, or Home with volume down for the
     active slot (on USB that does nothing). With Bluetooth off it only says `bluetooth off`.
     The slot's old device is removed,
     `pairing` shows for 3 s, and then the status line with, say, `bt4 ⣉`. Any key or button stops it and does nothing
     else, and so do 3 minutes without a device: `pairing stopped`. Once a device has paired, `paired: ` and its name show for 3 s. Add a Bluetooth
     device on the PC and choose `Brailliant BI 40X` with the serial number; there is no code to compare.
   - **Devices paired in stock** work here too: the first time, without a slots file yet,
     the firmware takes over stock's pairings, the five most recently connected, the last
     one in `bt1`. Stock's own files are only read. Both firmwares have the chip's own
     address, so the PC sees one reader. A device paired here, though, has to pair in
     stock again, and the other way round once the slots file exists: each firmware keeps
     its own keys.
   - The reader looks for the slot's device for 2 minutes after you choose the slot or
     Bluetooth goes on. When a device has disconnected, the reader waits: looking for it at
     once could wake a PC that just went to sleep. Any key looks for it again, except volume,
     Home and what is pressed with Home; so does choosing the slot again.
   - The reader beeps as with USB when the device in use connects or disconnects.
     Disconnected, the status line returns.
   - Two Bluetooth devices can be connected at a time, besides USB: the one in use, and one
     in the background whose braille is kept, so that going back to it is instant. A third
     makes one go: one that sits idle before one a screen reader uses, then the one
     connected longest; never the one you chose or the active slot's. A device in the
     background gets no keys. No device can hold up another: what has to go waits in a
     queue per channel and goes when the device takes it; one that takes nothing for a
     second (time to renew encryption) is dropped. With only one, a phone kept trying every 15 to 45 s while
     another device was in use. Tried on a BI 40X with a PC and an iPhone.
   - With Bluetooth on but no slot filled, nobody can connect: the reader stops listening
     for calls (`no slots: not connectable`), until pairing.
   - **No sniff.** Sniff mode, in which a link only wakes every so many milliseconds, is
     the usual way to save power on a connection, and was tried on the connection not in
     use. But with two links the chip must keep both devices' timetables, and the link in
     use then went quiet for longer than its device allows: a PC that gives up after 2 s
     dropped it within a minute or so, every time, whichever side led the other link.
     Without sniff that never happened, and the battery showed no gain either. With only
     one link there is no second timetable to clash with, so sniff would likely work there.
   - A device from another slot can connect by itself and then takes over, but not from
     one with a screen reader, nor from a PC on USB that is in use. In that last case it
     connects, and you can go to it.
   - A PC that is plugged in takes over if the slot in use isn't connected.
   - The connection in use is remembered when the reader restarts. A PC that is already
     plugged in doesn't take over from it in the first 10 s, unless Bluetooth is off.

   OK is only logged for now.
5. **Press power** (under 1 s) to turn the cells off, and again to turn them on. In
   between nothing else wakes them and no key reaches the PC; holding Home or power still
   works, and only a message that the reader stops is shown. The cells also sleep after
   the time set in stock ("sleep timeout", 5 minutes by default): on the status line
   without a key press, with a PC without a key press or new braille. A blinking cursor
   doesn't count. Any key wakes them from that and does nothing else. So do new braille, a
   connection of the slot in use made or lost (also a device that takes over), and a
   charger plugged in or out; another slot's device connects without waking them. Either
   way only the cells and their voltage are off; USB stays connected. A stick plugged in
   while they are off is only noticed once they are on again.

   **Three minutes after the cells, the reader goes into deep sleep**, as stock does, if
   nothing is plugged in (BI 40X only). Bluetooth goes off too, so then only power or a
   cable wakes it, and not a key or new braille.

   **After a longer sleep the reader switches off**, also with a PC or phone connected: the
   battery would drain almost as fast as in use. The time is stock's "auto power off" (180
   minutes by default, or never), counted from when the cells went off. Keys and new braille
   start it again, also while power keeps the cells off. While the battery charges the reader
   stays on, and the time starts when charging stops. With the sleep timeout set to never,
   only cells turned off with power count as asleep. Switching off loses the session's log,
   unless the stick went in first.
6. Plugging the stick back in later adds the whole session's log to `dumbfw-log.txt`;
   the cells show `log saved`, then the stick can come out again.
7. To leave, **hold Home for 2 s**. The reader reboots to stock, like Home returns to
   the stock menu. Without a key map that has Home for this model, hold dot 8 for 5 s
   instead (Enter on QWERTY models), through leaven's own mapping of that key.
8. **Hold power for 3 s** to switch the reader off: the falling beep says it can be let
   go. Pressing power again starts stock.

If the firmware hangs, the kernel's softdog resets the reader to stock 30 s later. It can't
catch a kernel hang, but the SoC watchdog can't either: the bootloader locks it off.
If it finds neither the keypad nor the buttons within 20 s of boot, it shows
`err no keys` and reboots to stock. Below 3% on the fuel gauge itself, with no cable
attached, read twice (10 s apart), it shows `battery empty` and switches off.

### Measuring battery drain

Without a meter, the fuel gauge is the instrument. Once a minute the firmware logs a line like
`gauge 02=c740 04=54bf asleep=false bt=Some(true) bt_host=true pairing=false attach=0 power=Some(false) test=off`:
the RT9428's raw cell voltage (0x02, 78.125 µV per step) and charge (0x04, 1/256 % per
step), then the state. The gauge has no current reading (0x16, a MAX17048's CRATE, reads
`ffff`), so the results are relative drain rates, not milliamps.

    uv run scripts/drain.py D:/dumbfw-log.txt

This fits a line to each run of samples in one state, and prints %/h, mV/h and hours from
100% to empty per state. Runs under 10 minutes are listed but not counted.

**Don't compare states within one session.** The gauge works out the charge from the voltage,
so the rates change with the battery level by more than most loads do: a test that began and
ended in the same state gave -86 and -55 mV/h. Use the power test for that.

The line after it, `wakeups/s`, lists what interrupted the CPU and how often, and the context
switches. It is exact, so it shows small changes that the voltage can't, such as a slower
timer or less polling. The log holds 1 MiB, days of these lines; what comes after that is lost.

**Power test:** takes 1 hour and 18 minutes, unattended. Put an empty file named
`dumbfw-power-test` on the stick, charge the reader, unplug the charger and any PC, then plug
the stick into the USB-A port while the firmware runs. The cells show `power test started`,
or `no test: unplug charger`. Starting deletes the file, so the test runs once.

After 15 minutes for the voltage to settle, it switches one load at a time off and on every
minute, 10 times on, and logs the voltage each second. A load pulls the voltage down at once,
so comparing each minute on with the minutes off around it cancels the battery's decline:

| Minutes | Load | On | Off |
|---|---|---|---|
| 21 | `cpu` | kept busy | as usual |
| 21 | `cells` | awake | asleep |
| 21 | `bluetooth` | on, without a host | off |

`drain.py` prints per load how far it pulls the voltage down, with the uncertainty and a very
rough share of what the reader draws. A load that is too small to see is marked as such. The
last line, `whole test`, is for comparing two builds: start both from the same charge.

**Leave the stick in until the reader switches off.** A stick draws power itself: an idle one
pulled the voltage down by 11 mV, twice as much as a busy CPU. `drain.py` leaves out the
minutes in which it was plugged in or out, but the `whole test` line is then no good for
comparing. Use the same stick for both builds.

- No setting is saved. Bluetooth goes back to its setting at the end.
- A stick left in gets the log after each load, and the reader switches off when done. It also
  gets `dumbfw-hardware.txt`: the kernel's clocks, power supplies and sound chip parts, to find
  hardware that is on for nothing. Without the stick the reader stays on and keeps the log
  until the stick comes back.
- For a first look, stop after about 40 minutes: the CPU comes first, and its step should be
  the clearest.
- Turn Bluetooth off on nearby hosts, or one may connect during the test (`bt_host=true`).
- Holding Home stops the test, by rebooting to stock.

For real Bluetooth use, compare normal sessions on battery over the same stretch of charge.

### 3. Bluetooth tester (`out/flash-bttest`, BI 40X only)

Finds out how to start the reader's WiFi/Bluetooth chip, a Marvell/NXP 88W8997 on a
Laird ST60 module. WiFi is never used. The chip keeps no firmware of its own, so the
files to try are in a folder `bttest` on the stick. The build puts the Laird firmware there
that dumbfw uses. You can add others; none are in this repository:

| Name on the stick | Loaded over | For example |
|---|---|---|
| `uart-NAME.bin` | the serial port, Bluetooth only | NXP's `uart8997_bt_v4.bin` ([imx-firmware](https://github.com/nxp-imx/imx-firmware)) |
| `uart-helper.bin` | the serial port, before each of those | NXP's `helper_uart_3000000.bin` |
| `sdio-NAME.bin` | SDIO, WiFi and Bluetooth together | Laird's `88W8997_60_sdio_uart_v*.bin` ([releases](https://github.com/Ezurio/Sterling-60-Release-Packages/releases)), or stock's own from `/lib/firmware/lrdmwl` |

It needs no keys and takes about five minutes per file. The cells show the step, such as
`3 of 3 laird-5.5.59.5 load 60%`. Firmware over SDIO is tested further: data sent through
the chip and back, Bluetooth without the SDIO side, and 20 restarts as fast as they go.

With the first firmware that works the cells show `pair: BI40X test 180 s - 0 paired`.
**For those three minutes, find and pair `BI40X test` with a phone or PC**, several if you
like; any code asked about can be accepted. The device may disconnect right after: the
tester offers no services. Use a device that isn't paired with the reader in stock,
because stock probably has the same Bluetooth address, and remove `BI40X test` from the
device afterwards. The reader forgets the pairing. `done: … work - remove usb` is the end;
without the stick the reader reboots to stock.

`bttest-log.txt` on the stick has every step, with a summary at the end. Of the
reader's address it only has the vendor half, and of other devices only their number,
signal strength and delay, and which services they ask for. The log is written step by step, and a step that hangs
resets the reader to stock.

**A PC works on the BI 40X** with the default config (NVDA, Windows). The reader has one USB-C port:
- Its host side is SoC root port B. The boot-time logs show the stick as `usb 1-2`.
- The SoC's device controller uses port A, so an external switch must route the
  connector's data lines.
- Stock drives PB1 = 1 and PB2 = 0 in both modes; only PA2 follows the mode (1 with a
  PC). Our kernel leaves these lines as inputs that already read those levels.


## Design decisions

- **FunctionFS, not the kernel's `f_hid`.**
  - BRLTTY and NVDA send cells as SET_REPORT control requests, but BRLTTY also requires
    an OUT endpoint 2. Linux 6.6 `f_hid` stalls SET_REPORT whenever an OUT endpoint exists.
  - FunctionFS handles both in userspace, answers GET_REPORT for the capabilities
    report, and needs no kernel patch.
- **Protocol as the drivers read it:**
  - vendor usage page 0x93
  - feature report 1: capabilities, cell count at byte 24
  - input report 4: zero-terminated list of pressed key codes, 46 bytes
  - output report 5: `[5, 1, 0, count, cells…]`, sized 4 + cells, because both drivers take the cell count from it
  - feature report 6: keep-awake, also taken as an output report, as BRLTTY sends it
  - input report 7: powering off
- **The standard protocol** (usage page 0x41, `hid::standard_descriptor`), a second
  top-level collection in the same report descriptor, as stock's, with report ID 0x20:
  - input: dots 1-8; Space; Pan Left and Right (thumb left and right); D-pad Left and
    Right (thumb previous and next); a Router Key per cell; and the command keys as the
    buttons of stock's two Screen Reader Controls collections. Both space bars are Space.
  - Those buttons' numbers are VoiceOver's commands; other screen readers see plain
    buttons. Which command key stock puts on which isn't known, so: C1 and C3 move up and
    down (0x41, 0x42), C2 and C5 the rotor up and down (0x23, 0x24), C4 and C6 stop and
    start interacting (0x35, 0x34). The d-pad and pan keys in those collections stay
    unused, as the thumb keys are in the braille buttons already.
  - The same report twice in a row isn't sent, as from a second space bar while the first
    is down: a host might take it for a new press.
  - output: a byte per cell, the 8-dot cell usage 0x04 as stock and Apple use it.
  - feature: the screen reader's identifier, 16 bytes, which VoiceOver sends. Logged only.
  - The descriptor is stock's 40-cell one byte for byte (`cargo test`).
  - Endpoints IN 1 / OUT 2 on interface 0, matching BRLTTY's "firmware 1.1" entry.
  - The VM patches `dummy_hcd` so it can hand out those numbers. The reader's
    `atmel_usba` gives them too: NVDA works on a BI 40X.
- **The reader's own USB IDs (1C71) and product names, by model.**
  - The model comes from `bread-model`'s EEPROM name. 40 → C131 BI 40X, 20 → C141 BI 20X.
  - The Mantis, Chameleon, BrailleOne and eReader each get their own PID.
  - `_HWQT40` has no known PID and borrows the Mantis one.
- **Keys:** our keypad driver (leaven's, in `device/drivers/`) also emits each raw
  controller event as `MSC_SCAN`.
  - The firmware maps scans to HumanWare codes from a text file, so the key tester's
    output drops in without a rebuild.
  - Leaven itself keeps mapping only dot 8 and Enter.
- **The rest is reused from the boot-time image:**
  - leaven's kernel and boards
  - `quiet lpj=1757184`
  - the UDC enabled in the DT
  - `bootinprod` cleared at boot
- **Second space bar and Home:** HumanWare's protocol has neither, and our standard reports
  send only Space. Both space bars send
  Space (held while either is down). Home stays on the reader, for the status line and
  as the exit key: code 255 in the key map, never sent to the host.
- **Buttons:** power, volume and OK aren't on the keypad controller but on SoC GPIOs.
  leaven's DTs leave them out, so `device/dts/buttons-*.dtsi` adds a `gpio-keys` node per
  model with the stock DT's pins and pin settings. The exception is volume down on the
  BI 40X: keypad scan 124, code 254 in the key map, and like the others never sent to the
  host.
- **Connections:** `src/hosts.rs` has the slots, pairing mode and each host's own braille,
  so that switching shows it at once. Only the active host gets keys. The slots and the
  active one are in `userprofile/dumbfw-slots.txt` on stock's profile partition, saved 2 s
  after a change or before a restart. Stock's own list of devices
  (`wirelessprofile/known_hid_devices.json`) has no slots, and stock drops fields it
  doesn't know. Names and addresses of devices never go to the log, and neither do link
  keys, which are in the same file. A slots file that is there but can't be read is never
  saved over until the next restart, as that would lose every pairing; a failed save is
  tried again 30 s later and before a reboot. A device's name is only taken once it has
  connected with its key: anyone can send a name with a paired device's address.
- **Status lines:** `src/status.rs` has the text, `Shared` in `dumbfw.rs` decides what is
  on the cells. The battery and charger are read each minute and on the charger's and
  the USB-C chip's interrupts (BI 40X); other models read their USB-C chip four times a
  second, to notice a quick change of cables. The cells are written when their content
  changes, and each second only while the clock shows.
- **Sleep:** `src/sleep.rs` has the timer and tells new braille from repeats and a
  blinking cursor (one cell going back and forth). Our display driver (`device/drivers/`)
  adds `cells_off` to leaven's: pins down, then the 200 V off, the sequence it
  already uses at shutdown. On the BI 40X it also turns off the cells' 5 V, unless a stick is
  in: USB-A uses the same. With the 5 V on the pins rise slowly without voltage; stock
  instead sets them all up almost at once, so its sleep is not the sequence in leaven's
  notes on stock's driver. The next write turns them on. A wake-up by key swallows the
  whole chord; holding Home or power still works from sleep.
- **Deep sleep:** `src/suspend.rs` is the kernel's suspend to RAM (`ulp0`, as stock uses).
  The Bluetooth chip loses its power first and gets its firmware again when the cells wake.
  The wake-up lines are in `device/dts/buttons-bi40.dtsi`: power, the charger and alarm 2 of
  the DS1337, which at least every hour lets the firmware check the battery and the time to
  switch off. The log has the fuel gauge's values before and after. If the kernel doesn't
  sleep, the firmware tries again an hour later.
  - **Testing it:** put an empty file `dumbfw-sleep-test` on the stick, start dumbfw with
    nothing else plugged in and leave the stick in. After 20 s the kernel tries each part of
    going to sleep, and then sleeps for 1 to 2 minutes. The cells show `sleep test ok` or
    `sleep test failed`. The log is saved before each part, so after a hang it ends with the
    one that hung. The watchdog doesn't run in deep sleep, so it can't reset the reader then.
- **Clock:** the BI 40X has a DS1337 on I2C, the other models use the SoC's clock
  (untested), both as in their stock DTs. The kernel sets its own time from it at boot,
  like stock's, and the firmware shows the kernel's. The hardware clock is never set. It
  keeps UTC: stock's `userTime.xml`
  has the offset to local time, and whether the user switched summer time on, which adds
  an hour. The offset is the time the user once chose minus the clock's, with the seconds
  taken as 00, so it differs per reader (3574 s instead of an hour, say). Stock only writes
  that file once the user sets the time; without it the clock's own time is shown. A file
  that is there but can't be used gives dashes.
- **Stock's settings:** `src/settings.rs` reads `globalConfig.xml` and `userTime.xml` from
  `userprofile` on stock's profile partition (`mmcblk0p6`) at boot. It follows "disable
  perkins in terminal" (`DisablePerkinsInTerminal`): when on, dots 1-8 and both space bars
  are not sent to the host, the same keys stock's 2.6 terminal drops. If anything can't be
  read, stock's default applies: all keys are sent. `BluetoothEnabled`, unless
  `AirplaneMode` is on, starts the Bluetooth chip.
- **Saving settings:** stock formats the profile partition when it fails to mount, so
  `src/partition.rs` is careful with it.
  - The kernel refuses writes to it, except while a setting is saved. A read-only ext4
    mount alone can still write.
  - To save, the partition is mounted for a moment, as stock does, which replays the
    journal if needed. Only the one value changes. The new file is written next to the old
    one and synced, then takes its place, so a power cut leaves one or the other. (Stock
    empties the file and writes it again.) After unmounting it is read back.
  - A file that is cut off or looks different, or a partition ext4 marked as damaged, is
    left alone. Nothing is ever repaired or formatted.
  - It happens in a thread, so keys and braille never wait. A reboot or power-off waits
    for it, at most 5 s.
- **Bluetooth:** `src/bluetooth.rs` uses the kernel's stack without BlueZ's daemon, with
  Laird's firmware 5.5.59.5, which `device/build.sh` downloads and puts in the image. It
  is loaded over SDIO the first time Bluetooth goes on. That takes 3 s, 2 of which the
  firmware needs to start. After that, on and off only switch the radio: the chip keeps
  its power and firmware. If it stops answering, its power goes off and the firmware is
  loaded again. `fix_hci_uart` in `scripts/fetch.sh` repairs a kernel bug that made that
  happen now and then. A setting is saved only after the radio has really gone on or off. The
  chip is powered off before a reboot, so stock finds it as after a cold start: by the
  firmware, for good so that nothing switches it on again, and by `device/radio/radio.c`
  at every restart, a kernel panic's or the watchdog's included.
- **HID over Bluetooth:** classic Bluetooth only, as stock.
  - `src/sdp.rs` answers service discovery with what stock's record has. The report
    descriptor is the USB one, both protocols. Stock adds a keyboard; that is left out until
    we send its reports.
  - `src/bthid.rs` runs while the radio is on. The reader is visible and accepts pairing
    only in pairing mode, without a code, as it has no keys for digits. Anyone nearby could
    pair in that time. Otherwise only devices in a slot get a connection, and encrypted.
  - A key the kernel makes outside pairing mode, a debug key, or a pairing that doesn't
    last is refused: the device is disconnected, the kernel gets our keys back (so someone
    using a known device's address can't remove its key) and the address gets no channel
    for 10 s. A key of a kind the kernel doesn't take is left out, not all of them.
  - One SDP channel per device; when four are open, a newcomer only takes the place of one
    that has been quiet for a second, so nobody can cut off another's search. A device sent away for a third one is refused for a minute, so two
    that call back by themselves don't push each other away in turn. A device that
    connects again while its old connection is still up takes over without a sound.
  - Disconnecting and unpairing don't wait for the device. Lines that anyone in range can
    cause (refused connections, ended links, ignored reports) are logged once a minute at
    most, with a count. If the management socket keeps failing, the service stops and
    says so.
  - With two devices connected, the PC got braille half as fast once the reader had
    called the iPhone (a write every 68 ms instead of 30). Asking to lead didn't help.
    What does: every link asks the chip for a turn every 10 ms (QoS and flow
    specification, best effort), uses single-slot packets only (DM1, DH1, 2-DH1, 3-DH1;
    a report is under 54 bytes). Page scan every 2.56 s instead of 1.28 s was part of
    it at first, but without it (tested) braille is just as fast.
  - For finding out such things, the log says per connection who leads and who called,
    what the chip reports of the link (mode, packets, QoS, quality, channels) soon after
    it comes and then hourly (each 10 s, it was all the traffic to the chip while links
    were quiet), how much went in and out per service, and every channel request. Saving the
    log also writes `dumbfw-hci.btsnoop`, every Bluetooth packet of the session for
    Wireshark: device addresses are replaced by 01:00:00:00:00:00 and so on, keys,
    PINs, passkeys and names are blanked, and data keeps only its headers, so nothing
    typed or read is in it.
  - One connection serves every slot the device is in.
  - Link keys are not shared with stock, which keeps its own in BlueZ's files.
- **Beeps** follow leaven's `unlock-sound.sh` routes and mixer settings: the RT5640
  speaker on the BI 40X, the DA7213 speaker on the 20-cell speaker models, the piezo
  (PWM channel 3) on the Mantis Q40 and eReader. The speaker is driven through ALSA's
  kernel ioctls, with no alsa-lib or `aplay` on the image; `src/sound.rs` checks its
  armhf struct layouts in tests, and the VM plays through a virtio sound card.
- **Power and battery:** stock's kernel powers off by resetting into the bootloader,
  which writes `0xA5000001` to the shutdown controller (`shutdowncmd`), or boots stock
  in charge mode when USB power is present. We write that register directly. The
  bootloader locks the SoC watchdog off (WDT_MR is write-once), so softdog is ours.
  The BQ25895 charger is kept as stock's kernel driver keeps it (`src/charger.rs`):
  its I2C watchdog off, 1984 mA to 4.096 V, set again if the chip lost them; and the
  input limit set to what the USB-C source offers (1.5 or 3 A) as the TUSB320 reads it,
  after which, once the source is good, the chip's Input Current Optimizer finds the most it
  gives without sagging.
  A source offering the default leaves the chip's own D+/D- choice, 500 mA at a PC;
  when the offer drops back to it (or the TUSB320 stays unreadable for 10 s) the chip's
  own limit is put back. If the chip keeps resetting the limit, it is set again each minute.
  The ILIM pin still caps the input. The log gets the source, the limits, VBUS and the
  current into the battery on every change and each minute with power. On the BI 40X, stock's
  `/etc/PowerManager.xml` enables charging by driving PA2 low and stops at 100%; unset,
  the pin's pull-up keeps the charger off. We do the same, charging again below 95%
  (stock's restart point is unknown). The RT9428 fuel gauge is read over `/dev/i2c-0`
  like a MAX17048 (charge in register 0x04, in 1/256 %), read only, and scaled by 1.17
  like stock's `CapacityScaling`: stock shows 100% at a raw 86%. Stock's driver has no
  other calibration. The whole register is used, so no percent is skipped.
- **Stick first, then USB.** All stick I/O (key map, log) is finished and the
  stick is unmounted before the gadget is bound. The firmware waits up to 15 s for the
  stick; the boot-time tests mounted it 1.9–4.3 s after init.

Known limits:
- The host sees the latest key state, not every event. A press and release that the
  keypad driver delivers in the same 20 ms poll cancel out.
- Unverified on a reader: the Rust port (same protocol bytes as the C version that
  worked), the buttons, the beeps (leaven also lists its speaker output as untested;
  the DA7213 control names are inferred from leaven's `amixer sset` names), BRLTTY on a
  real Linux host, and the Mantis Q40 and Brailliant 20.
- The reader's USB-C switch lines are left alone (a PC works without them); the C
  version's opt-in `usb_device_gpio` setting in `dumbfw.conf` was dropped.


### The firmware's own keys

Pressed together in any order; what they do depends on which keys are down, not on which came
first (`action` in `src/keys.rs`).

| Keys | Released | Held |
|---|---|---|
| Home | under 1 s: status line or braille | 2 s: back to stock |
| Home + one space bar, after Home | under 1 s: Perkins keyboard on or off | |
| Home + both space bars | under 1 s: airplane mode on or off | |
| Home + command 1 to 5 | slot 1 to 5 | 3 s: pair that slot |
| Home + command 6 | USB | |
| Home + volume down | Bluetooth on or off | 3 s: pair the active slot |
| Home + volume up | | 3 s: upgrade from the stick |
| Volume up, volume down | next, previous connection | |
| Power | under 1 s: cells off | 3 s: reader off, whatever else is down |

- What is held acts as soon as its time has passed; the release then does nothing more.
- A key counts as pressed with Home if it went down at most 1 s before it, so a stuck key
  doesn't take the exit away.
- A key that wakes the cells or stops a pairing does nothing else, and neither do the keys
  pressed along with it. Only the holds of Home alone and power still work then.
- All other keys go to the host as they go down and up.

### Boot time

Measured on a BI 40X (2026-12-10) with `initcall_debug`, and with the kernel's own
decompressors run on the reader. The firmware now starts 1.13 s after the kernel,
instead of 1.90 s.

Chosen:
- LZO for the kernel and the RAM disk (see the table below).
- No crypto self-tests: 0.65 s at every boot.
- The codec, keypad and USB host drivers start alongside the rest.
- usb-storage looks at a stick at once instead of after 1 s.
- The codec driver is a module (about 0.3 s, measured without the codec): the RT5640 driver
  waits 400 ms after switching on the codec's supply, as its datasheet asks, and the
  kernel waits for built-in drivers before it starts the firmware. dumbfw loads the
  module in the background at once, and a beep waits up to 3 s for the card. Module
  support makes the kernel 95 KB bigger, the module adds 29 KB to the RAM disk.
- No start-up sound: only connecting and disconnecting beep.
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
  the kernel's DRBG, which always brings it along as a second, independent source of
  randomness. Without it the DRBG seeds from the kernel's own random numbers only, which
  are also safe. It needs a kernel patch, and the second source is worth more than the
  time.
- **Not waiting for the stick (about 2.5 s, from the stick only):** the stick takes
  2.5 s to show up as storage. The firmware could get USB and Bluetooth ready first and
  read the key map and write the log in the background. Not needed while the reader
  boots from its eMMC.
- **Leaving out more of the kernel:** what's left gives size, not time.

### Power while in use

Once started, the CPU is busy only a few percent of the time, so what counts is how deeply
it idles and how often it is woken. Suspend is a separate matter (#12).

Chosen:
- **cpuidle:** when idle the CPU stops (WFI), and for longer idles the DDR goes into
  power-down too. The state is called RAM_SR, but on the SAMA5D3 the kernel uses
  power-down: automatic self-refresh is broken there while running (erratum 59.4.3 in
  the datasheet). The menu governor: in 180 s windows on the BI 40X it kept the DDR in
  power-down 97-99% of the time, teo 91-96%, with the CPU awake 0.3-1%. The log has a
  line an hour with the share of time in each state, of the time running: deep sleep is
  said apart.
- **The system timer on a TC block**, as in stock's DT, instead of the PIT alone. The PIT
  only ticks every 10 ms: it woke the CPU 100 times a second, also when idle, and its
  clock was too coarse to measure an idle period. The TC block fires only when a timer
  is due, so the kernel goes tickless when idle (`NO_HZ_IDLE`).
- **Runtime power management** (`CONFIG_PM`): the I2C, SPI and MMC drivers stop their
  clocks between transfers, and USB suspends an empty stick port.
- **The keypad woken by its interrupt** (PC3, as in stock's DT for all models) instead of
  a read every 20 ms: 50 wakeups a second fewer while no key is used. The controller holds
  PC3 low for as long as any key is down, and a second key doesn't change it (measured
  on the BI 40X), so the driver polls every 20 ms while keys are in use and turns the
  interrupt back on after 200 ms without events.
- **The BI 40X's USB-C chip and charger on their interrupts** (PB15, PB0, as in stock's
  DT), instead of reads each second: the USB-C chip when it changes (its interrupt cleared
  and checked, as its datasheet asks), the charger when it finds a source and sets its own
  input limit, power comes or goes, charging is done or a fault comes. Both, and the
  battery, are also read each minute. Other models keep reading their USB-C chip each
  pass. The USB-C chip's line is read through the GPIO character device; the charger's is
  an interrupt key of the deep-sleep wake-up device (`buttons-bi40.dtsi`), as it wakes the
  reader too and a pin can only have one owner.
- **The BI 40X's USB-C port is device only** (TUSB320 register 0x0A, mode UFP): no more
  role roulette with a PC's USB-C port, no retries, and the reader never powers that
  port. Sticks go into the USB-A port, which is where U-Boot boots from and where the
  log is saved and upgrades are read. The mode can only change with nothing attached:
  as host, the chip lets go of the cable for a moment (Rd and Rp off). Before a reboot
  or power-off, and after a crash, it goes back to its PORT pin, as stock finds it after
  power-on. A watchdog reset skips that: stock then keeps the port device only until the
  chip loses power.
- **Unused and outside-driven pins on the BI 40X** (`device/dts/pins-bi40.dtsi`), from
  the key tester's dump of all five banks: no pull where it worked against a level set
  from outside (PA3, PB2, PC21 pulled up but low; PE2, PE3 pulled down but high), the
  vibrator (PB27) driven low instead of pulled up against its driver, and PC15, which
  floated, pulled up.
- **The main loop** sleeps until an event or its next timer: each second only while the
  clock shows, otherwise up to 10 s (the watchdog, 30 s); a quarter of a second only while
  a key is down, a chord or USB is settling. A stick for the log is noticed through the
  kernel's device messages (uevents), not by looking.
- **The Bluetooth thread** sleeps until its own next timer, or until the firmware wants
  something else (a slot, pairing, a key press). It still looks every quarter of a
  second while channels open or data waits.
- **One beat for the safety nets:** the main loop's 10 s and the Bluetooth thread's look
  in case something was missed fall on the same moments (whole multiples of 10 s since
  boot), and the minute's reads of battery, charger and USB-C on one of them: the CPU
  wakes once for all of them.
- **Asking the radio chip about links** soon after a link comes, then hourly instead of
  each 10 s: with quiet links that was all the traffic on its serial line.

Not chosen, for later:
- **A slower CPU clock:** Linux has no frequency scaling for the SAMA5D3, and the bus
  clock that the peripherals' speeds come from would change with it. Deep idle gains
  more.
- **Stock's pull-ups on unused pins:** stock's DT lists them but never applies them, and
  lists PC2, the clock alarm, among them. Most pins already have their pull-up from reset.
- **More DDR power-down:** power-down outside cpuidle too, a shorter target residency for
  RAM_SR, or the fast power-down exit. The DDR is already in power-down 97-99% of the
  time, so less than a milliwatt is left, not worth changing kernel defaults.
- **The cells, for later:** their SPI has no DMA (as in stock's DT), so each 40-cell
  frame is about 40 interrupts, now the largest source.
- **Coalescing cell updates:** each image the host sends is shown as it comes.

## Booting from the reader's own storage (BI 40X)

Put an empty file named `dumbfw-emmc-install` on the dumbfw stick and boot it as usual.
The cells show `emmc installing`, then `emmc installed`, and the file is deleted. From
then on:

- **Power on** vibrates for 0.125 s (stock: 0.25 s) and boots dumbfw from the eMMC in about
  a second, without a stick.
- **Hold Home** in dumbfw to reboot to stock. Restarts from stock stay in stock.
- **Power + volume up** at power-on still starts HumanWare recovery; plugging in USB
  while off still starts stock's charge mode.
- If dumbfw fails to start twice in a row, the image before it is started (twice at
  most), then stock. A missing or unreadable image also falls through. U-Boot saves the
  switch to the older image itself, so it stays the one in use even if its firmware
  predates folders per image; the log says so.
- **Upgrading:** put a dumbfw stick with a newer image in the USB-A port, and in dumbfw
  hold **Home with volume up for 3 s**, pressed in either order. The cells show `checking`, then `upgrading`,
  then `upgraded: press power`, and the reader turns off: the next power-on starts the
  new image. Without a stick: `no stick`; without a whole image on it: `no firmware`;
  the eMMC is then left alone. On a reader without the eMMC boot this installs it.

Installing and upgrading go the same way. The image on the stick must match its
`SHA256SUMS`, which also lists its files. Each image gets a folder of its own,
`dumbfw-` with the first 8 hex digits of its `SHA256SUMS`'s SHA-256, on the stock kernel
partition (`mmc 0:2`, stock's files untouched). An upgrade first removes the folders of
images other than the one in use, copies the new image into its folder, and checks it
after a remount (so the eMMC itself is read). Only then one write of the U-Boot
environment switches over: `dumbfwdir` to the new folder, `dumbfwold` to the one before
it, `dumbfwtries` to 0. U-Boot keeps its environment twice and uses the newest whole
copy, so a power cut leaves either the old image or the new one, never a mix. The image
before stays as fallback until the next upgrade.

What it writes: the image folders, and the U-Boot variables in `src/emmc.rs`: new ones,
and the else branch of `testRecoveryButton` changed from `run bootToOSNormal` to
`run testDumbfw`. It refuses if `testRecoveryButton` isn't the known stock value, and
logs the whole environment before writing. Each good boot from the eMMC writes the
variables of the image that booted, if they differ, so an upgrade brings its own. The
folder `dumbfw/` of installs from before folders per image is used as is until the next
upgrade removes it. `dumbfw-emmc-uninstall` on the stick restores `testRecoveryButton`,
removes the variables and deletes the image folders. If the environment is ever
corrupt, U-Boot's built-in default boots stock.

## Decisions and open items

Settled for now:
- Presenting HumanWare's vendor ID and product names is fine.
- Target reader: Brailliant BI 40X. Mantis Q40 and Brailliant 20 testers come later,
  so their PIDs and key maps are still guesses.
- Hold Home to reboot to stock; hold power to switch off. On the Mantis Q40, Home is the
  OK button, as in stock (untested); holding Enter for 5 s also still works there.

Still needed from a real reader:
1. **USB-C switching** (BI 40X, stock `/sys/kernel/debug/gpio`):

   | Line | Stock, PC | Stock, stick | Our kernel (input, read back) |
   |---|---|---|---|
   | PB1 `otgCtrl` | out 1 | out 1 | 1 (pull-up) |
   | PB2 `otgCtrl` | out 0 | out 0 | 0 |
   | PA2 (sysfs) | out 1 | out 0 | 1 (pull-up) |
   | PC7, PC9 (5 V) | out 1 | out 1 | out 1 |

   Only PA2 follows the mode. Our levels already match stock's PC state, and a PC
   works on the BI 40X without touching them.
   Stock 2.6's own kernel driver (`type-c-tusb320`) refuses the host role once with a soft
   reset of the TUSB320 (register 0x0A bit 3, twice), which makes it choose again; it
   takes host the second time. On the BI 40X dumbfw makes the port device only instead;
   other models do as stock until a device shows on the USB-C host port, `1-3` in stock's
   PowerManager.xml (`1-2` is the USB-A port).
   Still unexplained: the TUSB320 reported "sink" with a stick in.
2. **Stock USB descriptors:** with stock in USB mode and a data cable to a PC:
   - any OS: `uv run scripts/probe-hid.py` (HID collections, report descriptor,
     capabilities report)
   - endpoints: `lsusb -v -d 1c71:` on Linux, or USBView (Windows SDK) on Windows

## License

MIT (see `LICENSE`), except kernel code and device trees (`device/drivers/`,
`device/radio/`, `device/dts/`, `vm/fake_display.c`): GPL, as in each file's SPDX header.
`device/drivers/` comes from leaven; see its `README.md`. The built dumbfw and Bluetooth tester images also have Laird's Bluetooth
firmware, with the licences from its release next to it. NXP's may not allow distributing it.
