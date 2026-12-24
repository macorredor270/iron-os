//! The fonts a page brings (`@font-face`) and which of them draws each run
//! of text.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::webfont::Font;
use crate::{Coverage, LineMetrics, UNITS, math};

/// One `@font-face`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Face {
    /// In lower case, as in [`FontBook::choose`].
    pub family: String,
    /// Where to get it, best first.
    pub sources: Vec<String>,
    pub weights: (u16, u16),
    pub italic: bool,
    /// `unicode-range`; empty for every character.
    pub ranges: Vec<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Declared,
    Failed,
    Loaded(Font),
}

type Choice = (Rc<[String]>, u16, bool, Option<Rc<FontSet>>);

/// The faces of a page.
#[derive(Debug, Default)]
pub struct FontBook {
    faces: Vec<(Face, State)>,
    /// What [`FontBook::choose`] answered since the last change.
    chosen: RefCell<Vec<Choice>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Member {
    font: Font,
    ranges: Vec<(u32, u32)>,
    /// Drawn bolder or slanted, as the family has no such face.
    thicken: bool,
    slant: bool,
}

/// The fonts for one text style, best first. What none of them has is drawn
/// in IRON Sans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontSet {
    /// Tells sets apart in glyph caches; never 0.
    pub id: u32,
    members: Vec<Member>,
    bold: bool,
    italic: bool,
    /// What no font has is drawn in fixed-width IRON Sans.
    mono: bool,
}

/// Families that stand for a font of the system.
const GENERIC: [&str; 7] = [
    "sans-serif",
    "serif",
    "monospace",
    "ui-monospace",
    "system-ui",
    "cursive",
    "ui-sans-serif",
];

/// How badly a range of weights serves `wanted`; 0 when it has it.
fn misfit((low, high): (u16, u16), wanted: u16) -> u16 {
    if (low..=high).contains(&wanted) {
        return 0;
    }
    let (away, below) = match wanted < low {
        true => (low - wanted, false),
        false => (wanted - high, true),
    };
    // The side to look at first: heavier for bold text, lighter for light
    // text, and up to 500 for regular text.
    let first = match wanted {
        400..=500 => below || low <= 500,
        w => below == (w < 400),
    };
    if first { away } else { away + 1000 }
}

fn covers(ranges: &[(u32, u32)], c: char) -> bool {
    let c = u32::from(c);
    ranges.is_empty() || ranges.iter().any(|&(from, to)| (from..=to).contains(&c))
}

