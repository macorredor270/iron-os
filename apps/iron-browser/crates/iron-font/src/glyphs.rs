//! Glyph outlines of IRON Sans, an original monoline geometric design.
//!
//! Units: 1000 per em, baseline at y = 0, y up. x-height 520, cap height and
//! figures 700, ascenders 740, descenders -210. Each glyph is a string of
//! stroke commands (all numbers in font units, angles in degrees, counter-
//! clockwise from the +x axis; an arc goes from `a0` to `a1`, so `a1 < a0`
//! runs clockwise):
//!
//! - `M x y` move, `L x y` line to;
//! - `A cx cy rx ry a0 a1` elliptical arc (the pen ends at its end point);
//! - `E cx cy rx ry` whole ellipse; `D x y` round dot.
//!
//! Accented letters are composed from a base letter and a mark ([`MARKS`]);
//! `¿` and `¡` are `?` and `!` turned around.

use crate::math;
use crate::symbols::{ACCENTED, ALIASES, SCRIPTS, SYMBOLS};
use alloc::vec::Vec;

#[derive(Clone, Copy)]
pub struct Glyph {
    pub advance: u16,
    pub path: &'static str,
}

pub const FALLBACK_ADVANCE: f32 = 600.0;
const FALLBACK_PATH: &str = "M 90 0 L 90 700 L 510 700 L 510 0 L 90 0";

pub(crate) const fn g(advance: u16, path: &'static str) -> Glyph {
    Glyph { advance, path }
}

