// SPDX-License-Identifier: MIT
//! The display over classic Bluetooth, on the kernel's stack: pairing, the HID service and
//! its two channels. The reports are those of USB with one byte before them.
//!
//! One thread does all of it while the radio is on. It looks at what the firmware wants
//! (`Reader::wanted`) and brings the kernel there.

use crate::bluez::{self, ev, op, Listener, Mgmt, PSM_SDP};
use crate::hid::{PSM_CONTROL, PSM_INTERRUPT};
use crate::hosts::{LinkKey, CONNECTIONS};
use crate::sdp::{self, Services};
use crate::{say, sys};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Between attempts to reach a device. One takes the chip 5 s.
const RETRY: Duration = Duration::from_secs(10);
const TRIES: u32 = 12;
/// A device that has just paired connects by itself, once it has looked at our services.
const AFTER_PAIRING: Duration = Duration::from_secs(15);
/// For a device that opened one channel, or that we are connecting to.
const SLOW: Duration = Duration::from_secs(20);
/// Service searches at a time: anyone in range may ask, without pairing. The oldest goes
/// when there are more, and one that asks nothing for a while.
const ASKERS: usize = 4;
const ASKER_IDLE: Duration = Duration::from_secs(5);
/// After a failed accept, as when out of file descriptors, the listeners rest this long.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);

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
    fn output(&self, address: &str, report: &[u8]);
    /// Whether a device that connects by itself is welcome.
    fn welcome(&self, address: &str) -> bool;
    fn connected(&self, address: &str, connected: bool);
    /// Returns whether it was still wanted.
    fn paired(&self, address: &str, name: &str, key: LinkKey) -> bool;
    fn named(&self, address: &str, name: &str);
    /// The device ended the pairing.
    fn unplugged(&self, address: &str);
    /// The radio is on, but nothing can connect.
    fn failed(&self);
    /// For the log.
    fn label(&self, address: &str) -> String;
}

static WAKE: OnceLock<Option<(File, File)>> = OnceLock::new();

fn wake_pipe() -> Option<&'static (File, File)> {
    WAKE.get_or_init(|| sys::wake_pipe().map_err(|e| say!("bluetooth: keys will be slow: {e}")).ok()).as_ref()
}

/// There are reports to send. Other wishes are seen within a quarter of a second.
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
    /// For hci device `number`, whose radio is on.
    pub fn start(number: u16, product: &'static str, reader: &'static dyn Reader) -> Service {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || match Session::new(number, product, reader) {
            Ok(mut session) => {
                session.run(&stopped);
                session.close();
            }
            Err(e) => {
                say!("bluetooth: no hid: {e}");
                reader.failed();
            }
        });
        Service { stop, thread }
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

struct Client {
    address: String,
    control: File,
    stage: Stage,
    since: Instant,
}

enum Fate {
    Stays,
    Leaves,
    Unplugged,
}

struct Session {
    reader: &'static dyn Reader,
    mgmt: Mgmt,
    services: Services,
    sdp: Listener,
    control: Listener,
    interrupt: Listener,
    /// SDP channels and when each last asked something.
    askers: Vec<(File, Instant)>,
    clients: Vec<Client>,
    /// From the link's remote name request, before any pairing: only applied to slots once
    /// the device has shown it has the key.
    names: Vec<(String, String)>,
    /// No accepts until then.
    accept_pause: Instant,
    /// What the kernel has.
    keys: Vec<(String, LinkKey)>,
    pairing: bool,
    /// The device we look for, how often we did and when to do it again.
    target: Option<String>,
    tries: u32,
    next_try: Instant,
    presses: u32,
}

fn peer(address: &str) -> Vec<u8> {
    let mut p = bluez::address_bytes(address).to_vec();
    p.push(0); // classic
    p
}

fn key_params(keys: &[(String, LinkKey)]) -> Vec<u8> {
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

/// What devices see in their list: with the serial number, as stock, to tell readers apart.
/// NVDA goes by the service's name, which must be the product's alone.
fn visible_name(product: &str) -> String {
    // Same paths as bread-model. The number stays out of the log.
    let record = ["/sys/bus/nvmem/devices/0-00500/nvmem", "/sys/bus/i2c/devices/0-0050/eeprom"].iter().find_map(|p| {
        let mut record = [0; 60];
        std::fs::File::open(p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut record)).ok().map(|_| record)
    });
    match record.as_ref().and_then(|r| bluez::serial_in(r)) {
        Some(serial) => format!("{product} {serial}"),
        None => {
            say!("bluetooth: no serial number for the name");
            product.into()
        }
    }
}

