//! `background-*` and `mask-*` layers, and gradients. A style keeps a hash of
//! each address; [`crate::StyleMap::image_urls`] maps the hashes back.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use crate::color::{Color, parse_color};
use crate::style::ComputedStyle;
use crate::syntax::{call, find_top, hash, split_outside, url, words};
use crate::values::{Length, parse_length, parse_number};

/// Image layers kept per box; further ones are dropped.
const MAX_LAYERS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundSize {
    /// Width and height; `auto` keeps the image's ratio.
    Lengths([Length; 2]),
    Cover,
    Contain,
}

const AUTO_SIZE: BackgroundSize = BackgroundSize::Lengths([Length::Auto; 2]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundImage {
    None,
    /// Key into [`crate::StyleMap::image_urls`].
    Url(u32),
    Gradient(Gradient),
}

/// The lists of `background-image`, `-size`, `-position` and `-repeat`; the
/// last three repeat themselves to cover every image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layers {
    images: Vec<BackgroundImage>,
    sizes: Vec<BackgroundSize>,
    positions: Vec<[Length; 2]>,
    repeats: Vec<[bool; 2]>,
    /// Which layers stop at the padding box (`padding-box` in the shorthand).
    padded: Vec<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundLayer {
    pub image: BackgroundImage,
    pub size: BackgroundSize,
    pub position: [Length; 2],
    pub repeat: [bool; 2],
    pub padded: bool,
}

impl Layers {
    fn initial() -> Rc<Self> {
        Rc::new(Layers {
            images: Vec::new(),
            sizes: alloc::vec![AUTO_SIZE],
            positions: alloc::vec![[Length::Percent(0); 2]],
            repeats: alloc::vec![[true; 2]],
            padded: Vec::new(),
        })
    }

    /// Positions and sizes on their way from `a` to `b`; the images of the
    /// nearer one.
    pub(crate) fn mix(
        a: &Layers,
        b: &Layers,
        t: i64,
        length: fn(Length, Length, i64) -> Length,
    ) -> Layers {
        let pair = |a: &[Length; 2], b: &[Length; 2]| [0, 1].map(|i| length(a[i], b[i], t));
        let mut out = if t < 500 { a.clone() } else { b.clone() };
        let count = a.positions.len().max(b.positions.len());
        out.positions = (0..count)
            .map(|i| {
                let of = |l: &Layers| l.positions[i % l.positions.len()];
                pair(&of(a), &of(b))
            })
            .collect();
        let count = a.sizes.len().max(b.sizes.len());
        out.sizes = (0..count)
            .map(|i| {
                let of = |l: &Layers| l.sizes[i % l.sizes.len()];
                match (of(a), of(b)) {
                    (BackgroundSize::Lengths(a), BackgroundSize::Lengths(b)) => {
                        BackgroundSize::Lengths(pair(&a, &b))
                    }
                    (a, _) if t < 500 => a,
                    (_, b) => b,
                }
            })
            .collect();
        out
    }

    /// Topmost first, without the empty ones.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = BackgroundLayer> + '_ {
        self.images
            .iter()
            .enumerate()
            .filter(|(_, image)| **image != BackgroundImage::None)
            .map(|(i, image)| BackgroundLayer {
                image: *image,
                size: self.sizes[i % self.sizes.len()],
                position: self.positions[i % self.positions.len()],
                repeat: self.repeats[i % self.repeats.len()],
                padded: self.padded.get(i).copied().unwrap_or(false),
            })
    }
}

/// Notes the addresses in `value` by the key that styles carry.
pub(crate) fn collect_urls(value: &str, urls: &mut BTreeMap<u32, String>) {
    for layer in split_outside(value, |c| c == ',') {
        if let Some(address) = url(layer).filter(|a| !a.is_empty()) {
            urls.entry(hash(&address)).or_insert(address);
        }
    }
}

fn parse_image(text: &str, em: i32) -> Option<BackgroundImage> {
    if text.eq_ignore_ascii_case("none") {
        return Some(BackgroundImage::None);
    }
    if let Some(gradient) = parse_gradient(text, em) {
        return Some(BackgroundImage::Gradient(gradient));
    }
    // The first of an `image-set()` will do.
    url(text)
        .filter(|address| !address.is_empty())
        .map(|address| BackgroundImage::Url(hash(&address)))
}

