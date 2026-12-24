//! A small SVG renderer for logos and icons: a minimal XML reader, shapes
//! (`path`, `rect`, `circle`, `ellipse`, `line`, `polyline`, `polygon`),
//! groups and `<use>`, transforms, inherited presentation attributes and
//! `style`, simple `<style>` rules (tag, `.class`, `#id`), solid fills and
//! strokes (linear and radial gradients), `viewBox`, and an
//! anti-aliased scanline rasterizer (non-zero and even-odd rules).
//!
//! Not supported: filters, clipping paths, patterns, markers.

use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::math::{atan2, ceil, cos, floor, round, sin, sqrt};
use crate::{Image, ImageError, Vector};

/// Largest side of a rendered SVG, in pixels.
const MAX_SIDE: f64 = 2048.0;
const SUBSAMPLES: usize = 4;
/// Most elements and path points processed (guards against huge files).
const MAX_ELEMENTS: usize = 20_000;
const MAX_POINTS: usize = 400_000;

pub fn is_svg(data: &[u8]) -> bool {
    let head = &data[..data.len().min(1024)];
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    text.contains("<svg")
}

// ---------------------------------------------------------------------------
// XML
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Element {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
}

#[derive(Debug, Clone)]
enum Node {
    Element(Element),
    Text(String),
}

impl Element {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn text(&self) -> String {
        let mut s = String::new();
        for c in &self.children {
            match c {
                Node::Text(t) => s.push_str(t),
                Node::Element(e) => s.push_str(&e.text()),
            }
        }
        s
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Parses the document into its root `<svg>` element.
fn parse_xml(src: &str) -> Option<Element> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut stack: Vec<Element> = alloc::vec![Element {
        name: String::new(),
        attrs: Vec::new(),
        children: Vec::new(),
    }];
    let mut count = 0;
    while i < b.len() {
        if b[i] != b'<' {
            let end = src[i..].find('<').map_or(b.len(), |p| i + p);
            let text = &src[i..end];
            if !text.trim().is_empty() {
                stack.last_mut()?.children.push(Node::Text(unescape(text)));
            }
            i = end;
            continue;
        }
        let rest = &src[i..];
        if rest.starts_with("<!--") {
            i += rest.find("-->").map_or(rest.len(), |p| p + 3);
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>").unwrap_or(rest.len());
            stack
                .last_mut()?
                .children
                .push(Node::Text(rest[9..end].to_string()));
            i += (end + 3).min(rest.len());
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            i += rest.find('>').map_or(rest.len(), |p| p + 1);
            continue;
        }
        if rest.starts_with("</") {
            i += rest.find('>').map_or(rest.len(), |p| p + 1);
            if stack.len() > 1 {
                let e = stack.pop()?;
                stack.last_mut()?.children.push(Node::Element(e));
            }
            continue;
        }
        // Start tag.
        let mut j = i + 1;
        while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' && b[j] != b'/' {
            j += 1;
        }
        let name = src[i + 1..j].to_string();
        // Strip a namespace prefix (svg:path).
        let name = name.rsplit(':').next().unwrap_or("").to_string();
        let mut attrs = Vec::new();
        let mut self_closing = false;
        loop {
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= b.len() {
                break;
            }
            if b[j] == b'>' {
                j += 1;
                break;
            }
            if b[j] == b'/' {
                self_closing = true;
                j += 1;
                continue;
            }
            let start = j;
            while j < b.len()
                && b[j] != b'='
                && !b[j].is_ascii_whitespace()
                && b[j] != b'>'
                && b[j] != b'/'
            {
                j += 1;
            }
            let key = src[start..j].to_string();
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut value = String::new();
            if j < b.len() && b[j] == b'=' {
                j += 1;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                    let q = b[j];
                    let vs = j + 1;
                    j = vs;
                    while j < b.len() && b[j] != q {
                        j += 1;
                    }
                    value = unescape(&src[vs..j.min(b.len())]);
                    j += 1;
                } else {
                    let vs = j;
                    while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                        j += 1;
                    }
                    value = src[vs..j].to_string();
                }
            }
            let key = key.strip_prefix("xlink:").unwrap_or(&key).to_string();
            attrs.push((key, value));
        }
        i = j;
        count += 1;
        if count > MAX_ELEMENTS {
            break;
        }
        let e = Element {
            name,
            attrs,
            children: Vec::new(),
        };
        if self_closing {
            stack.last_mut()?.children.push(Node::Element(e));
        } else {
            stack.push(e);
        }
    }
    while stack.len() > 1 {
        let e = stack.pop()?;
        stack.last_mut()?.children.push(Node::Element(e));
    }
    fn find_svg(e: &Element) -> Option<&Element> {
        if e.name == "svg" {
            return Some(e);
        }
        e.children.iter().find_map(|c| match c {
            Node::Element(e) => find_svg(e),
            _ => None,
        })
    }
    find_svg(&stack[0]).cloned()
}

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

/// Affine transform [a b c d e f]: x' = a x + c y + e, y' = b x + d y + f.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Matrix([f64; 6]);

impl Matrix {
    const IDENTITY: Matrix = Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    /// How much lengths grow under it, both ways averaged.
    fn scale(&self) -> f64 {
        let [a, b, c, d, ..] = self.0;
        sqrt((a * d - b * c).max(b * c - a * d))
    }

    /// `self` applied after `other` (other first).
    fn then(self, next: Matrix) -> Matrix {
        let [a, b, c, d, e, f] = self.0;
        let [na, nb, nc, nd, ne, nf] = next.0;
        Matrix([
            na * a + nc * b,
            nb * a + nd * b,
            na * c + nc * d,
            nb * c + nd * d,
            na * e + nc * f + ne,
            nb * e + nd * f + nf,
        ])
    }

    fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }
}

/// Numbers in an attribute (`1.5e2-3,.5` style lists).
fn numbers(s: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_digit() || c == b'-' || c == b'+' || c == b'.' {
            let (n, len) = number(&s[i..]);
            if len == 0 {
                i += 1;
                continue;
            }
            out.push(n);
            i += len;
        } else {
            i += 1;
        }
    }
    out
}

/// Parses one number at the start of `s`; returns it and its length.
fn number(s: &str) -> (f64, usize) {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    let mut digits = false;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits = true;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
    }
    if !digits {
        return (0.0, 0);
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'-' || b[j] == b'+') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }
    (s[..i].parse().unwrap_or(0.0), i)
}

fn parse_transform(s: &str) -> Matrix {
    let mut m = Matrix::IDENTITY;
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().trim_start_matches(',').trim();
        let Some(close) = rest[open..].find(')') else {
            break;
        };
        let args = numbers(&rest[open + 1..open + close]);
        let arg = |i: usize, d: f64| args.get(i).copied().unwrap_or(d);
        let t = match name {
            "matrix" if args.len() >= 6 => {
                Matrix([args[0], args[1], args[2], args[3], args[4], args[5]])
            }
            "translate" => Matrix([1.0, 0.0, 0.0, 1.0, arg(0, 0.0), arg(1, 0.0)]),
            "scale" => {
                let sx = arg(0, 1.0);
                Matrix([sx, 0.0, 0.0, arg(1, sx), 0.0, 0.0])
            }
            "rotate" => {
                let a = arg(0, 0.0) * core::f64::consts::PI / 180.0;
                let (cx, cy) = (arg(1, 0.0), arg(2, 0.0));
                let r = Matrix([cos(a), sin(a), -sin(a), cos(a), 0.0, 0.0]);
                Matrix([1.0, 0.0, 0.0, 1.0, -cx, -cy])
                    .then(r)
                    .then(Matrix([1.0, 0.0, 0.0, 1.0, cx, cy]))
            }
            "skewX" => {
                let a = arg(0, 0.0) * core::f64::consts::PI / 180.0;
                Matrix([1.0, 0.0, sin(a) / cos(a), 1.0, 0.0, 0.0])
            }
            "skewY" => {
                let a = arg(0, 0.0) * core::f64::consts::PI / 180.0;
                Matrix([1.0, sin(a) / cos(a), 0.0, 1.0, 0.0, 0.0])
            }
            _ => Matrix::IDENTITY,
        };
        // Listed transforms apply right to left.
        m = t.then(m);
        rest = &rest[open + close + 1..];
    }
    m
}

/// Polylines of a shape (each subpath closed or not), in user units.
type Subpaths = Vec<(Vec<(f64, f64)>, bool)>;

/// Flattens a cubic Bézier into `out`.
fn cubic(
    out: &mut Vec<(f64, f64)>,
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    k: f64,
) {
    let len = dist(p0, p1) + dist(p1, p2) + dist(p2, p3);
    let n = ((len * k / 2.0) as usize).clamp(4, 64);
    for i in 1..=n {
        let t = i as f64 / n as f64;
        let u = 1.0 - t;
        let x =
            u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0;
        let y =
            u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1;
        out.push((x, y));
    }
}

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    sqrt((a.0 - b.0) * (a.0 - b.0) + (a.1 - b.1) * (a.1 - b.1))
}