impl Session {
    fn new(number: u16, product: &str, reader: &'static dyn Reader) -> Result<Session, String> {
        let mut mgmt = Mgmt::open_ready(number, Duration::from_secs(5))?;
        let listen = |psm, secure| Listener::with(psm, secure).map_err(|e| format!("channel {psm}: {e}"));
        let (sdp, control, interrupt) = (listen(PSM_SDP, false)?, listen(PSM_CONTROL, true)?, listen(PSM_INTERRUPT, true)?);
        let wanted = reader.wanted();
        // No way to compare numbers, so pairing needs none. A peripheral, keyboard, as stock.
        const NO_INPUT_OUTPUT: u8 = 3;
        let mut hid = [0xfb, 0x34, 0x9b, 0x5f, 0x80, 0, 0, 0x80, 0, 0x10, 0, 0, 0, 0, 0, 0, 0];
        hid[12..14].copy_from_slice(&sdp::HID_SERVICE.to_le_bytes());
        let commands: [(&str, u16, &[u8]); 10] = [
            ("simple pairing", op::SET_SIMPLE_PAIRING, &[1]),
            ("secure connections", op::SET_SECURE_CONNECTIONS, &[1]),
            ("not pairing", op::SET_BONDABLE, &[0]),
            ("io capability", op::SET_IO_CAPABILITY, &[NO_INPUT_OUTPUT]),
            ("name", op::SET_NAME, &bluez::name_params(&visible_name(product))),
            ("no services", op::REMOVE_UUID, &[0; 16]), // of the last time
            ("service", op::ADD_UUID, &hid),
            ("class", op::SET_CLASS, &[5, 0x40]),
            ("keys", op::LOAD_LINK_KEYS, &key_params(&wanted.keys)),
            ("connectable", op::SET_CONNECTABLE, &[1]),
        ];
        for (what, opcode, params) in commands {
            if let Err(e) = mgmt.command(opcode, params) {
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
            services: Services::new(product, crate::cells()),
            sdp,
            control,
            interrupt,
            askers: Vec::new(),
            clients: Vec::new(),
            names: Vec::new(),
            accept_pause: Instant::now(),
            keys: wanted.keys,
            pairing: false,
            target: None,
            tries: 0,
            next_try: Instant::now(),
            presses: wanted.presses,
        })
    }

    fn run(&mut self, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            self.follow();
            self.wait();
            self.send();
            while let Some((code, data)) = self.next_event() {
                self.event(code, &data);
            }
            self.accept();
            let services = &self.services;
            self.askers.retain_mut(|(a, last)| match bluez::receive(a, Duration::ZERO) {
                Ok(None) => last.elapsed() < ASKER_IDLE,
                Ok(Some(request)) if !request.is_empty() => {
                    *last = Instant::now();
                    services.answer(&request, bluez::send_limit(a)).is_some_and(|answer| bluez::send(a, &answer).is_ok())
                }
                _ => false,
            });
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
    }

    /// The radio goes off.
    fn close(&mut self) {
        while !self.clients.is_empty() {
            self.remove(0);
        }
        if self.pairing {
            self.command("not visible", op::SET_DISCOVERABLE, &[0, 0, 0]);
        }
    }

    fn command(&mut self, what: &str, opcode: u16, params: &[u8]) {
        if let Err(e) = self.mgmt.command(opcode, params) {
            say!("bluetooth: {what}: {e}");
        }
    }

    fn follow(&mut self) {
        let wanted = self.reader.wanted();
        let gone: Vec<String> = self.keys.iter().map(|k| &k.0).filter(|a| !wanted.keys.iter().any(|k| k.0 == **a)).cloned().collect();
        self.keys = wanted.keys;
        for address in gone {
            self.unpair(&address);
        }
        if wanted.pairing != self.pairing {
            self.pairing = wanted.pairing;
            self.command("pairing", op::SET_BONDABLE, &[self.pairing as u8]);
            self.command("visible", op::SET_DISCOVERABLE, &[self.pairing as u8, 0, 0]);
            say!("bluetooth: {}", if self.pairing { "visible" } else { "no longer visible" });
        }
        let now = Instant::now();
        if wanted.connect != self.target {
            (self.target, self.tries, self.next_try) = (wanted.connect, 0, now);
            let target = &self.target;
            self.clients.retain(|c| !matches!(c.stage, Stage::OpeningControl | Stage::OpeningInterrupt(_)) || Some(&c.address) == target.as_ref());
        }
        if wanted.presses != self.presses {
            (self.presses, self.tries) = (wanted.presses, 0);
        }
        let Some(address) = self.target.clone() else { return };
        if self.tries >= TRIES || now < self.next_try || self.client(&address).is_some() {
            return;
        }
        (self.tries, self.next_try) = (self.tries + 1, now + RETRY);
        match bluez::connect(&address, PSM_CONTROL) {
            Ok(control) => self.clients.push(Client { address, control, stage: Stage::OpeningControl, since: now }),
            Err(e) => self.not_reached(&address, &e.to_string()),
        }
    }

