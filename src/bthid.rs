// SPDX-License-Identifier: MIT
//! The display over classic Bluetooth, on the kernel's stack: pairing, the HID service and
//! its two channels. The reports are those of USB with one byte before them.
//!
//! One thread does all of it while the radio is on. It looks at what the firmware wants
//! (`Reader::wanted`) and brings the kernel there.

use crate::bluez::{self, ev, op, Listener, Mgmt, PSM_SDP};
use crate::hid::{Protocol, PSM_CONTROL, PSM_INTERRUPT};
use crate::hosts::{LinkKey, CONNECTIONS};
use crate::sdp::{self, Services};
use crate::{btsnoop, linklog, say, say_seldom, sys};
use std::collections::VecDeque;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// When a key calls the active slot's device: at once, but no sooner than the first wait
/// after the last call, so typing doesn't keep the chip paging.
fn key_call_at(last_call: Option<Instant>, now: Instant) -> Instant {
    last_call.map_or(now, |l| now.max(l + CALL_AFTER[0]))
}

/// Tries to reach a device: one at once, then one after each of these waits. A try takes the
/// chip up to 5 s.
const CALL_AFTER: [Duration; 4] =
    [Duration::from_secs(10), Duration::from_secs(20), Duration::from_secs(40), Duration::from_secs(80)];
/// We call a device this long after it paired, once it has looked at our services.
const AFTER_PAIRING: Duration = Duration::from_secs(15);
/// For a device that opened one channel, or that we are connecting to.
const SLOW: Duration = Duration::from_secs(20);
/// Service searches at a time: anyone in range may ask, without pairing. The oldest goes
/// when there are more, and one that asks nothing for a while.
const ASKERS: usize = 4;
const ASKER_IDLE: Duration = Duration::from_secs(5);
/// After a failed accept, as when out of file descriptors, the listeners rest this long.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);
const SENT_AWAY: Duration = Duration::from_secs(60);
const REFUSED_KEY: Duration = Duration::from_secs(10);
/// A device that failed the key check: what it causes next is logged and shown seldom.
const REFUSED_QUIET: Duration = Duration::from_secs(60);
const MGMT_ERRORS: u32 = 5;
/// Shunned devices kept in mind; the one we want waits at least this long.
const SHUNNED: usize = 16;
const SHUNNED_TARGET: Duration = Duration::from_secs(1);
/// An SDP channel that may make room for a newer one.
const ASKER_QUIET: Duration = Duration::from_secs(1);

#[derive(PartialEq)]
pub struct Wanted {
    pub pairing: bool,
    /// Of all devices in a slot.
    pub keys: Vec<(String, LinkKey)>,
    /// The device to look for.
    pub connect: Option<String>,
    /// Changes with each key press.
    pub presses: u32,
}

/// The firmware's side. Devices go by their address, which stays out of the log.
pub trait Reader: Sync {
    fn wanted(&self) -> Wanted;
    /// Reports to send, oldest first.
    fn reports(&self) -> Vec<(String, Vec<u8>)>;
    /// What a device asks for. Kinds: 1 input, 3 feature.
    fn report(&self, address: &str, kind: u8, id: u8) -> Option<Vec<u8>>;
    /// A report from a device: an output report, or with `feature` a feature report.
    fn output(&self, address: &str, feature: bool, report: &[u8]);
    /// Whether a device that we didn't call for the active slot is welcome.
    fn welcome(&self, address: &str) -> bool;
    /// How much a connected device should stay, when one has to go: 2 for the active slot's,
    /// 1 for one in use, 0 for one that sits idle.
    fn keep(&self, address: &str) -> u8;
    fn connected(&self, address: &str, connected: bool);
    /// Returns whether it was still wanted.
    fn paired(&self, address: &str, name: &str, key: LinkKey) -> bool;
    fn named(&self, address: &str, name: &str);
    /// The device ended the pairing.
    fn unplugged(&self, address: &str);
    /// The device failed the key check; `forgotten`: it has no key for us any more.
    fn refused(&self, address: &str, forgotten: bool);
    /// The service broke: the firmware switches the chip off.
    fn failed(&self);
    /// For the log.
    fn label(&self, address: &str) -> String;
}

static WAKE: OnceLock<Option<(File, File)>> = OnceLock::new();

fn wake_pipe() -> Option<&'static (File, File)> {
    WAKE.get_or_init(|| sys::wake_pipe().map_err(|e| say!("bluetooth: keys will be slow: {e}")).ok()).as_ref()
}

/// There are reports to send, or `Reader::wanted` changed.
pub fn wake() {
    if let Some((_, f)) = wake_pipe() {
        let _ = sys::raw_write(f, &[0]);
    }
}

pub struct Service {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Service {
    /// For hci device `number`, whose radio is on. Sets up here and not in the thread, so that
    /// the caller's busy message covers it and a failure is the caller's to show.
    pub fn start(number: u16, product: &'static str, keyboard: bool, reader: &'static dyn Reader) -> Result<Service, String> {
        let mut session = Session::new(number, product, keyboard, reader)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let broken = !session.run(&stopped);
            session.close();
            if broken {
                stopped.store(true, Ordering::Relaxed);
                reader.failed();
            }
        });
        Ok(Service { stop, thread })
    }

    /// It stopped by itself, and called `failed`.
    pub fn gave_up(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Before the radio goes off. Every device has been reported as gone by then.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        wake();
        let _ = self.thread.join();
    }
}

enum Stage {
    OpeningControl,
    OpeningInterrupt(File),
    /// The device opened the first channel and has to open the second.
    Waiting,
    Up(File),
}

/// Asking the chip is all the traffic on its serial line while links are quiet: soon after
/// a new link, then hourly.
const DIAGNOSIS_EVERY: Duration = Duration::from_secs(3600);
const DIAGNOSIS_NEW: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Diagnosis {
    next: Option<Instant>,
    /// When the chip was asked; its answers are logged a moment later.
    asked: Option<Instant>,
    /// Per device (or the chip), its answers.
    lines: Vec<(String, Vec<String>)>,
    /// Links asked what their device can do.
    known: Vec<u16>,
    /// Packets sent per link since the last time.
    sent: Vec<(u16, u32)>,
    loops: u32,
    ticks: u64,
    since: Option<Instant>,
    /// Per device (or the chip), what its last logged line said, measurements left out.
    logged: Vec<(String, String)>,
    /// Per link, the power modes already logged.
    modes: Vec<(u16, String)>,
}

/// Parts of a diagnosis line that change all the time: they don't make it worth a line.
fn steady(parts: &[String]) -> String {
    const MEASURED: [&str; 6] = ["rssi ", "quality ", "failed contacts ", "hops on ", "sends at ", "this thread woke "];
    let keep = parts.iter().filter(|p| !MEASURED.iter().any(|m| p.starts_with(m)));
    // Answers come in any order.
    let mut keep: Vec<&str> = keep.map(|p| if p.starts_with("link ") { p.split(',').next().unwrap_or(p) } else { p }).collect();
    keep.sort_unstable();
    keep.join(", ")
}

/// A note about a link's power mode: these come and go all the time.
fn is_mode(text: &str) -> bool {
    ["awake", "asleep", "on hold"].iter().any(|m| text.starts_with(m))
}

fn is_signal(text: &str) -> bool {
    ["rssi ", "quality ", "hops on "].iter().any(|s| text.starts_with(s))
}

impl Diagnosis {
    fn add(&mut self, who: String, text: String) {
        match self.lines.iter_mut().find(|l| l.0 == who) {
            // The kernel asks some of the same, at link setup.
            Some(l) if l.1.contains(&text) => {}
            Some(l) => l.1.push(text),
            None => self.lines.push((who, vec![text])),
        }
    }
}

/// CPU time of the whole firmware, in ticks of 10 ms.
fn cpu_ticks() -> u64 {
    ticks_of(&std::fs::read_to_string("/proc/self/stat").unwrap_or_default())
}

fn ticks_of(stat: &str) -> u64 {
    let after = stat.rsplit_once(") ").map_or("", |s| s.1);
    let fields: Vec<&str> = after.split(' ').collect();
    // utime and stime are fields 14 and 15, here 11 and 12.
    fields.get(11).zip(fields.get(12)).map_or(0, |(u, s)| u.parse::<u64>().unwrap_or(0) + s.parse::<u64>().unwrap_or(0))
}