fn parse_layer_size(text: &str, em: i32) -> Option<BackgroundSize> {
    let words = words(text);
    let first = *words.first()?;
    if first.eq_ignore_ascii_case("cover") {
        return Some(BackgroundSize::Cover);
    }
    if first.eq_ignore_ascii_case("contain") {
        return Some(BackgroundSize::Contain);
    }
    let second = match words.get(1) {
        Some(word) => parse_length(word, em, true)?,
        None => Length::Auto,
    };
    Some(BackgroundSize::Lengths([
        parse_length(first, em, true)?,
        second,
    ]))
}

fn parse_repeat(text: &str) -> Option<[bool; 2]> {
    let one = |word: &str| match word {
        "repeat" | "round" | "space" => Some(true),
        "no-repeat" => Some(false),
        _ => None,
    };
    let lower = text.to_ascii_lowercase();
    Some(match words(&lower)[..] {
        ["repeat-x"] => [true, false],
        ["repeat-y"] => [false, true],
        [a] => [one(a)?; 2],
        [a, b] => [one(a)?, one(b)?],
        _ => return None,
    })
}

/// `left`, `center top`, `right 8px bottom 25%`… as offsets of the two axes.
pub(crate) fn parse_position(value: &str, em: i32) -> Option<[Length; 2]> {
    const CENTER: Length = Length::Percent(50_000);
    let lower = value.to_ascii_lowercase();
    let words = words(&lower);
    let mut out = [None; 2];
    let mut i = 0;
    while i < words.len() {
        let side = match words[i] {
            "left" => Some((0, false)),
            "right" => Some((0, true)),
            "top" => Some((1, false)),
            "bottom" => Some((1, true)),
            _ => None,
        };
        let mut length = if words[i] == "center" {
            CENTER
        } else if let Some((_, far)) = side {
            Length::Percent(if far { 100_000 } else { 0 })
        } else {
            parse_length(words[i], em, false)?
        };
        let axis = match side {
            Some((axis, _)) => axis,
            // `center left`: the free axis is the one the other word leaves.
            None if words[i] == "center"
                && out[0].is_none()
                && matches!(words.get(i + 1), Some(&("left" | "right"))) =>
            {
                1
            }
            None => usize::from(out[0].is_some()),
        };
        // An offset after a side, when it has all four words or three.
        if let Some((_, far)) = side
            && words.len() > 2
            && let Some(offset) = words.get(i + 1).and_then(|w| parse_length(w, em, false))
        {
            length = match (far, offset) {
                (false, offset) => offset,
                (true, Length::Px(px)) => Length::Calc(-px, 100_000, i32::MIN, i32::MAX),
                (true, Length::Percent(p)) => Length::Percent(100_000 - p),
                (true, _) => return None,
            };
            i += 1;
        }
        if out[axis].replace(length).is_some() {
            return None;
        }
        i += 1;
    }
    let [x, y] = out;
    (x.is_some() || y.is_some()).then(|| [x.unwrap_or(CENTER), y.unwrap_or(CENTER)])
}

/// The colour and the layers of a `background` or `mask` shorthand.
fn parse_shorthand(value: &str, em: i32) -> Option<(Color, Rc<Layers>)> {
    let mut color = Color::TRANSPARENT;
    let mut layers = Layers::initial();
    let out = Rc::make_mut(&mut layers);
    (out.sizes, out.positions, out.repeats) = Default::default();
    for item in split_outside(value, |c| c == ',').iter().take(MAX_LAYERS) {
        let mut image = BackgroundImage::None;
        let mut size = AUTO_SIZE;
        let (mut place, mut repeat) = (String::new(), String::new());
        let slash = find_top(item, 0, b"/");
        let tail = slash.map_or("", |i| &item[i + 1..]);
        for word in words(slash.map_or(item, |i| &item[..i])) {
            shorthand_word(word, em, &mut image, &mut color, &mut place, &mut repeat)?;
        }
        let tail = words(tail);
        // One or two lengths, then the rest of the words.
        let sized = [2, 1].into_iter().find_map(|n| {
            let text = tail.get(..n)?.join(" ");
            Some((n, parse_layer_size(&text, em)?))
        });
        if let Some((n, found)) = sized {
            size = found;
            for word in &tail[n..] {
                shorthand_word(word, em, &mut image, &mut color, &mut place, &mut repeat)?;
            }
        }
        out.images.push(image);
        // A single box keyword here sets both the origin and the clip.
        let padded = words(item)
            .iter()
            .any(|w| w.eq_ignore_ascii_case("padding-box"));
        out.padded.push(padded);
        out.sizes.push(size);
        out.positions
            .push(parse_position(&place, em).unwrap_or([Length::Percent(0); 2]));
        out.repeats
            .push(parse_repeat(repeat.trim()).unwrap_or([true; 2]));
    }
    (!layers.images.is_empty()).then_some((color, layers))
}