/// Elliptical arc (SVG endpoint parameterisation) into `out`.
#[allow(clippy::too_many_arguments)]
fn arc(
    out: &mut Vec<(f64, f64)>,
    p0: (f64, f64),
    rx: f64,
    ry: f64,
    angle: f64,
    large: bool,
    sweep: bool,
    p1: (f64, f64),
    k: f64,
) {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if rx == 0.0 || ry == 0.0 || p0 == p1 {
        out.push(p1);
        return;
    }
    let phi = angle * core::f64::consts::PI / 180.0;
    let (cp, sp) = (cos(phi), sin(phi));
    let dx = (p0.0 - p1.0) / 2.0;
    let dy = (p0.1 - p1.1) / 2.0;
    let x1 = cp * dx + sp * dy;
    let y1 = -sp * dx + cp * dy;
    let lambda = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
    if lambda > 1.0 {
        let s = sqrt(lambda);
        rx *= s;
        ry *= s;
    }
    let num = rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1;
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let mut co = if den == 0.0 {
        0.0
    } else {
        sqrt((num / den).max(0.0))
    };
    if large == sweep {
        co = -co;
    }
    let cxp = co * rx * y1 / ry;
    let cyp = -co * ry * x1 / rx;
    let cx = cp * cxp - sp * cyp + (p0.0 + p1.0) / 2.0;
    let cy = sp * cxp + cp * cyp + (p0.1 + p1.1) / 2.0;
    let a1 = atan2((y1 - cyp) / ry, (x1 - cxp) / rx);
    let a2 = atan2((-y1 - cyp) / ry, (-x1 - cxp) / rx);
    let tau = 2.0 * core::f64::consts::PI;
    let mut delta = a2 - a1;
    if sweep && delta < 0.0 {
        delta += tau;
    } else if !sweep && delta > 0.0 {
        delta -= tau;
    }
    let n = ((delta.abs() * (rx + ry) * k / 4.0) as usize).clamp(4, 96);
    for i in 1..=n {
        let t = a1 + delta * i as f64 / n as f64;
        let (x, y) = (rx * cos(t), ry * sin(t));
        out.push((cp * x - sp * y + cx, sp * x + cp * y + cy));
    }
}

/// `k` is the pixels in a user unit, which sets how finely curves are cut.
fn parse_path(d: &str, k: f64) -> Subpaths {
    let mut subs: Subpaths = Vec::new();
    let mut cur: Vec<(f64, f64)> = Vec::new();
    let (mut x, mut y) = (0.0, 0.0);
    let (mut sx, mut sy) = (0.0, 0.0);
    // Last control point (for S/T reflection) and the command that set it.
    let mut last_ctrl: Option<(f64, f64, u8)> = None;
    let b = d.as_bytes();
    let mut i = 0;
    let mut cmd = b'M';
    let mut total = 0usize;
    let finish = |cur: &mut Vec<(f64, f64)>, closed: bool, subs: &mut Subpaths| {
        if cur.len() > 1 {
            subs.push((core::mem::take(cur), closed));
        } else {
            cur.clear();
        }
    };
    loop {
        // Skip separators; read a command letter if present.
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        if i >= b.len() || total > MAX_POINTS {
            break;
        }
        if b[i].is_ascii_alphabetic() {
            cmd = b[i];
            i += 1;
            if cmd == b'Z' || cmd == b'z' {
                if !cur.is_empty() {
                    finish(&mut cur, true, &mut subs);
                }
                x = sx;
                y = sy;
                last_ctrl = None;
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let upper = cmd.to_ascii_uppercase();
        let argc = match upper {
            b'M' | b'L' | b'T' => 2,
            b'H' | b'V' => 1,
            b'C' => 6,
            b'S' | b'Q' => 4,
            b'A' => 7,
            _ => return subs,
        };
        let mut args = [0f64; 7];
        for (k, slot) in args.iter_mut().enumerate().take(argc) {
            while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
                i += 1;
            }
            // Arc flags may be written without separators ("a1 1 0 01 5 5").
            if upper == b'A' && (k == 3 || k == 4) && i < b.len() && (b[i] == b'0' || b[i] == b'1')
            {
                *slot = (b[i] - b'0') as f64;
                i += 1;
                continue;
            }
            let (n, len) = number(&d[i..]);
            if len == 0 {
                if !cur.is_empty() {
                    finish(&mut cur, false, &mut subs);
                }
                return subs;
            }
            *slot = n;
            i += len;
        }
        let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
        let start = (x, y);
        match upper {
            b'M' => {
                if !cur.is_empty() {
                    finish(&mut cur, false, &mut subs);
                }
                x = ox + args[0];
                y = oy + args[1];
                sx = x;
                sy = y;
                cur.push((x, y));
                // Further pairs are line-tos.
                cmd = if rel { b'l' } else { b'L' };
                last_ctrl = None;
            }
            b'L' => {
                x = ox + args[0];
                y = oy + args[1];
                if cur.is_empty() {
                    cur.push(start);
                }
                cur.push((x, y));
                last_ctrl = None;
            }
            b'H' => {
                x = if rel { x + args[0] } else { args[0] };
                if cur.is_empty() {
                    cur.push(start);
                }
                cur.push((x, y));
                last_ctrl = None;
            }
            b'V' => {
                y = if rel { y + args[0] } else { args[0] };
                if cur.is_empty() {
                    cur.push(start);
                }
                cur.push((x, y));
                last_ctrl = None;
            }
            b'C' | b'S' => {
                let (c1, c2, end) = if upper == b'C' {
                    (
                        (ox + args[0], oy + args[1]),
                        (ox + args[2], oy + args[3]),
                        (ox + args[4], oy + args[5]),
                    )
                } else {
                    let c1 = match last_ctrl {
                        Some((cx, cy, b'C')) => (2.0 * x - cx, 2.0 * y - cy),
                        _ => (x, y),
                    };
                    (
                        c1,
                        (ox + args[0], oy + args[1]),
                        (ox + args[2], oy + args[3]),
                    )
                };
                if cur.is_empty() {
                    cur.push(start);
                }
                cubic(&mut cur, start, c1, c2, end, k);
                last_ctrl = Some((c2.0, c2.1, b'C'));
                (x, y) = end;
            }
            b'Q' | b'T' => {
                let (q, end) = if upper == b'Q' {
                    ((ox + args[0], oy + args[1]), (ox + args[2], oy + args[3]))
                } else {
                    let q = match last_ctrl {
                        Some((cx, cy, b'Q')) => (2.0 * x - cx, 2.0 * y - cy),
                        _ => (x, y),
                    };
                    (q, (ox + args[0], oy + args[1]))
                };
                // Quadratic as cubic.
                let c1 = (
                    start.0 + 2.0 / 3.0 * (q.0 - start.0),
                    start.1 + 2.0 / 3.0 * (q.1 - start.1),
                );
                let c2 = (
                    end.0 + 2.0 / 3.0 * (q.0 - end.0),
                    end.1 + 2.0 / 3.0 * (q.1 - end.1),
                );
                if cur.is_empty() {
                    cur.push(start);
                }
                cubic(&mut cur, start, c1, c2, end, k);
                last_ctrl = Some((q.0, q.1, b'Q'));
                (x, y) = end;
            }
            b'A' => {
                let end = (ox + args[5], oy + args[6]);
                if cur.is_empty() {
                    cur.push(start);
                }
                arc(
                    &mut cur,
                    start,
                    args[0],
                    args[1],
                    args[2],
                    args[3] != 0.0,
                    args[4] != 0.0,
                    end,
                    k,
                );
                (x, y) = end;
                last_ctrl = None;
            }
            _ => {}
        }
        total = subs.iter().map(|s| s.0.len()).sum::<usize>() + cur.len();
    }
    if !cur.is_empty() {
        finish(&mut cur, false, &mut subs);
    }
    subs
}

fn ellipse(cx: f64, cy: f64, rx: f64, ry: f64, k: f64) -> Subpaths {
    if rx <= 0.0 || ry <= 0.0 {
        return Vec::new();
    }
    let n = (((rx + ry) * k) as usize).clamp(16, 128);
    let pts = (0..n)
        .map(|i| {
            let t = 2.0 * core::f64::consts::PI * i as f64 / n as f64;
            (cx + rx * cos(t), cy + ry * sin(t))
        })
        .collect();
    alloc::vec![(pts, true)]
}

fn rect_path(x: f64, y: f64, w: f64, h: f64, rx: f64, ry: f64) -> Subpaths {
    if w <= 0.0 || h <= 0.0 {
        return Vec::new();
    }
    let (rx, ry) = (rx.min(w / 2.0), ry.min(h / 2.0));
    if rx <= 0.0 || ry <= 0.0 {
        return alloc::vec![(
            alloc::vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)],
            true
        )];
    }
    let mut pts = Vec::new();
    let corner = |pts: &mut Vec<(f64, f64)>, cx: f64, cy: f64, from: f64| {
        for i in 0..=8 {
            let t = (from + 90.0 * i as f64 / 8.0) * core::f64::consts::PI / 180.0;
            pts.push((cx + rx * cos(t), cy + ry * sin(t)));
        }
    };
    corner(&mut pts, x + w - rx, y + ry, 270.0);
    corner(&mut pts, x + w - rx, y + h - ry, 0.0);
    corner(&mut pts, x + rx, y + h - ry, 90.0);
    corner(&mut pts, x + rx, y + ry, 180.0);
    alloc::vec![(pts, true)]
}

