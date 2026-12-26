// SPDX-License-Identifier: MIT
//! Service discovery: tells a Bluetooth host that this is a HID braille display. The records
//! have what stock's have, so that a host sees the same device under either firmware, and
//! two things more: that it runs on a battery, and the Mantis's volume keys.

use crate::hid;

/// A data element, as records are made of.
enum Item {
    U8(u8),
    U16(u16),
    U32(u32),
    Uuid(u16),
    Bool(bool),
    Text(Vec<u8>),
    List(Vec<Item>),
}
use Item::*;

impl Item {
    fn put(&self, out: &mut Vec<u8>) {
        match self {
            U8(v) => out.extend([0x08, *v]),
            U16(v) => put_number(out, 0x09, &v.to_be_bytes()),
            U32(v) => put_number(out, 0x0a, &v.to_be_bytes()),
            Uuid(v) => put_number(out, 0x19, &v.to_be_bytes()),
            Bool(v) => out.extend([0x28, *v as u8]),
            Text(t) => put_long(out, 0x25, t),
            List(items) => {
                let mut inner = Vec::new();
                items.iter().for_each(|i| i.put(&mut inner));
                put_long(out, 0x35, &inner);
            }
        }
    }

    fn has(&self, uuid: u32) -> bool {
        match self {
            Uuid(v) => *v as u32 == uuid,
            List(items) => items.iter().any(|i| i.has(uuid)),
            _ => false,
        }
    }
}

fn put_number(out: &mut Vec<u8>, kind: u8, bytes: &[u8]) {
    out.push(kind);
    out.extend_from_slice(bytes);
}

/// `kind` is the one with a length of 1 byte; the next has 2.
fn put_long(out: &mut Vec<u8>, kind: u8, data: &[u8]) {
    match u8::try_from(data.len()) {
        Ok(len) => out.extend([kind, len]),
        Err(_) => put_number(out, kind + 1, &(data.len() as u16).to_be_bytes()),
    }
    out.extend_from_slice(data);
}

/// Attributes by number, in order. The first is the record's handle.
type Record = Vec<(u16, Item)>;

const L2CAP: u16 = 0x0100;
const HIDP: u16 = 0x0011;
const PUBLIC: u16 = 0x1002;
pub const HID_SERVICE: u16 = 0x1124;
const DEVICE_ID: u16 = 0x1200;

pub struct Services(Vec<Record>);

impl Services {
    pub fn new(product: &str, cells: usize, keyboard: bool) -> Services {
        let mut descriptor = hid::report_descriptor(cells);
        if keyboard {
            descriptor.extend(hid::KEYBOARD_DESCRIPTOR);
        }
        let text = |t: &str| Text(t.as_bytes().to_vec());
        let channel = |psm: u16| List(vec![List(vec![Uuid(L2CAP), U16(psm)]), List(vec![Uuid(HIDP)])]);
        let hid = vec![
            (0x0000, U32(0x10001)),
            (0x0001, List(vec![Uuid(HID_SERVICE)])),
            (0x0004, channel(hid::PSM_CONTROL)),
            (0x0005, List(vec![Uuid(PUBLIC)])),
            (0x0006, List(vec![U16(0x656e), U16(0x006a), U16(0x0100)])), // English, UTF-8
            (0x0009, List(vec![List(vec![Uuid(HID_SERVICE), U16(0x0100)])])),
            (0x000d, List(vec![channel(hid::PSM_INTERRUPT)])),
            // Name, description and provider. NVDA goes by the name.
            (0x0100, text(product)),
            (0x0101, text("Humanware")),
            (0x0102, text("Humanware")),
            (0x0200, U16(0x0100)),
            (0x0201, U16(0x0111)),
            (0x0202, U8(0x40)), // a keyboard
            (0x0203, U8(0)),
            (0x0204, Bool(true)), // either side can end the pairing
            (0x0205, Bool(true)), // the reader connects again by itself
            (0x0206, List(vec![List(vec![U8(0x22), Text(descriptor)])])),
            (0x0207, List(vec![List(vec![U16(0x0409), U16(0x0100)])])),
            (0x0209, Bool(true)), // runs on a battery: hosts may save its power (not in stock)
            (0x020b, U16(0x0100)),
            (0x020c, U16(0x0c80)),
            (0x020d, Bool(true)), // a host can connect too
            (0x020e, Bool(false)),
            (0x020f, U16(0x0640)),
            (0x0210, U16(0x0320)),
        ];
        // What BlueZ 5.66 says by default, as in stock.
        let id = vec![
            (0x0000, U32(0x10000)),
            (0x0001, List(vec![Uuid(DEVICE_ID)])),
            (0x0005, List(vec![Uuid(PUBLIC)])),
            (0x0009, List(vec![List(vec![Uuid(DEVICE_ID), U16(0x0103)])])),
            (0x0200, U16(0x0103)),
            (0x0201, U16(0x1d6b)),
            (0x0202, U16(0x0246)),
            (0x0203, U16(0x0542)),
            (0x0204, Bool(true)),
            (0x0205, U16(0x0002)),
        ];
        Services(vec![id, hid])
    }