    /// Once for each series of attempts: the log has no room for more.
    fn not_reached(&self, address: &str, why: &str) {
        if self.tries <= 1 {
            say!("bluetooth: {} not reached: {why}", self.reader.label(address));
        }
    }

    fn unpair(&mut self, address: &str) {
        if let Some(i) = self.client(address) {
            self.remove(i);
        }
        let mut params = peer(address);
        params.push(1); // and disconnect
        self.command("unpair", op::UNPAIR, &params);
    }

    fn client(&self, address: &str) -> Option<usize> {
        self.clients.iter().position(|c| c.address == address)
    }

    /// Closes its channels. Returns the address.
    fn remove(&mut self, i: usize) -> String {
        let Client { address, stage, .. } = self.clients.remove(i);
        if let Stage::Up(_) = stage {
            say!("bluetooth: {} disconnected", self.reader.label(&address));
            self.reader.connected(&address, false);
            // Now we wait for a key, as a Bluetooth keyboard does: calling back at once could
            // wake a PC that went to sleep.
            if self.target.as_ref() == Some(&address) {
                // Keys from before don't count.
                (self.tries, self.presses) = (TRIES, self.reader.wanted().presses);
            }
        }
        address
    }

    /// Until something happens. Everything that can be ready is dealt with after this.
    fn wait(&self) {
        let mut fds = Vec::new();
        let mut add = |fd, events| fds.push(libc::pollfd { fd, events, revents: 0 });
        if let Some((f, _)) = wake_pipe() {
            add(f.as_raw_fd(), libc::POLLIN);
        }
        add(self.mgmt.as_raw_fd(), libc::POLLIN);
        if Instant::now() >= self.accept_pause {
            for fd in [self.sdp.as_raw_fd(), self.control.as_raw_fd(), self.interrupt.as_raw_fd()] {
                add(fd, libc::POLLIN);
            }
        }
        self.askers.iter().for_each(|a| add(a.0.as_raw_fd(), libc::POLLIN));
        for c in &self.clients {
            add(c.control.as_raw_fd(), if let Stage::OpeningControl = c.stage { libc::POLLOUT } else { libc::POLLIN });
            match &c.stage {
                Stage::OpeningInterrupt(f) => add(f.as_raw_fd(), libc::POLLOUT),
                Stage::Up(f) => add(f.as_raw_fd(), libc::POLLIN),
                _ => {}
            }
        }
        let timeout = if self.mgmt.has_events() { 0 } else { 250 };
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if let Some((f, _)) = wake_pipe().filter(|_| fds[0].revents & libc::POLLIN != 0) {
            let _ = sys::raw_read(f, &mut [0; 64]);
        }
    }

    fn send(&mut self) {
        for (address, report) in self.reader.reports() {
            let Some(i) = self.client(&address) else { continue };
            let Stage::Up(interrupt) = &self.clients[i].stage else { continue };
            if let Err(e) = bluez::send(interrupt, &[&[0xa1], &report[..]].concat()) {
                say!("bluetooth: sending to {}: {e}", self.reader.label(&address));
                self.remove(i);
            }
        }
    }

    fn next_event(&mut self) -> Option<(u16, Vec<u8>)> {
        self.mgmt.event(Duration::ZERO).unwrap_or_else(|e| {
            say!("bluetooth: {e}");
            None
        })
    }