// ---------------------------------------------------------------------------
// Style
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
enum Paint {
    None,
    Color([u8; 3]),
    /// A gradient, by its place in the list of them.
    Server(usize),
}

#[derive(Debug, Clone)]
struct Style {
    fill: Paint,
    stroke: Paint,
    stroke_width: f64,
    fill_opacity: f64,
    stroke_opacity: f64,
    opacity: f64,
    even_odd: bool,
    visible: bool,
    color: [u8; 3],
    font_size: f64,
    bold: bool,
    mono: bool,
    /// How much of a line of text lies before its `x`: 0, 0.5 or 1.
    anchor: f64,
}

impl Style {
    fn initial() -> Style {
        Style {
            fill: Paint::Color([0, 0, 0]),
            stroke: Paint::None,
            stroke_width: 1.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            opacity: 1.0,
            even_odd: false,
            visible: true,
            color: [0, 0, 0],
            font_size: 16.0,
            bold: false,
            mono: false,
            anchor: 0.0,
        }
    }
}

fn hex(s: &str) -> Option<[u8; 3]> {
    let h = s.strip_prefix('#')?;
    let v = |i: usize, n: usize| u8::from_str_radix(h.get(i..i + n)?, 16).ok();
    match h.len() {
        3 | 4 => Some([v(0, 1)? * 17, v(1, 1)? * 17, v(2, 1)? * 17]),
        6 | 8 => Some([v(0, 2)?, v(2, 2)?, v(4, 2)?]),
        _ => None,
    }
}

fn named(s: &str) -> Option<[u8; 3]> {
    Some(match s {
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        "red" => [255, 0, 0],
        "green" => [0, 128, 0],
        "lime" => [0, 255, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "orange" => [255, 165, 0],
        "gray" | "grey" => [128, 128, 128],
        "silver" => [192, 192, 192],
        "navy" => [0, 0, 128],
        "purple" => [128, 0, 128],
        "teal" => [0, 128, 128],
        "maroon" => [128, 0, 0],
        "olive" => [128, 128, 0],
        "aqua" | "cyan" => [0, 255, 255],
        "fuchsia" | "magenta" => [255, 0, 255],
        "darkgray" | "darkgrey" => [169, 169, 169],
        "lightgray" | "lightgrey" => [211, 211, 211],
        _ => return None,
    })
}

/// Parses a colour; `Err(())` means "not a colour" (keep inheriting).
fn color(s: &str, current: [u8; 3]) -> Option<[u8; 3]> {
    let s = s.trim().to_ascii_lowercase();
    if s == "currentcolor" {
        return Some(current);
    }
    if let Some(c) = hex(&s).or_else(|| named(&s)) {
        return Some(c);
    }
    if let Some(inner) = s.strip_prefix("hsl(").or_else(|| s.strip_prefix("hsla(")) {
        return hsl(inner);
    }
    let inner = s.strip_prefix("rgb(").or_else(|| s.strip_prefix("rgba("))?;
    let parts: Vec<&str> = inner
        .trim_end_matches(')')
        .split([',', ' '])
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() < 3 {
        return None;
    }
    let ch = |p: &str| -> Option<u8> {
        if let Some(pc) = p.strip_suffix('%') {
            Some((pc.parse::<f64>().ok()? * 2.55).clamp(0.0, 255.0) as u8)
        } else {
            Some(p.parse::<f64>().ok()?.clamp(0.0, 255.0) as u8)
        }
    };
    Some([ch(parts[0])?, ch(parts[1])?, ch(parts[2])?])
}

/// The inside of `hsl()`, its alpha ignored as in `rgb()`.
fn hsl(inner: &str) -> Option<[u8; 3]> {
    let mut parts = inner
        .trim_end_matches(')')
        .split([',', ' '])
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.trim_end_matches("deg")
                .trim_end_matches('%')
                .parse::<f64>()
        });
    let mut next = || parts.next()?.ok();
    let (h, sat, light) = (next()?, next()? / 100.0, next()? / 100.0);
    let (sat, light) = (sat.clamp(0.0, 1.0), light.clamp(0.0, 1.0));
    let a = sat * light.min(1.0 - light);
    let channel = |n: f64| {
        let k = ((n + h / 30.0) % 12.0 + 12.0) % 12.0;
        let c = light - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0);
        (c * 255.0 + 0.5) as u8
    };
    Some([channel(0.0), channel(8.0), channel(4.0)])
}

/// Gradients by id.
type Servers = Vec<(String, Gradient)>;

#[derive(Debug)]
struct Gradient {
    radial: bool,
    /// `x1 y1 x2 y2`, or `cx cy r fx fy`; a percentage is flagged.
    coords: [(f64, bool); 5],
    user_space: bool,
    transform: Matrix,
    /// 0 pads, 1 repeats, 2 reflects.
    spread: u8,
    /// Offset, then colour and opacity.
    stops: Vec<(f64, [u8; 3], f64)>,
}

impl Gradient {
    /// Colour and opacity at `(x, y)` of the gradient's own space, whose
    /// coordinates are `c`.
    fn at(&self, c: [f64; 5], x: f64, y: f64) -> ([u8; 3], f64) {
        let t = if self.radial {
            let [cx, cy, r, fx, fy] = c;
            // A focus outside the circle is brought just inside it.
            let (mut ox, mut oy) = (fx - cx, fy - cy);
            let far = sqrt(ox * ox + oy * oy);
            if far > 0.99 * r {
                (ox, oy) = (ox * 0.99 * r / far, oy * 0.99 * r / far);
            }
            let (dx, dy) = (x - cx - ox, y - cy - oy);
            let (a, b) = (dx * dx + dy * dy, ox * dx + oy * dy);
            // The way from the focus to the circle through the point is `s`
            // times as long as the way to the point.
            let root = sqrt((b * b - a * (ox * ox + oy * oy - r * r)).max(0.0));
            if a > 0.0 { a / (root - b) } else { 0.0 }
        } else {
            let [x1, y1, x2, y2, _] = c;
            let (dx, dy) = (x2 - x1, y2 - y1);
            let long = dx * dx + dy * dy;
            if long > 0.0 {
                ((x - x1) * dx + (y - y1) * dy) / long
            } else {
                1.0
            }
        };
        let t = match self.spread {
            1 => t - floor(t),
            2 => {
                let t = t - 2.0 * floor(t / 2.0);
                if t > 1.0 { 2.0 - t } else { t }
            }
            _ => t,
        };
        let next = self.stops.iter().position(|s| s.0 > t);
        let (low, high) = match next {
            Some(0) => (self.stops[0], self.stops[0]),
            Some(i) => (self.stops[i - 1], self.stops[i]),
            None => {
                let last = self.stops[self.stops.len() - 1];
                (last, last)
            }
        };
        let span = high.0 - low.0;
        let f = if span > 0.0 { (t - low.0) / span } else { 0.0 };
        let mix = |a: f64, b: f64| a + (b - a) * f;
        let rgb = [0, 1, 2].map(|i| round(mix(low.1[i].into(), high.1[i].into())) as u8);
        (rgb, mix(low.2, high.2))
    }
}

