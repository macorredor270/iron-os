//! CSS colours: names, `#hex`, `rgb()`, `hsl()`, `hwb()`, `lab()`, `lch()`,
//! `oklab()`, `oklch()`, `color()` and `color-mix()`, all reduced to sRGB.
//!
//! The maths only adds, multiplies and divides `f64`s, so every architecture
//! gets the same bytes.

use crate::syntax::{call, split_outside, words};
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    /// 0 = transparent, 255 = opaque.
    pub a: u8,
}

impl Color {
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    pub const TRANSPARENT: Color = Color {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub fn is_transparent(self) -> bool {
        self.a == 0
    }
}

impl core::fmt::Display for Color {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.is_transparent() {
            f.write_str("transparent")
        } else {
            write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        }
    }
}

/// Named and system colours, sorted for binary search.
const NAMED: &[(&str, u32)] = &[
    ("accentcolor", 0x0075ff),
    ("activetext", 0xff0000),
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aqua", 0x00ffff),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("black", 0x000000),
    ("blanchedalmond", 0xffebcd),
    ("blue", 0x0000ff),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("buttonborder", 0x767676),
    ("buttonface", 0xefefef),
    ("buttontext", 0x000000),
    ("cadetblue", 0x5f9ea0),
    ("canvas", 0xffffff),
    ("canvastext", 0x000000),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc),
    ("crimson", 0xdc143c),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xa9a9a9),
    ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b),
    ("darkolivegreen", 0x556b2f),
    ("darkorange", 0xff8c00),
    ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000),
    ("darksalmon", 0xe9967a),
    ("darkseagreen", 0x8fbc8f),
    ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f),
    ("darkslategrey", 0x2f4f4f),
    ("darkturquoise", 0x00ced1),
    ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("field", 0xffffff),
    ("fieldtext", 0x000000),
    ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0),
    ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("gray", 0x808080),
    ("graytext", 0x6d6d6d),
    ("green", 0x008000),
    ("greenyellow", 0xadff2f),
    ("grey", 0x808080),
    ("highlight", 0xb3d7ff),
    ("highlighttext", 0x000000),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5),
    ("lawngreen", 0x7cfc00),
    ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080),
    ("lightcyan", 0xe0ffff),
    ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightgrey", 0xd3d3d3),
    ("lightpink", 0xffb6c1),
    ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa),
    ("lightskyblue", 0x87cefa),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("lime", 0x00ff00),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("linktext", 0x0000ee),
    ("magenta", 0xff00ff),
    ("mark", 0xffff00),
    ("marktext", 0x000000),
    ("maroon", 0x800000),
    ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd),
    ("mediumorchid", 0xba55d3),
    ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee),
    ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc),
    ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1),
    ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead),
    ("navy", 0x000080),
    ("oldlace", 0xfdf5e6),
    ("olive", 0x808000),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa),
    ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee),
    ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5),
    ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("powderblue", 0xb0e0e6),
    ("purple", 0x800080),
    ("rebeccapurple", 0x663399),
    ("red", 0xff0000),
    ("rosybrown", 0xbc8f8f),
    ("royalblue", 0x4169e1),
    ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072),
    ("sandybrown", 0xf4a460),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("selecteditem", 0x0075ff),
    ("selecteditemtext", 0xffffff),
    ("sienna", 0xa0522d),
    ("silver", 0xc0c0c0),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("teal", 0x008080),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("visitedtext", 0x551a8b),
    ("wheat", 0xf5deb3),
    ("white", 0xffffff),
    ("whitesmoke", 0xf5f5f5),
    ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32),
];

/// Three coordinates and the opacity (0 to 1).
type Coords = ([f64; 3], f64);

fn clamp01(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

fn round(v: f64) -> f64 {
    let whole = v as i64 as f64;
    if v - whole >= 0.5 { whole + 1.0 } else { whole }
}

/// The `n`-th root of `x` (0 or more) by Newton's method from above.
fn root(x: f64, n: i32) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut y = if x > 1.0 { x } else { 1.0 };
    for _ in 0..200 {
        let next = y - (y - x / power(y, n - 1)) / f64::from(n);
        if next >= y {
            break;
        }
        y = next;
    }
    y
}