struct Client {
    address: String,
    control: File,
    stage: Stage,
    since: Instant,
    /// Answers on the control channel, and input reports on the interrupt channel.
    to_control: Outbox,
    to_interrupt: Outbox,
    /// The firmware was told it is connected. A newer connection of the same device takes
    /// this over, so that a device that connects again doesn't go and come back.
    told_up: bool,
    /// The kernel's number for the link, once up.
    handle: Option<u16>,
}

impl Client {
    fn new(address: String, control: File, stage: Stage) -> Client {
        Client { address, control, stage, since: Instant::now(), to_control: Outbox::default(), to_interrupt: Outbox::default(), told_up: false, handle: None }
    }
}

/// An SDP channel: who, when it last asked something, and its answers still to go.
struct Asker {
    channel: File,
    address: String,
    last: Instant,
    out: Outbox,
}

impl Asker {
    /// Answers what it asks. False when it has to go: closed, broken or long idle.
    fn serve(&mut self, services: &Services) -> bool {
        match bluez::receive(&self.channel, Duration::ZERO) {
            // Answers that had to wait go now, else poll would keep waking for them.
            Ok(None) => self.out.flush(&self.channel).is_ok() && (self.idle() < ASKER_IDLE || self.out.waiting()),
            Ok(Some(request)) if !request.is_empty() => {
                self.last = Instant::now();
                let Some(answer) = services.answer(&request, bluez::send_limit(&self.channel)) else { return false };
                self.out.send(&self.channel, answer).is_ok()
            }
            _ => false,
        }
    }

    fn idle(&self) -> Duration {
        self.last.elapsed()
    }
}

/// What still has to go on one channel. The one thread never waits for a device: a channel
/// whose queue is full keeps its packets here, in order, and the others go on.
#[derive(Default)]
struct Outbox {
    packets: VecDeque<Vec<u8>>,
    /// Since when nothing could go.
    stuck: Option<Instant>,
}

/// How long a channel may take nothing before the device is dropped: time enough to renew
/// encryption. And how much may wait for it.
const STUCK: Duration = Duration::from_secs(1);
/// While channels open, devices ask or output waits: how often the thread looks, as their
/// own timers are not counted.
const BUSY_WAIT: Duration = Duration::from_millis(250);
/// Otherwise it sleeps until its next timer or something happens, but wakes on the shared
/// beat (see `crate::BEAT`) in case something was missed: with the main loop, at once.
fn until_beat() -> Duration {
    let now = crate::now();
    // A millisecond after it, so that the beat has passed when it wakes.
    Duration::from_secs_f64(crate::next_beat(now, crate::BEAT) - now) + Duration::from_millis(1)
}
const WAITING: usize = 64;

impl Outbox {
    fn push(&mut self, packet: Vec<u8>) {
        self.packets.push_back(packet);
    }

    /// After what waits, as far as it goes now.
    fn send(&mut self, f: &File, packet: Vec<u8>) -> Result<(), String> {
        self.push(packet);
        self.flush(f)
    }

    fn waiting(&self) -> bool {
        !self.packets.is_empty()
    }