/// The gradient `e`, taking what it does not say from those its `href` names.
fn gradient(root: &Element, e: &Element) -> Option<Gradient> {
    let mut chain = alloc::vec![e];
    // Bounded: references may go round in a circle.
    while chain.len() < 16
        && let Some(id) = chain[chain.len() - 1]
            .attr("href")
            .and_then(|h| h.strip_prefix('#'))
        && let Some(next) = find_by_id(root, id)
    {
        chain.push(next);
    }
    let attr = |name: &str| chain.iter().find_map(|g| g.attr(name));
    let radial = e.name == "radialGradient";
    let coord = |name: &str, or: (f64, bool)| {
        let v = attr(name).map(str::trim);
        let percent = v.is_some_and(|v| v.ends_with('%'));
        let read = v.and_then(|v| match percent {
            true => Some(number(v).0 / 100.0),
            false => length(Some(v)).or_else(|| Some(number(v).0)),
        });
        read.map_or(or, |n| (n, percent))
    };
    let coords = if radial {
        let (cx, cy) = (coord("cx", (0.5, true)), coord("cy", (0.5, true)));
        let r = coord("r", (0.5, true));
        [cx, cy, r, coord("fx", cx), coord("fy", cy)]
    } else {
        let zero = (0.0, true);
        let x2 = coord("x2", (1.0, true));
        [
            coord("x1", zero),
            coord("y1", zero),
            x2,
            coord("y2", zero),
            zero,
        ]
    };
    let is_stop = |c: &&Node| matches!(c, Node::Element(s) if s.name == "stop");
    let holder = chain
        .iter()
        .find(|g| g.children.iter().any(|c| is_stop(&c)));
    let mut stops: Vec<(f64, [u8; 3], f64)> = Vec::new();
    for child in holder.map_or(&[][..], |g| &g.children[..]) {
        let Node::Element(stop) = child else { continue };
        if stop.name != "stop" {
            continue;
        }
        let property = |name: &str| {
            let styled = stop.attr("style").and_then(|style| {
                style.split(';').rev().find_map(|d| {
                    let (n, v) = d.split_once(':')?;
                    (n.trim() == name).then(|| v.trim())
                })
            });
            styled.or_else(|| stop.attr(name))
        };
        let share = |v: &str| {
            let (n, _) = number(v.trim());
            if v.trim().ends_with('%') {
                n / 100.0
            } else {
                n
            }
            .clamp(0.0, 1.0)
        };
        let offset = stop.attr("offset").map_or(0.0, share);
        // Offsets never go back.
        let offset = stops.last().map_or(offset, |s| offset.max(s.0));
        let rgb = property("stop-color").and_then(|c| color(c, [0, 0, 0]));
        let opacity = property("stop-opacity").map_or(1.0, share);
        stops.push((offset, rgb.unwrap_or([0, 0, 0]), opacity));
    }
    (!stops.is_empty()).then(|| Gradient {
        radial,
        coords,
        user_space: attr("gradientUnits") == Some("userSpaceOnUse"),
        transform: attr("gradientTransform").map_or(Matrix::IDENTITY, parse_transform),
        spread: match attr("spreadMethod") {
            Some("repeat") => 1,
            Some("reflect") => 2,
            _ => 0,
        },
        stops,
    })
}

fn paint(v: &str, current: [u8; 3], servers: &Servers) -> Option<Paint> {
    let v = v.trim();
    if v == "none" || v == "transparent" {
        return Some(Paint::None);
    }
    if let Some(r) = v.strip_prefix("url(") {
        let id = r
            .split(')')
            .next()?
            .trim()
            .trim_matches(|c| c == '\'' || c == '"')
            .trim_start_matches('#');
        let fallback = r.split(')').nth(1).map(str::trim).filter(|f| !f.is_empty());
        return servers
            .iter()
            .position(|(n, _)| n == id)
            .map(Paint::Server)
            .or_else(|| fallback.and_then(|f| paint(f, current, servers)));
    }
    color(v, current).map(Paint::Color)
}

/// Simple `<style>` rules: (selector, declarations).
type Rules = Vec<(String, String)>;

fn parse_rules(css: &str) -> Rules {
    let mut rules = Vec::new();
    let mut rest = css;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        let body = rest[open + 1..open + close].to_string();
        for sel in rest[..open].split(',') {
            let sel = sel.trim();
            if !sel.is_empty() && !sel.contains(' ') && !sel.contains(':') {
                rules.push((sel.to_string(), body.clone()));
            }
        }
        rest = &rest[open + close + 1..];
    }
    rules
}

fn apply_property(st: &mut Style, name: &str, value: &str, servers: &Servers) {
    let value = value.trim().trim_end_matches("!important").trim();
    let num = |v: &str| numbers(v).first().copied();
    match name.trim() {
        "fill" => {
            if let Some(p) = paint(value, st.color, servers) {
                st.fill = p;
            }
        }
        "stroke" => {
            if let Some(p) = paint(value, st.color, servers) {
                st.stroke = p;
            }
        }
        "color" => {
            if let Some(c) = color(value, st.color) {
                st.color = c;
            }
        }
        "stroke-width" => st.stroke_width = num(value).unwrap_or(st.stroke_width).max(0.0),
        "fill-opacity" => st.fill_opacity = num(value).unwrap_or(1.0).clamp(0.0, 1.0),
        "stroke-opacity" => st.stroke_opacity = num(value).unwrap_or(1.0).clamp(0.0, 1.0),
        "opacity" => st.opacity *= num(value).unwrap_or(1.0).clamp(0.0, 1.0),
        "font-size" => st.font_size = units(value, st.font_size).unwrap_or(st.font_size),
        "font-weight" => st.bold = value.starts_with("bold") || num(value) >= Some(600.0),
        "font-family" => st.mono = value.contains("mono") || value.contains("Courier"),
        "text-anchor" => {
            st.anchor = match value {
                "middle" => 0.5,
                "end" => 1.0,
                _ => 0.0,
            }
        }
        "fill-rule" => st.even_odd = value == "evenodd",
        "display" if value == "none" => st.visible = false,
        "visibility" => st.visible = value != "hidden" && value != "collapse",
        _ => {}
    }
}

fn element_style(e: &Element, parent: &Style, rules: &Rules, servers: &Servers) -> Style {
    let mut st = parent.clone();
    // opacity does not inherit: it multiplies down the tree as group opacity.
    for name in [
        "color",
        "fill",
        "stroke",
        "stroke-width",
        "fill-opacity",
        "stroke-opacity",
        "opacity",
        "fill-rule",
        "display",
        "visibility",
        "font-size",
        "font-family",
        "font-weight",
        "text-anchor",
    ] {
        if let Some(v) = e.attr(name) {
            apply_property(&mut st, name, v, servers);
        }
    }
    let classes: Vec<&str> = e
        .attr("class")
        .map_or(Vec::new(), |c| c.split_whitespace().collect());
    for (sel, body) in rules {
        let hit = if let Some(c) = sel.strip_prefix('.') {
            classes.contains(&c)
        } else if let Some(id) = sel.strip_prefix('#') {
            e.attr("id") == Some(id)
        } else {
            *sel == e.name || sel == "*"
        };
        if hit {
            for decl in body.split(';') {
                if let Some((n, v)) = decl.split_once(':') {
                    apply_property(&mut st, n, v, servers);
                }
            }
        }
    }
    if let Some(style) = e.attr("style") {
        for decl in style.split(';') {
            if let Some((n, v)) = decl.split_once(':') {
                apply_property(&mut st, n, v, servers);
            }
        }
    }
    st
}

// ---------------------------------------------------------------------------
// Rasterizer
// ---------------------------------------------------------------------------

/// Fills polygons (device coordinates) into `img` with `rgb` at `alpha`.
fn fill(
    img: &mut Image,
    polys: &[Vec<(f64, f64)>],
    paint: &dyn Fn(f64, f64) -> ([u8; 3], f64),
    alpha: f64,
    even_odd: bool,
) {
    if alpha <= 0.0 {
        return;
    }
    let width = img.width;
    scan(
        img.width,
        img.height,
        polys,
        even_odd,
        &mut |at, coverage| {
            let (x, y) = ((at % width) as f64 + 0.5, (at / width) as f64 + 0.5);
            let (rgb, opacity) = paint(x, y);
            let a = (f64::from(coverage) * alpha * opacity) as f32;
            crate::canvas::over(&mut img.rgba[at * 4..at * 4 + 4], rgb, a);
        },
    );
}