/// Printable ASCII, from `' '` (0x20) to `'~'` (0x7e).
static ASCII: [Glyph; 95] = [
    g(260, ""),                                        // space
    g(220, "M 110 700 L 110 210 D 110 0"),             // !
    g(340, "M 110 700 L 110 520 M 230 700 L 230 520"), // "
    g(
        620,
        "M 240 700 L 180 0 M 460 700 L 400 0 M 90 470 L 550 470 M 70 230 L 530 230",
    ), // #
    g(
        620,
        "A 310 530 200 160 25 270 A 310 180 220 180 90 -155 M 310 820 L 310 -120",
    ), // $
    g(660, "E 170 560 110 135 E 490 140 110 135 M 540 700 L 120 0"), // %
    g(
        680,
        "M 620 0 L 210 470 A 310 575 125 125 220 -25 L 140 250 A 300 190 190 190 160 345 L 610 360",
    ), // &
    g(200, "M 100 700 L 100 520"),                     // '
    g(320, "A 330 260 220 500 128 232"),               // (
    g(320, "A -10 260 220 500 52 -52"),                // )
    g(
        520,
        "M 260 700 L 260 420 M 140 630 L 380 490 M 140 490 L 380 630",
    ), // *
    g(620, "M 310 90 L 310 510 M 100 300 L 520 300"),  // +
    g(220, "M 120 30 L 70 -130"),                      // ,
    g(400, "M 80 280 L 320 280"),                      // -
    g(220, "D 110 0"),                                 // .
    g(460, "M 410 760 L 50 -160"),                     // /
    g(600, "E 300 350 220 360"),                       // 0
    g(600, "M 140 550 L 340 700 L 340 0"),             // 1
    g(600, "A 300 500 200 200 160 -40 L 100 0 L 520 0"), // 2
    g(600, "A 290 535 190 165 155 -90 A 290 190 220 190 90 -155"), // 3
    g(600, "M 420 0 L 420 700 L 60 210 L 560 210"),    // 4
    g(
        600,
        "M 500 700 L 160 700 L 125 395 A 310 235 215 240 138 -150",
    ), // 5
    g(600, "E 300 235 210 235 M 92 250 A 410 250 318 455 180 103"), // 6
    g(600, "M 70 700 L 530 700 L 220 0"),              // 7
    g(600, "E 300 530 180 170 E 300 190 220 190"),     // 8
    g(600, "E 300 465 210 235 M 508 450 A 190 450 318 455 0 -77"), // 9
    g(220, "D 110 470 D 110 0"),                       // :
    g(220, "D 110 470 M 120 30 L 70 -130"),            // ;
    g(620, "M 510 520 L 110 300 L 510 80"),            // <
    g(620, "M 100 390 L 520 390 M 100 210 L 520 210"), // =
    g(620, "M 110 520 L 510 300 L 110 80"),            // >
    g(520, "A 280 525 195 175 160 -60 L 280 250 D 280 0"), // ?
    g(
        840,
        "E 430 290 150 170 M 580 460 L 580 200 A 670 200 90 110 180 360 L 760 300 A 430 300 330 400 0 300",
    ), // @
    g(690, "M 40 0 L 345 700 L 650 0 M 155 240 L 535 240"), // A
    g(
        620,
        "M 100 0 L 100 700 L 330 700 A 330 535 165 165 90 -90 L 100 370 M 330 370 A 345 185 185 185 90 -90 L 100 0",
    ), // B
    g(700, "A 390 350 310 360 42 318"),                // C
    g(
        710,
        "M 100 0 L 100 700 L 300 700 A 300 350 320 350 90 -90 L 100 0",
    ), // D
    g(
        590,
        "M 520 700 L 100 700 L 100 0 L 520 0 M 100 360 L 450 360",
    ), // E
    g(560, "M 520 700 L 100 700 L 100 0 M 100 360 L 450 360"), // F
    g(
        760,
        "A 390 350 310 360 42 360 L 700 330 M 460 340 L 700 340 M 700 340 L 700 80",
    ), // G
    g(
        720,
        "M 100 0 L 100 700 M 620 0 L 620 700 M 100 360 L 620 360",
    ), // H
    g(220, "M 110 0 L 110 700"),                       // I
    g(520, "M 420 700 L 420 210 A 230 210 190 210 0 -180"), // J
    g(
        630,
        "M 100 0 L 100 700 M 590 700 L 100 250 M 270 410 L 610 0",
    ), // K
    g(530, "M 100 700 L 100 0 L 500 0"),               // L
    g(860, "M 90 0 L 90 700 L 430 110 L 770 700 L 770 0"), // M
    g(730, "M 100 0 L 100 700 L 630 0 L 630 700"),     // N
    g(780, "E 390 350 320 360"),                       // O
    g(
        600,
        "M 100 0 L 100 700 L 340 700 A 340 520 185 180 90 -90 L 100 340",
    ), // P
    g(780, "E 390 350 320 360 M 480 150 L 700 -60"),   // Q
    g(
        630,
        "M 100 0 L 100 700 L 340 700 A 340 520 185 180 90 -90 L 100 340 M 330 340 L 600 0",
    ), // R
    g(640, "A 320 530 220 170 25 270 A 320 180 240 180 90 -155"), // S
    g(640, "M 40 700 L 600 700 M 320 700 L 320 0"),    // T
    g(
        720,
        "M 100 700 L 100 260 A 360 260 260 260 180 360 L 620 700",
    ), // U
    g(660, "M 40 700 L 330 0 L 620 700"),              // V
    g(940, "M 40 700 L 250 0 L 470 600 L 690 0 L 900 700"), // W
    g(650, "M 60 700 L 590 0 M 590 700 L 60 0"),       // X
    g(640, "M 40 700 L 320 340 L 600 700 M 320 340 L 320 0"), // Y
    g(640, "M 70 700 L 560 700 L 70 0 L 580 0"),       // Z
    g(320, "M 280 760 L 110 760 L 110 -200 L 280 -200"), // [
    g(460, "M 50 760 L 410 -160"),                     // \
    g(320, "M 40 760 L 210 760 L 210 -200 L 40 -200"), // ]
    g(600, "M 120 450 L 300 700 L 480 450"),           // ^
    g(520, "M 0 -110 L 520 -110"),                     // _
    g(300, "M 100 720 L 190 600"),                     // `
    g(600, "E 280 260 220 265 M 500 520 L 500 0"),     // a
    g(600, "M 90 740 L 90 0 E 315 260 220 265"),       // b
    g(560, "A 300 260 230 265 42 318"),                // c
    g(600, "E 280 260 220 265 M 500 740 L 500 0"),     // d
    g(580, "M 70 270 L 525 270 A 300 260 228 265 0 318"), // e
    g(
        380,
        "M 190 0 L 190 560 A 330 560 140 160 180 45 M 50 500 L 360 500",
    ), // f
    g(
        600,
        "E 280 260 220 265 M 500 520 L 500 -40 A 280 -40 220 170 0 -165",
    ), // g
    g(
        600,
        "M 90 740 L 90 0 M 90 300 A 300 300 210 220 180 0 L 510 0",
    ), // h
    g(200, "M 100 520 L 100 0 D 100 690"),             // i
    g(260, "M 160 520 L 160 -80 A 50 -80 110 130 0 -100 D 160 690"), // j
    g(520, "M 90 740 L 90 0 M 470 520 L 90 190 M 230 310 L 490 0"), // k
    g(200, "M 100 740 L 100 0"),                       // l
    g(
        820,
        "M 90 520 L 90 0 M 90 330 A 245 330 155 190 180 0 L 400 0 M 400 330 A 555 330 155 190 180 0 L 710 0",
    ), // m
    g(
        600,
        "M 90 520 L 90 0 M 90 300 A 300 300 210 220 180 0 L 510 0",
    ), // n
    g(600, "E 300 260 230 265"),                       // o
    g(600, "M 90 520 L 90 -210 E 315 260 220 265"),    // p
    g(600, "E 280 260 220 265 M 500 520 L 500 -210"),  // q
    g(400, "M 90 520 L 90 0 M 90 300 A 300 300 210 220 180 70"), // r
    g(540, "A 280 395 185 125 25 270 A 280 135 200 135 90 -160"), // s
    g(
        390,
        "M 170 690 L 170 130 A 300 130 130 125 180 290 M 40 520 L 370 520",
    ), // t
    g(
        600,
        "M 90 520 L 90 220 A 300 220 210 220 180 360 M 510 520 L 510 0",
    ), // u
    g(560, "M 50 520 L 280 0 L 510 520"),              // v
    g(780, "M 40 520 L 215 0 L 390 520 L 565 0 L 740 520"), // w
    g(550, "M 70 520 L 480 0 M 480 520 L 70 0"),       // x
    g(560, "M 50 520 L 280 0 M 510 520 L 200 -210"),   // y
    g(540, "M 70 520 L 470 520 L 70 0 L 480 0"),       // z
    g(
        360,
        "M 300 760 L 200 760 L 200 330 L 100 280 L 200 230 L 200 -200 L 300 -200",
    ), // {
    g(240, "M 120 780 L 120 -220"),                    // |
    g(
        360,
        "M 60 760 L 160 760 L 160 330 L 260 280 L 160 230 L 160 -200 L 60 -200",
    ), // }
    g(
        620,
        "M 90 270 A 200 270 110 90 180 0 A 420 270 110 90 180 360",
    ), // ~
];