    /// Sends what the kernel takes now. Err when the channel is broken or stuck.
    fn flush(&mut self, f: &File) -> Result<(), String> {
        while let Some(p) = self.packets.front() {
            match bluez::try_send(f, p) {
                Ok(true) => {
                    self.packets.pop_front();
                    self.stuck = None;
                }
                Ok(false) => {
                    let since = *self.stuck.get_or_insert_with(Instant::now);
                    if since.elapsed() > STUCK || self.packets.len() > WAITING {
                        return Err(format!("nothing could go for {} ms", since.elapsed().as_millis()));
                    }
                    return Ok(());
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(())
    }
}

enum Fate {
    Stays,
    Leaves,
    Unplugged,
}

/// The tries to reach one device: how many were made, and when the next is due.
struct Calls {
    address: String,
    made: usize,
    next: Instant,
    /// Its link timed out: the tries go on when the slot changes or the link's end is seen.
    lost: bool,
    /// That it wasn't reached is logged once a series.
    said: bool,
}

impl Calls {
    fn at_once(address: &str, now: Instant) -> Calls {
        Calls { address: address.into(), made: 0, next: now, lost: false, said: false }
    }

    /// Its link timed out: as if the first try failed just now.
    fn after_loss(address: &str, now: Instant) -> Calls {
        Calls { address: address.into(), made: 1, next: now + CALL_AFTER[0], lost: true, said: false }
    }

    fn over(&self) -> bool {
        self.made > CALL_AFTER.len()
    }

    fn tried(&mut self, now: Instant) {
        self.next = now + CALL_AFTER.get(self.made).copied().unwrap_or_default();
        self.made += 1;
    }
}

struct Session {
    reader: &'static dyn Reader,
    mgmt: Mgmt,
    services: Services,
    sdp: Listener,
    control: Listener,
    interrupt: Listener,
    askers: Vec<Asker>,
    /// What the chip says and knows about links, logged, to see what makes keys and
    /// braille slow with two devices.
    links: Option<linklog::LinkLog>,
    tuning: Option<bluez::LinkTuning>,
    /// Links tuned.
    tuned: Vec<u16>,
    monitor: Option<linklog::Monitor>,
    monitor_tried: bool,
    diagnosis: Diagnosis,
    /// Devices whose channels we refuse for a while, from when until when: one we just sent
    /// away, which would come back at once, and one whose key we refused.
    shunned: Vec<(String, Instant, Instant)>,
    /// Errors in a row on the management socket.
    mgmt_errors: u32,
    clients: Vec<Client>,
    /// From the link's remote name request, before any pairing: only applied to slots once
    /// the device has shown it has the key.
    names: Vec<(String, String)>,
    /// Links to devices we know, from the moment they are made: their setup is ours too.
    known_links: Vec<(u16, String)>,
    /// No accepts until then.
    accept_pause: Instant,
    /// What the kernel has.
    keys: Vec<(String, LinkKey)>,
    pairing: bool,
    /// The active slot's device.
    target: Option<String>,
    /// Devices being reached, the target's first.
    calls: Vec<Calls>,
    presses: u32,
    /// When the last call started: keys call no sooner than `CALL_AFTER[0]` after it.
    last_call: Option<Instant>,
    /// Devices that failed the key check lately, and when: their lines and messages come
    /// seldom, as one that keeps trying would fill the log and keep the cells awake.
    refused_at: Vec<(String, Instant)>,
    /// Since when nobody could connect, and whether calls are refused for that.
    nobody_since: Option<Instant>,
    unreachable: bool,
    /// After a failed switch of that or of pairing, when to try again.
    switch_again: Instant,
}

/// Calls are refused once nobody could connect for this long.
const UNREACHABLE_AFTER: Duration = Duration::from_secs(2);
/// A switch of that or of pairing which failed is tried again after this.
const SWITCH_AGAIN: Duration = Duration::from_millis(500);

fn peer(address: &str) -> Vec<u8> {
    let mut p = bluez::address_bytes(address).to_vec();
    p.push(0); // classic
    p
}

/// Key kinds the kernel takes: one more and it refuses all of them. Debug keys never.
const DEBUG_KEY: u8 = 3;
fn usable(key: &LinkKey) -> bool {
    key.kind <= 8 && key.kind != DEBUG_KEY
}

fn key_params(keys: &[(String, LinkKey)]) -> Vec<u8> {
    let keys: Vec<_> = keys.iter().filter(|k| usable(&k.1)).collect();
    let mut v = vec![0]; // no debug keys
    v.extend((keys.len() as u16).to_le_bytes());
    for (address, key) in keys {
        v.extend(peer(address));
        v.push(key.kind);
        v.extend(key.value);
        v.push(key.pin_len);
    }
    v
}

/// The reader's serial number. It stays out of the log.
pub fn serial() -> Option<String> {
    bluez::serial_in(crate::model::record()?.get(..60)?).map(String::from)
}

/// What devices see in their list: with the serial number, as stock, to tell readers apart.
/// NVDA goes by the service's name, which must be the product's alone.
fn visible_name(product: &str) -> String {
    match serial() {
        Some(serial) => format!("{product} {serial}"),
        None => {
            say!("bluetooth: no serial number for the name");
            product.into()
        }
    }
}

impl Session {
    fn new(number: u16, product: &str, keyboard: bool, reader: &'static dyn Reader) -> Result<Session, String> {
        let mut mgmt = Mgmt::open_ready(number, Duration::from_secs(5))?;
        let listen = |psm, secure| Listener::with(psm, secure).map_err(|e| format!("channel {psm}: {e}"));
        let (sdp, control, interrupt) = (listen(PSM_SDP, false)?, listen(PSM_CONTROL, true)?, listen(PSM_INTERRUPT, true)?);
        let wanted = reader.wanted();
        let unusable = wanted.keys.iter().filter(|k| !usable(&k.1)).count();
        if unusable > 0 {
            say!("bluetooth: {unusable} keys of a kind we don't use left out");
        }
        let mut hid = vec![0xfb, 0x34, 0x9b, 0x5f, 0x80, 0, 0, 0x80, 0, 0x10, 0, 0, 0, 0, 0, 0, 0];
        hid[12..14].copy_from_slice(&sdp::HID_SERVICE.to_le_bytes());
        let ours = [
            ("no services", op::REMOVE_UUID, vec![0; 16]), // of the last time
            ("service", op::ADD_UUID, hid),
            ("class", op::SET_CLASS, bluez::CLASS_KEYBOARD.to_vec()),
            ("keys", op::LOAD_LINK_KEYS, key_params(&wanted.keys)),
            ("connectable", op::SET_CONNECTABLE, vec![1]),
        ];
        for (what, opcode, params) in bluez::peripheral_setup(&visible_name(product), false).into_iter().chain(ours) {
            if let Err(e) = mgmt.command(opcode, &params) {
                // Without the others, something still works.
                if matches!(opcode, op::LOAD_LINK_KEYS | op::SET_CONNECTABLE | op::SET_BONDABLE) {
                    return Err(format!("{what}: {e}"));
                }
                say!("bluetooth: {what}: {e}");
            }
        }
        say!("bluetooth: hid ready, {} devices known", wanted.keys.len());
        Ok(Session {
            reader,
            mgmt,
            services: Services::new(product, crate::cells(), keyboard),
            sdp,
            control,
            interrupt,
            askers: Vec::new(),
            links: linklog::LinkLog::open(number).map_err(|e| say!("bluetooth: no link events: {e}")).ok(),
            tuning: bluez::LinkTuning::open(number).map_err(|e| say!("bluetooth: links not tuned: {e}")).ok(),
            tuned: Vec::new(),
            monitor: None,
            monitor_tried: false,
            diagnosis: Diagnosis::default(),
            shunned: Vec::new(),
            mgmt_errors: 0,
            clients: Vec::new(),
            names: Vec::new(),
            known_links: Vec::new(),
            accept_pause: Instant::now(),
            keys: wanted.keys,
            pairing: false,
            target: None,
            calls: Vec::new(),
            presses: wanted.presses,
            last_call: None,
            refused_at: Vec::new(),
            nobody_since: None,
            unreachable: false,
            switch_again: Instant::now(),
        })
    }

    /// Until told to stop. False when it can't go on.
    fn run(&mut self, stop: &AtomicBool) -> bool {
        let mut looked = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            self.trace();
            self.follow();
            self.wait(looked);
            looked = Instant::now();
            self.send();
            self.flush();
            while let Some((code, data)) = self.next_event() {
                self.event(code, &data);
            }
            self.diagnosis.loops += 1;
            self.tune();
            self.link_events();
            self.diagnose();
            if self.mgmt_errors >= MGMT_ERRORS {
                say("bluetooth: the management socket keeps failing: hid stopped");
                return false;
            }
            self.accept();
            let services = &self.services;
            self.askers.retain_mut(|a| a.serve(services));
            let mut i = 0;
            while i < self.clients.len() {
                match self.serve(i) {
                    Fate::Stays => i += 1,
                    Fate::Leaves => {
                        self.remove(i);
                    }
                    Fate::Unplugged => {
                        let address = self.remove(i);
                        say!("bluetooth: {} ended the pairing", self.reader.label(&address));
                        self.reader.unplugged(&address);
                    }
                }
            }
        }
        true
    }

    /// The radio goes off.
    fn close(&mut self) {
        // The chip goes off before it can say the links ended: `remove` says it then.
        self.links = None;
        while !self.clients.is_empty() {
            self.remove(0);
        }
        if self.pairing {
            self.command("not visible", op::SET_DISCOVERABLE, &[0, 0, 0]);
        }
    }

    /// False when it failed: that is logged, seldom because some are tried again and again.
    /// Command failures count toward the give-up threshold, as a dead or wedged chip fails
    /// here — with a management status error or the "no answer from the kernel" timeout —
    /// while its management socket stays readable-clean.
    fn command(&mut self, what: &str, opcode: u16, params: &[u8]) -> bool {
        let result = self.mgmt.command(opcode, params);
        match &result {
            Err(e) => {
                self.mgmt_errors += 1;
                say_seldom!("bluetooth: {what}: {e}");
            }
            Ok(_) => self.mgmt_errors = 0,
        }
        result.is_ok()
    }

    /// Without waiting for the device.
    fn disconnect(&mut self, address: &str) {
        if let Err(e) = self.mgmt.disconnect(&peer(address)) {
            say!("bluetooth: disconnect: {e}");
        }
    }

    fn shun(&mut self, address: &str, how_long: Duration) {
        let now = Instant::now();
        self.shunned.retain(|s| s.0 != address && now < s.2);
        if self.shunned.len() >= SHUNNED {
            self.shunned.remove(0);
        }
        self.shunned.push((address.into(), now, now + how_long));
    }

    /// Whether a device that we didn't call gets its channels: one we know, not sent
    /// away just now, and welcome to the firmware. The one we want may come back sooner.
    fn admits(&self, address: &str) -> bool {
        let wanted = self.reader.wanted();
        let shunned = self.shunned.iter().any(|(a, since, until)| {
            let wait = if wanted.connect.as_deref() == Some(address) { (*since + SHUNNED_TARGET).min(*until) } else { *until };
            a == address && Instant::now() < wait
        });
        wanted.keys.iter().any(|k| k.0 == address) && !shunned && self.reader.welcome(address)
    }

    /// A key the kernel made that we don't want: the device goes, the kernel gets our keys
    /// back (loading replaces all of them), and for a while its channels are refused.
    fn refuse_key(&mut self, address: &str) {
        if let Some(i) = self.client(address) {
            self.remove(i);
        }
        self.shun(address, REFUSED_KEY);
        self.disconnect(address);
        // The saved list, not `self.keys`: a pairing in this same batch of events is in it
        // already, and `follow` still sees what changed.
        let keys = key_params(&self.reader.wanted().keys);
        self.command("keys", op::LOAD_LINK_KEYS, &keys);
    }

    fn follow(&mut self) {
        let wanted = self.reader.wanted();
        self.refuse_calls(wanted.keys.is_empty() && !wanted.pairing);
        let gone: Vec<String> = self.keys.iter().map(|k| &k.0).filter(|a| !wanted.keys.iter().any(|k| k.0 == **a)).cloned().collect();
        self.keys = wanted.keys;
        for address in gone {
            self.unpair(&address);
        }
        let now = Instant::now();
        // Only once the chip takes calls again: it can't be visible otherwise. Switched only
        // when both steps worked, else tried again.
        if wanted.pairing != self.pairing && !(wanted.pairing && self.unreachable) && now >= self.switch_again {
            let on = wanted.pairing as u8;
            let bondable = self.command(if on == 1 { "pairing" } else { "not pairing" }, op::SET_BONDABLE, &[on]);
            let visible = self.command(if on == 1 { "visible" } else { "not visible" }, op::SET_DISCOVERABLE, &[on, 0, 0]);
            // While pairing, page scan every 160 ms, interlaced: an Android phone calls a new
            // device only once, for about 5 s, and failed to pair at every 2.56 s. Off again,
            // the kernel puts back our every 1.28 s.
            self.command(if on == 1 { "fast connectable" } else { "not fast connectable" }, op::SET_FAST_CONNECTABLE, &[on]);
            if bondable && visible {
                self.pairing = wanted.pairing;
                say!("bluetooth: {}", if self.pairing { "visible" } else { "no longer visible" });
            } else {
                self.switch_again = now + SWITCH_AGAIN;
            }
        }
        if wanted.connect != self.target {
            // The slot left behind is not looked for any more, unless its link timed out.
            if let Some(old) = std::mem::replace(&mut self.target, wanted.connect) {
                self.calls.retain(|c| c.address != old || c.lost);
            }
            if let Some(t) = self.target.clone() {
                self.call(Calls::at_once(&t, now));
            }
            let calls = &self.calls;
            self.clients.retain(|c| !matches!(c.stage, Stage::OpeningControl | Stage::OpeningInterrupt(_)) || calls.iter().any(|k| k.address == c.address));
        }
        if wanted.presses != self.presses {
            self.presses = wanted.presses;
            if let Some(t) = self.target.clone().filter(|t| self.client(t).is_none()) {
                self.call(Calls::at_once(&t, key_call_at(self.last_call, now)));
            }
        }
        // A series ends after its last try, once that has failed or worked.
        let (keys, clients, reader) = (&self.keys, &self.clients, &self.reader);
        self.calls.retain(|c| {
            let done = c.over() && !clients.iter().any(|k| k.address == c.address);
            if done {
                say!("bluetooth: {} not reached, no more tries", reader.label(&c.address));
            }
            keys.iter().any(|k| k.0 == c.address) && !done
        });
        // One at a time: the chip pages one device anyway.
        if self.clients.iter().any(|c| matches!(c.stage, Stage::OpeningControl | Stage::OpeningInterrupt(_))) {
            return;
        }
        let (clients, reader, target) = (&self.clients, &self.reader, self.target.as_deref());
        let Some(c) = self.calls.iter_mut().find(|c| !c.over() && now >= c.next && !clients.iter().any(|k| k.address == c.address)) else { return };
        c.tried(now);
        // Another slot's device only while there is room: it may not push one in use away.
        // Then the try counts as made.
        if target != Some(c.address.as_str()) && !reader.welcome(&c.address) {
            return;
        }
        let address = c.address.clone();
        self.last_call = Some(now);
        match bluez::connect(&address, PSM_CONTROL) {
            Ok(control) => self.clients.push(Client::new(address, control, Stage::OpeningControl)),
            Err(e) => self.not_reached(&address, &e.to_string()),
        }
    }

    /// Starts a new series of tries for a device; the target's goes first.
    fn call(&mut self, mut calls: Calls) {
        // A link that timed out stays looked for, whatever slot is chosen meanwhile.
        calls.lost |= self.calls.iter().any(|c| c.address == calls.address && c.lost);
        self.calls.retain(|c| c.address != calls.address);
        let first = self.target.as_ref() == Some(&calls.address);
        self.calls.insert(if first { 0 } else { self.calls.len() }, calls);
    }

    /// With no slots filled and not pairing, no device may connect: the chip stops listening
    /// for calls, until that changes.
    fn refuse_calls(&mut self, nobody: bool) {
        let idle = nobody && self.links.is_some() && self.clients.is_empty() && self.askers.is_empty() && self.known_links.is_empty();
        if !idle {
            self.nobody_since = None;
            self.reachable();
            return;
        }
        let since = *self.nobody_since.get_or_insert_with(Instant::now);
        if !self.unreachable && since.elapsed() >= UNREACHABLE_AFTER && self.switch_connectable(false) {
            say("bluetooth: no slots: not connectable");
        }
    }

    fn reachable(&mut self) {
        if self.unreachable && self.switch_connectable(true) {
            say_seldom!("bluetooth: connectable again");
        }
    }

    /// Whether it worked; on is tried again a little later when it failed.
    fn switch_connectable(&mut self, on: bool) -> bool {
        if Instant::now() < self.switch_again {
            return false;
        }
        let done = self.command(if on { "connectable" } else { "not connectable" }, op::SET_CONNECTABLE, &[on as u8]);
        // Off counts even when it failed: it may have worked after all, its answer lost.
        self.unreachable = !(on && done);
        if !done {
            self.switch_again = Instant::now() + SWITCH_AGAIN;
        }
        done
    }

    /// Whether this device failed the key check in the last minute.
    fn refused_lately(&mut self, address: &str) -> bool {
        self.refused_at.retain(|r| r.1.elapsed() < REFUSED_QUIET);
        self.refused_at.iter().any(|r| r.0 == address)
    }

    /// A line about one of our devices: seldom while it keeps failing the key check.
    fn say_for(&mut self, address: &str, line: &str) {
        if self.refused_lately(address) { say_seldom(line) } else { say(line) }
    }

    /// Once for each series of tries: the log has no room for more.
    fn not_reached(&mut self, address: &str, why: &str) {
        if let Some(c) = self.calls.iter_mut().find(|c| c.address == address && !c.said) {
            c.said = true;
            say!("bluetooth: {} not reached: {why}", self.reader.label(address));
        }
    }

    fn unpair(&mut self, address: &str) {
        if let Some(i) = self.client(address) {
            self.remove(i);
        }
        if let Err(e) = self.mgmt.unpair(&peer(address)) {
            say!("bluetooth: unpair: {e}");
        }
    }

    fn client(&self, address: &str) -> Option<usize> {
        self.clients.iter().position(|c| c.address == address)
    }

    /// Closes its channels. Returns the address.
    fn remove(&mut self, i: usize) -> String {
        let Client { address, told_up, .. } = self.clients.remove(i);
        if told_up {
            // The chip's events log the link's end with its reason; only without them here.
            if !self.links.as_ref().is_some_and(|l| l.alive()) {
                say!("bluetooth: {} disconnected", self.reader.label(&address));
            }
            self.reader.connected(&address, false);
            // Now we wait for a key, as a Bluetooth keyboard does: calling back could wake a
            // PC that went to sleep. Only a link that timed out is called back by itself.
            self.calls.retain(|c| c.address != address || c.lost);
            // Keys from before don't count.
            if self.target.as_ref() == Some(&address) {
                self.presses = self.reader.wanted().presses;
            }
        }
        address
    }

    /// Until something happens. Everything that can be ready is dealt with after this.
    fn wait(&self, looked: Instant) {
        let mut fds = Vec::new();
        let mut add = |fd, events| fds.push(libc::pollfd { fd, events, revents: 0 });
        if let Some((f, _)) = wake_pipe() {
            add(f.as_raw_fd(), libc::POLLIN);
        }
        add(self.mgmt.as_raw_fd(), libc::POLLIN);
        if let Some(links) = self.links.as_ref().filter(|l| l.alive()) {
            add(links.as_raw_fd(), libc::POLLIN);
        }
        if let Some(monitor) = self.monitor.as_ref().filter(|m| m.alive()) {
            add(monitor.as_raw_fd(), libc::POLLIN);
        }
        if Instant::now() >= self.accept_pause {
            for fd in [self.sdp.as_raw_fd(), self.control.as_raw_fd(), self.interrupt.as_raw_fd()] {
                add(fd, libc::POLLIN);
            }
        }
        // Also POLLOUT where something waits to go.
        let out = |o: &Outbox| if o.waiting() { libc::POLLOUT } else { 0 };
        self.askers.iter().for_each(|a| add(a.channel.as_raw_fd(), libc::POLLIN | out(&a.out)));
        for c in &self.clients {
            add(c.control.as_raw_fd(), if let Stage::OpeningControl = c.stage { libc::POLLOUT } else { libc::POLLIN | out(&c.to_control) });
            match &c.stage {
                Stage::OpeningInterrupt(f) => add(f.as_raw_fd(), libc::POLLOUT),
                Stage::Up(f) => add(f.as_raw_fd(), libc::POLLIN | out(&c.to_interrupt)),
                _ => {}
            }
        }
        let timeout = if self.mgmt.has_events() { 0 } else { self.until_next(looked).as_millis() as libc::c_int };
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if let Some((f, _)) = wake_pipe().filter(|_| fds[0].revents & libc::POLLIN != 0) {
            let _ = sys::raw_read(f, &mut [0; 64]);
        }
    }

    /// How long nothing needs the thread: the nearest of its own timers. Changes from the
    /// firmware come through `wake`. `looked`: from when on the timers were looked at.
    fn until_next(&self, looked: Instant) -> Duration {
        let busy = !self.askers.is_empty()
            || self.clients.iter().any(|c| !matches!(c.stage, Stage::Up(_)) || c.to_control.waiting() || c.to_interrupt.waiting());
        if busy {
            return BUSY_WAIT;
        }
        let now = Instant::now();
        let next_call = self.calls.iter().filter(|c| !c.over() && self.client(&c.address).is_none()).map(|c| c.next).min();
        wait_until(looked, now, until_beat(), [
            next_call,
            // No slots: calls refused after a while; a failed switch tried again.
            self.nobody_since.filter(|_| !self.unreachable).map(|t| t + UNREACHABLE_AFTER),
            Some(self.switch_again),
            Some(self.accept_pause),
            self.diagnosis.asked.map(|t| t + Duration::from_millis(500)),
            self.diagnosis.next,
        ])
    }

    fn send(&mut self) {
        for (address, report) in self.reader.reports() {
            let Some(i) = self.client(&address) else { continue };
            // The report is already off the queue, so don't drop it. When `told_up` is set
            // (silent replacement, before the interrupt channel is up), park it in
            // `to_interrupt` until `flush` sends it. On first connect `told_up` is unset and
            // `up()` resyncs via `connected(true)`, so we don't park.
            if matches!(self.clients[i].stage, Stage::Up(_)) || self.clients[i].told_up {
                self.clients[i].to_interrupt.push([&[0xa1], &report[..]].concat());
            }
        }
    }

    /// What waits on each channel, as far as it goes now. A device that takes nothing for too
    /// long is dropped; the others don't wait for it.
    fn flush(&mut self) {
        let mut i = 0;
        while i < self.clients.len() {
            let c = &mut self.clients[i];
            let mut result = c.to_control.flush(&c.control);
            if let (Ok(()), Stage::Up(f)) = (&result, &c.stage) {
                result = c.to_interrupt.flush(f);
            }
            match result {
                Ok(()) => i += 1,
                Err(e) => {
                    say_seldom!("bluetooth: sending to {}: {e}", self.reader.label(&c.address));
                    self.remove(i);
                }
            }
        }
    }

    /// A link to one of our devices. A handle comes back for a new link: the old entry is stale.
    fn know_link(&mut self, handle: u16, address: &str) {
        self.known_links.retain(|l| l.0 != handle && l.1 != address);
        self.known_links.truncate(CONNECTIONS * 2);
        self.known_links.push((handle, address.into()));
    }

    /// Whether a link is to one of our connected devices.
    fn ours(&self, handle: u16) -> bool {
        self.known_links.iter().any(|l| l.0 == handle) || self.clients.iter().any(|c| matches!(c.stage, Stage::Up(_)) && c.handle == Some(handle))
    }

    /// The label of the device on a link, or the link's number.
    fn on_link(&self, handle: u16) -> String {
        let mut up = self.clients.iter().filter(|c| matches!(c.stage, Stage::Up(_)) && c.handle == Some(handle)).map(|c| &c.address);
        let known = self.known_links.iter().find(|l| l.0 == handle).map(|l| &l.1);
        up.next().or(known).map_or(format!("link {handle}"), |a| self.reader.label(a))
    }

    /// The monitor socket, and counting the packets sent, wake this thread for every packet:
    /// only for a trace.
    fn trace(&mut self) {
        if !self.monitor_tried && btsnoop::tracing() {
            self.monitor_tried = true;
            self.monitor = linklog::Monitor::open(self.mgmt.device()).map_err(|e| say!("bluetooth: no monitor: {e}")).ok();
            say!("bluetooth: trace {}", if self.monitor.is_some() { "on" } else { "failed" });
            if let Some(Err(e)) = self.links.as_ref().map(|l| l.filter(true)) {
                say!("bluetooth: packets sent not counted: {e}");
            }
        }
    }

    /// Logs what the chip says about links: news at once, answers to `diagnose` together.
    fn link_events(&mut self) {
        let Some(links) = &self.links else { return };
        let mut notes = Vec::new();
        while let Some(note) = links.next() {
            notes.push(note);
        }
        let signals = self.monitor.as_mut().map(|m| m.read()).unwrap_or_default();
        // Anyone in range can send these: only our own devices' get a line each.
        for (handle, text) in signals {
            if self.ours(handle) {
                say!("bluetooth: {} {text}", self.on_link(handle));
            } else {
                say_seldom!("bluetooth: L2CAP signalling on a link not ours");
            }
        }
        for note in notes {
            match note {
                linklog::Note::Made { handle, address, text } => {
                    if self.reader.wanted().keys.iter().any(|k| k.0 == address) {
                        self.know_link(handle, &address);
                        let line = format!("bluetooth: {} {text}", self.on_link(handle));
                        self.say_for(&address, &line);
                    } else {
                        // Its handle may be one of ours before.
                        self.known_links.retain(|l| l.0 != handle);
                        say_seldom!("bluetooth: a link not ours: {text}");
                    }
                }
                linklog::Note::Gone { handle, reason } => {
                    match self.known_links.iter().position(|l| l.0 == handle) {
                        Some(i) => {
                            let (_, address) = self.known_links.remove(i);
                            let line = format!("bluetooth: {} link ended, reason {}", self.reader.label(&address), linklog::why(reason));
                            self.say_for(&address, &line);
                            // Out of range, or silent: called back from 10 s on.
                            const TIMEOUT: u8 = 0x08;
                            const LMP_TIMEOUT: u8 = 0x22;
                            if matches!(reason, TIMEOUT | LMP_TIMEOUT) {
                                self.call(Calls::after_loss(&address, Instant::now()));
                            }
                        }
                        None => say_seldom!("bluetooth: a link not ours ended, reason {}", linklog::why(reason)),
                    }
                }
                linklog::Note::Refused { handle, status } => match self.known_links.iter().find(|l| l.0 == handle).map(|l| l.1.clone()) {
                    Some(address) => {
                        let line = format!("bluetooth: {} key check failed, status {}", self.reader.label(&address), linklog::why(status));
                        self.say_for(&address, &line);
                        // Other statuses are a link that broke meanwhile: its end says what follows.
                        const KEY_FAILED: u8 = 0x05;
                        const KEY_MISSING: u8 = 0x06;
                        if matches!(status, KEY_FAILED | KEY_MISSING) {
                            let again = self.refused_lately(&address);
                            self.refused_at.push((address.clone(), Instant::now()));
                            // Not called again until a key is pressed. A device without its key
                            // leaves its slot, if we had one to give: else it is ours that is gone.
                            let ours = self.keys.iter().any(|k| k.0 == address);
                            self.calls.retain(|c| c.address != address);
                            if !again {
                                self.reader.refused(&address, status == KEY_MISSING && ours);
                            }
                        }
                    }
                    None => say_seldom!("bluetooth: a link not ours failed the key check, status {}", linklog::why(status)),
                },
                // Only for a device in a slot, so others nearby can't fill the log. When we
                // called, "not reached" says it already; 02 is a call we cancelled.
                linklog::Note::Failed { address, status } => {
                    if status != 0x02 && self.reader.wanted().keys.iter().any(|k| k.0 == address) && self.client(&address).is_none() {
                        say_seldom!("bluetooth: {} link failed, status {status:02x}", self.reader.label(&address));
                    }
                }
                linklog::Note::Link { handle, text, now: true } if !self.ours(handle) => say_seldom!("bluetooth: a link not ours: {text}"),
                linklog::Note::Link { handle, text, now: true } if is_mode(&text) => {
                    // A link that sleeps and wakes: each mode once.
                    if !self.diagnosis.modes.iter().any(|m| m.0 == handle && m.1 == text) {
                        say!("bluetooth: {} {text}", self.on_link(handle));
                        self.diagnosis.modes.push((handle, text));
                    }
                }
                linklog::Note::Link { handle, text, now: true } => say!("bluetooth: {} {text}", self.on_link(handle)),
                // Asked for the cells (`bluez::signal`), not for the log.
                linklog::Note::Link { text, now: false, .. } if self.diagnosis.asked.is_none() && is_signal(&text) => {}
                linklog::Note::Link { handle, text, now: false } => self.diagnosis.add(self.on_link(handle), text),
                linklog::Note::Chip { text, now: true } => say!("bluetooth: chip: {text}"),
                linklog::Note::Chip { text, now: false } => self.diagnosis.add("chip".into(), text),
                linklog::Note::Device { address, text } => {
                    if self.client(&address).is_some() {
                        say!("bluetooth: {} {text}", self.reader.label(&address));
                    }
                }
                linklog::Note::Sent(links) => {
                    for (handle, packets) in links {
                        match self.diagnosis.sent.iter_mut().find(|s| s.0 == handle) {
                            Some(s) => s.1 += packets,
                            None => self.diagnosis.sent.push((handle, packets)),
                        }
                    }
                }
            }
        }
    }

    /// Each link of ours, once it is up: what keeps a second device from slowing the first.
    fn tune(&mut self) {
        let Some(tuning) = &self.tuning else { return };
        let handles: Vec<u16> = self.clients.iter().filter(|c| matches!(c.stage, Stage::Up(_))).filter_map(|c| c.handle).collect();
        for h in &handles {
            if !self.tuned.contains(h) {
                tuning.link(*h);
                say!("bluetooth: link {h} tuned: single slots, a turn every {} ms", bluez::LATENCY_US / 1000);
            }
        }
        self.tuned = handles;
    }

    /// Soon after a new link and hourly while connected: asks the chip about every link and
    /// itself, and logs the answers, the packets sent (with the trace) and how busy we were.
    fn diagnose(&mut self) {
        let now = Instant::now();
        if self.diagnosis.asked.is_some_and(|t| now >= t + Duration::from_millis(500)) {
            self.diagnosis.asked = None;
            // Only what changed, measurements aside: a line each time would fill the log.
            for (who, mut parts) in std::mem::take(&mut self.diagnosis.lines) {
                // Answers come in any order: logged in one, the link's own part first.
                parts.sort_unstable_by(|a, b| (!a.starts_with("link "), a).cmp(&(!b.starts_with("link "), b)));
                let now = steady(&parts);
                match self.diagnosis.logged.iter_mut().find(|l| l.0 == who) {
                    Some(l) if l.1 == now => continue,
                    Some(l) => l.1 = now,
                    None => self.diagnosis.logged.push((who.clone(), now)),
                }
                say!("bluetooth: {who}: {}", parts.join(", "));
            }
        }
        let Some(links) = &self.links else { return };
        let up: Vec<(String, u16)> = self.clients.iter().filter(|c| matches!(c.stage, Stage::Up(_))).filter_map(|c| Some((c.address.clone(), c.handle?))).collect();
        // A link that ended is forgotten: a new one may get its number.
        let handles: Vec<u16> = up.iter().map(|u| u.1).collect();
        self.diagnosis.known.retain(|h| handles.contains(h));
        self.diagnosis.modes.retain(|m| handles.contains(&m.0));
        // A device that comes back gets its line again.
        let labels: Vec<String> = up.iter().map(|u| self.reader.label(&u.0)).collect();
        self.diagnosis.logged.retain(|l| l.0 == "chip" || labels.contains(&l.0));
        if up.is_empty() {
            self.diagnosis.next = None;
            return;
        }
        if now < *self.diagnosis.next.get_or_insert(now + DIAGNOSIS_NEW) {
            return;
        }
        self.diagnosis.next = Some(now + DIAGNOSIS_EVERY);
        self.diagnosis.asked = Some(now);
        for (address, handle) in &up {
            let first = !self.diagnosis.known.contains(handle);
            if first {
                self.diagnosis.known.push(*handle);
            }
            links.ask_link(*handle, first);
            let sent = self.diagnosis.sent.iter().find(|s| s.0 == *handle).map_or(0, |s| s.1);
            let data = self.monitor.as_mut().map_or(String::new(), |m| m.counts(*handle));
            let counts = if btsnoop::tracing() { format!(", {sent} packets sent, {data}") } else { String::new() };
            self.diagnosis.add(self.reader.label(address), format!("link {handle}{counts}"));
        }
        links.ask_chip();
        let d = &mut self.diagnosis;
        d.sent.clear();
        let (ticks, seconds) = (cpu_ticks(), d.since.map_or(0.0, |s| now.duration_since(s).as_secs_f64()));
        let cpu = if seconds > 0.0 { format!("{:.0}%", ticks.saturating_sub(d.ticks) as f64 / 100.0 / seconds * 100.0) } else { "?".into() };
        let load = std::fs::read_to_string("/proc/loadavg").ok().and_then(|l| l.split(' ').next().map(String::from)).unwrap_or_default();
        let text = format!("this thread woke {} times, firmware cpu {cpu}, load {load}", d.loops);
        d.add("chip".into(), text);
        (d.loops, d.ticks, d.since) = (0, ticks, Some(now));
    }

    fn next_event(&mut self) -> Option<(u16, Vec<u8>)> {
        match self.mgmt.event(Duration::ZERO) {
            Ok(Some(event)) => {
                self.mgmt_errors = 0;
                Some(event)
            }
            Ok(None) => None,
            Err(e) => {
                self.mgmt_errors += 1;
                say_seldom!("bluetooth: {e}");
                None
            }
        }
    }

    fn event(&mut self, code: u16, data: &[u8]) {
        // The answer to a disconnect or unpair we didn't wait for. Not connected (2) is fine.
        if matches!(code, ev::COMMAND_COMPLETE | ev::COMMAND_STATUS) {
            if let [low, high, status, ..] = *data {
                let opcode = u16::from_le_bytes([low, high]);
                if matches!(opcode, op::DISCONNECT | op::UNPAIR) && !matches!(status, 0 | 2) {
                    say_seldom!("bluetooth: {} failed, management status {status:02x}", if opcode == op::DISCONNECT { "disconnect" } else { "unpair" });
                }
            }
            return;
        }
        // In NEW_LINK_KEY one byte goes before the address.
        let at = (code == ev::NEW_LINK_KEY) as usize;
        let Some(peer) = data.get(at..at + 7) else { return };
        let address = bluez::address_text(peer);
        let detail = data.get(at + 7).copied().unwrap_or(0);
        match code {
            ev::CONNECTED => {
                if let Some(name) = data.get(13..).and_then(bluez::name_in) {
                    self.names.retain(|n| n.0 != address);
                    self.names.push((address, name));
                }
            }
            ev::NEW_LINK_KEY => {
                let Some(key) = data.get(8..26) else { return };
                let key = LinkKey { kind: key[0], value: key[1..17].try_into().unwrap(), pin_len: key[17] };
                if !self.pairing || !usable(&key) {
                    // Anyone can ask for a channel, and the kernel then makes a key by itself.
                    say_seldom!("bluetooth: {} made a key while not pairing, or a debug key: refused", self.reader.label(&address));
                    return self.refuse_key(&address);
                }
                let name = self.names.iter().find(|n| n.0 == address).map_or("", |n| &n.1).to_string();
                if data[0] == 1 && self.reader.paired(&address, &name, key) {
                    say!("bluetooth: {} paired, key {}", self.reader.label(&address), bluez::key_kind(key.kind));
                    self.shunned.retain(|s| s.0 != address);
                    let calls = Calls::at_once(&address, Instant::now() + AFTER_PAIRING);
                    self.target = Some(address);
                    self.call(calls);
                } else {
                    // Not unpairing: the address may be one we know, from someone else.
                    say_seldom!("bluetooth: a pairing that does not last: refused");
                    self.refuse_key(&address);
                }
            }
            ev::CONFIRM_REQUEST => {
                self.command("confirm", if self.pairing { op::CONFIRM } else { op::CONFIRM_REFUSE }, peer);
            }
            ev::PIN_REQUEST => {
                self.command("pin", op::PIN_REFUSE, peer);
            }
            // Failed key checks on our links are logged from the chip's event.
            ev::PAIRING_FAILED if self.known_links.iter().any(|l| l.1 == address) => {}
            ev::PAIRING_FAILED => say_seldom!("bluetooth: pairing with {} failed, status {detail:02x}", self.reader.label(&address)),
            // The link's end and its reason are logged from the chip's own event.
            ev::DISCONNECTED => self.names.retain(|n| n.0 != address),
            _ => {}
        }
    }

    fn accept(&mut self) {
        if Instant::now() < self.accept_pause {
            return;
        }
        let mut failed = false;
        let mut next = |l: &Listener| {
            l.accept(Duration::ZERO).unwrap_or_else(|e| {
                say_seldom!("bluetooth: accept: {e}");
                failed = true;
                None
            })
        };
        let asker = next(&self.sdp);
        let control = next(&self.control);
        let interrupt = next(&self.interrupt);
        if failed {
            self.accept_pause = Instant::now() + ACCEPT_PAUSE;
        }
        // One SDP channel per device, its newest. A full list makes room only by one that
        // has been quiet for a while, so that nobody can cut off another's search.
        if let Some((channel, address)) = asker {
            self.askers.retain(|a| a.address != address);
            if self.askers.len() >= ASKERS {
                if let Some(i) = self.askers.iter().position(|a| a.idle() > ASKER_QUIET) {
                    self.askers.remove(i);
                }
            }
            if self.askers.len() < ASKERS {
                self.askers.push(Asker { channel, address, last: Instant::now(), out: Outbox::default() });
            }
        }
        if let Some((control, address)) = control {
            // Asked again, as it may have paired just now.
            if self.admits(&address) {
                // It knows best whether an older connection still works. That one goes
                // without a word: the firmware keeps what it was told.
                let mut new = Client::new(address, control, Stage::Waiting);
                if let Some(i) = self.client(&new.address) {
                    new.told_up = self.clients.remove(i).told_up;
                }
                self.clients.push(new);
            } else {
                say_seldom!("bluetooth: {} wants to connect: refused", self.reader.label(&address));
            }
        }
        if let Some((interrupt, address)) = interrupt {
            match self.client(&address) {
                // Asked again: the device in use may have connected since the first channel.
                Some(i) if matches!(self.clients[i].stage, Stage::Waiting) && !self.reader.welcome(&address) => {
                    say_seldom!("bluetooth: {} wants to connect: refused, another device is in use", self.reader.label(&address));
                    self.remove(i);
                }
                Some(i) if matches!(self.clients[i].stage, Stage::Waiting) => self.up(i, interrupt),
                _ => say_seldom!("bluetooth: a second channel without the first: refused"),
            }
        }
    }

    fn up(&mut self, i: usize, interrupt: File) {
        let client = &mut self.clients[i];
        client.stage = Stage::Up(interrupt);
        let (address, told) = (client.address.clone(), client.told_up);
        client.told_up = true;
        self.calls.retain(|c| c.address != address);
        // It was there: the next key may call at once.
        self.last_call = None;
        // Who leads the link and who called: with two devices that once made keys and
        // braille slow, before every link asked for 10 ms (see diagnose).
        self.diagnosis.next = Some(Instant::now() + DIAGNOSIS_NEW);
        let role = match bluez::link(self.mgmt.device(), &address) {
            Ok(l) => {
                self.clients[i].handle = Some(l.handle);
                // A link made while pairing is ours too: its end is logged.
                self.know_link(l.handle, &address);
                format!("{}, {}", if l.lead { "we lead" } else { "it leads" }, if l.ours { "we called" } else { "it called" })
            }
            Err(e) => format!("role unknown: {e}"),
        };
        say!("bluetooth: {} {} ({role})", self.reader.label(&address), if told { "connected again" } else { "connected" });
        // It has the key now, so its name can be trusted.
        if let Some((_, name)) = self.names.iter().find(|n| n.0 == address) {
            self.reader.named(&address, name);
        }
        if !told {
            self.reader.connected(&address, true);
        }
        while self.clients.iter().filter(|c| matches!(c.stage, Stage::Up(_))).count() > CONNECTIONS {
            let Some(old) = self.victim(&address) else { break };
            let gone = self.remove(old);
            // Also if it keeps another channel open. A device that keeps reconnecting
            // would push the next one away: it has to wait a minute.
            self.disconnect(&gone);
            self.shun(&gone, SENT_AWAY);
        }
    }

    /// The one to go when there are too many: one that sits idle before one in use, the
    /// oldest of those; never the newcomer, nor the active slot's (which `keep` says).
    fn victim(&self, newcomer: &str) -> Option<usize> {
        let up = self.clients.iter().enumerate().filter(|(_, c)| matches!(c.stage, Stage::Up(_)) && c.address != newcomer);
        let (keep, i) = up.map(|(i, c)| (self.reader.keep(&c.address), i)).min()?;
        (keep < 2).then_some(i)
    }

    fn serve(&mut self, i: usize) -> Fate {
        let client = &self.clients[i];
        if !matches!(client.stage, Stage::Up(_)) && client.since.elapsed() > SLOW {
            let address = client.address.clone();
            self.not_reached(&address, "takes too long");
            return Fate::Leaves;
        }
        let opening = match &client.stage {
            Stage::OpeningControl => Some(&client.control),
            Stage::OpeningInterrupt(f) => Some(f),
            _ => None,
        };
        match opening.map(bluez::connect_result) {
            None => {}
            Some(Ok(false)) if matches!(client.stage, Stage::OpeningControl) => return Fate::Stays,
            Some(Ok(false)) => {}
            Some(Ok(true)) => match std::mem::replace(&mut self.clients[i].stage, Stage::Waiting) {
                // The user may have chosen another slot since we started on this one.
                Stage::OpeningInterrupt(_) if !self.calls.iter().any(|c| c.address == self.clients[i].address) => {
                    return Fate::Leaves;
                }
                Stage::OpeningInterrupt(f) => {
                    self.up(i, f);
                    return Fate::Stays; // `i` may be another one now
                }
                _ => match bluez::connect(&self.clients[i].address, PSM_INTERRUPT) {
                    Ok(f) => self.clients[i].stage = Stage::OpeningInterrupt(f),
                    Err(_) => return Fate::Leaves,
                },
            },
            Some(Err(e)) => {
                let address = client.address.clone();
                self.not_reached(&address, &e.to_string());
                return Fate::Leaves;
            }
        }
        let client = &self.clients[i];
        let (reader, address) = (self.reader, &client.address);
        let answer = match bluez::receive(&client.control, Duration::ZERO) {
            Ok(None) => Answer::Nothing,
            Ok(Some(m)) if !m.is_empty() => control(&m, |kind, id| reader.report(address, kind, id), |feature, r| reader.output(address, feature, r)),
            _ => return Fate::Leaves,
        };
        if answer == Answer::Unplug {
            return Fate::Unplugged;
        }
        if let Stage::Up(interrupt) = &client.stage {
            match bluez::receive(interrupt, Duration::ZERO) {
                Ok(None) => {}
                Ok(Some(m)) if !m.is_empty() => {
                    if let [0xa2, report @ ..] = &m[..] {
                        reader.output(address, false, report);
                    }
                }
                _ => return Fate::Leaves,
            }
        }
        if let Answer::Send(a) = answer {
            let c = &mut self.clients[i];
            if c.to_control.send(&c.control, a).is_err() {
                return Fate::Leaves;
            }
        }
        Fate::Stays
    }
}

#[derive(Debug, PartialEq)]
enum Answer {
    Nothing,
    Send(Vec<u8>),
    Unplug,
}

/// One message on the control channel: what to do in the high half of the first byte.
fn control(message: &[u8], report: impl FnOnce(u8, u8) -> Option<Vec<u8>>, output: impl FnOnce(bool, &[u8])) -> Answer {
    const OUTPUT: u8 = 2;
    const FEATURE: u8 = 3;
    const OK: u8 = 0;
    const NO_SUCH_REPORT: u8 = 2;
    const UNSUPPORTED: u8 = 3;
    const BAD_PARAMETER: u8 = 4;
    let (what, rest) = (message[0], &message[1..]);
    let data = |kind: u8, data: &[u8]| Answer::Send([&[0xa0 | kind], data].concat());
    Answer::Send(vec![match what >> 4 {
        0x0 => return Answer::Nothing,
        0x1 => return if what & 15 == 5 { Answer::Unplug } else { Answer::Nothing },
        0x4 => match rest {
            [] => BAD_PARAMETER,
            [id, size @ ..] => match report(what & 3, *id) {
                Some(r) => {
                    let max = match size {
                        [low, high, ..] if what & 8 != 0 => u16::from_le_bytes([*low, *high]) as usize,
                        _ => r.len(),
                    };
                    return data(what & 3, &r[..r.len().min(max)]);
                }
                None => NO_SUCH_REPORT,
            },
        },
        // SET_REPORT: an output or feature report of ours, else an error, not success.
        0x5 => match rest {
            _ if !matches!(what & 3, OUTPUT | FEATURE) => BAD_PARAMETER,
            [] => BAD_PARAMETER,
            [id, ..] if Protocol::of(*id).is_none() => NO_SUCH_REPORT,
            _ => {
                output(what & 3 == FEATURE, rest);
                OK
            }
        },
        0x6 => return data(0, &[1]), // the report protocol
        0x7 | 0x9 => OK,
        0x8 => return data(0, &[0]), // reports only when something changes
        0xa => {
            output(what & 3 == FEATURE, rest); // as stock
            return Answer::Nothing;
        }
        _ => UNSUPPORTED,
    }])
}

/// Until the nearest deadline, at most `most`. Those before `looked` have been dealt with; one
/// that passed since then may have been missed.
fn wait_until(looked: Instant, now: Instant, most: Duration, deadlines: impl IntoIterator<Item = Option<Instant>>) -> Duration {
    deadlines.into_iter().flatten().filter(|t| *t > looked).map(|t| t.saturating_duration_since(now)).fold(most, Duration::min)
}

#[cfg(test)]
mod tests {

    /// When each try of a series is made, in seconds from `start`.
    fn tries(mut c: Calls, start: Instant) -> Vec<u64> {
        let mut at = Vec::new();
        while !c.over() {
            let now = c.next;
            at.push((now - start).as_secs());
            c.tried(now);
        }
        at
    }

    #[test]
    fn calls_at_once_then_after_10_20_40_80_s_then_stops() {
        let start = Instant::now();
        assert_eq!(tries(Calls::at_once("a", start), start), [0, 10, 30, 70, 150]);
    }

    #[test]
    fn keys_call_no_more_than_once_in_10_s() {
        let now = Instant::now();
        let s = Duration::from_secs;
        assert_eq!(key_call_at(None, now), now);
        assert_eq!(key_call_at(Some(now - s(4)), now), now + s(6));
        assert_eq!(key_call_at(Some(now - s(30)), now), now);
    }

    #[test]
    fn a_timed_out_link_is_called_from_10_s_on() {
        let start = Instant::now();
        assert_eq!(tries(Calls::after_loss("a", start), start), [10, 30, 70, 150]);
    }

    #[test]
    fn waits_for_the_nearest_deadline_ahead() {
        let now = Instant::now();
        let s = Duration::from_secs;
        assert_eq!(wait_until(now, now, s(10), []), s(10));
        assert_eq!(wait_until(now, now, s(10), [None, Some(now + s(5)), Some(now + s(2))]), s(2));
        // Passed deadlines don't make it spin; at most the idle wait.
        assert_eq!(wait_until(now, now, s(10), [Some(now), Some(now + s(600))]), s(10));
        // One that passes after the look at it is looked at again at once.
        assert_eq!(wait_until(now, now + s(2), s(10), [Some(now + s(1))]), s(0));
    }

    #[test]
    fn a_diagnosis_line_only_when_more_than_measurements_change() {
        let parts = |rssi: &str, sent: &str, role: &str| -> Vec<String> { [format!("link 12, {sent} packets sent, hid interrupt in 3/40 B"), role.into(), format!("rssi {rssi}"), "quality 255".into()].into() };
        assert_eq!(steady(&parts("-40", "100", "we lead")), steady(&parts("-62", "7", "we lead")));
        assert_ne!(steady(&parts("-40", "100", "we lead")), steady(&parts("-40", "100", "it leads")));
        assert_eq!(steady(&parts("-40", "1", "we lead")), "link 12, we lead");
        let chip = |a: &str, b: &str| -> Vec<String> { ["this thread woke 66 times, firmware cpu 0%".into(), a.into(), b.into(), "sends at 6 dBm".into()].into() };
        assert_eq!(steady(&chip("page scan set", "scans page")), steady(&chip("scans page", "page scan set")), "order and power aside");
        assert!(is_mode("asleep, wakes every 30 ms (status 00)") && is_mode("awake (status 00)"));
        assert!(!is_mode("link made, encrypted 0"));
    }

    use super::*;

    #[test]
    fn cpu_time_from_stat() {
        let stat = "123 (dumbfw (init)) S 0 1 1 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 3 0 5 1000 50";
        assert_eq!(ticks_of(stat), 300);
        assert_eq!(ticks_of(""), 0);
    }

    #[test]
    fn control_channel() {
        let mut written = Vec::new();
        let mut ask = |m: &[u8]| control(m, |kind, id| (kind == 3 && id == 1).then(|| vec![1, 2, 3]), |feature, r| written.push((feature, r.to_vec())));
        let send = |b: &[u8]| Answer::Send(b.to_vec());
        assert_eq!(ask(&[0x43, 1]), send(&[0xa3, 1, 2, 3]));
        assert_eq!(ask(&[0x4b, 1, 2, 0]), send(&[0xa3, 1, 2]));
        assert_eq!(ask(&[0x4b, 1, 200, 0]), send(&[0xa3, 1, 2, 3]));
        assert_eq!(ask(&[0x41, 1]), send(&[2]));
        assert_eq!(ask(&[0x43]), send(&[4]));
        assert_eq!(ask(&[0x52, 5, 1, 0, 1, 0xff]), send(&[0]));
        assert_eq!(ask(&[0x71]), send(&[0]));
        assert_eq!(ask(&[0x60]), send(&[0xa0, 1]));
        assert_eq!(ask(&[0xf0]), send(&[3]));
        assert_eq!((ask(&[0x13]), ask(&[0x15]), ask(&[0x00])), (Answer::Nothing, Answer::Unplug, Answer::Nothing));
        assert_eq!(ask(&[0x53, 0x20, 9]), send(&[0]));
        assert_eq!(ask(&[0x51, 5, 1]), send(&[4])); // an input report
        assert_eq!(ask(&[0x52]), send(&[4]));
        assert_eq!(ask(&[0x52, 0x30, 1]), send(&[2]));
        assert_eq!(written, [(false, vec![5, 1, 0, 1, 0xff]), (true, vec![0x20, 9])]);
    }

    #[test]
    fn outbox_waits_without_blocking() {
        use std::os::unix::net::UnixDatagram;
        let (ours, theirs) = UnixDatagram::pair().unwrap();
        let f = File::from(std::os::fd::OwnedFd::from(ours));
        let mut full = 0;
        while bluez::try_send(&f, &[0; 64]).unwrap() {
            full += 1;
        }
        let mut out = Outbox::default();
        (1..=3).for_each(|n| out.push(vec![n; 64]));
        assert!(out.flush(&f).is_ok() && out.packets.len() == 3 && out.stuck.is_some());
        // Room again: they go, in order.
        (0..full).for_each(|_| drop(theirs.recv(&mut [0; 64])));
        assert!(out.flush(&f).is_ok() && !out.waiting() && out.stuck.is_none());
        let mut got = [0; 64];
        for n in 1..=3 {
            theirs.recv(&mut got).unwrap();
            assert_eq!(got[0], n);
        }
        // Nothing goes for too long: the device is dropped.
        while bluez::try_send(&f, &[0; 64]).unwrap() {}
        out.push(vec![4; 64]);
        out.stuck = Some(Instant::now() - STUCK - Duration::from_millis(1));
        assert!(out.flush(&f).is_err());
    }

    #[test]
    fn wakes_once() {
        let (read, write) = sys::wake_pipe().unwrap();
        let ready = || {
            let mut p = libc::pollfd { fd: read.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            unsafe { libc::poll(&mut p, 1, 0) == 1 }
        };
        assert!(!ready());
        // Also when nobody reads for long.
        (0..100_000).for_each(|_| drop(sys::raw_write(&write, &[0])));
        assert!(ready());
        while sys::raw_read(&read, &mut [0; 4096]).is_ok_and(|n| n > 0) {}
        assert!(!ready());
    }

    #[test]
    fn keys_for_the_kernel() {
        let key = LinkKey { kind: 7, value: [9; 16], pin_len: 0 };
        let v = key_params(&[("00:00:5E:00:53:01".into(), key)]);
        assert_eq!((v.len(), &v[..11]), (3 + 25, &[0, 1, 0, 0x01, 0x53, 0, 0x5e, 0, 0, 0, 7][..]));
        // One the kernel would refuse, with all others, and a debug key: left out.
        let bad = |kind| ("00:00:5E:00:53:02".to_string(), LinkKey { kind, ..key });
        let v = key_params(&[bad(9), ("00:00:5E:00:53:01".into(), key), bad(DEBUG_KEY)]);
        assert_eq!((v.len(), v[1]), (3 + 25, 1));
    }
}
