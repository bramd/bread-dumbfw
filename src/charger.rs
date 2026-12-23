// SPDX-License-Identifier: MIT
//! The BI 40X's charger, a TI BQ25895 on I2C1 at 0x6a, kept as stock's kernel driver keeps
//! it: the values from stock's device tree, and the input current that the USB-C port's
//! TUSB320 says the source offers. A reset of the chip (its own, or a battery cut) brings
//! back its defaults: 4.208 V, and the input limit from its own D+/D- detection, 500 mA at a
//! PC's port. So the values are checked at each step and set again when lost.
//!
//! Steps come on the chip's interrupt (a source found by D+/D-, power coming or going,
//! charging done, a fault), on the USB-C chip's, and each minute.
//!
//! Safe by design: the input limit is never more than the USB-C source says it can give, the
//! ILIM pin's resistor still caps it in hardware, and the chip's own protections (input
//! voltage regulation, thermal regulation, battery temperature, safety timer) stay on.
//!
//! Registers and bits as in TI's BQ25895 datasheet (SLUSC88C, October 2022).

/// One byte registers, read and written over I2C.
pub trait Chip {
    fn read(&mut self, reg: u8) -> Option<u8>;
    fn write(&mut self, reg: u8, value: u8) -> bool;
}

const REG_INPUT: u8 = 0x00;
const REG_ADC: u8 = 0x02;
const REG_TIMER: u8 = 0x07;
const REG_ICO: u8 = 0x09;
const FORCE_ICO: u8 = 0x80;
pub const REG_STATUS: u8 = 0x0b;
const REG_FAULT: u8 = 0x0c;
const REG_PART: u8 = 0x14;
const ADC_START: u8 = 0x80;
const POWER_GOOD: u8 = 0x04;
const WATCHDOG: u8 = 0x30;
const IINLIM: u8 = 0x3f;

/// Bits that start something when written as 1 and read 1 while it runs: never written
/// back as read. REG02: CONV_START, FORCE_DPDM; REG03: WD_RST; REG09: FORCE_ICO, PUMPX.
fn self_clearing(reg: u8) -> u8 {
    match reg {
        REG_ADC => 0x82,
        0x03 => 0x40,
        REG_ICO => 0x83,
        _ => 0,
    }
}

/// Sets `bits` of `reg` to `value`, keeping the others; false when it fails.
fn set_bits(chip: &mut dyn Chip, reg: u8, bits: u8, value: u8) -> Option<bool> {
    let old = chip.read(reg)?;
    let new = (old & !bits & !self_clearing(reg)) | value;
    Some(new == old & !self_clearing(reg) || chip.write(reg, new))
}

/// Stock's device tree, as its driver rounds it: register, bits, value, what it means.
/// The watchdog first: on, it would bring back the defaults 40 s after our last write.
/// REG0A bits 3:0 are reserved on the BQ25895 (a BQ25890's boost limit): left alone.
const STOCK: [(u8, u8, u8, &str); 8] = [
    (REG_TIMER, WATCHDOG, 0x00, "watchdog off"),
    (0x04, 0x7f, 31, "charge 1984 mA"),
    (0x06, 0xfc, 16 << 2, "to 4.096 V"),
    (0x05, 0xff, 0x01, "pre-charge 64 mA, done at 128 mA"),
    (0x03, 0x0e, 3 << 1, "system at least 3.3 V"),
    (0x08, 0x03, 0x03, "thermal regulation at 120 C"),
    (0x0a, 0xf0, 0x70, "port power 4.998 V"),
    (REG_INPUT, 0x40, 0x40, "input limit by the ILIM pin too"),
];

/// Seconds from starting the ADC to reading it: a conversion takes up to 1 s.
const ADC_TIME: f64 = 1.0;

/// Seconds the TUSB320 may be unreadable before a raised limit goes back.
const UNREADABLE_FOR: f64 = 10.0;

/// Steps in a row that must read another part number before the chip is left alone.
const ODD_PART_STEPS: u8 = 3;

/// What the USB-C source offers, from the TUSB320: register 9 bits 7:6 say which side we
/// are (2: its device, so it powers us), register 8 bits 5:4 how much it says it gives.
pub fn offered_ma(attached: i32, reg8: Option<u8>) -> Option<u16> {
    match (attached, reg8.map(|r| (r >> 4) & 3)) {
        (2, Some(1)) => Some(1500),
        (2, Some(3)) => Some(3000),
        _ => None,
    }
}

fn offer_name(attached: i32, reg8: Option<u8>) -> &'static str {
    match (attached, reg8.map(|r| (r >> 4) & 3)) {
        (2, Some(0)) => "default (500 mA)",
        (2, Some(1)) => "1.5 A",
        (2, Some(2)) => "accessory (500 mA)",
        (2, Some(3)) => "3 A",
        (2, None) => "unreadable",
        (1, _) => "none: we power the port",
        _ => "none",
    }
}