impl FontBook {
    pub fn new(faces: Vec<Face>) -> Self {
        Self {
            faces: faces.into_iter().map(|f| (f, State::Declared)).collect(),
            chosen: RefCell::default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }

    /// The faces of `family` nearest to `weight` and `italic`: more than one
    /// when they share the characters among them.
    fn nearest(&self, family: &str, weight: u16, italic: bool) -> impl Iterator<Item = usize> {
        let rank = |f: &Face| (f.italic != italic, misfit(f.weights, weight));
        let of_family = |(_, (f, state)): &(usize, &(Face, State))| {
            f.family == family && *state != State::Failed
        };
        let faces = self.faces.iter().enumerate();
        let best = faces
            .clone()
            .filter(of_family)
            .map(|(_, (f, _))| rank(f))
            .min();
        faces
            .filter(of_family)
            .filter(|(_, (f, _))| Some(rank(f)) == best)
            .map(|(i, _)| i)
            // Of two for the same characters the last one counts.
            .rev()
            .collect::<Vec<_>>()
            .into_iter()
    }

    /// The faces still to be downloaded to show `text` in `families`.
    pub fn missing(
        &self,
        families: &[String],
        weight: u16,
        italic: bool,
        text: &[char],
    ) -> Vec<usize> {
        let mut out = Vec::new();
        for family in families {
            if GENERIC.contains(&family.as_str()) {
                break;
            }
            let mut known = false;
            for i in self.nearest(family, weight, italic) {
                known = true;
                let (face, state) = &self.faces[i];
                if *state == State::Declared && text.iter().any(|&c| covers(&face.ranges, c)) {
                    out.push(i);
                }
            }
            // shortcut: the families after the first one that exists are not
            // downloaded for the characters it lacks.
            if known {
                break;
            }
        }
        out
    }

    pub fn face(&self, index: usize) -> &Face {
        &self.faces[index].0
    }

    /// The download of a face ended, well or not.
    pub fn loaded(&mut self, index: usize, font: Option<Font>) {
        self.faces[index].1 = font.map_or(State::Failed, State::Loaded);
        self.chosen.get_mut().clear();
    }

    /// What draws text in `families` (lower case, best first); `None` for
    /// plain IRON Sans.
    pub fn choose(
        &self,
        families: &Rc<[String]>,
        weight: u16,
        italic: bool,
    ) -> Option<Rc<FontSet>> {
        static NEXT_ID: AtomicU32 = AtomicU32::new(1);
        let generic = families.iter().find(|f| GENERIC.contains(&f.as_str()));
        let mono = generic.is_some_and(|f| f.ends_with("monospace"));
        if self.faces.is_empty() && !italic && !mono {
            return None;
        }
        let same = |(f, w, i, _): &&Choice| {
            *w == weight && *i == italic && (Rc::ptr_eq(f, families) || f == families)
        };
        if let Some((_, _, _, set)) = self.chosen.borrow().iter().find(same) {
            return set.clone();
        }
        let mut members = Vec::new();
        for family in families.iter() {
            if GENERIC.contains(&family.as_str()) {
                break;
            }
            for i in self.nearest(family, weight, italic) {
                let (face, State::Loaded(font)) = &self.faces[i] else {
                    continue;
                };
                members.push(Member {
                    font: font.at_weight(weight),
                    ranges: face.ranges.clone(),
                    thicken: weight >= 600 && face.weights.1 < 600,
                    slant: italic && !face.italic,
                });
            }
        }
        let set = (italic || mono || !members.is_empty()).then(|| {
            Rc::new(FontSet {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed).max(1),
                members,
                bold: weight >= 600,
                italic,
                mono,
            })
        });
        let mut chosen = self.chosen.borrow_mut();
        chosen.push((Rc::clone(families), weight, italic, set.clone()));
        set
    }
}

impl FontSet {
    /// Fixed-width IRON Sans, for text outside pages.
    pub const MONO: FontSet = FontSet {
        id: u32::MAX,
        members: Vec::new(),
        bold: false,
        italic: false,
        mono: true,
    };

    fn member(&self, c: char) -> Option<&Member> {
        self.members
            .iter()
            .find(|m| covers(&m.ranges, c) && m.font.has(c))
    }

    /// Metrics of the line: those of the first font.
    pub fn line_metrics(&self, px: i32) -> LineMetrics {
        match self.members.first() {
            Some(m) => m.font.line_metrics(px),
            None => crate::line_metrics(px),
        }
    }

    /// The ink of `c`.
    pub fn glyph(&self, c: char, px: i32) -> Option<Coverage> {
        let (ink, thicken, slant) = match self.member(c) {
            Some(m) => (m.font.rasterize(c, px)?, m.thicken, m.slant),
            None => {
                let ink = crate::draw(c.encode_utf8(&mut [0; 4]), px, self.bold, self.mono)?;
                (ink, false, self.italic)
            }
        };
        let ink = if thicken { thickened(&ink, px) } else { ink };
        Some(if slant { slanted(&ink) } else { ink })
    }
}

/// The ink drawn over itself, moved right by a fraction of the size.
fn thickened(ink: &Coverage, px: i32) -> Coverage {
    let by = (px as f32 / 28.0).max(0.4);
    let (whole, part) = (by as usize, ((by - by as usize as f32) * 256.0) as u32);
    let width = ink.width + whole + 1;
    let mut alpha = alloc::vec![0; width * ink.height];
    for y in 0..ink.height {
        for x in 0..width {
            let at = |back: usize| match x.checked_sub(back) {
                Some(x) if x < ink.width => u32::from(ink.at(x, y)),
                _ => 0,
            };
            let full = (0..=whole).map(at).max().unwrap_or(0);
            let edge = (at(whole + 1) * part) >> 8;
            alpha[y * width + x] = full.max(edge) as u8;
        }
    }
    Coverage {
        width,
        alpha,
        ..*ink
    }
}