/// Other single glyphs (not composed).
static EXTRA: [(char, Glyph); 23] = [
    ('\u{a0}', g(260, "")),
    ('ı', g(200, "M 100 520 L 100 0")),
    ('·', g(220, "D 110 300")),
    ('•', g(420, "E 210 300 45 45 E 210 300 15 15")),
    ('°', g(320, "E 160 600 90 90")),
    ('–', g(520, "M 40 280 L 480 280")),
    ('—', g(1000, "M 40 280 L 960 280")),
    ('…', g(820, "D 140 0 D 410 0 D 680 0")),
    ('‘', g(220, "M 120 540 L 160 700")),
    ('’', g(220, "M 100 700 L 60 540")),
    ('“', g(360, "M 120 540 L 160 700 M 240 540 L 280 700")),
    ('”', g(360, "M 120 700 L 80 540 M 240 700 L 200 540")),
    (
        '«',
        g(
            520,
            "M 260 480 L 80 280 L 260 80 M 460 480 L 280 280 L 460 80",
        ),
    ),
    (
        '»',
        g(
            520,
            "M 60 480 L 240 280 L 60 80 M 260 480 L 440 280 L 260 80",
        ),
    ),
    ('×', g(620, "M 130 120 L 490 480 M 490 120 L 130 480")),
    ('✓', g(680, "M 90 300 L 260 110 L 600 560")),
    ('÷', g(620, "M 100 300 L 520 300 D 310 500 D 310 100")),
    (
        '€',
        g(
            680,
            "A 400 350 290 360 42 318 M 40 420 L 420 420 M 40 270 L 400 270",
        ),
    ),
    ('©', g(860, "E 430 350 380 380 A 440 350 160 175 42 318")),
    (
        '®',
        g(
            860,
            "E 430 350 380 380 M 330 170 L 330 530 L 450 530 A 450 445 90 85 90 -90 L 330 360 M 440 360 L 540 170",
        ),
    ),
    (
        '£',
        g(
            620,
            "M 520 0 L 90 0 A 230 0 110 120 0 90 L 230 500 A 380 500 150 170 180 20 M 70 330 L 420 330",
        ),
    ),
    ('ª', g(380, "E 180 560 110 120 M 290 680 L 290 440")),
    ('º', g(380, "E 190 560 115 120")),
];