/// The USB-C controller's name from its registers 0x00-0x07 (DEVICE_ID): a TUSB320
/// spells "TUSB320" from 0x06 down to 0x00, with 0x07 zero.
pub fn usbc_name(id: &[Option<u8>]) -> String {
    let bytes: Option<Vec<u8>> = id.iter().rev().copied().collect();
    match bytes {
        Some(b) => b.iter().filter(|c| **c != 0).map(|&c| if c.is_ascii_graphic() { c as char } else { '?' }).collect(),
        None => "unreadable".into(),
    }
}

/// Only then is its current mode used for the charger.
pub fn usbc_known(name: &str) -> bool {
    name == "TUSB320"
}

fn input_ma(reg0: u8) -> u16 {
    100 + 50 * (reg0 & IINLIM) as u16
}

fn input_code(ma: u16) -> u8 {
    ((ma.clamp(100, 3250) - 100) / 50) as u8
}

fn source_name(status: u8) -> &'static str {
    ["no input", "PC port (SDP)", "charging port (CDP)", "charger (DCP)", "MaxCharge charger", "unknown adapter", "non-standard adapter", "we power the port"][(status >> 5) as usize]
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Charge {
    /// As the BQ25895's CHRG_STAT: 0 not charging, 1 pre-charge, 2 fast charging, 3 done.
    pub state: u8,
    /// There is external power.
    pub power: bool,
}

pub fn charge(status: u8) -> Charge {
    Charge { state: (status >> 3) & 3, power: status & POWER_GOOD != 0 }
}

/// What any charger has for the status line. `full`: charging is held off until the battery
/// needs it again.
pub fn charge_facts(charge: Option<Charge>, full: bool) -> Vec<String> {
    let fact = match charge {
        None => "charger unknown",
        Some(Charge { power: false, .. }) => "no external power",
        Some(Charge { state: 0, .. }) if full => "full",
        Some(Charge { state, .. }) => ["not charging", "pre-charge", "charging", "charge done"][state as usize],
    };
    vec![fact.into()]
}

/// The BQ25895's, each short enough for 20 cells.
pub fn facts(read: impl Fn(u8) -> Option<u8>, full: bool) -> Vec<String> {
    let status = read(REG_STATUS);
    let mut facts = charge_facts(status.map(charge), full);
    let Some(status) = status.filter(|s| s & POWER_GOOD != 0) else { return facts };
    // Only the chip we know has the rest; its measurements are up to a minute old.
    if read(REG_PART).map(|p| (p >> 3) & 7) == Some(7) {
        if let Some(ma) = read(0x12).map(|v| 50 * (v & 0x7f) as u16).filter(|_| matches!(charge(status).state, 1 | 2)) {
            facts.push(format!("{ma} mA to battery"));
        }
        facts.push(["no input", "PC port", "charging port", "charger", "MaxCharge charger", "unknown adapter", "odd adapter", "we power the port"][(status >> 5) as usize].into());
        facts.extend(read(0x11).map(|v| format!("{:.1} V", 2.6 + 0.1 * (v & 0x7f) as f64)));
        facts.extend(read(REG_INPUT).map(|v| format!("limit {} mA", input_ma(v))));
    }
    facts
}

/// The registers `report` reads; 0x0c (faults) clears when read, so it is read once.
const REPORTED: std::ops::RangeInclusive<u8> = 0x00..=0x14;

/// One log line from all registers.
fn describe(r: &[Option<u8>]) -> String {
    let get = |i: u8| r.get(i as usize).copied().flatten();
    let mut parts = Vec::new();
    if let Some(s) = get(REG_STATUS) {
        const CHARGE: [&str; 4] = ["not charging", "pre-charge", "fast charging", "charge done"];
        parts.push(format!("{}, {}", source_name(s), CHARGE[((s >> 3) & 3) as usize]));
    }
    if let Some(v) = get(REG_INPUT) {
        parts.push(format!("input limit {} mA", input_ma(v)));
    }
    if let Some(v) = get(0x13) {
        // IDPM_LIM, the limit in effect with ICO on; VDPM_STAT and IDPM_STAT.
        let held = match v >> 6 {
            0 => "",
            1 => " (current at the limit)",
            2 => " (voltage at the floor)",
            _ => " (current at the limit, voltage at the floor)",
        };
        parts.push(format!("in effect {} mA{held}", input_ma(v)));
    }
    if let Some(v) = get(0x11) {
        parts.push(format!("VBUS {:.1} V", 2.6 + 0.1 * (v & 0x7f) as f64));
    }
    if let Some(v) = get(0x0d) {
        parts.push(format!("floor {:.1} V", 2.6 + 0.1 * (v & 0x7f) as f64));
    }
    // THERM_STAT is REG0E bit 7; REG11 bit 7 is VBUS_GD.
    if get(0x0e).is_some_and(|v| v & 0x80 != 0) {
        parts.push("thermal regulation".into());
    }
    if let Some(v) = get(0x12) {
        parts.push(format!("into battery {} mA", 50 * (v & 0x7f) as u16));
    }
    if let Some(v) = get(0x0e) {
        parts.push(format!("battery {:.2} V", 2.304 + 0.02 * (v & 0x7f) as f64));
    }
    if let Some(v) = get(0x0c).filter(|v| *v != 0) {
        parts.push(format!("faults 0x{v:02x}"));
    }
    let raw: Vec<String> = r.iter().map(|v| v.map_or("--".into(), |v| format!("{v:02x}"))).collect();
    format!("{}; regs {}", parts.join(", "), raw.join(" "))
}