fn shorthand_word(
    word: &str,
    em: i32,
    image: &mut BackgroundImage,
    color: &mut Color,
    place: &mut String,
    repeat: &mut String,
) -> Option<()> {
    let lower = word.to_ascii_lowercase();
    let add = |list: &mut String| {
        list.push_str(&lower);
        list.push(' ');
    };
    match lower.as_str() {
        "scroll" | "fixed" | "local" | "border-box" | "padding-box" | "content-box" | "text"
        | "none" | "luminance" | "alpha" | "match-source" | "add" | "intersect" | "exclude"
        | "subtract" => {}
        "left" | "right" | "top" | "bottom" | "center" => add(place),
        _ if parse_repeat(&lower).is_some() => add(repeat),
        _ if parse_length(&lower, em, false).is_some() => add(place),
        _ => {
            if let Some(found) = parse_color(word) {
                *color = found;
            } else {
                // An image that cannot be painted leaves the rest in place.
                match parse_image(word, em) {
                    Some(found) => *image = found,
                    None if word.ends_with(')') => {}
                    None => return None,
                }
            }
        }
    }
    Some(())
}

/// Applies `background`, `background-image`, `-size`… or their `mask` twins.
pub(crate) fn apply_layers(style: &mut ComputedStyle, name: &str, value: &str, em: i32) {
    let (mask, part) = match name.strip_prefix("mask") {
        Some(part) => (true, part),
        None => (false, name.strip_prefix("background").unwrap_or("")),
    };
    if part.is_empty() {
        if let Some((color, layers)) = parse_shorthand(value, em) {
            // `none` keeps its size, place and repeat for a later `-image`.
            let plain = Layers::initial();
            let kept = layers.iter().next().is_some()
                || layers.sizes.first() != plain.sizes.first()
                || layers.positions.first() != plain.positions.first()
                || layers.repeats.first() != plain.repeats.first();
            let layers = kept.then_some(layers);
            if mask {
                style.mask = layers;
            } else {
                style.background = color;
                style.layers = layers;
                style.clip_text = value.to_ascii_lowercase().ends_with(" text");
            }
        }
        return;
    }
    let items = split_outside(value, |c| c == ',');
    let field = if mask {
        &mut style.mask
    } else {
        &mut style.layers
    };
    let out = Rc::make_mut(field.get_or_insert_with(Layers::initial));
    let items = items.into_iter().take(MAX_LAYERS);
    match part {
        "-image" => {
            out.images = items
                .map(|item| parse_image(item, em).unwrap_or(BackgroundImage::None))
                .collect();
        }
        "-size" => {
            let list: Option<Vec<_>> = items.map(|item| parse_layer_size(item, em)).collect();
            out.sizes = list.filter(|l| !l.is_empty()).unwrap_or(out.sizes.clone());
        }
        "-position" => {
            let list: Option<Vec<_>> = items.map(|item| parse_position(item, em)).collect();
            out.positions = list
                .filter(|l| !l.is_empty())
                .unwrap_or(out.positions.clone());
        }
        "-position-x" | "-position-y" => {
            let axis = usize::from(part.ends_with('y'));
            let first = items.into_iter().next().and_then(|i| parse_position(i, em));
            if let Some(position) = first {
                // A lone length lands on the first axis.
                let at = usize::from(axis == 1 && value.trim_start().starts_with(['t', 'b']));
                for place in &mut out.positions {
                    place[axis] = position[at];
                }
            }
        }
        "-repeat" => {
            let list: Option<Vec<_>> = items.map(parse_repeat).collect();
            out.repeats = list
                .filter(|l| !l.is_empty())
                .unwrap_or(out.repeats.clone());
        }
        _ => {}
    }
}

/// Most color stops a gradient keeps.
const MAX_STOPS: usize = 8;

/// A `linear-gradient()` or `radial-gradient()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gradient {
    pub shape: Shape,
    /// Color and position (thousandths of a percent), in order.
    pub stops: [(Color, i32); MAX_STOPS],
    pub len: u8,
    /// Which stops have a pixel part, in `offsets`. With any, the positions
    /// are as written: [`Gradient::stops_along`] places them.
    pub px: u8,
    pub offsets: [i16; MAX_STOPS],
    /// `repeating-*`: the stops start again after the last one.
    pub repeating: bool,
}

/// Where a stop without a position is stored among pixel stops.
const UNPLACED: i32 = i32::MIN;