/// Marks for composed letters, centred on x = 0 over a lowercase letter.
pub static MARKS: [(char, &str); 14] = [
    ('ˇ', "M -110 730 L 0 610 L 110 730"),
    ('˘', "A 0 720 110 100 180 360"),
    ('¯', "M -110 660 L 110 660"),
    ('˙', "D 0 680"),
    ('˝', "M -110 590 L -20 740 M 40 590 L 130 740"),
    ('˛', "A 30 -90 70 90 100 300"),
    (',', "M 20 -80 L -30 -200"),
    ('´', "M -50 600 L 70 740"),
    ('`', "M 50 600 L -70 740"),
    ('^', "M -120 600 L 0 730 L 120 600"),
    ('¨', "D -120 660 D 120 660"),
    (
        '~',
        "M -150 640 A -75 640 75 55 180 0 A 75 640 75 55 180 360",
    ),
    ('°', "E 0 690 75 75"),
    ('¸', "M 0 0 L 40 -90 L -40 -180"),
];

/// Accented letters: (letter, base, mark).
static COMPOSED: [(char, char, char); 50] = [
    ('á', 'a', '´'),
    ('à', 'a', '`'),
    ('â', 'a', '^'),
    ('ä', 'a', '¨'),
    ('ã', 'a', '~'),
    ('å', 'a', '°'),
    ('é', 'e', '´'),
    ('è', 'e', '`'),
    ('ê', 'e', '^'),
    ('ë', 'e', '¨'),
    ('í', 'ı', '´'),
    ('ì', 'ı', '`'),
    ('î', 'ı', '^'),
    ('ï', 'ı', '¨'),
    ('ó', 'o', '´'),
    ('ò', 'o', '`'),
    ('ô', 'o', '^'),
    ('ö', 'o', '¨'),
    ('õ', 'o', '~'),
    ('ú', 'u', '´'),
    ('ù', 'u', '`'),
    ('û', 'u', '^'),
    ('ü', 'u', '¨'),
    ('ñ', 'n', '~'),
    ('ç', 'c', '¸'),
    ('ý', 'y', '´'),
    ('ÿ', 'y', '¨'),
    ('Á', 'A', '´'),
    ('À', 'A', '`'),
    ('Â', 'A', '^'),
    ('Ä', 'A', '¨'),
    ('Ã', 'A', '~'),
    ('Å', 'A', '°'),
    ('É', 'E', '´'),
    ('È', 'E', '`'),
    ('Ê', 'E', '^'),
    ('Ë', 'E', '¨'),
    ('Í', 'I', '´'),
    ('Ì', 'I', '`'),
    ('Î', 'I', '^'),
    ('Ï', 'I', '¨'),
    ('Ó', 'O', '´'),
    ('Ò', 'O', '`'),
    ('Ô', 'O', '^'),
    ('Ö', 'O', '¨'),
    ('Õ', 'O', '~'),
    ('Ú', 'U', '´'),
    ('Ü', 'U', '¨'),
    ('Ñ', 'N', '~'),
    ('Ç', 'C', '¸'),
];