#[derive(Default)]
pub struct Charger {
    set_up: bool,
    unknown: bool,
    named: bool,
    failed: bool,
    last_status: Option<u8>,
    last_offer: Option<(i32, Option<u8>)>,
    last_fault: Option<u8>,
    /// When the ADC started by a report has its values.
    report_at: Option<f64>,
    /// The input limit we keep, from USB-C's offer; None leaves it to the chip.
    target: Option<u16>,
    /// IINLIM as the chip had chosen it before we raised it, put back when the offer goes.
    own_limit: Option<u8>,
    /// The limit was set: the optimizer runs once the source is good.
    optimize: bool,
    unreadable_since: Option<f64>,
    /// Times in a row the limit was set again because it did not stay.
    retries: u32,
    odd_part: u8,
}

impl Charger {
    /// Sets stock's values when the chip lost them and the input limit to what USB-C offers.
    /// Returns lines for the log: on a change, and each `minute` while there is power. `tusb`
    /// is the TUSB320's attached state and register 8; `interrupt`: the charger raised its own.
    pub fn step(&mut self, chip: &mut dyn Chip, now: f64, tusb: (i32, Option<u8>), minute: bool, interrupt: bool) -> Vec<String> {
        let mut log = Vec::new();
        // Taken now, so that a step that ends early drops it instead of keeping it due.
        let report = self.report_at.take_if(|t| now >= *t).is_some();
        if self.unknown {
            return log;
        }
        if !self.set_up {
            self.set_up(chip, &mut log);
        } else if chip.read(REG_TIMER).is_some_and(|v| v & WATCHDOG != 0) {
            log.push("charger: its settings were lost, setting them again".into());
            self.set_up = false;
            self.set_up(chip, &mut log);
        }
        if !self.set_up {
            return log;
        }
        self.input_limit(chip, now, tusb, minute, interrupt, &mut log);
        // Reading it lets the chip raise its interrupt for the next fault.
        let fault = chip.read(REG_FAULT);
        if fault.is_some() && fault != self.last_fault {
            if fault != Some(0) || self.last_fault.is_some() {
                log.push(format!("charger: faults 0x{:02x}", fault.unwrap_or(0)));
            }
            self.last_fault = fault;
        }
        let status = chip.read(REG_STATUS);
        // PG_STAT: before it, at a plug-in, the optimizer would find nothing to measure.
        if self.optimize && status.is_some_and(|s| s & POWER_GOOD != 0) {
            self.optimize = false;
            let ok = set_bits(chip, REG_ICO, FORCE_ICO, FORCE_ICO) == Some(true);
            log.push(format!("charger: optimizer {}", if ok { "started" } else { "failed" }));
        }
        let changed = status.map(|s| s & 0xe4) != self.last_status.map(|s| s & 0xe4) || self.last_offer != Some(tusb);
        if changed {
            log.push(format!("charger: USB-C offers {}", offer_name(tusb.0, tusb.1)));
            (self.last_status, self.last_offer) = (status, Some(tusb));
        }
        // A report needs the ADC: started now, read a second later.
        if report {
            let mut regs: Vec<Option<u8>> = REPORTED.map(|i| chip.read(i)).collect();
            regs[REG_FAULT as usize] = fault; // read again, it is already cleared
            log.push(format!("charger: {}", describe(&regs)));
        } else if self.report_at.is_none()
            && (changed || (minute && status.is_some_and(|s| s & POWER_GOOD != 0)))
            && set_bits(chip, REG_ADC, ADC_START, ADC_START) == Some(true)
        {
            self.report_at = Some(now + ADC_TIME);
        }
        log
    }

    /// When a step is wanted besides the minute and the interrupts: a report's ADC values.
    pub fn due(&self) -> f64 {
        self.report_at.unwrap_or(f64::INFINITY)
    }