    /// The answer to a request, of at most `mtu` bytes. None if there is nothing to answer.
    pub fn answer(&self, request: &[u8], mtu: usize) -> Option<Vec<u8>> {
        let &[kind, t0, t1, _, _, ref params @ ..] = request else { return None };
        let (kind, body) = match self.body(kind, params, mtu) {
            Ok(body) => (kind + 1, body), // each answer's kind follows its request's
            Err(error) => (0x01, vec![0, error]),
        };
        let mut answer = vec![kind, t0, t1];
        answer.extend((body.len() as u16).to_be_bytes());
        answer.extend(body);
        Some(answer)
    }

    fn body(&self, kind: u8, params: &[u8], mtu: usize) -> Result<Vec<u8>, u8> {
        let mut r = Reader(params);
        match kind {
            0x02 => {
                let uuids = r.uuids().ok_or(BAD_REQUEST)?;
                let max = r.number(2).ok_or(BAD_REQUEST)? as usize;
                let found: Vec<u32> = self.find(&uuids).map(handle).take(max).collect();
                let count = (found.len() as u16).to_be_bytes();
                let mut body = [count, count].concat();
                found.iter().for_each(|h| body.extend(h.to_be_bytes()));
                body.push(0);
                Ok(body)
            }
            0x04 => {
                let wanted = r.number(4).ok_or(BAD_REQUEST)?;
                let max = r.number(2).ok_or(BAD_REQUEST)? as usize;
                let ranges = r.ranges().ok_or(BAD_REQUEST)?;
                let record = self.0.iter().find(|rec| handle(rec) == wanted).ok_or(BAD_HANDLE)?;
                part(&attributes(record, &ranges), max, mtu, r.0)
            }
            0x06 => {
                let uuids = r.uuids().ok_or(BAD_REQUEST)?;
                let max = r.number(2).ok_or(BAD_REQUEST)? as usize;
                let ranges = r.ranges().ok_or(BAD_REQUEST)?;
                let records: Vec<u8> = self.find(&uuids).flat_map(|rec| attributes(rec, &ranges)).collect();
                let mut all = Vec::new();
                put_long(&mut all, 0x35, &records);
                part(&all, max, mtu, r.0)
            }
            _ => Err(BAD_REQUEST),
        }
    }

    /// The records with all of these in them.
    fn find<'a>(&'a self, uuids: &'a [u32]) -> impl Iterator<Item = &'a Record> {
        self.0.iter().filter(|rec| uuids.iter().all(|&u| rec.iter().any(|(_, item)| item.has(u))))
    }
}

const BAD_HANDLE: u8 = 2;
const BAD_REQUEST: u8 = 3;
const BAD_CONTINUATION: u8 = 5;

fn handle(record: &Record) -> u32 {
    if let (_, U32(h)) = record[0] { h } else { 0 }
}

fn attributes(record: &Record, ranges: &[(u16, u16)]) -> Vec<u8> {
    let mut inner = Vec::new();
    for (id, item) in record.iter().filter(|(id, _)| ranges.iter().any(|r| (r.0..=r.1).contains(id))) {
        U16(*id).put(&mut inner);
        item.put(&mut inner);
    }
    let mut out = Vec::new();
    put_long(&mut out, 0x35, &inner);
    out
}