impl Gradient {
    /// The stops in thousandths of a percent of a line `length` pixels long.
    pub fn stops_along(&self, length: i32) -> [(Color, i32); MAX_STOPS] {
        let mut stops = self.stops;
        if self.px == 0 {
            return stops;
        }
        let n = usize::from(self.len);
        let mut placed = [None; MAX_STOPS];
        for i in 0..n {
            let at = stops[i].1;
            placed[i] = (at != UNPLACED).then(|| match self.px >> i & 1 {
                0 => at,
                _ => (i64::from(at)
                    + i64::from(self.offsets[i]) * 100_000 / i64::from(length.max(1)))
                .clamp(-10_000_000, 10_000_000) as i32,
            });
        }
        place(&mut stops[..n], &placed[..n]);
        stops
    }
}

/// Fills in the ends and the unplaced stops, never going backwards.
fn place(stops: &mut [(Color, i32)], placed: &[Option<i32>]) {
    let n = stops.len();
    let at = |i: usize| match placed[i] {
        Some(position) => Some(position),
        None if i == 0 => Some(0),
        None if i == n - 1 => Some(100_000),
        None => None,
    };
    let mut last = i32::MIN;
    for (i, stop) in stops.iter_mut().enumerate() {
        let position = at(i).unwrap_or_else(|| {
            // Spread unplaced stops up to the next placed one.
            let gap = (i..n).position(|c| at(c).is_some()).unwrap_or(0);
            let next = at(i + gap).unwrap_or(100_000);
            last + (next - last) / (gap as i32 + 1)
        });
        last = position.max(last);
        stop.1 = last;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Unit vector it points along, in thousandths (`y` grows downwards).
    Linear(i32, i32),
    /// Centre and radii; without radii it reaches the farthest corner.
    Radial {
        center: [Length; 2],
        radii: Option<[Length; 2]>,
        circle: bool,
    },
    /// Around `center`, starting `from` degrees after straight up.
    Conic { from: i32, center: [Length; 2] },
}

/// `sin(degrees)` in thousandths (Bhaskara's approximation, without `libm`).
fn sine(degrees: i32) -> i32 {
    let d = degrees.rem_euclid(360);
    let (d, sign) = if d > 180 { (d - 180, -1) } else { (d, 1) };
    let p = d * (180 - d);
    sign * (4000 * p / (40500 - p))
}

/// The direction in the first argument, if that is what it is.
fn parse_direction(first: &str) -> Option<Shape> {
    let toward = |a: i32| Shape::Linear(sine(a), -sine(a + 90));
    if let Some(side) = first.strip_prefix("to ") {
        // shortcut: corners are 45° steps, not the box-dependent CSS angle.
        let has = |name| side.split_ascii_whitespace().any(|w| w == name);
        let x = i32::from(has("right")) - i32::from(has("left"));
        let y = i32::from(has("bottom")) - i32::from(has("top"));
        return Some(toward(match (x, y) {
            (0, -1) => 0,
            (1, -1) => 45,
            (1, 0) => 90,
            (1, 1) => 135,
            (-1, 1) => 225,
            (-1, 0) => 270,
            (-1, -1) => 315,
            _ => 180,
        }));
    }
    let (n, unit) = parse_number(first)?;
    let n = i64::from(n);
    Some(toward(match unit {
        "deg" => (n / 1000) as i32,
        "turn" => (n * 360 / 1000) as i32,
        "rad" => (n * 57_296 / 1_000_000) as i32,
        "grad" => (n * 9 / 10_000) as i32,
        _ => return None,
    }))
}

/// `circle 80px at 50% 20%`.
/// `from 45deg at 20% 30%`, either part or both.
fn parse_conic(first: &str) -> Option<Shape> {
    let (start, place) = match first.strip_prefix("at ") {
        Some(place) => ("", place),
        None => first.split_once(" at ").unwrap_or((first, "")),
    };
    let from = match start.strip_prefix("from ") {
        Some(angle) => match parse_number(angle.trim())? {
            (n, "deg") => n / 1000,
            (n, "turn") => (i64::from(n) * 360 / 1000) as i32,
            (0, _) => 0,
            _ => return None,
        },
        None if start.is_empty() && !place.is_empty() => 0,
        None => return None,
    };
    let center = match place {
        "" => [Length::Percent(50_000); 2],
        place => parse_position(place, 16)?,
    };
    Some(Shape::Conic { from, center })
}

fn parse_radial(first: &str) -> Option<Shape> {
    let (size, place) = match first.strip_prefix("at ") {
        Some(place) => ("", place),
        None => first.split_once(" at ").unwrap_or((first, "center")),
    };
    let mut circle = false;
    let mut radii = Vec::new();
    for word in words(size) {
        match word {
            "circle" => circle = true,
            "ellipse" | "farthest-corner" => {}
            // shortcut: the other extents are painted as the farthest side.
            "closest-side" | "closest-corner" | "farthest-side" => {
                radii = alloc::vec![Length::Percent(50_000); 2];
            }
            _ => radii.push(parse_length(word, 16, false)?),
        }
    }
    let radii = match radii[..] {
        [] => None,
        [r] => {
            circle = true;
            Some([r; 2])
        }
        [a, b] => Some([a, b]),
        _ => return None,
    };
    Some(Shape::Radial {
        center: parse_position(place, 16)?,
        radii,
        circle,
    })
}

fn parse_gradient(value: &str, em: i32) -> Option<Gradient> {
    let lower = value.trim().to_ascii_lowercase();
    let lower = lower.strip_prefix("-webkit-").unwrap_or(&lower);
    let (repeating, text) = match lower.strip_prefix("repeating-") {
        Some(rest) => (true, rest),
        None => (false, lower),
    };
    let linear = call(text, "linear-gradient");
    let conic = call(text, "conic-gradient");
    let other = || conic.or_else(|| call(text, "radial-gradient"));
    let args = split_outside(linear.or_else(other)?, |c| c == ',');
    let first = *args.first()?;
    // `to right in oklab`: the colour space hardly shows.
    let (first, space) = match first.strip_prefix("in ") {
        Some(_) => ("", true),
        None => first
            .split_once(" in ")
            .map_or((first, false), |(a, _)| (a, true)),
    };
    let shape = if linear.is_some() {
        parse_direction(first)
    } else if conic.is_some() {
        parse_conic(first)
    } else {
        parse_radial(first)
    };
    let mut colors: Vec<(Color, Option<i32>)> = Vec::new();
    let mut px = 0u8;
    let mut offsets = [0i16; MAX_STOPS];
    for arg in args.iter().skip(usize::from(shape.is_some() || space)) {
        let words = words(arg);
        let Some(color) = parse_color(words.first()?) else {
            // A hint between two colours.
            continue;
        };
        if words.len() == 1 {
            colors.push((color, None));
        }
        for position in &words[1..] {
            let length = conic
                .is_none()
                .then(|| parse_length(position, em, false))
                .flatten();
            let position = match (length, parse_number(position)) {
                (Some(Length::Percent(p)), _) => Some((p, 0)),
                (Some(Length::Px(n)), _) => Some((0, n)),
                (Some(Length::Calc(n, p, ..)), _) => Some((p, n)),
                (_, Some((n, "%"))) => Some((n, 0)),
                (_, Some((0, _))) => Some((0, 0)),
                (_, Some((n, "deg"))) if conic.is_some() => {
                    Some(((i64::from(n) * 100 / 360) as i32, 0))
                }
                (_, Some((n, "turn"))) if conic.is_some() => Some((n.saturating_mul(100), 0)),
                // Anything else is left for its neighbours to place.
                _ => None,
            };
            if let Some((_, n)) = position.filter(|p| p.1 != 0)
                && colors.len() < MAX_STOPS
            {
                px |= 1 << colors.len();
                offsets[colors.len()] = n.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
            }
            colors.push((color, position.map(|p| p.0)));
        }
    }
    colors.truncate(MAX_STOPS);
    let n = colors.len();
    if n < 2 {
        return None;
    }
    let mut stops = [(Color::TRANSPARENT, UNPLACED); MAX_STOPS];
    for (stop, color) in stops.iter_mut().zip(&colors) {
        *stop = (color.0, color.1.unwrap_or(UNPLACED));
    }
    if px == 0 {
        let placed: Vec<Option<i32>> = colors.iter().map(|c| c.1).collect();
        place(&mut stops[..n], &placed);
    }
    let default = if linear.is_some() {
        Shape::Linear(0, 1000)
    } else if conic.is_some() {
        Shape::Conic {
            from: 0,
            center: [Length::Percent(50_000); 2],
        }
    } else {
        Shape::Radial {
            center: [Length::Percent(50_000); 2],
            radii: None,
            circle: false,
        }
    };
    Some(Gradient {
        shape: shape.unwrap_or(default),
        stops,
        len: n as u8,
        px,
        offsets,
        repeating,
    })
}