/// Calls `each` with the index and coverage of every pixel of a `w` x `h`
/// picture that the polygons touch.
pub fn scan(
    w: usize,
    h: usize,
    polys: &[Vec<(f64, f64)>],
    even_odd: bool,
    each: &mut dyn FnMut(usize, f32),
) {
    // Edges: (x0, y0, x1, y1, winding) with y0 < y1.
    let mut edges = Vec::new();
    let (mut ymin, mut ymax) = (f64::MAX, f64::MIN);
    for poly in polys {
        let n = poly.len();
        for i in 0..n {
            let (a, b) = (poly[i], poly[(i + 1) % n]);
            if a.1 == b.1
                || !a.0.is_finite()
                || !b.0.is_finite()
                || !a.1.is_finite()
                || !b.1.is_finite()
            {
                continue;
            }
            let (p, q, dir) = if a.1 < b.1 { (a, b, 1i32) } else { (b, a, -1) };
            ymin = ymin.min(p.1);
            ymax = ymax.max(q.1);
            edges.push((p.0, p.1, q.0, q.1, dir));
        }
    }
    if edges.is_empty() {
        return;
    }
    // Each line looks only at the edges that reach it.
    edges.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
    let (mut next, mut active) = (0, Vec::new());
    let y0 = (floor(ymin).max(0.0)) as usize;
    let y1 = (ceil(ymax).min(h as f64)) as usize;
    let mut coverage = alloc::vec![0f32; w + 1];
    let mut crossings: Vec<(f64, i32)> = Vec::new();
    for py in y0..y1 {
        coverage.iter_mut().for_each(|c| *c = 0.0);
        let (mut cmin, mut cmax) = (w, 0);
        for s in 0..SUBSAMPLES {
            let sy = py as f64 + (s as f64 + 0.5) / SUBSAMPLES as f64;
            crossings.clear();
            while let Some(&edge) = edges.get(next).filter(|e| e.1 <= sy) {
                active.push(edge);
                next += 1;
            }
            active.retain(|&(x0, ey0, x1, ey1, dir)| {
                let on = sy < ey1;
                if on {
                    let x = x0 + (sy - ey0) * (x1 - x0) / (ey1 - ey0);
                    crossings.push((x, dir));
                }
                on
            });
            crossings.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal));
            let mut wind = 0;
            for k in 0..crossings.len() {
                wind += crossings[k].1;
                let inside = if even_odd {
                    (k + 1) % 2 == 1
                } else {
                    wind != 0
                };
                if !inside || k + 1 >= crossings.len() {
                    continue;
                }
                let xa = crossings[k].0.clamp(0.0, w as f64);
                let xb = crossings[k + 1].0.clamp(0.0, w as f64);
                if xb <= xa {
                    continue;
                }
                let weight = 1.0 / SUBSAMPLES as f32;
                let (ia, ib) = (xa as usize, xb as usize);
                cmin = cmin.min(ia);
                cmax = cmax.max(ib + 1);
                if ia == ib {
                    coverage[ia] += weight * (xb - xa) as f32;
                } else {
                    coverage[ia] += weight * ((ia + 1) as f64 - xa) as f32;
                    for c in &mut coverage[ia + 1..ib] {
                        *c += weight;
                    }
                    if ib < w {
                        coverage[ib] += weight * (xb - ib as f64) as f32;
                    }
                }
            }
        }
        for px in cmin..cmax.min(w) {
            let a = coverage[px].min(1.0);
            if a > 0.0 {
                each(py * w + px, a);
            }
        }
    }
}

/// Polygons covering a stroke of `width` along each subpath (segments as
/// quads, joins and caps as small squares).
fn stroke_polys(subs: &[(Vec<(f64, f64)>, bool)], width: f64) -> Vec<Vec<(f64, f64)>> {
    let hw = width / 2.0;
    let mut out = Vec::new();
    for (pts, closed) in subs {
        let n = pts.len();
        let segs = if *closed { n } else { n.saturating_sub(1) };
        for i in 0..segs {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            let len = dist(a, b);
            if len == 0.0 {
                continue;
            }
            let (nx, ny) = (-(b.1 - a.1) / len * hw, (b.0 - a.0) / len * hw);
            out.push(alloc::vec![
                (a.0 + nx, a.1 + ny),
                (b.0 + nx, b.1 + ny),
                (b.0 - nx, b.1 - ny),
                (a.0 - nx, a.1 - ny)
            ]);
        }
        for (i, &(x, y)) in pts.iter().enumerate() {
            // A square's corners would stick out of a curve: there the
            // join is round. At a corner or an end it stays square.
            let inner = *closed || (i > 0 && i + 1 < n);
            if inner && straight_on(pts[(i + n - 1) % n], (x, y), pts[(i + 1) % n]) {
                let at = |j: u32| {
                    let t = core::f64::consts::PI * f64::from(j) / 6.0;
                    (x + hw * cos(t), y + hw * sin(t))
                };
                out.push((0..12).map(at).collect());
            } else {
                out.push(alloc::vec![
                    (x - hw, y - hw),
                    (x + hw, y - hw),
                    (x + hw, y + hw),
                    (x - hw, y + hw)
                ]);
            }
        }
    }
    out.into_iter().map(clockwise).collect()
}