    fn event(&mut self, code: u16, data: &[u8]) {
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
                if !self.pairing {
                    // Anyone can ask for a channel, and the kernel then makes a key by itself.
                    say!("bluetooth: {} made a key while not pairing: refused", self.reader.label(&address));
                    self.command("disconnect", op::DISCONNECT, peer);
                    let keys = key_params(&self.keys);
                    return self.command("keys", op::LOAD_LINK_KEYS, &keys);
                }
                let name = self.names.iter().find(|n| n.0 == address).map_or("", |n| &n.1).to_string();
                if data[0] == 1 && self.reader.paired(&address, &name, key) {
                    say!("bluetooth: {} paired, key {}", self.reader.label(&address), bluez::key_kind(key.kind));
                    (self.target, self.tries, self.next_try) = (Some(address), 0, Instant::now() + AFTER_PAIRING);
                } else {
                    say("bluetooth: a pairing that does not last: refused");
                    self.unpair(&address);
                }
            }
            ev::CONFIRM_REQUEST => self.command("confirm", if self.pairing { op::CONFIRM } else { op::CONFIRM_REFUSE }, peer),
            ev::PIN_REQUEST => self.command("pin", op::PIN_REFUSE, peer),
            ev::PAIRING_FAILED => say!("bluetooth: pairing with {} failed, status {detail:02x}", self.reader.label(&address)),
            ev::DISCONNECTED => {
                self.names.retain(|n| n.0 != address);
                say!("bluetooth: link to {} ended, reason {detail} (1 timeout, 2 us, 3 them, 4 pairing)", self.reader.label(&address))
            }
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
                say!("bluetooth: accept: {e}");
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
        if let Some((asker, _)) = asker {
            if self.askers.len() >= ASKERS {
                self.askers.remove(0);
            }
            self.askers.push((asker, Instant::now()));
        }
        if let Some((control, address)) = control {
            // Asked again, as it may have paired just now.
            let known = self.reader.wanted().keys.iter().any(|k| k.0 == address);
            if known && self.reader.welcome(&address) {
                // It knows best whether an older connection still works.
                if let Some(i) = self.client(&address) {
                    self.remove(i);
                }
                self.clients.push(Client { address, control, stage: Stage::Waiting, since: Instant::now() });
            } else {
                say!("bluetooth: {} wants to connect: refused", self.reader.label(&address));
            }
        }
        if let Some((interrupt, address)) = interrupt {
            match self.client(&address) {
                // Asked again: the device in use may have connected since the first channel.
                Some(i) if matches!(self.clients[i].stage, Stage::Waiting) && !self.reader.welcome(&address) => {
                    say!("bluetooth: {} wants to connect: refused, another device is in use", self.reader.label(&address));
                    self.remove(i);
                }
                Some(i) if matches!(self.clients[i].stage, Stage::Waiting) => self.up(i, interrupt),
                _ => say("bluetooth: a second channel without the first: refused"),
            }
        }
    }

    fn up(&mut self, i: usize, interrupt: File) {
        let client = &mut self.clients[i];
        client.stage = Stage::Up(interrupt);
        say!("bluetooth: {} connected", self.reader.label(&client.address));
        let address = client.address.clone();
        // It has the key now, so its name can be trusted.
        if let Some((_, name)) = self.names.iter().find(|n| n.0 == address) {
            self.reader.named(&address, name);
        }
        self.reader.connected(&address, true);
        // The oldest has to go, now that the new one is there.
        let is_up = |c: &Client| matches!(c.stage, Stage::Up(_));
        while self.clients.iter().filter(|c| is_up(c)).count() > CONNECTIONS {
            let Some(old) = self.clients.iter().position(|c| is_up(c) && c.address != address) else { break };
            let gone = self.remove(old);
            // Also if it keeps another channel open.
            self.command("disconnect", op::DISCONNECT, &peer(&gone));
        }
    }

    fn serve(&mut self, i: usize) -> Fate {
        let client = &self.clients[i];
        if !matches!(client.stage, Stage::Up(_)) && client.since.elapsed() > SLOW {
            self.not_reached(&client.address, "takes too long");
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
                Stage::OpeningInterrupt(_) if self.reader.wanted().connect.as_ref() != Some(&self.clients[i].address) => {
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
                self.not_reached(&client.address, &e.to_string());
                return Fate::Leaves;
            }
        }
        let client = &self.clients[i];
        let (reader, address) = (self.reader, &client.address);
        match bluez::receive(&client.control, Duration::ZERO) {
            Ok(None) => {}
            Ok(Some(m)) if !m.is_empty() => match control(&m, |kind, id| reader.report(address, kind, id), |r| reader.output(address, r)) {
                Answer::Nothing => {}
                Answer::Send(a) if bluez::send(&client.control, &a).is_ok() => {}
                Answer::Send(_) => return Fate::Leaves,
                Answer::Unplug => return Fate::Unplugged,
            },
            _ => return Fate::Leaves,
        }
        if let Stage::Up(interrupt) = &client.stage {
            match bluez::receive(interrupt, Duration::ZERO) {
                Ok(None) => {}
                Ok(Some(m)) if !m.is_empty() => {
                    if let [0xa2, report @ ..] = &m[..] {
                        reader.output(address, report);
                    }
                }
                _ => return Fate::Leaves,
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
fn control(message: &[u8], report: impl FnOnce(u8, u8) -> Option<Vec<u8>>, output: impl FnOnce(&[u8])) -> Answer {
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
        0x5 => {
            output(rest);
            OK
        }
        0x6 => return data(0, &[1]), // the report protocol
        0x7 | 0x9 => OK,
        0x8 => return data(0, &[0]), // reports only when something changes
        0xa => {
            output(rest); // as stock
            return Answer::Nothing;
        }
        _ => UNSUPPORTED,
    }])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_channel() {
        let mut written = Vec::new();
        let mut ask = |m: &[u8]| control(m, |kind, id| (kind == 3 && id == 1).then(|| vec![1, 2, 3]), |r| written.push(r.to_vec()));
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
        assert_eq!(written, [[5, 1, 0, 1, 0xff]]);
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
    }
}