/// The ink leaning right by about 12 degrees around the baseline.
fn slanted(ink: &Coverage) -> Coverage {
    // In 256ths of a pixel, for the row `y` of the ink.
    let shift = |y: usize| -(ink.y + y as i32) * 54 - 27;
    let (top, bottom) = (shift(0), shift(ink.height.saturating_sub(1)));
    let left = bottom.min(top) >> 8;
    let width = ink.width + ((top.max(bottom) >> 8) - left + 1) as usize;
    let mut alpha = alloc::vec![0; width * ink.height];
    for y in 0..ink.height {
        let shift = shift(y) - (left << 8);
        let (whole, part) = ((shift >> 8) as usize, (shift & 255) as u32);
        for x in 0..ink.width {
            let a = u32::from(ink.at(x, y));
            let row = y * width + x + whole;
            alpha[row] += ((a * (256 - part)) >> 8) as u8;
            alpha[row + 1] += ((a * part) >> 8) as u8;
        }
    }
    Coverage {
        x: ink.x + left,
        width,
        alpha,
        ..*ink
    }
}

/// How one run of text is set.
#[derive(Clone, Copy)]
pub struct Run<'a> {
    pub font: Option<&'a FontSet>,
    pub px: i32,
    pub bold: bool,
    /// `letter-spacing`, in thousandths of a pixel.
    pub spacing: i32,
}

impl Run<'_> {
    /// Passes each character of `text` to `emit` with where its pen is, in
    /// pixels from the start, and returns where the pen ends.
    pub fn set(&self, text: &str, mut emit: impl FnMut(char, f32)) -> f32 {
        let px = self.px.max(1) as f32;
        let spacing = self.spacing as f32 / 1000.0;
        let (mut pen, mut before) = (0.0, None::<(char, &Member)>);
        for c in text.chars() {
            let member = self.font.and_then(|f| f.member(c));
            if let (Some(m), Some((last, of))) = (member, before)
                && core::ptr::eq(m, of)
            {
                pen += m.font.kerning(last, c, px);
            }
            emit(c, pen);
            pen += spacing
                + match member {
                    Some(m) => m.font.advance(c, px),
                    None if self.font.is_some_and(|f| f.mono) => crate::MONO_ADVANCE * px / UNITS,
                    None => crate::advance(c, self.bold) * px / UNITS,
                };
            before = member.map(|m| (c, m));
        }
        pen
    }

    /// Width of `text` in whole pixels.
    pub fn width(&self, text: &str) -> i32 {
        math::floor(self.set(text, |_, _| {}) + 0.5) as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_are_looked_for_on_the_right_side() {
        let best = |wanted| {
            let have = [(300, 300), (400, 400), (700, 700)];
            have.into_iter()
                .min_by_key(|&w| misfit(w, wanted))
                .unwrap()
                .0
        };
        assert_eq!(
            [500, 600, 350, 100, 900].map(best),
            [400, 700, 300, 300, 700]
        );
    }

    #[test]
    fn code_is_set_in_equal_cells() {
        let families: Rc<[String]> = Rc::from([String::from("menlo"), String::from("monospace")]);
        let set = FontBook::default().choose(&families, 400, false).unwrap();
        let run = Run {
            font: Some(&set),
            px: 20,
            bold: false,
            spacing: 0,
        };
        assert_eq!([run.width("iiii"), run.width("WWWW")], [48, 48]);
        let ink = set.glyph('W', 20).unwrap();
        // The bitmap has a blank margin: look at what is painted.
        let painted = |x: &usize| (0..ink.height).any(|y| ink.at(*x, y) > 0);
        let first = (0..ink.width).find(painted).unwrap() as i32 + ink.x;
        let last = (0..ink.width).rfind(painted).unwrap() as i32 + ink.x;
        assert!(first >= -1 && last < 14, "{first}..{last}");
    }

    #[test]
    fn slanting_keeps_the_ink() {
        let ink = Coverage {
            x: 0,
            y: -10,
            width: 1,
            height: 12,
            alpha: alloc::vec![200; 12],
        };
        let out = slanted(&ink);
        assert_eq!((out.height, out.x), (12, -1));
        let sum: u32 = out.alpha.iter().map(|&a| u32::from(a)).sum();
        assert!((2350..=2400).contains(&sum));
    }
}