/// Whether the path turns less than about 25 degrees at `b`.
fn straight_on(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> bool {
    let (u, v) = ((b.0 - a.0, b.1 - a.1), (c.0 - b.0, c.1 - b.1));
    u.0 * v.0 + u.1 * v.1 > 0.9 * dist(a, b) * dist(b, c)
}

/// `poly` in clockwise order (positive area), so overlapping pieces add up
/// under the non-zero rule instead of cancelling.
fn clockwise(mut poly: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    let n = poly.len();
    let area: f64 = (0..n)
        .map(|i| {
            let (a, b) = (poly[i], poly[(i + 1) % n]);
            a.0 * b.1 - b.0 * a.1
        })
        .sum();
    if area < 0.0 {
        poly.reverse();
    }
    poly
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

/// A font-relative length, `em` being the size it is relative to.
fn units(v: &str, em: f64) -> Option<f64> {
    let (n, len) = number(v.trim_start());
    let scale = match v.trim_start().get(len..)?.trim() {
        "" | "px" => 1.0,
        "pt" => 4.0 / 3.0,
        "em" => em,
        "%" => em / 100.0,
        _ => return None,
    };
    (len > 0).then_some(n * scale)
}

/// Characters of one style, and where their element puts the first of them.
struct Span {
    st: Style,
    at: [Option<f64>; 2],
    by: [f64; 2],
    text: String,
}

/// Splits `<text>` into spans. `space` says whether a space would be dropped.
fn spans(
    e: &Element,
    st: &Style,
    rules: &Rules,
    servers: &Servers,
    mut next: ([Option<f64>; 2], [f64; 2]),
    space: &mut bool,
    out: &mut Vec<Span>,
) {
    // shortcut: of a list of positions only the first counts.
    let first = |name| {
        let v: &str = e.attr(name)?.split([' ', ',']).find(|v| !v.is_empty())?;
        units(v, st.font_size)
    };
    next.0 = [first("x").or(next.0[0]), first("y").or(next.0[1])];
    next.1 = [
        first("dx").unwrap_or(next.1[0]),
        first("dy").unwrap_or(next.1[1]),
    ];
    for child in &e.children {
        match child {
            Node::Text(t) => {
                let mut text = String::new();
                for c in t.chars() {
                    let blank = c.is_ascii_whitespace();
                    if !(blank && *space) {
                        text.push(if blank { ' ' } else { c });
                    }
                    *space = blank;
                }
                if !text.is_empty() {
                    let (at, by) = core::mem::take(&mut next);
                    let st = st.clone();
                    out.push(Span { st, at, by, text });
                }
            }
            Node::Element(c) if matches!(c.name.as_str(), "tspan" | "a") => {
                let st = element_style(c, st, rules, servers);
                let before = out.len();
                spans(c, &st, rules, servers, next, space, out);
                if out.len() > before {
                    next = Default::default();
                }
            }
            Node::Element(_) => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

struct Renderer<'a> {
    root: &'a Element,
    rules: Rules,
    servers: Servers,
    img: Image,
    depth: usize,
    /// Size of the innermost viewport, in its own units.
    view: (f64, f64),
    /// Masks still to apply: each takes two more pictures of the size.
    masks: u8,
}

fn find_by_id<'a>(e: &'a Element, id: &str) -> Option<&'a Element> {
    if e.attr("id") == Some(id) {
        return Some(e);
    }
    e.children.iter().find_map(|c| match c {
        Node::Element(c) => find_by_id(c, id),
        _ => None,
    })
}

fn collect(root: &Element, e: &Element, rules: &mut Rules, servers: &mut Servers) {
    if e.name == "style" {
        rules.extend(parse_rules(&e.text()));
    }
    if (e.name == "linearGradient" || e.name == "radialGradient")
        && let Some(id) = e.attr("id")
        && let Some(found) = gradient(root, e)
    {
        servers.push((id.to_string(), found));
    }
    for c in &e.children {
        if let Node::Element(c) = c {
            collect(root, c, rules, servers);
        }
    }
}

impl Renderer<'_> {
    fn draw(&mut self, subs: Subpaths, m: Matrix, st: &Style) {
        if subs.is_empty() || !st.visible {
            return;
        }
        let polys: Vec<Vec<(f64, f64)>> = subs
            .iter()
            .map(|(p, _)| p.iter().map(|&(x, y)| m.apply(x, y)).collect())
            .collect();
        let alpha = st.fill_opacity * st.opacity;
        self.paint(st.fill, &subs, m, &polys, alpha, st.even_odd);
        if st.stroke != Paint::None && st.stroke_width > 0.0 {
            let polys: Vec<Vec<(f64, f64)>> = stroke_polys(&subs, st.stroke_width)
                .into_iter()
                .map(|p| p.into_iter().map(|(x, y)| m.apply(x, y)).collect())
                .collect();
            // Overlapping quads: non-zero so they do not cancel out.
            let alpha = st.stroke_opacity * st.opacity;
            self.paint(st.stroke, &subs, m, &polys, alpha, false);
        }
    }

    /// `<text>` in the built-in typeface, its lines stroked with the fill.
    // shortcut: no web fonts, kerning, `stroke` or `textPath` on SVG text.
    fn text(&mut self, e: &Element, m: Matrix, st: &Style) {
        let mut all = Vec::new();
        spans(
            e,
            st,
            &self.rules,
            &self.servers,
            Default::default(),
            &mut true,
            &mut all,
        );
        if let Some(last) = all.last_mut() {
            last.text.truncate(last.text.trim_end_matches(' ').len());
        }
        let mut pen = [0.0, 0.0];
        let mut from = 0;
        while from < all.len() {
            // Up to the next absolute position, one anchor shifts it all.
            let to = (from + 1..all.len())
                .find(|&i| all[i].at != [None, None])
                .unwrap_or(all.len());
            let start = all[from].at[0].unwrap_or(pen[0]) + all[from].by[0];
            let mut drawn: Vec<(Subpaths, &Style)> = Vec::new();
            for span in &all[from..to] {
                for (axis, p) in pen.iter_mut().enumerate() {
                    *p = span.at[axis].unwrap_or(*p) + span.by[axis];
                }
                let em = span.st.font_size / f64::from(iron_font::UNITS);
                let mut subs: Subpaths = Vec::new();
                for c in span.text.chars() {
                    let advance =
                        iron_font::lines(c, span.st.bold, span.st.mono, &mut |x0, y0, x1, y1| {
                            let at = |x: f32, y: f32| {
                                (pen[0] + f64::from(x) * em, pen[1] - f64::from(y) * em)
                            };
                            let (a, b) = (at(x0, y0), at(x1, y1));
                            match subs.last_mut() {
                                Some((line, _)) if line.last() == Some(&a) => line.push(b),
                                _ => subs.push((alloc::vec![a, b], false)),
                            }
                        });
                    pen[0] += f64::from(advance) * em;
                }
                drawn.push((subs, &span.st));
            }
            let shift = (pen[0] - start) * all[from].st.anchor;
            pen[0] -= shift;
            for (mut subs, st) in drawn {
                for (x, _) in subs.iter_mut().flat_map(|s| s.0.iter_mut()) {
                    *x -= shift;
                }
                let lines = Style {
                    fill: Paint::None,
                    stroke: st.fill,
                    stroke_width: st.font_size
                        * f64::from(iron_font::line_width(st.bold) / iron_font::UNITS),
                    stroke_opacity: st.fill_opacity,
                    ..st.clone()
                };
                self.draw(subs, m, &lines);
            }
            from = to;
        }
    }

    /// Fills `polys` (in pixels), the outline of the shape `subs` under `m`.
    fn paint(
        &mut self,
        paint: Paint,
        subs: &[(Vec<(f64, f64)>, bool)],
        m: Matrix,
        polys: &[Vec<(f64, f64)>],
        alpha: f64,
        even_odd: bool,
    ) {
        let index = match paint {
            Paint::None => return,
            Paint::Color(c) => {
                return fill(&mut self.img, polys, &|_, _| (c, 1.0), alpha, even_odd);
            }
            Paint::Server(index) => index,
        };
        let g = &self.servers[index].1;
        let (mut units, mut c) = (Matrix::IDENTITY, g.coords.map(|v| v.0));
        if g.user_space {
            let (w, h) = self.view;
            let diagonal = sqrt((w * w + h * h) / 2.0);
            let whole = match g.radial {
                true => [w, h, diagonal, w, h],
                false => [w, h, w, h, 0.0],
            };
            for i in 0..5 {
                if g.coords[i].1 {
                    c[i] *= whole[i];
                }
            }
        } else {
            let mut low = (f64::MAX, f64::MAX);
            let mut high = (f64::MIN, f64::MIN);
            for &(x, y) in subs.iter().flat_map(|s| &s.0) {
                low = (low.0.min(x), low.1.min(y));
                high = (high.0.max(x), high.1.max(y));
            }
            units = Matrix([high.0 - low.0, 0.0, 0.0, high.1 - low.1, low.0, low.1]);
        }
        // From a pixel back to the gradient's space.
        let [a, b, cc, d, e, f] = g.transform.then(units).then(m).0;
        let det = a * d - b * cc;
        if det == 0.0 || !det.is_finite() {
            return;
        }
        let shade = |x: f64, y: f64| {
            let (x, y) = (x - e, y - f);
            g.at(c, (d * x - cc * y) / det, (a * y - b * x) / det)
        };
        fill(&mut self.img, polys, &shade, alpha, even_odd);
    }

    /// Draws `e`, through the `<mask>` it names if any; `used` is the `<use>`
    /// that asked for it.
    // shortcut: the mask's region (`x`, `width`...) is not cut to, and
    // `maskContentUnits="objectBoundingBox"` draws `e` unmasked.
    fn element(&mut self, e: &Element, m: Matrix, parent: &Style, used: Option<&Element>) {
        let mask = e
            .attr("mask")
            .and_then(|v| v.trim().strip_prefix("url(")?.strip_suffix(')'))
            .and_then(|v| v.trim_matches(['"', '\'']).strip_prefix('#'))
            .and_then(|id| find_by_id(self.root, id))
            .filter(|m| m.name == "mask")
            .filter(|m| m.attr("maskContentUnits") != Some("objectBoundingBox"));
        let Some(mask) = mask.filter(|_| self.masks > 0) else {
            return self.unmasked(e, m, parent, used);
        };
        self.masks -= 1;
        let blank = Image::new(self.img.width, self.img.height);
        let under = core::mem::replace(&mut self.img, blank.clone());
        self.unmasked(e, m, parent, used);
        let drawn = core::mem::replace(&mut self.img, blank);
        let own = e
            .attr("transform")
            .map_or(m, |t| parse_transform(t).then(m));
        let st = element_style(mask, parent, &self.rules, &self.servers);
        for c in &mask.children {
            if let Node::Element(c) = c {
                self.element(c, own, &st, None);
            }
        }
        let cover = core::mem::replace(&mut self.img, under);
        let by_alpha = mask.attr("mask-type") == Some("alpha")
            || mask
                .attr("style")
                .is_some_and(|s| s.replace(' ', "").contains("mask-type:alpha"));
        let pixels = self.img.rgba.as_chunks_mut::<4>().0.iter_mut();
        for ((to, from), by) in pixels
            .zip(drawn.rgba.as_chunks::<4>().0)
            .zip(cover.rgba.as_chunks::<4>().0)
        {
            let light = if by_alpha {
                255.0
            } else {
                0.2125 * f64::from(by[0]) + 0.7154 * f64::from(by[1]) + 0.0721 * f64::from(by[2])
            };
            let a = f64::from(from[3]) / 255.0 * f64::from(by[3]) / 255.0 * light / 255.0;
            crate::canvas::over(to, [from[0], from[1], from[2]], a as f32);
        }
    }

    fn unmasked(&mut self, e: &Element, m: Matrix, parent: &Style, used: Option<&Element>) {
        self.depth += 1;
        if self.depth > 64 {
            self.depth -= 1;
            return;
        }
        let num = |name: &str| {
            e.attr(name)
                .and_then(|v| numbers(v).first().copied())
                .unwrap_or(0.0)
        };
        let st = element_style(e, parent, &self.rules, &self.servers);
        let m = e
            .attr("transform")
            .map_or(m, |t| parse_transform(t).then(m));
        if st.visible {
            match e.name.as_str() {
                "g" | "a" | "switch" => {
                    for c in &e.children {
                        if let Node::Element(c) = c {
                            self.element(c, m, &st, None);
                        }
                    }
                }
                "symbol" if used.is_none() => {}
                "svg" | "symbol" => {
                    let size = |name: &str, whole: f64| {
                        let own = used.and_then(|u| length(u.attr(name)));
                        own.or_else(|| length(e.attr(name))).unwrap_or(whole)
                    };
                    let (w, h) = (size("width", self.view.0), size("height", self.view.1));
                    let origin = Matrix([1.0, 0.0, 0.0, 1.0, num("x"), num("y")]);
                    let view = view_box(e);
                    let outside = self.view;
                    self.view = view.map_or((w, h), |v| (v.2, v.3));
                    let m = fit_view(e, view, w, h).then(origin).then(m);
                    for c in &e.children {
                        if let Node::Element(c) = c {
                            self.element(c, m, &st, None);
                        }
                    }
                    self.view = outside;
                }
                "use" => {
                    let target = e.attr("href").and_then(|h| h.strip_prefix('#'));
                    if let Some(t) = target.and_then(|id| find_by_id(self.root, id)) {
                        let t = t.clone();
                        let m = Matrix([1.0, 0.0, 0.0, 1.0, num("x"), num("y")]).then(m);
                        self.element(&t, m, &st, Some(e));
                    }
                }
                "text" => self.text(e, m, &st),
                "path" => {
                    if let Some(d) = e.attr("d") {
                        self.draw(parse_path(d, m.scale()), m, &st);
                    }
                }
                "rect" => {
                    let (rx, ry) = (
                        e.attr("rx").map(|_| num("rx")),
                        e.attr("ry").map(|_| num("ry")),
                    );
                    let (rx, ry) = (rx.or(ry).unwrap_or(0.0), ry.or(rx).unwrap_or(0.0));
                    self.draw(
                        rect_path(num("x"), num("y"), num("width"), num("height"), rx, ry),
                        m,
                        &st,
                    );
                }
                "circle" => {
                    let r = num("r");
                    self.draw(ellipse(num("cx"), num("cy"), r, r, m.scale()), m, &st)
                }
                "ellipse" => {
                    let (rx, ry) = (num("rx"), num("ry"));
                    self.draw(ellipse(num("cx"), num("cy"), rx, ry, m.scale()), m, &st)
                }
                "line" => {
                    let pts = alloc::vec![(num("x1"), num("y1")), (num("x2"), num("y2"))];
                    let st = Style {
                        fill: Paint::None,
                        ..st.clone()
                    };
                    self.draw(alloc::vec![(pts, false)], m, &st);
                }
                "polyline" | "polygon" => {
                    let n = e.attr("points").map(numbers).unwrap_or_default();
                    let pts: Vec<(f64, f64)> =
                        n.as_chunks::<2>().0.iter().map(|p| (p[0], p[1])).collect();
                    self.draw(alloc::vec![(pts, e.name == "polygon")], m, &st);
                }
                // defs, gradients, style, title, …: not drawn.
                _ => {}
            }
            // An HTML parser does not close `<circle/>` and friends in inline
            // SVG, so later siblings can end up inside a shape: draw them.
            if matches!(
                e.name.as_str(),
                "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon"
            ) {
                for c in &e.children {
                    if let Node::Element(c) = c {
                        self.element(c, m, parent, None);
                    }
                }
            }
        }
        self.depth -= 1;
    }
}

/// Length attribute in pixels (`px`, unitless, `pt`, `em`; `%` and others
/// are ignored).
fn length(v: Option<&str>) -> Option<f64> {
    let v = v?.trim();
    let (n, len) = number(v);
    if len == 0 {
        return None;
    }
    let unit = v[len..].trim();
    let px = match unit {
        "" | "px" => n,
        "pt" => n * 4.0 / 3.0,
        "em" => n * 16.0,
        "in" => n * 96.0,
        "cm" => n * 96.0 / 2.54,
        "mm" => n * 96.0 / 25.4,
        _ => return None,
    };
    (px > 0.0).then_some(px)
}

/// `viewBox`: left, top, width and height.
fn view_box(e: &Element) -> Option<(f64, f64, f64, f64)> {
    let v = e.attr("viewBox").map(numbers)?;
    (v.len() == 4 && v[2] > 0.0 && v[3] > 0.0).then(|| (v[0], v[1], v[2], v[3]))
}

/// Takes `view` to a `w`×`h` viewport, keeping its proportions (xMidYMid
/// meet) unless told not to.
fn fit_view(e: &Element, view: Option<(f64, f64, f64, f64)>, w: f64, h: f64) -> Matrix {
    let Some((vx, vy, vw, vh)) = view else {
        return Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    };
    let (mut sx, mut sy) = (w / vw, h / vh);
    let stretched = e
        .attr("preserveAspectRatio")
        .is_some_and(|p| p.trim() == "none");
    if !stretched {
        sx = sx.min(sy);
        sy = sx;
    }
    let (tx, ty) = ((w - vw * sx) / 2.0, (h - vh * sy) / 2.0);
    Matrix([sx, 0.0, 0.0, sy, tx - vx * sx, ty - vy * sy])
}

/// Renders an SVG document at its own size (or `size` if given).
pub fn render(data: &[u8], size: Option<(usize, usize)>) -> Result<Image, ImageError> {
    draw(data, size, false)
}

/// Like [`decode`], but a small drawing gets several pixels per pixel, so that
/// it can be enlarged.
pub fn sharp(data: &[u8]) -> Result<Image, ImageError> {
    let full = draw(data, None, true)?;
    let (w, h) = full.natural();
    let longest = w.max(h);
    if longest <= KEPT_SIDE {
        return Ok(full);
    }
    let small = |n: usize| (n * KEPT_SIDE / longest).max(1);
    let mut image = draw(data, Some((small(w), small(h))), false)?;
    image.vector = Some(Rc::new(Vector {
        source: data.to_vec(),
        natural: (w, h),
        last: RefCell::new(None),
    }));
    Ok(image)
}

/// The longest side a drawing is kept at.
const KEPT_SIDE: usize = 512;

fn draw(data: &[u8], size: Option<(usize, usize)>, dense: bool) -> Result<Image, ImageError> {
    let src = core::str::from_utf8(data).map_err(|_| ImageError::Corrupt)?;
    let root = parse_xml(src).ok_or(ImageError::Corrupt)?;
    let vb = view_box(&root);
    let (aw, ah) = (length(root.attr("width")), length(root.attr("height")));
    let (w, h) = match (aw, ah, vb) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(v)) => (w, w * v.3 / v.2),
        (None, Some(h), Some(v)) => (h * v.2 / v.3, h),
        (None, None, Some(v)) => (v.2, v.3),
        (Some(w), None, None) => (w, 150.0),
        (None, Some(h), None) => (300.0, h),
        (None, None, None) => (300.0, 150.0),
    };
    // Without a `viewBox` a drawing asked for at another size is still scaled.
    let vb = vb.or(size.map(|_| (0.0, 0.0, w, h)));
    let (w, h) = match size {
        Some((sw, sh)) => (sw as f64, sh as f64),
        None => (w, h),
    };
    let density = match dense {
        true => (1..8).find(|d| w.max(h) * *d as f64 >= 128.0).unwrap_or(8),
        false => 1,
    };
    let k = (MAX_SIDE / w.max(h)).min(density as f64);
    let (w, h) = (round(w * k).max(1.0), round(h * k).max(1.0));
    let m = match vb {
        Some(_) => fit_view(&root, vb, w, h),
        None => Matrix([k, 0.0, 0.0, k, 0.0, 0.0]),
    };
    let mut rules = Vec::new();
    let mut servers = Vec::new();
    collect(&root, &root, &mut rules, &mut servers);
    let mut r = Renderer {
        root: &root,
        rules,
        servers,
        img: Image::new(w as usize, h as usize),
        depth: 0,
        view: vb.map_or((w / k, h / k), |v| (v.2, v.3)),
        masks: 8,
    };
    let initial = Style::initial();
    // The root's own attributes apply; its transform does not exist in SVG 1.1.
    for c in &root.children {
        if let Node::Element(c) = c {
            let st = element_style(&root, &initial, &r.rules, &r.servers);
            r.element(c, m, &st, None);
        }
    }
    r.img.density = density;
    Ok(r.img)
}