fn power(x: f64, n: i32) -> f64 {
    (0..n).fold(1.0, |acc, _| acc * x)
}

/// Sine and cosine of an angle in degrees, by their series.
pub(crate) fn sin_cos(degrees: f64) -> (f64, f64) {
    let turns = degrees / 360.0;
    let whole = turns as i64 as f64;
    let x = (turns - whole) * core::f64::consts::TAU;
    // Halve the angle until the series converges at once, then double back.
    let h = x / 8.0;
    let h2 = h * h;
    let mut s = h * (1.0 - h2 / 6.0 * (1.0 - h2 / 20.0 * (1.0 - h2 / 42.0 * (1.0 - h2 / 72.0))));
    let mut c = 1.0 - h2 / 2.0 * (1.0 - h2 / 12.0 * (1.0 - h2 / 30.0 * (1.0 - h2 / 56.0)));
    for _ in 0..3 {
        (s, c) = (2.0 * s * c, c * c - s * s);
    }
    (s, c)
}

/// The angle of a vector, in degrees from 0 to 360.
fn angle(y: f64, x: f64) -> f64 {
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    // Bisect on the direction: the cross product tells which side it is on.
    let (mut low, mut high) = if y >= 0.0 {
        (0.0, 180.0)
    } else {
        (180.0, 360.0)
    };
    for _ in 0..40 {
        let middle = (low + high) / 2.0;
        let (s, c) = sin_cos(middle);
        if c * y - s * x > 0.0 {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

fn to_linear(v: f64) -> f64 {
    let (sign, v) = if v < 0.0 { (-1.0, -v) } else { (1.0, v) };
    sign * if v <= 0.040_45 {
        v / 12.92
    } else {
        // v^2.4 = v² · (v²)^(1/5)
        let base = (v + 0.055) / 1.055;
        base * base * root(base * base, 5)
    }
}

fn to_gamma(v: f64) -> f64 {
    let (sign, v) = if v < 0.0 { (-1.0, -v) } else { (1.0, v) };
    sign * if v <= 0.003_130_8 {
        v * 12.92
    } else {
        // v^(1/2.4) = ((v^(1/4))^(1/3))^5
        1.055 * power(root(root(v, 4), 3), 5) - 0.055
    }
}

fn apply(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

fn oklab_to_linear([l, a, b]: [f64; 3]) -> [f64; 3] {
    let lms = [
        l + 0.396_337_777_4 * a + 0.215_803_757_3 * b,
        l - 0.105_561_345_8 * a - 0.063_854_172_8 * b,
        l - 0.089_484_177_5 * a - 1.291_485_548 * b,
    ]
    .map(|v| v * v * v);
    apply(
        [
            [4.076_741_662_1, -3.307_711_591_3, 0.230_969_929_2],
            [-1.268_438_004_6, 2.609_757_401_1, -0.341_319_396_5],
            [-0.004_196_086_3, -0.703_418_614_7, 1.707_614_701],
        ],
        lms,
    )
}

fn linear_to_oklab(rgb: [f64; 3]) -> [f64; 3] {
    let lms = apply(
        [
            [0.412_221_470_8, 0.536_332_536_3, 0.051_445_992_9],
            [0.211_903_498_2, 0.680_699_545_1, 0.107_396_956_6],
            [0.088_302_461_9, 0.281_718_837_6, 0.629_978_700_5],
        ],
        rgb,
    )
    .map(|v| if v < 0.0 { -root(-v, 3) } else { root(v, 3) });
    apply(
        [
            [0.210_454_255_3, 0.793_617_785, -0.004_072_046_8],
            [1.977_998_495_1, -2.428_592_205, 0.450_593_709_9],
            [0.025_904_037_1, 0.782_771_766_2, -0.808_675_766],
        ],
        lms,
    )
}

/// CIE XYZ (D65) to linear sRGB.
const XYZ_TO_RGB: [[f64; 3]; 3] = [
    [
        3.240_969_941_904_5,
        -1.537_383_177_570_1,
        -0.498_610_760_293,
    ],
    [
        -0.969_243_636_280_9,
        1.875_967_501_507_7,
        0.041_555_057_407_2,
    ],
    [0.055_630_079_697, -0.203_976_958_888_9, 1.056_971_514_242_9],
];

fn lab_to_linear([l, a, b]: [f64; 3]) -> [f64; 3] {
    let y = (l + 16.0) / 116.0;
    let decode = |t: f64| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            (t - 16.0 / 116.0) * 108.0 / 841.0
        }
    };
    let d50 = [
        0.964_295_676 * decode(y + a / 500.0),
        decode(y),
        0.825_104_603 * decode(y - b / 200.0),
    ];
    let d65 = apply(
        [
            [0.955_473_452_7, -0.023_098_536_9, 0.063_259_308_6],
            [-0.028_369_706_9, 1.009_995_458, 0.021_041_398_9],
            [0.012_314_001_6, -0.020_507_696_4, 1.330_365_936_6],
        ],
        d50,
    );
    apply(XYZ_TO_RGB, d65)
}

fn hsl_to_rgb([h, s, l]: [f64; 3]) -> [f64; 3] {
    let h = wrap(h) / 30.0;
    let span = s * l.min(1.0 - l);
    [0.0, 8.0, 4.0].map(|n: f64| {
        let k = n + h;
        let k = if k >= 12.0 { k - 12.0 } else { k };
        l - span * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    })
}

fn wrap(h: f64) -> f64 {
    let turns = (h / 360.0) as i64 as f64;
    let h = h - turns * 360.0;
    if h < 0.0 { h + 360.0 } else { h }
}

fn polar([l, c, h]: [f64; 3]) -> [f64; 3] {
    let (sin, cos) = sin_cos(h);
    [l, c * cos, c * sin]
}

/// sRGB coordinates (0 to 1) as a [`Color`].
fn finish(rgb: [f64; 3], alpha: f64) -> Color {
    let byte = |v: f64| round(clamp01(v) * 255.0) as u8;
    match byte(alpha) {
        0 => Color::TRANSPARENT,
        a => Color {
            a,
            ..Color::rgb(byte(rgb[0]), byte(rgb[1]), byte(rgb[2]))
        },
    }
}

/// A number and its unit; `none` is zero.
fn component(text: &str) -> Option<(f64, String)> {
    let lower = text.to_ascii_lowercase();
    if lower == "none" {
        return Some((0.0, String::new()));
    }
    let mut end = lower
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-')))
        .unwrap_or(lower.len());
    // `1e-3`, but not `1em`.
    if lower[end..].starts_with('e') {
        let digits = lower[end + 1..].trim_start_matches(['+', '-']);
        let count = digits.bytes().take_while(u8::is_ascii_digit).count();
        if count > 0 {
            end = lower.len() - digits.len() + count;
        }
    }
    let value: f64 = lower[..end].parse().ok()?;
    Some((value, String::from(&lower[end..])))
}

/// `value` scaled so that `100%` is `whole`.
fn scaled(text: &str, whole: f64) -> Option<f64> {
    match component(text)? {
        (v, unit) if unit == "%" => Some(v / 100.0 * whole),
        (v, unit) if unit.is_empty() => Some(v),
        _ => None,
    }
}

fn hue(text: &str) -> Option<f64> {
    let (v, unit) = component(text)?;
    Some(match unit.as_str() {
        "" | "deg" => v,
        "turn" => v * 360.0,
        "grad" => v * 0.9,
        "rad" => v * 360.0 / core::f64::consts::TAU,
        _ => return None,
    })
}

/// The coordinates of a colour function's arguments and its opacity.
fn arguments(args: &str) -> Option<(Vec<&str>, f64)> {
    let mut parts = split_outside(args, |c| c == ',' || c == '/' || c.is_ascii_whitespace());
    let alpha = match parts.len() {
        3 => 1.0,
        4 => clamp01(scaled(parts.pop()?, 1.0)?),
        _ => return None,
    };
    Some((parts, alpha))
}

/// A colour function in any of the supported spaces, as sRGB coordinates.
fn function(text: &str) -> Option<Coords> {
    let (name, _) = text.split_once('(')?;
    let name = name.to_ascii_lowercase();
    let args = call(text, &name)?.trim();
    // Relative colours, `rgb(from <colour> r g b / 50%)`.
    if let Some(rest) = args.strip_prefix("from ") {
        return relative(&name, rest);
    }
    if name == "color-mix" {
        return mix(args);
    }
    if name == "light-dark" {
        let first = *split_outside(args, |c| c == ',').first()?;
        return coordinates(parse_color(first)?);
    }
    if name == "color" {
        let (space, rest) = args.split_once(|c: char| c.is_ascii_whitespace())?;
        let (parts, alpha) = arguments(rest)?;
        let v = triple(&parts, [1.0; 3])?;
        return Some((from_space(&space.to_ascii_lowercase(), v)?, alpha));
    }
    let (parts, alpha) = arguments(args)?;
    Some((space_function(&name, &parts)?, alpha))
}

fn triple(parts: &[&str], whole: [f64; 3]) -> Option<[f64; 3]> {
    Some([
        scaled(parts[0], whole[0])?,
        scaled(parts[1], whole[1])?,
        scaled(parts[2], whole[2])?,
    ])
}

/// The sRGB coordinates of `name(parts)`.
fn space_function(name: &str, parts: &[&str]) -> Option<[f64; 3]> {
    let gamma = |linear: [f64; 3]| linear.map(to_gamma);
    Some(match name {
        "rgb" | "rgba" => triple(parts, [255.0; 3])?.map(|v| v / 255.0),
        "hsl" | "hsla" => {
            let part = |i: usize| Some(clamp01(scaled(parts[i], 100.0)? / 100.0));
            hsl_to_rgb([hue(parts[0])?, part(1)?, part(2)?])
        }
        "hwb" => {
            let part = |i: usize| Some(clamp01(scaled(parts[i], 100.0)? / 100.0));
            let (w, b) = (part(1)?, part(2)?);
            if w + b >= 1.0 {
                [w / (w + b); 3]
            } else {
                hsl_to_rgb([hue(parts[0])?, 1.0, 0.5]).map(|v| v * (1.0 - w - b) + w)
            }
        }
        "lab" => gamma(lab_to_linear(triple(parts, [100.0, 125.0, 125.0])?)),
        "oklab" => gamma(oklab_to_linear(triple(parts, [1.0, 0.4, 0.4])?)),
        "lch" => {
            let c = scaled(parts[1], 150.0)?.max(0.0);
            let lab = polar([scaled(parts[0], 100.0)?, c, hue(parts[2])?]);
            gamma(lab_to_linear(lab))
        }
        "oklch" => {
            let c = scaled(parts[1], 0.4)?.max(0.0);
            let lab = polar([scaled(parts[0], 1.0)?, c, hue(parts[2])?]);
            gamma(oklab_to_linear(lab))
        }
        _ => return None,
    })
}

/// `color(<space> …)` as sRGB.
// shortcut: `a98-rgb`, `prophoto-rgb` and `rec2020` are not known.
fn from_space(space: &str, v: [f64; 3]) -> Option<[f64; 3]> {
    Some(match space {
        "srgb" => v,
        "srgb-linear" => v.map(to_gamma),
        "xyz" | "xyz-d65" => apply(XYZ_TO_RGB, v).map(to_gamma),
        "display-p3" => apply(
            [
                [1.224_940_176_3, -0.224_940_176_3, 0.0],
                [-0.042_056_954_7, 1.042_056_954_7, 0.0],
                [-0.019_637_554_6, -0.078_636_045_6, 1.098_273_600_2],
            ],
            v.map(to_linear),
        )
        .map(to_gamma),
        _ => return None,
    })
}

/// `from <colour> a b c / alpha`: the channel names stand for the numbers of
/// the original colour in the function's own space.
fn relative(name: &str, rest: &str) -> Option<Coords> {
    let parts = split_outside(rest, |c| c.is_ascii_whitespace() || c == '/');
    let [origin, tail @ ..] = &parts[..] else {
        return None;
    };
    let (rgb, alpha) = coordinates(parse_color(origin)?)?;
    let (space, tail) = match (name, tail) {
        ("color", [space, tail @ ..]) => (*space, tail),
        _ => (name, tail),
    };
    let (names, own): ([&str; 3], [f64; 3]) = match space {
        "rgb" | "rgba" => (["r", "g", "b"], rgb.map(|v| v * 255.0)),
        "srgb" => (["r", "g", "b"], rgb),
        "hsl" | "hsla" => {
            let [h, s, l] = rgb_to_hsl(rgb);
            (["h", "s", "l"], [h, s * 100.0, l * 100.0])
        }
        "oklab" => (["l", "a", "b"], linear_to_oklab(rgb.map(to_linear))),
        "oklch" => {
            let [l, a, b] = linear_to_oklab(rgb.map(to_linear));
            (["l", "c", "h"], [l, root(a * a + b * b, 2), angle(b, a)])
        }
        _ => return None,
    };
    let value = |text: &str, whole: f64| -> Option<f64> {
        if let Some(i) = names.iter().position(|n| text.eq_ignore_ascii_case(n)) {
            return Some(own[i]);
        }
        if text.eq_ignore_ascii_case("alpha") {
            return Some(alpha);
        }
        if let Some(sum) = call(text, "calc") {
            // One operation between a channel and a number.
            let w = words(sum);
            let term = |t: &str| {
                names
                    .iter()
                    .position(|n| t.eq_ignore_ascii_case(n))
                    .map(|i| own[i])
                    .or_else(|| t.eq_ignore_ascii_case("alpha").then_some(alpha))
                    .or_else(|| scaled(t, whole))
            };
            let [a, op, b] = w[..] else { return None };
            let (a, b) = (term(a)?, term(b)?);
            return Some(match op {
                "+" => a + b,
                "-" => a - b,
                "*" => a * b,
                "/" if b != 0.0 => a / b,
                _ => return None,
            });
        }
        scaled(text, whole).or_else(|| hue(text))
    };
    let whole = match space {
        "rgb" | "rgba" => [255.0; 3],
        "hsl" | "hsla" => [360.0, 100.0, 100.0],
        "oklab" | "oklch" => [1.0, 0.4, 0.4],
        _ => [1.0; 3],
    };
    let (coords, alpha) = match tail {
        [a, b, c] => ([a, b, c], alpha),
        [a, b, c, opacity] => ([a, b, c], clamp01(value(opacity, 1.0)?)),
        _ => return None,
    };
    let v = [
        value(coords[0], whole[0])?,
        value(coords[1], whole[1])?,
        value(coords[2], whole[2])?,
    ];
    let rgb = match space {
        "rgb" | "rgba" => v.map(|v| v / 255.0),
        "srgb" => v,
        "hsl" | "hsla" => hsl_to_rgb([v[0], clamp01(v[1] / 100.0), clamp01(v[2] / 100.0)]),
        "oklab" => oklab_to_linear(v).map(to_gamma),
        _ => oklab_to_linear(polar(v)).map(to_gamma),
    };
    Some((rgb, alpha))
}

fn rgb_to_hsl([r, g, b]: [f64; 3]) -> [f64; 3] {
    let (high, low) = (r.max(g).max(b), r.min(g).min(b));
    let (l, span) = ((high + low) / 2.0, high - low);
    if span == 0.0 {
        return [0.0, 0.0, l];
    }
    let s = span / (1.0 - (2.0 * l - 1.0).max(1.0 - 2.0 * l));
    let h = if high == r {
        (g - b) / span
    } else if high == g {
        (b - r) / span + 2.0
    } else {
        (r - g) / span + 4.0
    };
    [wrap(h * 60.0), s, l]
}

fn coordinates(c: Color) -> Option<Coords> {
    let v = |b: u8| f64::from(b) / 255.0;
    Some(([v(c.r), v(c.g), v(c.b)], v(c.a)))
}

/// `color-mix(in <space>, <colour> p%, <colour> p%)`.
// shortcut: `lab`/`lch`/`xyz` mix in `oklab`/`oklch`, `hwb` in `hsl`, and hues
// always take the shorter way round.
fn mix(args: &str) -> Option<Coords> {
    let parts = split_outside(args, |c| c == ',');
    let (space, colors) = match parts[..] {
        [space, a, b] => (space, [a, b]),
        [a, b] => ("in oklab", [a, b]),
        _ => return None,
    };
    let lower = space.to_ascii_lowercase();
    let space = lower.strip_prefix("in ")?.split_ascii_whitespace().next()?;
    let item = |text: &str| -> Option<(Coords, Option<f64>)> {
        let mut share = None;
        let mut color = None;
        for word in words(text) {
            match word.strip_suffix('%').and_then(|n| n.parse::<f64>().ok()) {
                Some(n) => share = Some(n / 100.0),
                None => color = Some(coordinates(parse_color(word)?)?),
            }
        }
        Some((color?, share))
    };
    let ((a, pa), (b, pb)) = (item(colors[0])?, item(colors[1])?);
    let (pa, pb) = match (pa, pb) {
        (None, None) => (0.5, 0.5),
        (Some(p), None) => (p, 1.0 - p),
        (None, Some(p)) => (1.0 - p, p),
        (Some(p), Some(q)) => (p, q),
    };
    let total = pa + pb;
    if total <= 0.0 {
        return None;
    }
    let t = pb / total;
    let into = |rgb: [f64; 3]| match space {
        "srgb" => rgb,
        "srgb-linear" => rgb.map(to_linear),
        "hsl" | "hwb" => rgb_to_hsl(rgb),
        "oklch" | "lch" => {
            let [l, a, b] = linear_to_oklab(rgb.map(to_linear));
            [l, root(a * a + b * b, 2), angle(b, a)]
        }
        _ => linear_to_oklab(rgb.map(to_linear)),
    };
    let hue_at = match space {
        "hsl" | "hwb" => Some(0),
        "oklch" | "lch" => Some(2),
        _ => None,
    };
    let (mut x, mut y) = (into(a.0), into(b.0));
    if let Some(h) = hue_at {
        // A grey or transparent side has no hue of its own.
        if a.1 == 0.0 || x[1] < 1e-4 {
            x[h] = y[h];
        } else if b.1 == 0.0 || y[1] < 1e-4 {
            y[h] = x[h];
        }
        if y[h] - x[h] > 180.0 {
            x[h] += 360.0;
        } else if x[h] - y[h] > 180.0 {
            y[h] += 360.0;
        }
    }
    let alpha = a.1 * (1.0 - t) + b.1 * t;
    if alpha == 0.0 {
        return Some(([0.0; 3], 0.0));
    }
    let mut out = [0.0; 3];
    for i in 0..3 {
        out[i] = if hue_at == Some(i) {
            x[i] * (1.0 - t) + y[i] * t
        } else {
            (x[i] * a.1 * (1.0 - t) + y[i] * b.1 * t) / alpha
        };
    }
    let rgb = match space {
        "srgb" => out,
        "srgb-linear" => out.map(to_gamma),
        "hsl" | "hwb" => hsl_to_rgb(out),
        "oklch" | "lch" => oklab_to_linear(polar(out)).map(to_gamma),
        _ => oklab_to_linear(out).map(to_gamma),
    };
    Some((rgb, alpha * total.min(1.0)))
}

/// Parses any CSS colour except `currentcolor`, which needs an element.
pub fn parse_color(text: &str) -> Option<Color> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let n = u32::from_str_radix(hex, 16).ok()?;
        let bytes = match hex.len() {
            3 => n << 4 | 0xf,
            4 => n,
            6 => n << 8 | 0xff,
            8 => n,
            _ => return None,
        };
        let part = |i: u32| {
            if hex.len() < 6 {
                (bytes >> (4 * i) & 0xf) as u8 * 17
            } else {
                (bytes >> (8 * i)) as u8
            }
        };
        return Some(match part(0) {
            0 => Color::TRANSPARENT,
            a => Color {
                a,
                ..Color::rgb(part(3), part(2), part(1))
            },
        });
    }
    if text.ends_with(')') {
        let (rgb, alpha) = function(text)?;
        return Some(finish(rgb, alpha));
    }
    // No name is longer; skip the copy for everything else.
    if text.len() > 24 {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if lower == "transparent" {
        return Some(Color::TRANSPARENT);
    }
    let at = NAMED.binary_search_by_key(&lower.as_str(), |n| n.0).ok()?;
    let [_, r, g, b] = NAMED[at].1.to_be_bytes();
    Some(Color::rgb(r, g, b))
}