    /// Raises the input limit to what USB-C offers, and puts the chip's own choice back when
    /// the offer goes. The chip can undo a raise, as its D+/D- detection ends just after a
    /// plug-in: then it is set again, at once and later on its interrupts and each minute.
    fn input_limit(&mut self, chip: &mut dyn Chip, now: f64, tusb: (i32, Option<u8>), minute: bool, interrupt: bool, log: &mut Vec<String>) {
        // Register 9 unreadable (attached state below 0) or register 8: the same grace.
        let unreadable = tusb.0 < 0 || (tusb.0 == 2 && tusb.1.is_none());
        let want = if unreadable {
            // One failed read of the TUSB320 changes nothing, a while of them does.
            let since = *self.unreadable_since.get_or_insert(now);
            if now - since < UNREADABLE_FOR { self.target } else { None }
        } else {
            self.unreadable_since = None;
            offered_ma(tusb.0, tusb.1)
        };
        let Some(v) = chip.read(REG_INPUT) else { return };
        let have = v & IINLIM;
        if want != self.target {
            let from = std::mem::replace(&mut self.target, want);
            self.retries = 0;
            match want {
                Some(ma) => {
                    if from.is_none() {
                        self.own_limit = Some(have);
                    }
                    if have != input_code(ma) {
                        let how = self.raise(chip, v, ma);
                        log.push(format!("charger: USB-C offers {ma} mA: input limit {} -> {ma} mA{how}", input_ma(v)));
                    }
                }
                None => {
                    self.optimize = false;
                    // Only if the limit is still ours: a new plug-in has the chip's own.
                    let own = self.own_limit.take().filter(|own| from.map(input_code) == Some(have) && *own != have);
                    if let Some(own) = own {
                        let ok = chip.write(REG_INPUT, (v & !IINLIM) | own);
                        let why = if unreadable { "unreadable" } else { "gone" };
                        log.push(format!("charger: USB-C offer {why}: input limit {} -> {} mA, the chip's own{}", input_ma(v), input_ma(own), if ok { "" } else { " failed" }));
                    }
                }
            }
        } else if let Some(ma) = self.target.filter(|ma| have != input_code(*ma)) {
            // Its interrupt: it found the source after USB-C did, and set its own limit, up
            // to twice. Ours again at once.
            if interrupt {
                self.retries = 0;
            }
            if self.retries == 0 || minute {
                self.retries += 1;
                if self.retries == 1 {
                    self.raise(chip, v, ma);
                } else {
                    chip.write(REG_INPUT, (v & !IINLIM) | input_code(ma));
                }
                if self.retries == 2 {
                    log.push(format!("charger: input limit keeps going back to {} mA, set to {ma} mA again each minute", input_ma(v)));
                }
            }
        } else {
            self.retries = 0;
        }
    }