pub fn decode(data: &[u8]) -> Result<Image, ImageError> {
    render(data, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_drawing_is_kept_small_and_drawn_again_when_shown_larger() {
        let img =
            sharp(br#"<svg width="2000" height="1000"><rect width="2000" height="1000"/></svg>"#)
                .unwrap();
        assert_eq!(
            (img.width, img.height, img.natural()),
            (512, 256, (2000, 1000))
        );
        let big = img.vector.unwrap().at(1000, 500).unwrap();
        assert_eq!((big.width, big.get(999, 499)[3]), (1000, 255));
    }

    fn px(img: &Image, x: usize, y: usize) -> [u8; 4] {
        img.get(x, y)
    }

    #[test]
    fn use_draws_a_plain_shape_moved() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
              <defs><rect id="r" width="5" height="10" fill="red"/></defs>
              <use href="#r" x="10"/>
            </svg>"##;
        let img = decode(svg).unwrap();
        assert_eq!(px(&img, 2, 5)[3], 0);
        assert_eq!(px(&img, 12, 5), [255, 0, 0, 255]);
    }

    #[test]
    fn hsl_colours() {
        assert_eq!(color("hsl(12, 93%, 43%)", [0; 3]), Some([212, 48, 8]));
        assert_eq!(color("hsl(240deg 100% 50%)", [0; 3]), Some([0, 0, 255]));
    }

    #[test]
    fn shapes_viewbox_and_colours() {
        let svg = br##"<?xml version="1.0"?>
            <svg xmlns="http://www.w3.org/2000/svg" width="40" height="20" viewBox="0 0 20 10">
              <style>.blue { fill: #00f }</style>
              <rect width="10" height="10" fill="red"/>
              <circle cx="15" cy="5" r="4" class="blue"/>
            </svg>"##;
        let img = decode(svg).unwrap();
        assert_eq!((img.width, img.height), (40, 20));
        // viewBox scaled ×2: the red square covers x 0..20.
        assert_eq!(px(&img, 10, 10), [255, 0, 0, 255]);
        assert_eq!(px(&img, 30, 10), [0, 0, 255, 255]);
        // Outside every shape: transparent.
        assert_eq!(px(&img, 21, 1)[3], 0);
        // Anti-aliased circle edge: some pixels are partly covered.
        let partial = (20..40)
            .flat_map(|x| (0..20).map(move |y| (x, y)))
            .filter(|&(x, y)| (1..255).contains(&px(&img, x, y)[3]))
            .count();
        assert!(partial > 8, "{partial}");
    }

    #[test]
    fn a_mask_hides_what_it_does_not_cover() {
        let svg = r##"<svg width="2" height="1"><mask id="m"><rect width="1" height="1" fill="#fff"/></mask>
            <rect width="2" height="1" mask="url(#m)"/></svg>"##;
        let img = super::draw(svg.as_bytes(), None, false).unwrap();
        assert_eq!((img.rgba[3], img.rgba[7]), (255, 0));
    }

    #[test]
    fn a_curve_drawn_large_is_cut_finely() {
        assert!(ellipse(0.0, 0.0, 5.0, 5.0, 10.0)[0].0.len() >= 100);
        assert!(parse_path("M0 0C0 5 5 10 10 10", 10.0)[0].0.len() > 60);
    }

    #[test]
    fn paths_transforms_and_fill_rules() {
        // A square with a hole: even-odd leaves the middle empty, non-zero
        // (same direction) fills it.
        let d = "M0 0H30V30H0Z M10 10h10v10h-10z";
        let make = |rule: &str| {
            alloc::format!(
                "<svg width='30' height='30'><g transform='translate(0,0) scale(1)'><path d='{d}' fill-rule='{rule}' fill='#000'/></g></svg>"
            )
        };
        let eo = decode(make("evenodd").as_bytes()).unwrap();
        assert_eq!(px(&eo, 15, 15)[3], 0);
        assert_eq!(px(&eo, 5, 5)[3], 255);
        let nz = decode(make("nonzero").as_bytes()).unwrap();
        assert_eq!(px(&nz, 15, 15)[3], 255);
        // Curves and arcs stay inside their bounds; stroke widens a line.
        let svg = b"<svg width='50' height='50'><path d='M5 25 C5 5 45 5 45 25 A20 20 0 0 1 5 25' fill='none' stroke='green' stroke-width='4'/>\
                    <line x1='0' y1='48' x2='50' y2='48' stroke='#000' stroke-width='2'/></svg>";
        let img = decode(svg).unwrap();
        assert_eq!(px(&img, 25, 47), [0, 0, 0, 255]);
        assert!(px(&img, 25, 44)[3] > 200, "{:?}", px(&img, 25, 44)); // arc bottom near y 45
        assert_eq!(px(&img, 25, 25)[3], 0); // inside: no fill
        // A thick stroked circle is solid all round (no cancelling pieces).
        let ring = decode(b"<svg width='24' height='24'><circle cx='12' cy='12' r='8' fill='none' stroke='#575757' stroke-width='3'/></svg>").unwrap();
        for (x, y) in [(12, 4), (19, 12), (12, 19), (4, 12)] {
            assert_eq!(px(&ring, x, y), [0x57, 0x57, 0x57, 255], "({x}, {y})");
        }
    }

    #[test]
    fn gradients_blend_their_stops_and_follow_references() {
        let svg = br##"<svg width="100" height="10"><linearGradient id="a">
            <stop stop-color="#f00"/><stop offset="1" style="stop-color:#f00;stop-opacity:0"/>
            </linearGradient><radialGradient id="r" href="#a"/>
            <linearGradient id="b" xlink:href="#a"/>
            <rect width="100" height="5" fill="url(#b)"/>
            <rect y="5" width="100" height="5" fill="url(#r)"/></svg>"##;
        let img = decode(svg).unwrap();
        assert!(img.get(0, 2)[3] > 240 && img.get(99, 2)[3] < 10);
        assert!((100..160).contains(&img.get(50, 2)[3]));
        assert!(img.get(50, 7)[3] > 200 && img.get(0, 7)[3] < 20);
    }

    #[test]
    fn use_gradients_and_hidden_elements() {
        let svg = br##"<svg width="10" height="10">
            <defs><linearGradient id="g"><stop offset="0" stop-color="#0f0"/><stop offset="1" stop-color="#0f0"/></linearGradient>
            <rect id="r" width="5" height="10"/></defs>
            <use href="#r" fill="url(#g)"/>
            <use xlink:href="#r" x="5" style="fill:#00f"/>
            <rect width="10" height="10" fill="red" display="none"/>
        </svg>"##;
        let img = decode(svg).unwrap();
        assert_eq!(px(&img, 2, 5), [0, 255, 0, 255]);
        assert_eq!(px(&img, 7, 5), [0, 0, 255, 255]);
    }

    #[test]
    fn text_is_placed_anchored_and_split_into_spans() {
        // The ink's left, right, top and bottom.
        let ink = |body: &str| {
            let svg = alloc::format!("<svg width='200' height='60'>{body}</svg>");
            let img = super::draw(svg.as_bytes(), None, false).unwrap();
            let mut b = [200, 0, 60, 0];
            for (i, p) in img.rgba.as_chunks::<4>().0.iter().enumerate() {
                if p[3] > 127 {
                    let (x, y) = (i % img.width, i / img.width);
                    b = [b[0].min(x), b[1].max(x), b[2].min(y), b[3].max(y)];
                }
            }
            b
        };
        let start = ink("<text x='100' y='40' font-size='20'>HH</text>");
        assert!((100..106).contains(&start[0]) && (38..43).contains(&start[3]));
        let end = ink("<text x='100' y='40' font-size='20' text-anchor='end'>HH</text>");
        assert!((95..101).contains(&end[1]));
        let middle = ink("<text x='100' y='40' font-size='20' text-anchor='middle'> HH </text>");
        assert!(middle[0] < 90 && middle[1] > 110 && (middle[0] + middle[1]).abs_diff(200) < 4);
        let span =
            ink("<text x='10' y='20'>H<tspan dx='50' dy='1em' font-size='20'>H</tspan></text>");
        assert!(span[1] > 70 && (38..43).contains(&span[3]));
    }

    #[test]
    fn hostile_input_does_not_panic() {
        for svg in [
            &b"<svg"[..],
            b"<svg width='1e9' height='1e9'><path d='M0 0 L1e300 1e300 Z'/></svg>",
            b"<svg><path d='M 1 1 C 2'/></svg>",
            b"<svg><g><g><g></svg>",
            b"<svg width='10' height='10'><path d='M0 0 A 0 0 0 1 1 5 5 a1 1 0 01 2 2'/></svg>",
            b"<svg width='5' height='5'><use href='#x' id='x'/></svg>",
        ] {
            let _ = decode(svg);
        }
    }

    #[test]
    fn use_of_a_symbol_takes_the_size_of_the_use() {
        let svg = b"<svg width='20' height='20'><symbol id='s' viewBox='0 0 10 10'>\
                    <rect width='10' height='10' fill='#f00'/></symbol>\
                    <use href='#s' width='20' height='20'/></svg>";
        let img = decode(svg).unwrap();
        let (w, d) = (img.width, img.density);
        assert_eq!(img.natural(), (20, 20));
        assert_eq!(px(&img, w - 2 * d, w - 2 * d), [255, 0, 0, 255]);
    }

    #[test]
    fn small_and_viewbox_only_drawings_keep_their_proportions() {
        let small = decode(b"<svg width='16' height='8'><rect width='16' height='8'/></svg>");
        assert_eq!(small.unwrap().natural(), (16, 8));
        let free = decode(b"<svg viewBox='0 0 40 20'><rect width='40' height='20'/></svg>");
        let (w, h) = free.unwrap().natural();
        assert_eq!(w, 2 * h);
    }
}