/// The part of a long answer that fits, and where the next one starts. The host sends that
/// back to us, so nothing has to be remembered.
fn part(all: &[u8], max: usize, mtu: usize, continuation: &[u8]) -> Result<Vec<u8>, u8> {
    let start = match *continuation {
        [0, ..] => 0,
        [2, a, b, ..] => u16::from_be_bytes([a, b]) as usize,
        _ => return Err(BAD_CONTINUATION),
    };
    if start >= all.len() {
        return Err(BAD_CONTINUATION);
    }
    // Header 5, length 2, continuation 3.
    let end = all.len().min(start + max.min(mtu.saturating_sub(10)).max(7));
    let mut body = ((end - start) as u16).to_be_bytes().to_vec();
    body.extend_from_slice(&all[start..end]);
    if end < all.len() {
        body.push(2);
        body.extend((end as u16).to_be_bytes());
    } else {
        body.push(0);
    }
    Ok(body)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }

    fn number(&mut self, bytes: usize) -> Option<u32> {
        Some(self.take(bytes)?.iter().fold(0, |n, &b| (n << 8) | b as u32))
    }

    fn list(&mut self) -> Option<Reader<'a>> {
        let len = match self.number(1)? {
            0x35 => self.number(1)?,
            0x36 => self.number(2)?,
            _ => return None,
        };
        self.take(len as usize).map(Reader)
    }

    fn uuids(&mut self) -> Option<Vec<u32>> {
        let mut list = self.list()?;
        let mut uuids = Vec::new();
        while !list.0.is_empty() {
            uuids.push(match list.number(1)? {
                0x19 => list.number(2)?,
                0x1a => list.number(4)?,
                0x1c => {
                    let short = list.number(4)?;
                    let base = [0, 0, 0x10, 0, 0x80, 0, 0, 0x80, 0x5f, 0x9b, 0x34, 0xfb];
                    if list.take(12)? == base { short } else { u32::MAX } // we have none like it
                }
                _ => return None,
            });
        }
        (!uuids.is_empty()).then_some(uuids)
    }

    /// Attribute numbers, or ranges of them.
    fn ranges(&mut self) -> Option<Vec<(u16, u16)>> {
        let mut list = self.list()?;
        let mut ranges = Vec::new();
        while !list.0.is_empty() {
            ranges.push(match list.number(1)? {
                0x09 => {
                    let id = list.number(2)? as u16;
                    (id, id)
                }
                0x0a => (list.number(2)? as u16, list.number(2)? as u16),
                _ => return None,
            });
        }
        Some(ranges)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn services() -> Services {
        Services::new("Brailliant BI 40X", 40, false)
    }

    #[test]
    fn search() {
        // As a PC asked: everything on L2CAP.
        let request = [0x02, 0, 1, 0, 8, 0x35, 3, 0x19, 1, 0, 0, 0x30, 0];
        assert_eq!(services().answer(&request, 672).unwrap(), [0x03, 0, 1, 0, 9, 0, 1, 0, 1, 0, 1, 0, 1, 0]);
        // The same as 128 bits, and one of another family.
        let mut long = vec![0x02, 0, 1, 0, 22, 0x35, 17, 0x1c, 0, 0, 1, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0x80, 0x5f, 0x9b, 0x34, 0xfb, 0, 9, 0];
        assert_eq!(services().answer(&long, 672).unwrap()[5..7], [0, 1]);
        long[23] = 0;
        assert_eq!(services().answer(&long, 672).unwrap()[5..7], [0, 0]);
    }

    #[test]
    fn long_answers_come_in_parts() {
        let s = services();
        let get = |max: u16, mtu| {
            let (mut all, mut continuation, mut parts) = (Vec::new(), vec![0], 0);
            loop {
                let mut request = vec![0x06, 0, 7, 0, 0, 0x35, 3, 0x19, 0x11, 0x24];
                request.extend(max.to_be_bytes());
                request.extend([0x35, 5, 0x0a, 0, 0, 0xff, 0xff]);
                request.extend(&continuation);
                let a = s.answer(&request, mtu).unwrap();
                assert!(a.len() <= mtu && a[0] == 0x07);
                assert_eq!(u16::from_be_bytes([a[3], a[4]]) as usize, a.len() - 5);
                let n = u16::from_be_bytes([a[5], a[6]]) as usize;
                assert!(n <= max as usize);
                all.extend_from_slice(&a[7..7 + n]);
                continuation = a[7 + n..].to_vec();
                parts += 1;
                if continuation == [0] {
                    return (all, parts);
                }
            }
        };
        let (all, parts) = get(0xffff, 2000);
        assert_eq!(parts, 1);
        assert_eq!((all[0], u16::from_be_bytes([all[1], all[2]]) as usize), (0x36, all.len() - 3));
        let descriptor = hid::report_descriptor(40);
        assert!(all.windows(descriptor.len()).any(|w| w == descriptor));
        assert!(all.windows(17).any(|w| w == b"Brailliant BI 40X"));
        let (same, parts) = get(0xffff, 48);
        assert!(same == all && parts > 10);
        assert_eq!(get(100, 672).0, all);
    }

    #[test]
    fn the_keyboard_comes_after_the_braille() {
        let descriptor = |keyboard| {
            let services = Services::new("", 40, keyboard);
            let (_, item) = services.0[1].iter().find(|(id, _)| *id == 0x0206).unwrap();
            let List(all) = item else { panic!() };
            let List(one) = &all[0] else { panic!() };
            let Text(bytes) = &one[1] else { panic!() };
            bytes.clone()
        };
        assert_eq!(descriptor(false), hid::report_descriptor(40));
        assert_eq!(descriptor(true), [&hid::report_descriptor(40)[..], &hid::KEYBOARD_DESCRIPTOR].concat());
    }

    #[test]
    fn one_attribute_of_one_record() {
        let request = |handle: u8| [0x04, 0, 2, 0, 12, 0, 1, 0, handle, 0, 100, 0x35, 3, 0x09, 2, 5, 0];
        assert_eq!(services().answer(&request(1), 672).unwrap(), [0x05, 0, 2, 0, 10, 0, 7, 0x35, 5, 0x09, 2, 5, 0x28, 1, 0]);
        assert_eq!(services().answer(&request(9), 672).unwrap(), [0x01, 0, 2, 0, 2, 0, 2]);
    }

    #[test]
    fn nonsense() {
        assert_eq!(services().answer(&[6, 0], 672), None);
        for bad in [&[0x06, 0, 1, 0, 0][..], &[0x06, 0, 1, 0, 3, 0x35, 200, 1], &[0x09, 0, 1, 0, 0], &[0x02, 0, 1, 0, 5, 0x35, 0, 0, 9, 0]] {
            assert_eq!(services().answer(bad, 672).unwrap(), [0x01, 0, 1, 0, 2, 0, 3]);
        }
        let past_the_end = [0x04, 0, 2, 0, 14, 0, 1, 0, 1, 0, 100, 0x35, 3, 0x09, 2, 5, 2, 0, 7];
        assert_eq!(services().answer(&past_the_end, 672).unwrap()[..7], [0x01, 0, 2, 0, 2, 0, 5]);
    }

    /// Anyone in range can send these, and a panic restarts the reader.
    #[test]
    fn cut_or_changed_requests_get_an_answer_that_fits() {
        let s = services();
        let requests = [
            vec![0x02, 0, 1, 0, 8, 0x35, 3, 0x19, 1, 0, 0, 0x30, 0],
            vec![0x02, 0, 1, 0, 23, 0x36, 0, 17, 0x1c, 0, 0, 1, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0x80, 0x5f, 0x9b, 0x34, 0xfb, 0, 9, 0],
            vec![0x04, 0, 2, 0, 14, 0, 1, 0, 1, 0, 100, 0x35, 3, 0x09, 2, 5, 2, 0, 2],
            vec![0x06, 0, 7, 0, 17, 0x35, 3, 0x19, 0x11, 0x24, 0xff, 0xff, 0x35, 5, 0x0a, 0, 0, 0xff, 0xff, 2, 0, 41],
        ];
        for request in requests {
            assert_ne!(s.answer(&request, 672).unwrap()[0], 1, "good as it is");
            let cut = (0..=request.len()).map(|n| request[..n].to_vec());
            let changed = (0..request.len()).flat_map(|i| {
                [0, 1, 0x7f, 0xff].map(|b| {
                    let mut r = request.clone();
                    r[i] = b;
                    r
                })
            });
            for r in cut.chain(changed) {
                for mtu in [48, 672] {
                    match s.answer(&r, mtu) {
                        None => assert!(r.len() < 5),
                        Some(a) => assert!(a.len() <= mtu && u16::from_be_bytes([a[3], a[4]]) as usize == a.len() - 5, "{r:x?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn several_uuids_and_records() {
        // A record must have all of them: HID with L2CAP is one, HID with device ID none.
        let count = |uuid: u16| {
            let [high, low] = uuid.to_be_bytes();
            let request = [0x02, 0, 1, 0, 11, 0x35, 6, 0x19, 0x11, 0x24, 0x19, high, low, 0, 9, 0];
            services().answer(&request, 672).unwrap()[5..7].to_vec()
        };
        assert_eq!(count(L2CAP), [0, 1]);
        assert_eq!(count(DEVICE_ID), [0, 0]);
        // HID as 32 bits, in a list with a long length.
        let request = [0x02, 0, 1, 0, 11, 0x36, 0, 5, 0x1a, 0, 0, 0x11, 0x24, 0, 9, 0];
        assert_eq!(services().answer(&request, 672).unwrap()[5..7], [0, 1]);
        // Attribute 0 (a range of one) and one that is not there, of both public records.
        let request = [0x06, 0, 1, 0, 18, 0x35, 3, 0x19, 0x10, 0x02, 0, 100, 0x35, 8, 0x0a, 0, 0, 0, 0, 0x09, 0xff, 0xff, 0];
        let mut answer = vec![0x07, 0, 1, 0, 25, 0, 22, 0x35, 20];
        answer.extend([0x35, 8, 0x09, 0, 0, 0x0a, 0, 1, 0, 0]);
        answer.extend([0x35, 8, 0x09, 0, 0, 0x0a, 0, 1, 0, 1]);
        answer.push(0);
        assert_eq!(services().answer(&request, 672).unwrap(), answer);
    }
}