    /// Sets the input limit, and the optimizer to run with power good: it finds the most the
    /// source gives before its voltage sags. Returns how it went, for the log.
    fn raise(&mut self, chip: &mut dyn Chip, v: u8, ma: u16) -> &'static str {
        if !chip.write(REG_INPUT, (v & !IINLIM) | input_code(ma)) {
            return " failed";
        }
        self.optimize = true;
        ""
    }

    fn set_up(&mut self, chip: &mut dyn Chip, log: &mut Vec<String>) {
        // PN, bits 5:3: 7 is the BQ25895. Its cousins differ in REG0A and VBUS_STAT.
        let Some(part) = chip.read(REG_PART) else {
            return self.fail(log, "charger: no answer from the charger chip".into());
        };
        if (part >> 3) & 7 != 7 {
            // A garbled read is not a verdict: only a few steps in a row are.
            self.odd_part += 1;
            if self.odd_part >= ODD_PART_STEPS {
                log.push(format!("charger: not the BQ25895 we know (part number {}, register 0x14 is 0x{part:02x}): left alone", (part >> 3) & 7));
                self.unknown = true;
            }
            return;
        }
        self.odd_part = 0;
        if !std::mem::replace(&mut self.named, true) {
            log.push(format!("charger: BQ25895, revision {}", part & 3));
        }
        let mut done = Vec::new();
        for (reg, bits, value, what) in STOCK {
            let Some(old) = chip.read(reg) else {
                return self.fail(log, format!("charger: cannot read 0x{reg:02x}"));
            };
            let new = (old & !bits & !self_clearing(reg)) | value;
            if new != old & !self_clearing(reg) {
                if !chip.write(reg, new) {
                    return self.fail(log, format!("charger: cannot write 0x{reg:02x}"));
                }
                done.push(what);
            }
        }
        log.push(if done.is_empty() { "charger: already set as stock".into() } else { format!("charger: set as stock: {}", done.join(", ")) });
        (self.set_up, self.failed) = (true, false);
    }

    /// Logged once until it works, as it is tried at each step.
    fn fail(&mut self, log: &mut Vec<String>, line: String) {
        if !std::mem::replace(&mut self.failed, true) {
            log.push(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A BQ25895 at its datasheet defaults, which puts back IINLIM as its D+/D- detection says.
    struct Fake {
        regs: [u8; 0x15],
        writes: Vec<(u8, u8)>,
        broken: bool,
    }

    const DEFAULTS: [u8; 0x15] = [0x48, 0x05, 0x3d, 0x3a, 0x20, 0x13, 0x5e, 0x9d, 0x03, 0x44, 0x93, 0x00, 0x00, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x39];

    impl Fake {
        fn new() -> Fake {
            Fake { regs: DEFAULTS, writes: Vec::new(), broken: false }
        }
        /// A PC's port, found by D+/D-: 500 mA.
        fn plug_pc(&mut self) {
            self.regs[0x0b] = 0x20 | 0x04 | 0x10;
            self.regs[0] = (self.regs[0] & 0xc0) | 8;
        }
    }

    impl Chip for Fake {
        fn read(&mut self, reg: u8) -> Option<u8> {
            if self.broken { None } else { self.regs.get(reg as usize).copied() }
        }
        fn write(&mut self, reg: u8, value: u8) -> bool {
            self.writes.push((reg, value));
            self.regs[reg as usize] = value;
            !self.broken
        }
    }

    const NOTHING: (i32, Option<u8>) = (0, Some(0));

    #[test]
    fn set_as_stock_once_with_the_watchdog_first() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        let log = c.step(&mut chip, 0.0, NOTHING, false, false);
        assert_eq!(chip.writes[..6], [(0x07, 0x8d), (0x04, 0x1f), (0x06, 0x42), (0x05, 0x01), (0x03, 0x36), (0x0a, 0x73)]);
        assert!(chip.writes[6..].iter().all(|w| w.0 == REG_ADC), "only the ADC after: {:?}", chip.writes);
        assert!(log[1].starts_with("charger: set as stock: watchdog off, charge 1984 mA, to 4.096 V"), "{log:?}");
        chip.writes.clear();
        c.step(&mut chip, 1.0, NOTHING, false, false);
        c.step(&mut chip, 2.0, NOTHING, false, false);
        assert!(chip.writes.iter().all(|w| w.0 == REG_ADC), "{:?}", chip.writes);
    }

    #[test]
    fn set_again_when_the_chip_resets() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        c.step(&mut chip, 0.0, NOTHING, false, false);
        chip.regs = DEFAULTS;
        chip.writes.clear();
        let log = c.step(&mut chip, 1.0, NOTHING, false, false);
        assert!(log.iter().any(|l| l.contains("were lost")), "{log:?}");
        assert_eq!(chip.regs[0x06], 0x42);
        assert_eq!(chip.regs[0x07] & WATCHDOG, 0);
    }

    #[test]
    fn input_limit_follows_usb_c_only_when_it_offers_more() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        chip.plug_pc();
        c.step(&mut chip, 0.0, (2, Some(0x00)), false, false);
        assert_eq!(input_ma(chip.regs[0]), 500, "default: the chip's own choice stays");
        let log = c.step(&mut chip, 1.0, (2, Some(0x10)), false, false);
        assert_eq!(chip.regs[0], 0x40 | 28, "1.5 A, the ILIM pin still on");
        assert!(log.iter().any(|l| l == "charger: USB-C offers 1500 mA: input limit 500 -> 1500 mA"), "{log:?}");
        assert!(log.iter().any(|l| l == "charger: optimizer started"), "{log:?}");
        assert_eq!(chip.regs[REG_ICO as usize] & FORCE_ICO, FORCE_ICO);
        // The chip's D+/D- detection puts back 500 mA: set again.
        chip.plug_pc();
        c.step(&mut chip, 2.0, (2, Some(0x10)), false, false);
        assert_eq!(input_ma(chip.regs[0]), 1500);
        c.step(&mut chip, 3.0, (2, Some(0x30)), false, false);
        assert_eq!(input_ma(chip.regs[0]), 3000);
        // Another cable, offering the default: left to the chip.
        chip.plug_pc();
        c.step(&mut chip, 4.0, (2, Some(0x00)), false, false);
        assert_eq!(input_ma(chip.regs[0]), 500);
        // Host: we give power, never take it.
        c.step(&mut chip, 5.0, (1, Some(0x30)), false, false);
        assert_eq!(input_ma(chip.regs[0]), 500);
    }

    #[test]
    fn set_again_at_each_of_the_chips_interrupts() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        // USB-C first, then the chip's D+/D- detection puts back 500 mA, twice.
        c.step(&mut chip, 0.0, (2, Some(0x30)), false, false);
        chip.plug_pc();
        c.step(&mut chip, 0.2, (2, Some(0x30)), false, true);
        assert_eq!(input_ma(chip.regs[0]), 3000);
        chip.plug_pc();
        c.step(&mut chip, 0.25, (2, Some(0x30)), false, true);
        assert_eq!(input_ma(chip.regs[0]), 3000, "the second time too");
        assert_eq!(icos(&chip), 2, "the optimizer each time, but not before power good");
        // Without an interrupt it waits for the minute.
        chip.plug_pc();
        c.step(&mut chip, 0.3, (2, Some(0x30)), false, false);
        assert_eq!(input_ma(chip.regs[0]), 500);
    }

    #[test]
    fn the_optimizer_waits_for_power_good() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        // USB-C reports the cable before the charger has a good source.
        c.step(&mut chip, 0.0, (2, Some(0x30)), false, false);
        assert_eq!(input_ma(chip.regs[0]), 3000);
        assert_eq!(icos(&chip), 0);
        // Power good, the limit still ours: the optimizer runs, once.
        chip.regs[0x0b] = 0x20 | 0x04 | 0x10;
        let log = c.step(&mut chip, 0.1, (2, Some(0x30)), false, true);
        assert!(log.iter().any(|l| l == "charger: optimizer started"), "{log:?}");
        c.step(&mut chip, 0.2, (2, Some(0x30)), false, true);
        assert_eq!(icos(&chip), 1);
        // Unplugged before power good: nothing owed.
        let mut c = Charger::default();
        let mut chip = Fake::new();
        c.step(&mut chip, 0.0, (2, Some(0x30)), false, false);
        c.step(&mut chip, 0.1, NOTHING, false, true);
        chip.regs[0x0b] = 0x20 | 0x04 | 0x10;
        c.step(&mut chip, 0.2, NOTHING, false, true);
        assert_eq!(icos(&chip), 0);
    }

    #[test]
    fn offers() {
        assert_eq!(offered_ma(2, Some(0x10)), Some(1500));
        assert_eq!(offered_ma(2, Some(0x30)), Some(3000));
        assert_eq!(offered_ma(2, Some(0x00)), None);
        assert_eq!(offered_ma(2, Some(0x20)), None);
        assert_eq!(offered_ma(1, Some(0x30)), None);
        assert_eq!(offered_ma(2, None), None);
        assert_eq!(input_code(1500), 28);
        assert_eq!(input_code(3000), 58);
        assert_eq!(input_code(9999), 63);
    }

    #[test]
    fn an_unknown_part_is_left_alone() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        chip.regs[REG_PART as usize] = 0x08;
        assert!(c.step(&mut chip, 0.0, (2, Some(0x30)), false, false).is_empty());
        assert!(c.step(&mut chip, 1.0, (2, Some(0x30)), false, false).is_empty());
        let log = c.step(&mut chip, 2.0, (2, Some(0x30)), false, false);
        assert_eq!(log, ["charger: not the BQ25895 we know (part number 1, register 0x14 is 0x08): left alone"]);
        chip.regs[REG_PART as usize] = 0x39;
        c.step(&mut chip, 3.0, (2, Some(0x30)), false, false);
        assert!(chip.writes.is_empty());
    }

    #[test]
    fn one_garbled_part_number_is_not_a_verdict() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        chip.regs[REG_PART as usize] = 0x00;
        assert!(c.step(&mut chip, 0.0, NOTHING, false, false).is_empty());
        chip.regs[REG_PART as usize] = 0x39;
        let log = c.step(&mut chip, 1.0, NOTHING, false, false);
        assert_eq!(log[0], "charger: BQ25895, revision 1");
        assert_eq!(chip.regs[0x06], 0x42);
    }

    fn icos(chip: &Fake) -> usize {
        chip.writes.iter().filter(|w| w.0 == REG_ICO && w.1 & FORCE_ICO != 0).count()
    }

    #[test]
    fn the_chips_own_limit_comes_back_when_the_offer_goes() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        chip.plug_pc();
        c.step(&mut chip, 0.0, (2, Some(0x30)), false, false);
        assert_eq!(input_ma(chip.regs[0]), 3000);
        // A multi-port charger lowers its Rp without a detach.
        let log = c.step(&mut chip, 1.0, (2, Some(0x00)), false, false);
        assert_eq!(chip.regs[0], 0x40 | 8, "500 mA, the ILIM pin still on");
        assert!(log.iter().any(|l| l == "charger: USB-C offer gone: input limit 3000 -> 500 mA, the chip's own"), "{log:?}");
        chip.writes.clear();
        c.step(&mut chip, 2.0, (2, Some(0x00)), false, false);
        assert!(chip.writes.iter().all(|w| w.0 == REG_ADC), "{:?}", chip.writes);
        // 3 A to 1.5 A: the new offer, no detour.
        c.step(&mut chip, 3.0, (2, Some(0x30)), false, false);
        c.step(&mut chip, 4.0, (2, Some(0x10)), false, false);
        assert_eq!(input_ma(chip.regs[0]), 1500);
    }

    #[test]
    fn an_unreadable_offer_lowers_the_limit_only_after_a_while() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        chip.plug_pc();
        c.step(&mut chip, 0.0, (2, Some(0x30)), false, false);
        for t in 1..11 {
            c.step(&mut chip, t as f64, (2, None), false, false);
            assert_eq!(input_ma(chip.regs[0]), 3000, "at {t} s");
        }
        let log = c.step(&mut chip, 11.0, (2, None), false, false);
        assert_eq!(input_ma(chip.regs[0]), 500);
        assert!(log.iter().any(|l| l == "charger: USB-C offer unreadable: input limit 3000 -> 500 mA, the chip's own"), "{log:?}");
        // Readable again: raised again.
        c.step(&mut chip, 12.0, (2, Some(0x30)), false, false);
        assert_eq!(input_ma(chip.regs[0]), 3000);
        // A single failed read in between changes nothing, of register 8 or 9.
        c.step(&mut chip, 13.0, (2, None), false, false);
        c.step(&mut chip, 14.0, (2, Some(0x30)), false, false);
        c.step(&mut chip, 15.0, (-1, None), false, false);
        c.step(&mut chip, 16.0, (2, Some(0x30)), false, false);
        c.step(&mut chip, 30.0, (2, None), false, false);
        assert_eq!(input_ma(chip.regs[0]), 3000);
        assert_eq!(icos(&chip), 2, "no new optimizer run after a failed read");
    }

    #[test]
    fn a_limit_that_does_not_stay_is_tried_each_minute_and_logged_once() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        chip.plug_pc();
        c.step(&mut chip, 0.0, (2, Some(0x30)), false, false);
        assert_eq!(icos(&chip), 1);
        let mut lines = Vec::new();
        for t in 1..200 {
            chip.plug_pc();
            lines.extend(c.step(&mut chip, t as f64, (2, Some(0x30)), t % 60 == 1, false).into_iter().filter(|l| l.contains("input limit") && !l.contains("regs ")));
        }
        let tries = chip.writes.iter().filter(|w| w.0 == REG_INPUT && w.1 & IINLIM == 58).count();
        assert_eq!(tries, 1 + 1 + 3, "raise, once at once, then at 61, 121 and 181 s");
        assert_eq!(icos(&chip), 2, "the optimizer at the raise and the first try only");
        assert_eq!(lines, ["charger: input limit keeps going back to 500 mA, set to 3000 mA again each minute"]);
    }

    #[test]
    fn an_unreadable_chip_is_logged_once_and_tried_again() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        chip.broken = true;
        assert_eq!(c.step(&mut chip, 0.0, NOTHING, false, false), ["charger: no answer from the charger chip"]);
        assert!(c.step(&mut chip, 1.0, NOTHING, false, false).is_empty());
        chip.broken = false;
        let log = c.step(&mut chip, 2.0, NOTHING, false, false);
        assert_eq!(log[0], "charger: BQ25895, revision 1");
        assert!(log[1].starts_with("charger: set as stock"));
    }

    #[test]
    fn reports_on_a_change_and_each_minute_with_power() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        c.step(&mut chip, 0.0, NOTHING, false, false);
        // The change of offer was logged at the first step; its report follows.
        assert!(c.step(&mut chip, 1.0, NOTHING, false, false).iter().any(|l| l.contains("regs ")));
        assert!(c.step(&mut chip, 30.0, NOTHING, true, false).is_empty(), "no power: no reports");
        chip.plug_pc();
        let log = c.step(&mut chip, 31.0, (2, Some(0)), false, false);
        assert!(log.iter().any(|l| l == "charger: USB-C offers default (500 mA)"), "{log:?}");
        assert!(chip.regs[REG_ADC as usize] & ADC_START != 0);
        chip.regs[0x0e] = 0x80 | 80; // 3.904 V, hot
        chip.regs[0x11] = 0x80 | 24; // 5.0 V, VBUS good
        chip.regs[0x12] = 9; // 450 mA
        chip.regs[0x13] = 0x40 | 7; // 450 mA, held there
        let log = c.step(&mut chip, 32.0, (2, Some(0)), false, false);
        let report = log.iter().find(|l| l.contains("regs ")).unwrap();
        assert!(report.starts_with("charger: PC port (SDP), fast charging, input limit 500 mA, in effect 450 mA (current at the limit), VBUS 5.0 V, floor 4.4 V, thermal regulation, into battery 450 mA, battery 3.90 V; regs 48"), "{report}");
        chip.regs[REG_ADC as usize] &= !ADC_START;
        assert!(c.step(&mut chip, 60.0, (2, Some(0)), false, false).is_empty(), "only on a change or the minute");
        c.step(&mut chip, 92.0, (2, Some(0)), true, false);
        assert!(chip.regs[REG_ADC as usize] & ADC_START != 0, "a minute later");
        assert_eq!(c.due(), 93.0);
    }

    #[test]
    fn a_report_is_dropped_when_the_chip_stops_answering() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        c.step(&mut chip, 0.0, NOTHING, false, false);
        assert_eq!(c.due(), 1.0, "the change of offer's report");
        chip.broken = true;
        c.step(&mut chip, 1.0, NOTHING, false, false);
        c.step(&mut chip, 2.0, NOTHING, false, false);
        assert_eq!(c.due(), f64::INFINITY, "not due forever");
    }

    #[test]
    fn faults_are_logged_when_they_change() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        assert!(!c.step(&mut chip, 0.0, NOTHING, true, false).iter().any(|l| l.contains("faults")), "none at the start");
        chip.regs[REG_FAULT as usize] = 0x20;
        let log = c.step(&mut chip, 1.0, NOTHING, false, false);
        assert!(log.iter().any(|l| l == "charger: faults 0x20"), "{log:?}");
        assert!(!c.step(&mut chip, 2.0, NOTHING, false, false).iter().any(|l| l.starts_with("charger: faults")));
        chip.regs[REG_FAULT as usize] = 0;
        assert!(c.step(&mut chip, 3.0, NOTHING, false, false).iter().any(|l| l == "charger: faults 0x00"));
    }

    #[test]
    fn running_bits_are_not_written_back() {
        let mut chip = Fake::new();
        // During D+/D- detection: FORCE_DPDM and CONV_START read 1.
        chip.regs[REG_ADC as usize] = 0x3d | 0x82;
        assert_eq!(set_bits(&mut chip, REG_ADC, ADC_START, ADC_START), Some(true));
        assert_eq!(chip.writes, [(REG_ADC, 0xbd)]);
        chip.regs[0x03] |= 0x40;
        assert_eq!(set_bits(&mut chip, 0x03, 0x0e, 0x06), Some(true));
        assert_eq!(chip.writes[1], (0x03, 0x36));
        // Already so: nothing written.
        assert_eq!(set_bits(&mut chip, 0x03, 0x0e, 0x06), Some(true));
        assert_eq!(chip.writes.len(), 2);
    }

    #[test]
    fn a_reset_bq25895_is_set_from_its_datasheet_defaults() {
        let mut c = Charger::default();
        let mut chip = Fake::new();
        c.step(&mut chip, 0.0, NOTHING, false, false);
        let r = chip.regs;
        assert_eq!(r[0x07] & WATCHDOG, 0);
        assert_eq!(r[0x04] & 0x7f, 31, "1984 mA");
        assert_eq!(3840 + 16 * (r[0x06] >> 2) as u32, 4096, "mV");
        assert_eq!(r[0x05], 0x01, "64 mA pre-charge, 128 mA termination");
        assert_eq!(3000 + 100 * ((r[0x03] >> 1) & 7) as u32, 3300, "mV");
        assert_eq!(r[0x03] & 0x31, 0x30, "OTG and charging left on, reserved bit 0");
        assert_eq!(r[0x08] & 3, 3, "120 C");
        assert_eq!(4550 + 64 * (r[0x0a] >> 4) as u32, 4998, "mV");
        assert_eq!(r[0x0a] & 0x0f, 0x03, "reserved bits as they were");
        assert_eq!(r[0x00] & 0x40, 0x40, "ILIM pin on");
        assert_eq!(r[0x07] & 0xcf, 0x8d, "termination, timer and reserved bit as they were");
    }

    #[test]
    fn usb_c_controller() {
        let id = |s: &[u8; 8]| s.iter().map(|b| Some(*b)).collect::<Vec<_>>();
        assert_eq!(usbc_name(&id(b"023BSUT\0")), "TUSB320");
        assert!(usbc_known(&usbc_name(&id(b"023BSUT\0"))));
        assert_eq!(usbc_name(&id(b"123BSUT\0")), "TUSB321");
        assert!(!usbc_known("TUSB321"));
        assert_eq!(usbc_name(&[Some(0x30), None]), "unreadable");
        assert_eq!(usbc_name(&id(b"\x01abc\0\0\0\0")), "cba?");
    }

    #[test]
    fn names() {
        assert_eq!(offer_name(2, Some(0x30)), "3 A");
        assert_eq!(offer_name(1, Some(0)), "none: we power the port");
        assert_eq!(source_name(0x60), "charger (DCP)");
    }

    #[test]
    fn facts_for_the_status_line() {
        let mut regs = {
            let mut r = [0u8; 0x15];
            (r[0x00], r[0x0b], r[0x11], r[0x12], r[0x14]) = (28, 0x60 | (2 << 3) | POWER_GOOD, 25, 24, 0x39);
            r
        };
        let text = |r: &[u8; 0x15], full| facts(|i| r.get(i as usize).copied(), full).join(", ");
        assert_eq!(text(&regs, false), "charging, 1200 mA to battery, charger, 5.1 V, limit 1500 mA");
        regs[0x0b] = 0x60 | POWER_GOOD; // not charging
        assert_eq!(text(&regs, true), "full, charger, 5.1 V, limit 1500 mA");
        regs[0x14] = 0x08; // another chip
        assert_eq!(text(&regs, false), "not charging");
        regs[0x0b] = 0;
        assert_eq!(text(&regs, false), "no external power");
        assert_eq!(facts(|_| None, false), ["charger unknown"]);
        // Without registers, as the BQ24075.
        let text = |state, full| charge_facts(Some(Charge { state, power: true }), full);
        assert_eq!([text(2, false), text(0, false), text(0, true)], [["charging"], ["not charging"], ["full"]]);
        // With the comma that says there is more, every fact must fit on 20 cells.
        for source in 0..8 {
            (regs[0x0b], regs[0x14], regs[0x12], regs[0x00]) = ((source << 5) | (2 << 3) | POWER_GOOD, 0x39, 0x7f, 0x3f);
            assert!(facts(|i| regs.get(i as usize).copied(), false).iter().all(|f| f.len() < 20));
        }
    }
}