/// Joiners, variation selectors and skin tones change the character before
/// them; drawn without them, they take no room.
fn invisible(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{fe00}'..='\u{fe0f}')
        || matches!(c, '\u{feff}' | '\u{1f3fb}'..='\u{1f3ff}')
}

fn find<T: Copy>(table: &'static [T], c: char, key: impl Fn(&T) -> char) -> Option<&'static T> {
    let at = table.binary_search_by_key(&c, key).ok()?;
    table.get(at)
}

/// The glyph drawn for `c` (for a composed letter, its base).
pub fn lookup(c: char) -> Option<&'static Glyph> {
    match c {
        ' '..='~' => Some(&ASCII[c as usize - 0x20]),
        '¿' => lookup('?'),
        '¡' => lookup('!'),
        _ => EXTRA
            .iter()
            .find(|(k, _)| *k == c)
            .map(|(_, glyph)| glyph)
            .or_else(|| find(&SYMBOLS, c, |s| s.0).map(|s| &s.1))
            .or_else(|| find(&ALIASES, c, |a| a.0).and_then(|a| lookup(a.1)))
            .or_else(|| composition(c).and_then(|(base, _)| lookup(base))),
    }
}

/// Size of a super- or subscript next to its full-size form.
const SCRIPT_SCALE: f32 = 0.6;

/// Advance width of `c` in font units, and whether it takes any room.
pub fn advance(c: char) -> Option<f32> {
    if invisible(c) {
        return None;
    }
    if let Some(&(_, base, _)) = find(&SCRIPTS, c, |s| s.0) {
        return advance(base).map(|a| a * SCRIPT_SCALE);
    }
    Some(lookup(c).map_or(FALLBACK_ADVANCE, |g| f32::from(g.advance)))
}

fn composition(c: char) -> Option<(char, char)> {
    COMPOSED
        .iter()
        .find(|(k, _, _)| *k == c)
        .or_else(|| find(&ACCENTED, c, |a| a.0))
        .map(|&(_, base, mark)| (base, mark))
}

/// Emits the stroke segments of `c` as `(x0, y0, x1, y1)` in font units.
pub fn strokes(c: char, emit: &mut dyn FnMut(f32, f32, f32, f32)) {
    if c.is_whitespace() || c == '\u{a0}' || invisible(c) {
        return;
    }
    if let Some(&(_, base, height)) = find(&SCRIPTS, c, |s| s.0) {
        let (k, up) = (SCRIPT_SCALE, f32::from(height));
        strokes(base, &mut |x0, y0, x1, y1| {
            emit(x0 * k, y0 * k + up, x1 * k, y1 * k + up)
        });
        return;
    }
    if let Some(&(_, same)) = find(&ALIASES, c, |a| a.0) {
        return strokes(same, emit);
    }
    if let Some((base, mark)) = composition(c) {
        strokes(base, emit);
        let advance = lookup(base).map_or(FALLBACK_ADVANCE, |g| f32::from(g.advance));
        // Over a capital the mark sits higher; the cedilla stays below.
        let tall = base.is_uppercase() || matches!(base, 'b' | 'd' | 'h' | 'l' | 't');
        let lift = if tall && !matches!(mark, '¸' | '˛' | ',') {
            170.0
        } else {
            0.0
        };
        let dx = match base {
            'ı' | 'I' => advance / 2.0,
            _ => advance / 2.0,
        };
        let path = MARKS
            .iter()
            .find(|(m, _)| *m == mark)
            .map_or("", |(_, p)| p);
        trace(path, &mut |x0, y0, x1, y1| {
            emit(x0 + dx, y0 + lift, x1 + dx, y1 + lift)
        });
        return;
    }
    if matches!(c, '¿' | '¡') {
        // Turn `?`/`!` around their centre at mid x-height.
        let source = if c == '¿' { '?' } else { '!' };
        let glyph = &ASCII[source as usize - 0x20];
        let width = f32::from(glyph.advance);
        trace(glyph.path, &mut |x0, y0, x1, y1| {
            emit(width - x0, 500.0 - y0, width - x1, 500.0 - y1)
        });
        return;
    }
    match lookup(c) {
        Some(glyph) => trace(glyph.path, emit),
        None => trace(FALLBACK_PATH, emit),
    }
}

