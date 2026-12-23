//! Hardware-independent USB logic: xHCI ring bookkeeping, descriptor parsing
//! and the HID boot protocol. Everything a device sends is untrusted.

/// Producer position in a transfer or command ring whose last slot is a link
/// TRB back to the start.
#[derive(Clone, Copy)]
pub struct Ring {
    index: usize,
    len: usize,
    cycle: bool,
}

pub struct Push {
    pub index: usize,
    pub cycle: bool,
    /// The link TRB to hand over, with the same cycle, after writing `index`.
    pub link: Option<usize>,
}

impl Ring {
    /// `len` slots including the link TRB.
    pub const fn new(len: usize) -> Self {
        Self {
            index: 0,
            len,
            cycle: true,
        }
    }

    /// Where the next push goes, to restart a halted endpoint there.
    pub fn position(&self) -> (usize, bool) {
        (self.index, self.cycle)
    }

    pub fn push(&mut self) -> Push {
        let (index, cycle) = (self.index, self.cycle);
        self.index += 1;
        let mut link = None;
        if self.index == self.len - 1 {
            link = Some(self.index);
            self.index = 0;
            self.cycle = !self.cycle;
        }
        Push { index, cycle, link }
    }
}

/// Consumer position in the single-segment event ring (no link TRB).
#[derive(Clone, Copy)]
pub struct EventRing {
    pub index: usize,
    len: usize,
    pub cycle: bool,
}

impl EventRing {
    pub const fn new(len: usize) -> Self {
        Self {
            index: 0,
            len,
            cycle: true,
        }
    }