/// Turns one path string into line segments.
fn trace(path: &str, emit: &mut dyn FnMut(f32, f32, f32, f32)) {
    let mut tokens = path.split_ascii_whitespace();
    let mut number = || {
        tokens
            .next()
            .and_then(|t| t.parse::<f32>().ok())
            .unwrap_or(0.0)
    };
    // `number` borrows `tokens`, so commands are read through a second
    // iterator over the same string.
    let ops = path
        .split_ascii_whitespace()
        .filter(|t| t.len() == 1 && t.as_bytes()[0].is_ascii_alphabetic());
    let mut pen: Option<(f32, f32)> = None;
    // The outline since the last `M`, for `Z` to fill.
    let mut outline: Vec<(f32, f32)> = Vec::new();
    for op in ops {
        // Skip the command letter in the number stream.
        let _ = number();
        match op {
            "M" => {
                let to = (number(), number());
                outline.clear();
                outline.push(to);
                pen = Some(to);
            }
            "L" => {
                let (x, y) = (number(), number());
                if let Some((px, py)) = pen {
                    emit(px, py, x, y);
                }
                outline.push((x, y));
                pen = Some((x, y));
            }
            "D" => {
                let (x, y) = (number(), number());
                // A short cross widens the round end into a dot.
                emit(x - 14.0, y, x + 14.0, y);
                emit(x, y - 14.0, x, y + 14.0);
            }
            "A" | "E" => {
                let (cx, cy, rx, ry) = (number(), number(), number(), number());
                let (a0, a1) = if op == "E" {
                    (0.0, 360.0)
                } else {
                    (number(), number())
                };
                let span = a1 - a0;
                let steps = ((span.abs() / 7.5) as usize).max(4);
                let point = |degrees: f32| {
                    let r = degrees * math::PI / 180.0;
                    (cx + rx * math::cos(r), cy + ry * math::sin(r))
                };
                let mut previous = point(a0);
                if op == "E" {
                    outline.clear();
                }
                outline.push(previous);
                for i in 1..=steps {
                    let next = point(a0 + span * i as f32 / steps as f32);
                    emit(previous.0, previous.1, next.0, next.1);
                    outline.push(next);
                    previous = next;
                }
                pen = Some(previous);
            }
            "Z" => hatch(&outline, emit),
            _ => {}
        }
    }
}

/// Fills a polygon with rows of strokes close enough to touch.
fn hatch(outline: &[(f32, f32)], emit: &mut dyn FnMut(f32, f32, f32, f32)) {
    let low = outline.iter().fold(f32::MAX, |m, p| m.min(p.1));
    let high = outline.iter().fold(f32::MIN, |m, p| m.max(p.1));
    let mut y = low + 1.0;
    let mut cuts = Vec::new();
    while y < high {
        cuts.clear();
        for (i, &(x0, y0)) in outline.iter().enumerate() {
            let (x1, y1) = outline[(i + 1) % outline.len()];
            if (y0 <= y) != (y1 <= y) {
                cuts.push(x0 + (x1 - x0) * (y - y0) / (y1 - y0));
            }
        }
        cuts.sort_by(f32::total_cmp);
        for &[from, to] in cuts.as_chunks::<2>().0 {
            emit(from, y, to, y);
        }
        y += 45.0;
    }
}