    pub fn advance(&mut self) {
        self.index += 1;
        if self.index == self.len {
            self.index = 0;
            self.cycle = !self.cycle;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HidKind {
    Keyboard,
    Mouse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HidEndpoint {
    pub kind: HidKind,
    pub interface: u8,
    /// Endpoint number, 1..=15, direction IN.
    pub number: u8,
    pub max_packet: u16,
    pub interval: u8,
}

/// Boot keyboard and mouse interfaces of a configuration descriptor, at most
/// one of each.
pub fn hid_endpoints(config: &[u8]) -> [Option<HidEndpoint>; 2] {
    let mut found = [None; 2];
    let mut current: Option<(HidKind, u8)> = None;
    let mut rest = config;
    while let Some(&length) = rest.first() {
        let length = usize::from(length);
        if length < 2 || length > rest.len() {
            break;
        }
        let descriptor = &rest[..length];
        rest = &rest[length..];
        match descriptor[1] {
            // Interface: alternate setting 0, HID class, boot subclass.
            4 if length >= 9 => {
                current = match (descriptor[3], &descriptor[5..8]) {
                    (0, [3, 1, 1]) => Some((HidKind::Keyboard, descriptor[2])),
                    (0, [3, 1, 2]) => Some((HidKind::Mouse, descriptor[2])),
                    _ => None,
                };
            }
            // Endpoint: interrupt IN.
            5 if length >= 7 => {
                let Some((kind, interface)) = current else {
                    continue;
                };
                let address = descriptor[2];
                let max_packet = u16::from_le_bytes([descriptor[4], descriptor[5]]) & 0x7ff;
                if address & 0x80 == 0
                    || address & 0x0f == 0
                    || descriptor[3] & 3 != 3
                    || !(3..=64).contains(&max_packet)
                    || descriptor[6] == 0
                {
                    continue;
                }
                found[kind as usize].get_or_insert(HidEndpoint {
                    kind,
                    interface,
                    number: address & 0x0f,
                    max_packet,
                    interval: descriptor[6],
                });
                current = None;
            }
            _ => {}
        }
    }
    found
}

/// PS/2 set 1 codes for HID usages 0x04..=0x65; `0xe0xx` is extended, 0 unused.
#[rustfmt::skip]
const SCANCODES: [u16; 0x62] = [
    0x1e, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32,
    0x31, 0x18, 0x19, 0x10, 0x13, 0x1f, 0x14, 0x16, 0x2f, 0x11, 0x2d, 0x15, 0x2c,
    0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
    0x1c, 0x01, 0x0e, 0x0f, 0x39, 0x0c, 0x0d, 0x1a, 0x1b, 0x2b, 0x2b, 0x27, 0x28,
    0x29, 0x33, 0x34, 0x35, 0x3a,
    0x3b, 0x3c, 0x3d, 0x3e, 0x3f, 0x40, 0x41, 0x42, 0x43, 0x44, 0x57, 0x58,
    0xe037, 0x46, 0, 0xe052, 0xe047, 0xe049, 0xe053, 0xe04f, 0xe051,
    0xe04d, 0xe04b, 0xe050, 0xe048,
    0x45, 0xe035, 0x37, 0x4a, 0x4e, 0xe01c,
    0x4f, 0x50, 0x51, 0x4b, 0x4c, 0x4d, 0x47, 0x48, 0x49, 0x52, 0x53,
    0x56, 0xe05d,
];
/// Modifier byte, bit 0 first.
const MODIFIERS: [u16; 8] = [0x1d, 0x2a, 0x38, 0xe05b, 0xe01d, 0x36, 0xe038, 0xe05c];
const REPEAT_DELAY_MS: u64 = 500;
const REPEAT_PERIOD_MS: u64 = 33;

fn scancode(usage: u8) -> u16 {
    usage
        .checked_sub(4)
        .and_then(|i| SCANCODES.get(usize::from(i)))
        .copied()
        .unwrap_or(0)
}

fn send(code: u16, released: bool, emit: &mut impl FnMut(u8)) {
    if code == 0 {
        return;
    }
    if code > 0xff {
        emit(0xe0);
    }
    emit(code as u8 | if released { 0x80 } else { 0 });
}

/// Turns boot keyboard reports into the scancodes a PS/2 keyboard would send.
#[derive(Default)]
pub struct BootKeyboard {
    modifiers: u8,
    keys: [u8; 6],
    repeat: Option<(u8, u64)>,
    /// HID LED output report bit 0; Caps Lock belongs to the shared decoder.
    pub leds: u8,
}

impl BootKeyboard {
    pub fn report(&mut self, report: &[u8], now_ms: u64, mut emit: impl FnMut(u8)) {
        if report.len() < 8 {
            return;
        }
        let keys: [u8; 6] = core::array::from_fn(|i| report[2 + i]);
        // Usages 1..=3 report rollover or a fault: the key state is unknown.
        if keys.iter().any(|&k| (1..=3).contains(&k)) {
            return;
        }
        let changed = self.modifiers ^ report[0];
        for (bit, &code) in MODIFIERS.iter().enumerate() {
            if changed & (1 << bit) != 0 {
                send(code, report[0] & (1 << bit) == 0, &mut emit);
            }
        }
        for &old in self.keys.iter().filter(|&&k| k != 0 && !keys.contains(&k)) {
            send(scancode(old), true, &mut emit);
            if self.repeat.is_some_and(|(k, _)| k == old) {
                self.repeat = None;
            }
        }
        for &new in keys.iter().filter(|&&k| k != 0 && !self.keys.contains(&k)) {
            send(scancode(new), false, &mut emit);
            match new {
                0x39 => {}
                0x53 => self.leds ^= 1,
                _ => self.repeat = Some((new, now_ms + REPEAT_DELAY_MS)),
            }
        }
        (self.modifiers, self.keys) = (report[0], keys);
    }

    /// A repeating key is held.
    pub fn held(&self) -> bool {
        self.repeat.is_some()
    }

    /// Typematic repeat of the last key held.
    pub fn tick(&mut self, now_ms: u64, mut emit: impl FnMut(u8)) {
        if let Some((key, due)) = self.repeat
            && now_ms >= due
        {
            send(scancode(key), false, &mut emit);
            self.repeat = Some((key, now_ms + REPEAT_PERIOD_MS));
        }
    }

    /// Releases everything, for an unplugged keyboard.
    pub fn release(&mut self, emit: impl FnMut(u8)) {
        self.report(&[0; 8], 0, emit);
    }
}

/// `(buttons, dx, dy, wheel)` of a boot mouse report, y growing upwards like PS/2.
pub fn mouse_report(report: &[u8]) -> Option<(u8, i32, i32, i32)> {
    let [buttons, x, y, ..] = *report else {
        return None;
    };
    let wheel = report.get(3).map_or(0, |&w| i32::from(w as i8));
    Some((buttons & 7, i32::from(x as i8), -i32::from(y as i8), wheel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_wraps_and_toggles_the_cycle() {
        let mut ring = Ring::new(4);
        let pushes: [(usize, bool, Option<usize>); 4] = core::array::from_fn(|_| {
            let p = ring.push();
            (p.index, p.cycle, p.link)
        });
        assert_eq!(
            pushes,
            [
                (0, true, None),
                (1, true, None),
                (2, true, Some(3)),
                (0, false, None)
            ]
        );
        let mut events = EventRing::new(2);
        events.advance();
        events.advance();
        assert_eq!((events.index, events.cycle), (0, false));
    }

    #[test]
    fn parses_boot_interfaces_and_rejects_bad_descriptors() {
        let good = [
            9, 4, 0, 0, 1, 3, 1, 1, 0, // keyboard interface
            9, 0x21, 0x11, 1, 0, 1, 0x22, 63, 0, // HID
            7, 5, 0x81, 3, 8, 0, 10,
        ];
        let found = hid_endpoints(&good);
        assert_eq!(found[0].unwrap().number, 1);
        assert!(found[1].is_none());
        for bad in [
            &good[..20],                                        // truncated endpoint
            &[0, 4],                                            // zero length
            &[200, 4, 0],                                       // longer than the buffer
            &[9, 4, 0, 0, 1, 3, 1, 1, 0, 7, 5, 1, 3, 8, 0, 10], // OUT endpoint
        ] {
            assert_eq!(hid_endpoints(bad), [None, None]);
        }
    }

    #[test]
    fn keyboard_reports_become_scancodes_and_repeat() {
        let mut keyboard = BootKeyboard::default();
        let mut out = [0u8; 16];
        let mut n = 0;
        let mut emit = |b| {
            out[n] = b;
            n += 1;
        };
        keyboard.report(&[2, 0, 4, 0, 0, 0, 0, 0], 0, &mut emit);
        keyboard.tick(499, &mut emit);
        keyboard.tick(500, &mut emit);
        keyboard.release(&mut emit);
        assert_eq!(&out[..n], &[0x2a, 0x1e, 0x1e, 0xaa, 0x9e]);
        assert_eq!(mouse_report(&[1, 2, 3]), Some((1, 2, -3, 0)));
        assert_eq!(mouse_report(&[1]), None);
    }
}
