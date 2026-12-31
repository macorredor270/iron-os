//! What the page's scripts reach of the document: the natives under the
//! classes of `dom.js`. Each takes the node as `this`; the tree itself is an
//! [`iron_dom::Document`] the engine holds while scripts run.

use crate::scrollers::Offsets;
use crate::webgl;
use alloc::collections::BTreeMap;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_css::ADOPTS;
use iron_css::{Color, Length, StyleMap, Stylesheet, SvgPaint, TextTransform};
use iron_dom::{
    Attribute, Document, ElementData, Namespace, NodeId, NodeKind, SHADOW,
    TEMPLATE_CONTENT as FRAGMENT,
};
use iron_image::Image;
use iron_js::{Engine, JsError, Value};
use iron_layout::{LayoutBox, Rect};

/// The window a page is shown in, in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub width: i32,
    pub height: i32,
    pub scroll: i32,
}

impl Default for View {
    fn default() -> Self {
        View {
            width: 1024,
            height: 768,
            scroll: 0,
        }
    }
}

/// What the engine holds for the natives.
#[derive(Default)]
pub(crate) struct Host {
    pub dom: Document,
    pub view: View,
    /// Where a script scrolled the page to.
    scrolled: Option<i32>,
    /// The offsets of the boxes that scroll, and whether a script moved one.
    boxes: Offsets,
    boxes_moved: bool,
    geometry: Option<Geometry>,
    /// The document of the geometry before.
    spare: Option<Document>,
    /// What the last layout leaves for the next.
    kept: iron_layout::Kept,
    /// The names of elements that scripts were told of: by value, the
    /// attributes and tags that had it.
    names: BTreeMap<String, Vec<(&'static str, String)>>,
    /// The styles of the one element last asked for, and of those above it.
    single: Option<((u64, i32, i32), StyleMap)>,
    /// The layout tree behind [`text_rects`], kept apart from the boxes.
    lines: Option<((u64, i32, i32), Option<LayoutBox>)>,
    /// The fonts loaded for the page.
    fonts: Rc<iron_font::FontBook>,
    /// The browser's sheet, the page's and what the cascade keeps of both.
    sheets: Option<(Stylesheet, iron_css::PageSheets, iron_css::RuleCache)>,
    /// Sizes of the boxes that `@container` asks for, in the last layout.
    containers: BTreeMap<usize, (i32, i32)>,
    /// Pictures of the canvases that have a context, by node.
    pub(crate) canvases: BTreeMap<usize, Rc<Image>>,
    /// The canvases with a WebGL context, which `canvases` then lacks.
    pub(crate) gl: BTreeMap<usize, webgl::Gl>,
    /// Decoded `<img>` pictures, and whether scripts may not read them.
    pub(crate) images: BTreeMap<usize, (Rc<Image>, bool)>,
    /// What scripts downloaded, by address, so that it is brought once; the
    /// painter takes it from here. The flag: a redirect left the origin.
    pictures: BTreeMap<String, (Option<Rc<Image>>, bool)>,
    /// Canvases that drew something scripts may not read.
    pub(crate) tainted: BTreeSet<usize>,
    /// The samples and decoders of `<video>`, `<audio>` and MediaSource.
    pub(crate) media: crate::media::Media,
    /// A canvas got new pixels since the browser last asked.
    pub(crate) drawn: bool,
    /// Layouts done since the host last handed over control.
    layouts: usize,
}

/// The document as it is laid out, for scripts that measure it.
struct Geometry {
    of: (u64, i32, i32),
    /// The document as it is shown.
    dom: Document,
    styles: StyleMap,
    /// The style sheets they come from.
    sheets: iron_css::PageSheets,
    laid: Option<Laid>,
}

#[cfg_attr(test, derive(PartialEq))]
struct Laid {
    height: i32,
    /// Border and padding boxes by node, in document coordinates.
    boxes: BTreeMap<usize, (Rect, Rect)>,
    areas: Vec<(NodeId, Rect)>,
    /// For each box that clips: its offset, scroll size and how far it goes.
    scrollers: BTreeMap<usize, Scrolled>,
}

type Scrolled = ((i32, i32), (i32, i32), (i32, i32));

/// Layouts one task may force before it gets the last one again.
// shortcut: a page that alternates writes and reads sees old sizes past
// this; lay out incrementally to lift it.
const MAX_LAYOUTS: usize = 200;

pub(crate) fn document(engine: &Engine) -> Option<&Document> {
    engine.host::<Host>().map(|host| &host.dom)
}

pub(crate) fn document_mut(engine: &mut Engine) -> Option<&mut Document> {
    engine.host_mut::<Host>().map(|host| &mut host.dom)
}

/// The sheets the page's scripts were styled with.
pub(crate) fn sheets(engine: &Engine) -> Option<&iron_css::PageSheets> {
    let (_, author, _) = engine.host::<Host>()?.sheets.as_ref()?;
    Some(author)
}

/// The fonts to measure text with changed.
pub(crate) fn set_fonts(engine: &mut Engine, fonts: Rc<iron_font::FontBook>) {
    if let Some(host) = engine.host_mut::<Host>() {
        host.fonts = fonts;
        host.geometry = None;
        host.kept = Default::default();
    }
}

/// Lends the document to the engine until [`give_back`].
pub(crate) fn lend(engine: &mut Engine, dom: &mut Document, view: Option<View>) {
    let mut host = engine.take_host::<Host>().unwrap_or_default();
    host.dom = core::mem::take(dom);
    host.layouts = 0;
    if let Some(view) = view {
        host.view = view;
    }
    engine.set_host(host);
}

pub(crate) fn give_back(engine: &mut Engine, dom: &mut Document) {
    if let Some(host) = engine.host_mut::<Host>() {
        *dom = core::mem::take(&mut host.dom);
    }
}

/// Tells a resting page the size of its window and how far it is scrolled.
pub fn set_view(engine: &mut Engine, view: View) {
    if let Some(host) = engine.host_mut::<Host>() {
        host.view = view;
    }
}

/// Takes the offsets of the boxes the user scrolled.
pub(crate) fn set_boxes(engine: &mut Engine, offsets: &Offsets) {
    if let Some(host) = engine.host_mut::<Host>() {
        host.boxes = offsets.clone();
        if let Some(geometry) = &mut host.geometry {
            geometry.laid = None;
        }
    }
}

/// The offsets of the boxes, if a script changed one since the last call.
pub(crate) fn take_boxes(engine: &mut Engine) -> Option<Offsets> {
    let host = engine.host_mut::<Host>()?;
    core::mem::take(&mut host.boxes_moved).then(|| host.boxes.clone())
}

/// Where scripts scrolled the page to since the last call.
pub(crate) fn take_scroll(engine: &mut Engine) -> Option<i32> {
    engine.host_mut::<Host>()?.scrolled.take()
}

/// What the canvas at `id` shows.
pub(crate) fn canvas(engine: &Engine, id: NodeId) -> Option<Rc<Image>> {
    let host = engine.host::<Host>()?;
    if host.media.shows(id.0) {
        return host.images.get(&id.0).map(|(image, _)| image.clone());
    }
    match host.gl.get(&id.0) {
        Some(gl) => Some(gl.picture()),
        None => host.canvases.get(&id.0).cloned(),
    }
}

/// Whether a canvas changed since the last call.
pub(crate) fn take_drawn(engine: &mut Engine) -> bool {
    engine.host_mut::<Host>().is_some_and(|host| {
        let shown = host
            .gl
            .values_mut()
            .fold(false, |any, gl| gl.present() | any);
        core::mem::take(&mut host.drawn) | shown
    })
}

pub(crate) type Picture = (Option<Rc<Image>>, bool);

pub(crate) fn picture(engine: &Engine, url: &str) -> Option<Picture> {
    engine.host::<Host>()?.pictures.get(url).cloned()
}

/// Every picture scripts downloaded on this page.
pub(crate) fn pictures(engine: &Engine) -> Vec<(String, Picture)> {
    engine.host::<Host>().map_or_else(Vec::new, |host| {
        host.pictures
            .iter()
            .map(|(u, p)| (u.clone(), p.clone()))
            .collect()
    })
}

/// Whether the pictures lent to scripts may grow by `image`: a page can ask
/// for any number of them.
pub(crate) fn picture_fits(engine: &Engine, image: &Rc<Image>) -> bool {
    engine.host::<Host>().is_some_and(|host| {
        let held: BTreeMap<*const Image, usize> = host
            .images
            .values()
            .map(|(i, _)| (Rc::as_ptr(i), i.width * i.height))
            .chain([(Rc::as_ptr(image), image.width * image.height)])
            .collect();
        held.len() <= 512 && held.values().sum::<usize>() <= 2 * CANVAS_PIXELS
    })
}

/// The pixels `drawImage` reads: a drawing kept small is drawn again at its
/// natural size.
fn readable(image: &Rc<Image>) -> Rc<Image> {
    let (w, h) = image.natural();
    let full = image.vector.as_ref().and_then(|v| v.at(w, h));
    full.unwrap_or_else(|| image.clone())
}

/// What `drawImage` finds for the element `id` from now on.
pub(crate) fn set_picture(
    engine: &mut Engine,
    id: NodeId,
    downloaded: Option<(String, Picture)>,
    shown: Option<(Rc<Image>, bool)>,
) {
    if let Some(host) = engine.host_mut::<Host>() {
        match shown {
            Some(shown) => host.images.insert(id.0, shown),
            None => host.images.remove(&id.0),
        };
        host.pictures.extend(downloaded);
    }
}

/// Lends the page's pictures to `drawImage`.
pub(crate) fn set_images(engine: &mut Engine, images: BTreeMap<usize, (Rc<Image>, bool)>) {
    if let Some(host) = engine.host_mut::<Host>() {
        host.images.extend(images);
    }
}

/// Pixels all canvases of a page may hold together.
pub(crate) const CANVAS_PIXELS: usize = 4096 * 4096;

fn floats(text: &str) -> Vec<f64> {
    text.split_ascii_whitespace()
        .filter_map(|n| n.parse().ok())
        .collect()
}

/// `x y x y;x y ...`
fn polys(text: &str) -> iron_image::canvas::Polys {
    text.split(';')
        .map(|sub| {
            floats(sub)
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[x, y]| (x, y))
                .collect()
        })
        .collect()
}

/// The colour a paint gives at device pixel `(x, y)`. `0 r g b a` is flat;
/// `1` a gradient and `2` a picture, both after the matrix back to their own
/// space.
fn paint_at(p: &[f64], source: Option<&Image>, alpha: f64, x: f64, y: f64) -> [u8; 4] {
    let n = |i: usize| p.get(i).copied().unwrap_or(0.0);
    let back = |x: f64, y: f64| (n(1) * x + n(3) * y + n(5), n(2) * x + n(4) * y + n(6));
    let mut c = [0.0; 4];
    match n(0) as u8 {
        0 => c = [n(1), n(2), n(3), n(4)],
        // A pattern: the picture, over and over.
        3 => {
            if let Some(img) = source {
                let (u, v) = back(x, y);
                let tile = |v: f64, size: usize, repeats: bool| {
                    let v = iron_font::math::floor(v as f32) as i64;
                    match repeats {
                        true => Some(v.rem_euclid(size as i64) as usize),
                        false => usize::try_from(v).ok().filter(|&v| v < size),
                    }
                };
                let u = tile(u * n(9), img.width, n(7) != 0.0);
                let v = tile(v * n(10), img.height, n(8) != 0.0);
                if let (Some(u), Some(v)) = (u, v) {
                    c = img.get(u, v).map(f64::from);
                }
            }
        }
        1 => {
            let (px, py) = back(x, y);
            let (x0, y0, r0, x1, y1, r1) = (n(8), n(9), n(10), n(11), n(12), n(13));
            let (dx, dy, dr) = (x1 - x0, y1 - y0, r1 - r0);
            let (qx, qy) = (px - x0, py - y0);
            let t = if n(7) == 2.0 {
                // Conic: the turns from the start angle, which is `r0` here.
                let turns = (atan2(qy, qx) - r0) / core::f64::consts::TAU;
                let part = turns - turns as i64 as f64;
                Some(if part < 0.0 { part + 1.0 } else { part })
            } else if n(7) == 0.0 {
                let len = dx * dx + dy * dy;
                (len > 0.0).then(|| (qx * dx + qy * dy) / len)
            } else {
                // The largest circle of the family that passes through the point.
                let a = dx * dx + dy * dy - dr * dr;
                let b = qx * dx + qy * dy + r0 * dr;
                let k = qx * qx + qy * qy - r0 * r0;
                let pick = |t: &f64| r0 + t * dr >= 0.0;
                if a.abs() < 1e-9 {
                    Some(k / (2.0 * b)).filter(pick)
                } else {
                    let d = b * b - a * k;
                    (d >= 0.0)
                        .then(|| iron_font::math::sqrt(d as f32) as f64)
                        .and_then(|d| {
                            let (u, v) = ((b + d) / a, (b - d) / a);
                            [u.max(v), u.min(v)].into_iter().find(pick)
                        })
                }
            };
            let stops = p.get(14..).unwrap_or_default().as_chunks::<5>().0;
            if let (Some(t), Some(first)) = (t, stops.first()) {
                let mut low = first;
                let mut high = first;
                for s in stops {
                    high = s;
                    if s[0] >= t {
                        break;
                    }
                    low = s;
                }
                let span = high[0] - low[0];
                let f = if span > 0.0 {
                    ((t - low[0]) / span).clamp(0.0, 1.0)
                } else {
                    f64::from(u8::from(t >= high[0]))
                };
                for i in 0..4 {
                    c[i] = low[i + 1] + (high[i + 1] - low[i + 1]) * f;
                }
            }
        }
        _ => {
            if let Some(img) = source {
                let (u, v) = back(x, y);
                // Kept inside the source rectangle and the picture.
                let u = u.min(n(7) + n(9) - 0.5).max(n(7)).max(0.0) as usize;
                let v = v.min(n(8) + n(10) - 0.5).max(n(8)).max(0.0) as usize;
                let px = img.get(u.min(img.width - 1), v.min(img.height - 1));
                c = px.map(f64::from);
            }
        }
    }
    c[3] *= alpha;
    c.map(|v| v.clamp(0.0, 255.0) as u8)
}

/// Within 0.005 radians, enough for a colour.
fn atan2(y: f64, x: f64) -> f64 {
    use core::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
    let abs = |v: f64| if v < 0.0 { -v } else { v };
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    let steep = abs(y) > abs(x);
    let z = if steep { abs(x / y) } else { abs(y / x) };
    let mut a = FRAC_PI_4 * z + 0.273 * z * (1.0 - z);
    if steep {
        a = FRAC_PI_2 - a;
    }
    if x < 0.0 {
        a = PI - a;
    }
    if y < 0.0 { -a } else { a }
}

/// A fill that filters, a shadow or a composite operation shape: drawn on a
/// layer of its own, then put on the canvas.
fn layered(
    img: &mut Image,
    shape: &iron_image::canvas::Polys,
    even_odd: bool,
    clips: &[(iron_image::canvas::Polys, bool)],
    mode: &str,
    filters: &[iron_css::Filter],
    paint: &dyn Fn(f64, f64) -> [u8; 4],
) {
    let reach = filters.iter().fold(0, |sum, f| {
        sum + match *f {
            iron_css::Filter::Blur(r) => r * 3,
            iron_css::Filter::DropShadow { dx, dy, blur, .. } => dx.abs().max(dy.abs()) + blur * 3,
            _ => 0,
        }
    });
    let mut bounds = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for &(x, y) in shape.iter().flatten() {
        bounds = [
            bounds[0].min(x),
            bounds[1].min(y),
            bounds[2].max(x),
            bounds[3].max(y),
        ];
    }
    let reach = f64::from(reach.min(1000));
    let (w, h) = (img.width as f64, img.height as f64);
    let left = (bounds[0] - reach).clamp(-reach, w + reach) as i32;
    let top = (bounds[1] - reach).clamp(-reach, h + reach) as i32;
    let right = (bounds[2] + reach + 1.0).clamp(-reach, w + reach) as i32;
    let bottom = (bounds[3] + reach + 1.0).clamp(-reach, h + reach) as i32;
    let (lw, lh) = (
        (right - left).max(0) as usize,
        (bottom - top).max(0) as usize,
    );
    // shortcut: a shadow costs its whole area on every fill.
    if lw * lh > CANVAS_PIXELS {
        return;
    }
    let mut layer = Image::new(lw, lh);
    let (ox, oy) = (f64::from(left), f64::from(top));
    let moved = shape
        .iter()
        .map(|p| p.iter().map(|&(x, y)| (x - ox, y - oy)).collect())
        .collect();
    iron_image::canvas::fill(&mut layer, &moved, even_odd, &[], false, &|x, y| {
        paint(x + ox, y + oy)
    });
    iron_paint::filter_rgba(lw, &mut layer.rgba, filters);
    iron_image::canvas::composite(img, &layer, (left, top), clips, mode);
}

/// The `canvas` native: `this` is the element, the first argument the job.
fn canvas_call(e: &mut Engine, this: &Value, args: &[Value]) -> Value {
    let op = text_arg(e, args, 0);
    let arg = |i: usize| text_arg(e, args, i);
    if op == "color" {
        return match iron_css::parse_color(&arg(1)) {
            Some(c) => numbers(e, &[c.r.into(), c.g.into(), c.b.into(), c.a.into()]),
            None => Value::Null,
        };
    }
    if op == "strokes" {
        let mut out = Vec::new();
        for c in arg(1).chars().take(1) {
            out.push((iron_font::advance(c, false) * 1000.0) as i32);
            iron_font::strokes(c, &mut |a, b, c, d| {
                out.extend([a, b, c, d].map(|v| (v * 1000.0) as i32));
            });
        }
        return numbers(e, &out);
    }
    let Some(id) = node_of(e, this) else {
        return Value::Null;
    };
    match op.as_str() {
        "open" => {
            let side = |i: usize| {
                floats(&arg(i))
                    .first()
                    .map_or(0, |&v| v.clamp(0.0, 4096.0) as usize)
            };
            let (w, h) = (side(1), side(2));
            let Some(host) = e.host_mut::<Host>() else {
                return Value::Null;
            };
            host.canvases.remove(&id.0);
            host.tainted.remove(&id.0);
            let used: usize = host.canvases.values().map(|i| i.width * i.height).sum();
            host.drawn = true;
            if w > 0 && h > 0 && used + w * h <= CANVAS_PIXELS {
                host.canvases.insert(id.0, Rc::new(Image::new(w, h)));
            }
            Value::Null
        }
        "fill" => {
            let shape = polys(&arg(1));
            let paint = floats(&arg(2));
            let alpha = floats(&arg(3)).first().copied().unwrap_or(1.0);
            let even_odd = arg(4) == "evenodd";
            let erase = arg(5) == "erase";
            // One clip per line, its rule first.
            let clips: Vec<_> = arg(6)
                .lines()
                .map(|l| (polys(l.get(1..).unwrap_or("")), l.starts_with('e')))
                .collect();
            let source = args.get(7).and_then(|v| node_of(e, v));
            let mode = arg(8);
            let filters = iron_css::parse_filters(&arg(9), 16).unwrap_or_default();
            let plain = erase || (filters.is_empty() && matches!(&*mode, "" | "source-over"));
            let Some(host) = e.host_mut::<Host>() else {
                return Value::Null;
            };
            let source = source.and_then(|s| {
                let (image, tainted) = host.source(s.0)?;
                if tainted {
                    host.tainted.insert(id.0);
                }
                Some(image)
            });
            if let Some(img) = host.canvases.get_mut(&id.0) {
                host.drawn = true;
                let paint = |x, y| paint_at(&paint, source.as_deref(), alpha, x, y);
                let img = Rc::make_mut(img);
                if plain {
                    iron_image::canvas::fill(img, &shape, even_odd, &clips, erase, &paint);
                } else {
                    layered(img, &shape, even_odd, &clips, &mode, &filters, &paint);
                }
            }
            Value::Null
        }
        "get" | "put" => {
            let at: Vec<i64> = floats(&arg(1)).iter().map(|&v| v as i64).collect();
            let &[x, y, w, h] = at.as_slice() else {
                return Value::Null;
            };
            if w <= 0 || h <= 0 || w.saturating_mul(h) > 1 << 22 {
                return Value::Null;
            }
            let data = if op == "put" {
                floats(&arg(2))
            } else {
                Vec::new()
            };
            let Some(host) = e.host_mut::<Host>() else {
                return Value::Null;
            };
            host.drawn |= op == "put";
            if op == "get" && host.tainted.contains(&id.0) {
                return Value::Bool(false);
            }
            let Some(img) = host.canvases.get_mut(&id.0) else {
                return Value::Null;
            };
            let img = Rc::make_mut(img);
            let mut out = Vec::new();
            for i in 0..(w * h) {
                let (px, py) = (x.saturating_add(i % w), y.saturating_add(i / w));
                let inside = px >= 0 && py >= 0 && px < img.width as i64 && py < img.height as i64;
                if op == "get" {
                    let p = if inside {
                        img.get(px as usize, py as usize)
                    } else {
                        [0; 4]
                    };
                    out.extend(p.map(i32::from));
                } else if let Some(p) = data.get(i as usize * 4..i as usize * 4 + 4)
                    && inside
                {
                    img.set(
                        px as usize,
                        py as usize,
                        [p[0], p[1], p[2], p[3]].map(|v| v as u8),
                    );
                }
            }
            numbers(e, &out)
        }
        // The file's bytes, `false` if scripts may not read the pixels.
        "png" => {
            let Some(host) = e.host::<Host>() else {
                return Value::Null;
            };
            if host.tainted.contains(&id.0) {
                return Value::Bool(false);
            }
            let Some((img, _)) = host.source(id.0) else {
                return Value::Null;
            };
            let png = iron_paint::rgba_png(img.width, img.height, &img.rgba);
            let bytes: Vec<i32> = png.into_iter().map(i32::from).collect();
            numbers(e, &bytes)
        }
        // Natural size, then the size of the decoded pixels.
        "source" => {
            let Some((image, _)) = e.host::<Host>().and_then(|h| h.images.get(&id.0)) else {
                return Value::Null;
            };
            let (w, h) = image.natural();
            let pixels = readable(image);
            let sizes = [w, h, pixels.width, pixels.height].map(|v| v as i32);
            numbers(e, &sizes)
        }
        _ => Value::Null,
    }
}

impl Host {
    /// The pixels `drawImage` and `texImage2D` take from an element, and
    /// whether scripts may not read them.
    pub(crate) fn source(&self, id: usize) -> Option<(Rc<Image>, bool)> {
        if let Some(gl) = self.gl.get(&id) {
            return Some((gl.picture(), false));
        }
        match self.canvases.get(&id) {
            Some(image) => Some((image.clone(), self.tainted.contains(&id))),
            None => self
                .images
                .get(&id)
                .map(|(image, tainted)| (readable(image), *tainted)),
        }
    }
}

/// Registers the natives as the global `$iron_dom`, which `dom.js` takes.
pub(crate) fn install(engine: &mut Engine) {
    let object = engine.create_object();
    for &(name, function) in NATIVES {
        engine.define_method(&object, name, function);
    }
    engine.set_global_value("$iron_dom", object);
}

type Native = fn(&mut Engine, Value, &[Value]) -> Result<Value, JsError>;

const NATIVES: &[(&str, Native)] = &[
    ("parentNode", |e, this, _| nav(e, this, visible_parent)),
    ("parentElement", |e, this, _| {
        nav(e, this, |dom, id| {
            visible_parent(dom, id).filter(|&p| is_element(dom, p))
        })
    }),
    ("firstChild", |e, this, _| {
        nav(e, this, |dom, id| kids(dom, id).next())
    }),
    ("lastChild", |e, this, _| {
        nav(e, this, |dom, id| kids(dom, id).last())
    }),
    ("nextSibling", |e, this, _| {
        nav(e, this, |dom, id| sibling(dom, id, true, false))
    }),
    ("previousSibling", |e, this, _| {
        nav(e, this, |dom, id| sibling(dom, id, false, false))
    }),
    ("firstElementChild", |e, this, _| {
        nav(e, this, |dom, id| {
            kids(dom, id).find(|&c| is_element(dom, c))
        })
    }),
    ("lastElementChild", |e, this, _| {
        nav(e, this, |dom, id| {
            kids(dom, id).filter(|&c| is_element(dom, c)).last()
        })
    }),
    ("nextElementSibling", |e, this, _| {
        nav(e, this, |dom, id| sibling(dom, id, true, true))
    }),
    ("previousElementSibling", |e, this, _| {
        nav(e, this, |dom, id| sibling(dom, id, false, true))
    }),
    ("root", |e, this, _| {
        nav(e, this, |dom, id| Some(root(dom, id)))
    }),
    ("inside", |e, this, _| {
        // The element a fragment kept in the tree belongs to.
        nav(e, this, |dom, id| dom.parent(id))
    }),
    ("content", template_content),
    ("shadow", shadow_root),
    ("adopt", adopt),
    ("childNodes", |e, this, _| {
        list(e, this, |dom, id| kids(dom, id).collect())
    }),
    ("children", |e, this, _| {
        list(e, this, |dom, id| {
            kids(dom, id).filter(|&c| is_element(dom, c)).collect()
        })
    }),
    ("node", |e, _, args| {
        Ok(match args.first() {
            Some(Value::Number(id)) => element_object(e, NodeId(*id as usize)),
            _ => Value::Null,
        })
    }),
    ("version", |e, _, _| {
        Ok(Value::Number(
            document(e).map_or(0.0, |dom| dom.version() as f64),
        ))
    }),
    ("all", |e, _, args| {
        Ok(match args.first() {
            Some(Value::Object(list)) => e.heap_mut().undefined_like(*list),
            _ => Value::Undefined,
        })
    }),
    ("nodeType", node_type),
    ("tag", |e, this, _| {
        let tag = node_of(e, &this)
            .and_then(|id| document(e)?.element(id))
            .map(|element| Value::str(&element.tag));
        Ok(tag.unwrap_or(Value::Null))
    }),
    ("getText", get_text),
    ("setText", set_text),
    ("getData", |e, this, _| {
        let data = node_of(e, &this).and_then(|id| match &document(e)?.node(id).kind {
            NodeKind::Text(text) | NodeKind::Comment(text) => Some(Value::str(text)),
            _ => None,
        });
        Ok(data.unwrap_or(Value::Null))
    }),
    ("getHtml", |e, this, args| {
        let outer = args.first().is_some_and(Value::truthy);
        let mut out = String::new();
        if let (Some(id), Some(dom)) = (node_of(e, &this), document(e)) {
            if outer {
                write_node(&mut out, dom, id, false);
            } else {
                write_children(&mut out, dom, id);
            }
        }
        Ok(Value::str(&out))
    }),
    ("parse", |e, _, args| {
        // A fragment with what `html` holds, as the content of an element.
        let html = text_arg(e, args, 0);
        let context = args.get(1).and_then(|value| node_of(e, value));
        let fragment = document_mut(e).map(|dom| {
            let mut around = context;
            while let Some(id) =
                around.filter(|&id| dom.element(id).is_none_or(|e| e.tag != "form"))
            {
                around = dom.parent(id);
            }
            // Without an element, or in a fragment, any tag may come.
            let context = context.and_then(|id| dom.element(id));
            let (tag, namespace) = context
                .filter(|e| e.tag != FRAGMENT)
                .map_or(("template", Namespace::Html), |e| {
                    (e.tag.as_str(), e.namespace)
                });
            let source = iron_html::parse_fragment(&html, tag, namespace, around.is_some());
            let fragment = new_element(dom, FRAGMENT);
            if let Ok(source) = source
                && let Some(root) = source.child_element(Document::ROOT, "html")
            {
                import_children(dom, &source, root, fragment);
            }
            fragment
        });
        Ok(fragment.map_or(Value::Null, |id| element_object(e, id)))
    }),
    ("parseDocument", |e, _, args| {
        // The nodes of another document, detached from this one.
        let html = text_arg(e, args, 0);
        let holder = document_mut(e).map(|dom| {
            let holder = new_element(dom, FRAGMENT);
            if let Ok(source) = iron_html::parse_inert(&html) {
                import_children(dom, &source, Document::ROOT, holder);
            }
            holder
        });
        Ok(holder.map_or(Value::Null, |id| element_object(e, id)))
    }),
    ("parseXml", |e, _, args| {
        // Like `parseDocument`, with XML's rules.
        let xml = text_arg(e, args, 0);
        let holder = document_mut(e).map(|dom| {
            let holder = new_element(dom, FRAGMENT);
            if let Ok(source) = iron_html::parse_xml(&xml) {
                import_children(dom, &source, Document::ROOT, holder);
            }
            holder
        });
        Ok(holder.map_or(Value::Null, |id| element_object(e, id)))
    }),
    ("create", |e, _, args| {
        // `create(tag, language)`: `svg`, `math` or nothing for HTML.
        let kind = NodeKind::Element(ElementData {
            tag: text_arg(e, args, 0),
            attributes: Vec::new(),
            namespace: match text_arg(e, args, 1).as_str() {
                "svg" => Namespace::Svg,
                "math" => Namespace::MathMl,
                _ => Namespace::Html,
            },
        });
        let id = document_mut(e).map(|dom| dom.create_detached(kind));
        Ok(id.map_or(Value::Null, |id| element_object(e, id)))
    }),
    ("createDoctype", |e, _, args| {
        let kind = NodeKind::Doctype {
            name: text_arg(e, args, 0),
            public: text_arg(e, args, 1),
            system: text_arg(e, args, 2),
        };
        let id = document_mut(e).map(|dom| dom.create_detached(kind));
        Ok(id.map_or(Value::Null, |id| element_object(e, id)))
    }),
    ("doctype", |e, this, args| {
        // Its name, public or system identifier.
        let part = node_of(e, &this).and_then(|id| match &document(e)?.node(id).kind {
            NodeKind::Doctype {
                name,
                public,
                system,
            } => Some(match text_arg(e, args, 0).as_str() {
                "public" => public.clone(),
                "system" => system.clone(),
                _ => name.clone(),
            }),
            _ => None,
        });
        Ok(part.map_or(Value::Null, |part| Value::str(&part)))
    }),
    ("quirks", |e, _, _| {
        Ok(Value::Bool(document(e).is_some_and(|dom| dom.quirks)))
    }),
    ("createText", |e, _, args| {
        let kind = NodeKind::Text(text_arg(e, args, 0));
        let id = document_mut(e).map(|dom| dom.create_detached(kind));
        Ok(id.map_or(Value::Null, |id| element_object(e, id)))
    }),
    ("createComment", |e, _, args| {
        let kind = NodeKind::Comment(text_arg(e, args, 0));
        let id = document_mut(e).map(|dom| dom.create_detached(kind));
        Ok(id.map_or(Value::Null, |id| element_object(e, id)))
    }),
    ("clone", |e, this, args| {
        let deep = args.first().is_some_and(Value::truthy);
        let Some(id) = node_of(e, &this) else {
            return Ok(Value::Null);
        };
        let copy = document_mut(e).map(|dom| copy_node(dom, id, deep));
        Ok(copy.map_or(Value::Null, |id| element_object(e, id)))
    }),
    ("insert", insert),
    ("remove", |e, this, _| {
        let Some(id) = node_of(e, &this) else {
            return Ok(Value::Bool(false));
        };
        let mut hook = false;
        if let Some(dom) = document_mut(e)
            && let Some(parent) = dom.parent(id)
        {
            dom.detach(id);
            hook = needs_hook(dom, id);
            mutated(e, "childList", parent, &[], &[id], None, None);
        }
        Ok(Value::Bool(hook))
    }),
    ("contains", |e, this, args| {
        let other = args.first().and_then(|node| node_of(e, node));
        Ok(Value::Bool(match (node_of(e, &this), other, document(e)) {
            (Some(this), Some(other), Some(dom)) => is_ancestor(dom, this, other),
            _ => false,
        }))
    }),
    ("before", |e, this, args| {
        // Whether `this` comes ahead of the other node of the same tree.
        let other = args.first().and_then(|node| node_of(e, node));
        Ok(Value::Bool(match (node_of(e, &this), other, document(e)) {
            (Some(this), Some(other), Some(dom)) => dom
                .descendants(root(dom, this))
                .into_iter()
                .find(|&id| id == this || id == other)
                .is_some_and(|first| first == this),
            _ => false,
        }))
    }),
    ("getAttribute", |e, this, args| {
        let name = attribute_name(e, &this, args);
        let found = node_of(e, &this)
            .and_then(|id| document(e)?.element(id)?.attr(&name))
            .map(Value::str);
        Ok(found.unwrap_or(Value::Null))
    }),
    ("hasAttribute", |e, this, args| {
        let name = attribute_name(e, &this, args);
        let found = node_of(e, &this).and_then(|id| document(e)?.element(id)?.attr(&name));
        Ok(Value::Bool(found.is_some()))
    }),
    ("setAttribute", |e, this, args| {
        let name = attribute_name(e, &this, args);
        let value = text_arg(e, args, 1);
        if let Some(id) = node_of(e, &this) {
            write_attribute(e, id, &name, Some(&value));
        }
        Ok(Value::Undefined)
    }),
    ("removeAttribute", |e, this, args| {
        let name = attribute_name(e, &this, args);
        if let Some(id) = node_of(e, &this) {
            write_attribute(e, id, &name, None);
        }
        Ok(Value::Undefined)
    }),
    ("defined", |e, this, _| {
        if let Some(id) = node_of(e, &this)
            && let Some(dom) = document_mut(e)
        {
            dom.set_defined(id);
        }
        Ok(Value::Undefined)
    }),
    ("attributes", |e, this, _| {
        let pairs: Vec<(Value, Value)> = node_of(e, &this)
            .and_then(|id| document(e)?.element(id))
            .map(|element| {
                element
                    .attributes
                    .iter()
                    .map(|a| (Value::str(&a.name), Value::str(&a.value)))
                    .collect()
            })
            .unwrap_or_default();
        let pairs = pairs
            .into_iter()
            .map(|(name, value)| Value::Object(e.heap_mut().alloc_array(alloc::vec![name, value])))
            .collect();
        Ok(Value::Object(e.heap_mut().alloc_array(pairs)))
    }),
    ("getElementById", |e, this, args| {
        let wanted = text_arg(e, args, 0);
        find(e, this, false, |_, element| element.id() == Some(&*wanted))
    }),
    ("byTag", |e, this, args| {
        let tag = text_arg(e, args, 0).to_ascii_lowercase();
        find(e, this, true, |_, element| {
            tag == "*" || element.tag.eq_ignore_ascii_case(&tag)
        })
    }),
    // The same in the shadow trees too, each before what is in its host.
    ("deepTag", |e, this, args| {
        let tag = text_arg(e, args, 0);
        let mut found = Vec::new();
        if let (Some(root), Some(dom)) = (node_of(e, &this), document(e)) {
            let mut left = alloc::vec![root];
            while let Some(id) = left.pop() {
                if id != root && !is_internal(dom, id) {
                    match dom.element(id) {
                        Some(element) if element.tag == tag => found.push(id),
                        Some(_) => {}
                        None => continue,
                    }
                }
                let children = dom.children(id).iter().rev().copied();
                left.extend(children.filter(|child| !is_internal(dom, *child)));
                left.extend(dom.child_element(id, SHADOW));
            }
        }
        Ok(objects(e, &found))
    }),
    // The elements `dom.js` has to see when a subtree enters or leaves the
    // document, found in one walk.
    ("hooked", |e, this, _| {
        let mut found = Vec::new();
        if let (Some(root), Some(dom)) = (node_of(e, &this), document(e)) {
            walk(dom, root, |id| {
                if dom.element(id).is_some_and(watched) || dom.child_element(id, SHADOW).is_some() {
                    found.push(id);
                }
                true
            });
        }
        Ok(objects(e, &found))
    }),
    ("byClass", |e, this, args| {
        let names = text_arg(e, args, 0);
        let names: Vec<&str> = names.split_ascii_whitespace().collect();
        find(e, this, true, |_, element| {
            !names.is_empty() && names.iter().all(|name| element.has_class(name))
        })
    }),
    ("byAttribute", |e, this, args| {
        let (name, value) = (text_arg(e, args, 0), args.get(1));
        let value = value.map(|_| text_arg(e, args, 1));
        find(e, this, true, |_, element| match &value {
            Some(value) => element.attr(&name) == Some(value),
            None => element.attr(&name).is_some(),
        })
    }),
    ("newNames", |e, _, _| {
        // `window.thatId` looks the element up: a name is needed once.
        let Some(host) = e.host_mut::<Host>() else {
            return Ok(Value::Undefined);
        };
        let mut new = Vec::new();
        for id in host.dom.descendants(Document::ROOT) {
            let Some(element) = host.dom.element(id) else {
                continue;
            };
            for attribute in ["id", "name"] {
                if let Some(value) = element.attr(attribute).filter(|v| !v.is_empty())
                    && !(host.names.get(value)).is_some_and(|of| {
                        of.iter().any(|(a, t)| *a == attribute && *t == element.tag)
                    })
                {
                    let of = host.names.entry(String::from(value)).or_default();
                    of.push((attribute, element.tag.clone()));
                    new.extend([attribute, value, &*element.tag].map(Value::str));
                }
            }
        }
        Ok(Value::Object(e.heap_mut().alloc_array(new)))
    }),
    ("query", query),
    ("matches", |e, this, args| {
        let Some(id) = node_of(e, &this) else {
            return Ok(Value::Bool(false));
        };
        select(e, id, args, |dom, matches| Value::Bool(matches(dom, id)))
    }),
    ("closest", |e, this, args| {
        let Some(id) = node_of(e, &this) else {
            return Ok(Value::Null);
        };
        let found = select(e, id, args, |dom, matches| {
            let mut current = Some(id);
            while let Some(node) = current {
                if matches(dom, node) {
                    return Value::Number(node.0 as f64);
                }
                current = visible_parent(dom, node);
            }
            Value::Null
        })?;
        Ok(match found {
            Value::Number(id) => element_object(e, NodeId(id as usize)),
            other => other,
        })
    }),
    ("supports", |e, _, args| {
        let selector = text_arg(e, args, 0);
        Ok(Value::Bool(
            iron_css::parse_selector_list(&selector).is_some(),
        ))
    }),
    ("media", |e, _, args| {
        let query = iron_css::parse_media_list(&text_arg(e, args, 0));
        let view = view_of(e);
        Ok(Value::Bool(query.matches(view.width, view.height)))
    }),
    ("view", |e, _, _| {
        let view = view_of(e);
        Ok(numbers(e, &[view.width, view.height, view.scroll]))
    }),
    ("scrollTo", |e, _, args| {
        if let (Some(Value::Number(y)), Some(host)) = (args.first(), e.host_mut::<Host>()) {
            host.view.scroll = *y as i32;
            host.scrolled = Some(*y as i32);
        }
        Ok(Value::Undefined)
    }),
    ("scroller", |e, this, args| {
        // [x, y, scrollWidth, scrollHeight]; with a position, goes there first.
        let Some(id) = node_of(e, &this) else {
            return Ok(Value::Null);
        };
        let found = |e: &mut Engine| geometry(e)?.scrollers.get(&id.0).copied();
        let Some((mut at, size, max)) = found(e) else {
            return Ok(Value::Null);
        };
        if let (Some(&Value::Number(x)), Some(&Value::Number(y))) = (args.first(), args.get(1)) {
            let to = ((x as i32).clamp(0, max.0), (y as i32).clamp(0, max.1));
            if to != at
                && let Some(host) = e.host_mut::<Host>()
            {
                at = to;
                host.boxes.insert(id.0, to);
                host.boxes_moved = true;
                if let Some(geometry) = &mut host.geometry {
                    geometry.laid = None;
                }
            }
        }
        Ok(numbers(e, &[at.0, at.1, size.0, size.1]))
    }),
    ("textRects", |e, this, args| {
        let Some(id) = node_of(e, &this) else {
            return Ok(Value::Null);
        };
        let offset = |i: usize, or: usize| match args.get(i) {
            Some(&Value::Number(n)) if n >= 0.0 => n as usize,
            _ => or,
        };
        let range = (offset(0, 0), offset(1, usize::MAX));
        let flat: Vec<i32> = text_rects(e, id, range)
            .iter()
            .flat_map(|r| [r.x, r.y, r.w, r.h])
            .collect();
        Ok(numbers(e, &flat))
    }),
    ("pageHeight", |e, _, _| {
        Ok(Value::Number(
            geometry(e).map_or(0.0, |g| f64::from(g.height)),
        ))
    }),
    ("rect", |e, this, _| {
        // Border box, then padding box, from the top of the document.
        let Some(id) = node_of(e, &this) else {
            return Ok(Value::Null);
        };
        let Some(&(b, p)) = geometry(e).and_then(|g| g.boxes.get(&id.0)) else {
            return Ok(Value::Null);
        };
        Ok(numbers(e, &[b.x, b.y, b.w, b.h, p.x, p.y, p.w, p.h]))
    }),
    ("canvas", |e, this, args| Ok(canvas_call(e, &this, args))),
    ("gl", |e, this, args| Ok(webgl::call(e, &this, args))),
    ("fromPoint", |e, _, args| {
        let number = |at: usize| match args.get(at) {
            Some(Value::Number(n)) => *n as i32,
            _ => -1,
        };
        let (x, y) = (number(0), number(1) + view_of(e).scroll);
        let found = geometry(e).and_then(|g| {
            let inside = |r: &Rect| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
            g.areas.iter().find(|(_, r)| inside(r)).map(|(id, _)| *id)
        });
        Ok(found.map_or(Value::Null, |id| element_object(e, id)))
    }),
    ("computed", |e, this, args| {
        let name = text_arg(e, args, 0);
        let Some(id) = node_of(e, &this) else {
            return Ok(Value::str(""));
        };
        Ok(Value::str(&computed(e, id, &name).unwrap_or_default()))
    }),
    ("bytes", crate::bytes::bytes),
    ("origin", |engine, _, _| {
        let origin = engine.origin();
        Ok(Value::str(origin.as_deref().unwrap_or_default()))
    }),
    ("player", |e, this, args| {
        Ok(crate::media::call(e, &this, args))
    }),
    // `clock(ms)` moves the held time of a load on; `clock()` lets it go.
    ("clock", |e, _, args| {
        match args.first() {
            Some(Value::Number(by)) => e.advance_clock(*by as u64),
            _ => e.release_clock(),
        }
        Ok(Value::Undefined)
    }),
    ("flush", |e, _, _| {
        e.run_microtasks()?;
        Ok(Value::Undefined)
    }),
];

// ------------------------------------------------------------------ objects

/// The one JS object of a node: `el === el`, and what a page sets on it stays.
/// Arena ids are never reused, so `$iron_nodes` is bounded by the document and
/// dies with the page's engine.
/// shortcut: detached nodes keep their entry until then.
pub(crate) fn element_object(engine: &mut Engine, id: NodeId) -> Value {
    let cache = match engine.global_value("$iron_nodes") {
        Value::Object(list) => list,
        _ => {
            let list = engine.heap_mut().alloc_array(Vec::new());
            engine.set_global_value("$iron_nodes", Value::Object(list));
            list
        }
    };
    // By number, without writing out a key: navigating comes through here.
    if let Some(found @ Value::Object(_)) = engine.heap().listed(cache, id.0) {
        return found.clone();
    }
    let class = match document(engine) {
        Some(dom) if id.0 < dom.len() => match &dom.node(id).kind {
            NodeKind::Document => String::from("#document"),
            NodeKind::Text(_) => String::from("#text"),
            NodeKind::Comment(_) => String::from("#comment"),
            NodeKind::Doctype { .. } => String::from("#doctype"),
            NodeKind::Element(element) => match element.namespace {
                Namespace::Html => element.tag.clone(),
                Namespace::Svg => format!("svg:{}", element.tag),
                Namespace::MathMl => String::from("math:*"),
                Namespace::Xml => String::from("xml:*"),
            },
        },
        _ => return Value::Null,
    };
    let object = engine.create_object();
    if let (Value::Object(node), Value::Object(classes)) =
        (&object, engine.global_value("$iron_classes"))
    {
        let mut prototype = engine.heap().get_property(classes, &class);
        if !matches!(prototype, Value::Object(_)) {
            // An unknown name: `<my-element>` before it is defined, or none.
            let other = if class.starts_with("svg:") {
                "svg:*"
            } else if class.contains('-') {
                "*"
            } else {
                "?"
            };
            prototype = engine.heap().get_property(classes, other);
        }
        if let Value::Object(prototype) = prototype {
            engine.heap_mut().set_prototype(*node, prototype);
        }
    }
    engine.heap_mut().list_at(cache, id.0, object.clone());
    engine.set_host_handle(&object, id.0 as u64);
    object
}

pub(crate) fn node_of(engine: &Engine, value: &Value) -> Option<NodeId> {
    let id = NodeId(engine.host_handle(value)? as usize);
    // A handle must point into the live arena: page code cannot forge one,
    // but a stale object could outlive a load.
    (id.0 < document(engine)?.len()).then_some(id)
}

/// The attribute the first argument names: HTML ones are in lower case.
fn attribute_name(engine: &Engine, element: &Value, args: &[Value]) -> String {
    let name = text_arg(engine, args, 0);
    let foreign = node_of(engine, element)
        .and_then(|id| document(engine)?.element(id))
        .is_some_and(|e| e.namespace != Namespace::Html);
    if foreign {
        name
    } else {
        name.to_ascii_lowercase()
    }
}

pub(crate) fn text_arg(engine: &Engine, args: &[Value], index: usize) -> String {
    args.get(index)
        .map(|value| value.to_js_string(engine.heap()))
        .unwrap_or_default()
}

fn numbers(engine: &mut Engine, list: &[i32]) -> Value {
    let list = list.iter().map(|&n| Value::Number(f64::from(n))).collect();
    Value::Object(engine.heap_mut().alloc_array(list))
}

fn objects(engine: &mut Engine, ids: &[NodeId]) -> Value {
    let nodes = ids.iter().map(|&id| element_object(engine, id)).collect();
    Value::Object(engine.heap_mut().alloc_array(nodes))
}

// --------------------------------------------------------------------- tree

/// Kept in the tree without being one of its nodes: see [`FRAGMENT`].
fn is_internal(dom: &Document, id: NodeId) -> bool {
    dom.element(id)
        .is_some_and(|e| e.tag.starts_with('#') || (e.tag == "style" && e.attr(ADOPTS).is_some()))
}

fn is_element(dom: &Document, id: NodeId) -> bool {
    dom.element(id).is_some() && !is_internal(dom, id)
}

fn visible_parent(dom: &Document, id: NodeId) -> Option<NodeId> {
    dom.parent(id).filter(|_| !is_internal(dom, id))
}

fn kids(dom: &Document, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    dom.children(id)
        .iter()
        .copied()
        .filter(|&child| !is_internal(dom, child))
}

fn sibling(dom: &Document, id: NodeId, forward: bool, element: bool) -> Option<NodeId> {
    let all = dom.children(visible_parent(dom, id)?);
    let at = all.iter().position(|&node| node == id)?;
    let fits = |&&node: &&NodeId| {
        if element {
            is_element(dom, node)
        } else {
            !is_internal(dom, node)
        }
    };
    if forward {
        all[at + 1..].iter().find(fits).copied()
    } else {
        all[..at].iter().rev().find(fits).copied()
    }
}

fn root(dom: &Document, mut id: NodeId) -> NodeId {
    while let Some(parent) = visible_parent(dom, id) {
        id = parent;
    }
    id
}

/// The nodes under `root` in document order, without what templates and
/// shadow roots keep apart.
fn walk(dom: &Document, root: NodeId, mut visit: impl FnMut(NodeId) -> bool) {
    let mut stack: Vec<NodeId> = kids(dom, root).collect();
    stack.reverse();
    while let Some(id) = stack.pop() {
        if !visit(id) {
            return;
        }
        let from = stack.len();
        stack.extend(kids(dom, id));
        stack[from..].reverse();
    }
}

pub(crate) fn is_ancestor(dom: &Document, ancestor: NodeId, node: NodeId) -> bool {
    let mut current = Some(node);
    while let Some(id) = current {
        if id == ancestor {
            return true;
        }
        current = dom.parent(id);
    }
    false
}

fn nav(
    engine: &mut Engine,
    this: Value,
    pick: fn(&Document, NodeId) -> Option<NodeId>,
) -> Result<Value, JsError> {
    let found = node_of(engine, &this).and_then(|id| pick(document(engine)?, id));
    Ok(found.map_or(Value::Null, |id| element_object(engine, id)))
}

fn list(
    engine: &mut Engine,
    this: Value,
    pick: fn(&Document, NodeId) -> Vec<NodeId>,
) -> Result<Value, JsError> {
    let found = node_of(engine, &this)
        .and_then(|id| Some(pick(document(engine)?, id)))
        .unwrap_or_default();
    Ok(objects(engine, &found))
}

/// The elements under `this` that `wanted` accepts: all, or the first.
fn find(
    engine: &mut Engine,
    this: Value,
    all: bool,
    wanted: impl Fn(NodeId, &ElementData) -> bool,
) -> Result<Value, JsError> {
    let mut found = Vec::new();
    if let (Some(root), Some(dom)) = (node_of(engine, &this), document(engine)) {
        walk(dom, root, |id| {
            if dom.element(id).is_some_and(|element| wanted(id, element)) {
                found.push(id);
            }
            all || found.is_empty()
        });
    }
    Ok(if all {
        objects(engine, &found)
    } else {
        found
            .first()
            .map_or(Value::Null, |&id| element_object(engine, id))
    })
}

fn node_type(engine: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let kind = node_of(engine, &this).and_then(|id| {
        let dom = document(engine)?;
        Some(match &dom.node(id).kind {
            NodeKind::Document => 9,
            NodeKind::Text(_) => 3,
            NodeKind::Comment(_) => 8,
            NodeKind::Doctype { .. } => 10,
            NodeKind::Element(_) if is_internal(dom, id) => 11,
            NodeKind::Element(_) => 1,
        })
    });
    Ok(kind.map_or(Value::Undefined, |kind| Value::Number(f64::from(kind))))
}

fn new_element(dom: &mut Document, tag: &str) -> NodeId {
    dom.create_detached(NodeKind::Element(ElementData {
        tag: String::from(tag),
        ..ElementData::default()
    }))
}

fn copy_node(dom: &mut Document, id: NodeId, deep: bool) -> NodeId {
    let kind = dom.node(id).kind.clone();
    let copy = dom.create_detached(kind);
    // A template's copy has its own content even when shallow is not asked.
    for child in dom.children(id).to_vec() {
        if deep && dom.element(child).is_none_or(|e| e.tag != SHADOW) {
            let child = copy_node(dom, child, true);
            dom.insert(copy, child);
        }
    }
    copy
}

/// The fragment of a `<template>`, made from its children the first time.
fn template_content(engine: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let Some(id) = node_of(engine, &this) else {
        return Ok(Value::Null);
    };
    let content = document_mut(engine).map(|dom| {
        if let Some(content) = dom.child_element(id, FRAGMENT) {
            return content;
        }
        let content = new_element(dom, FRAGMENT);
        for child in dom.children(id).to_vec() {
            dom.insert(content, child);
        }
        dom.insert(id, content);
        content
    });
    Ok(content.map_or(Value::Null, |id| element_object(engine, id)))
}

/// The shadow root of an element; created when asked with `true`.
fn shadow_root(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let create = args.first().is_some_and(Value::truthy);
    let root = node_of(engine, &this).and_then(|id| {
        let dom = document_mut(engine)?;
        dom.child_element(id, SHADOW).or_else(|| {
            create.then(|| {
                let root = new_element(dom, SHADOW);
                dom.insert(id, root);
                root
            })
        })
    });
    Ok(root.map_or(Value::Null, |id| element_object(engine, id)))
}

/// Makes the sheet with its text in the element given apply to this tree; with
/// nothing given, drops the ones that did.
fn adopt(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let source = args.first().and_then(|v| node_of(engine, v));
    let Some(home) = node_of(engine, &this) else {
        return Ok(Value::Undefined);
    };
    let Some(dom) = document_mut(engine) else {
        return Ok(Value::Undefined);
    };
    if let Some(source) = source {
        let marker = new_element(dom, "style");
        let attribute = Attribute {
            name: String::from(ADOPTS),
            value: format!("{}", source.0),
        };
        dom.add_attributes(marker, alloc::vec![attribute]);
        dom.insert(home, marker);
    } else {
        for child in dom.children(home).to_vec() {
            if dom.element(child).is_some_and(|e| e.attr(ADOPTS).is_some()) {
                dom.detach(child);
            }
        }
    }
    Ok(Value::Undefined)
}

/// Whether `dom.js` must look at a subtree that enters or leaves the
/// document: custom elements, and elements that load something.
fn needs_hook(dom: &Document, id: NodeId) -> bool {
    let hooks = |id: NodeId| dom.element(id).is_some_and(watched);
    let mut found = hooks(id);
    walk(dom, id, |id| {
        found |= hooks(id);
        !found
    });
    found
}

fn watched(element: &ElementData) -> bool {
    let tag = element.tag.as_str();
    tag.contains('-') || matches!(tag, "script" | "link" | "iframe" | "style")
}

/// `insert(child, before)`: the name of the exception to throw, or whether
/// the inserted nodes need a look.
fn insert(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let node = |at: usize| args.get(at).and_then(|value| node_of(engine, value));
    let (Some(parent), Some(child)) = (node_of(engine, &this), node(0)) else {
        return Ok(Value::str("TypeError"));
    };
    let mut before = node(1);
    let Some(dom) = document_mut(engine) else {
        return Ok(Value::Bool(false));
    };
    if matches!(
        dom.node(parent).kind,
        NodeKind::Text(_) | NodeKind::Comment(_) | NodeKind::Doctype { .. }
    ) || child == Document::ROOT
        || is_ancestor(dom, child, parent)
    {
        return Ok(Value::str("HierarchyRequestError"));
    }
    if before.is_some_and(|before| dom.parent(before) != Some(parent)) {
        return Ok(Value::str("NotFoundError"));
    }
    if before == Some(child) {
        before = sibling(dom, child, true, false);
    }
    // A fragment hands over its children and stays behind.
    let moved = if is_internal(dom, child) {
        dom.children(child).to_vec()
    } else {
        alloc::vec![child]
    };
    let from = if is_internal(dom, child) {
        (!moved.is_empty()).then_some(child)
    } else {
        dom.parent(child)
    };
    for &node in &moved {
        dom.insert_before(parent, node, before);
    }
    let hook = moved.iter().any(|&node| needs_hook(dom, node));
    if let Some(from) = from {
        mutated(engine, "childList", from, &[], &moved, None, None);
    }
    if !moved.is_empty() {
        mutated(engine, "childList", parent, &moved, &[], None, None);
    }
    Ok(Value::Bool(hook))
}

fn get_text(engine: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let mut out = String::new();
    if let (Some(id), Some(dom)) = (node_of(engine, &this), document(engine)) {
        if let NodeKind::Text(text) | NodeKind::Comment(text) = &dom.node(id).kind {
            out.push_str(text);
        }
        walk(dom, id, |id| {
            if let NodeKind::Text(text) = &dom.node(id).kind {
                out.push_str(text);
            }
            true
        });
    }
    Ok(Value::str(&out))
}

fn set_text(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = text_arg(engine, args, 0);
    let Some(id) = node_of(engine, &this) else {
        return Ok(Value::Undefined);
    };
    let Some(dom) = document_mut(engine) else {
        return Ok(Value::Undefined);
    };
    if let NodeKind::Text(data) | NodeKind::Comment(data) = &mut dom.node_mut(id).kind {
        let old = core::mem::replace(data, text);
        mutated(engine, "characterData", id, &[], &[], None, Some(old));
        return Ok(Value::Undefined);
    }
    let removed: Vec<NodeId> = kids(dom, id).collect();
    for &child in &removed {
        dom.detach(child);
    }
    let mut added = Vec::new();
    if !text.is_empty() {
        added.push(dom.append(id, NodeKind::Text(text)));
    }
    if !removed.is_empty() || !added.is_empty() {
        mutated(engine, "childList", id, &added, &removed, None, None);
    }
    Ok(Value::Undefined)
}

fn write_attribute(engine: &mut Engine, id: NodeId, name: &str, value: Option<&str>) {
    let Some(dom) = document_mut(engine) else {
        return;
    };
    let Some(old) = dom.element(id).map(|e| e.attr(name).map(String::from)) else {
        return;
    };
    // Writing the same value again changes nothing to lay out.
    if old.as_deref() != value
        && let NodeKind::Element(element) = &mut dom.node_mut(id).kind
    {
        let at = element.attributes.iter().position(|a| a.name == name);
        match (at, value) {
            (Some(at), Some(value)) => element.attributes[at].value = String::from(value),
            (None, Some(value)) => element.attributes.push(Attribute {
                name: String::from(name),
                value: String::from(value),
            }),
            (Some(at), None) => {
                element.attributes.remove(at);
            }
            (None, None) => {}
        }
    }
    if old.is_none() && value.is_none() {
        return;
    }
    mutated(engine, "attributes", id, &[], &[], Some(name), old);
}

/// Tells the page's `MutationObserver`s, once it has any, about a change.
fn mutated(
    engine: &mut Engine,
    kind: &str,
    target: NodeId,
    added: &[NodeId],
    removed: &[NodeId],
    name: Option<&str>,
    old: Option<String>,
) {
    let notify = engine.global_value("$iron_mutate");
    if !matches!(notify, Value::Object(_)) {
        return;
    }
    let added = objects(engine, added);
    let removed = objects(engine, removed);
    let args = alloc::vec![
        Value::str(kind),
        element_object(engine, target),
        added,
        removed,
        name.map_or(Value::Null, Value::str),
        old.as_deref().map_or(Value::Null, Value::str),
    ];
    // The page's callback runs later; only the bookkeeping runs here.
    let _ = engine.call_function(notify, Value::Undefined, args);
}

// --------------------------------------------------------------------- HTML

fn import(dom: &mut Document, source: &Document, node: NodeId) -> NodeId {
    let copy = dom.create_detached(source.node(node).kind.clone());
    for child in source.children(node) {
        let child = import(dom, source, *child);
        dom.insert(copy, child);
    }
    copy
}

/// Copies what is under `from` in another document to `parent`.
fn import_children(dom: &mut Document, source: &Document, from: NodeId, parent: NodeId) {
    for &child in source.children(from) {
        let child = import(dom, source, child);
        dom.insert(parent, child);
    }
}

fn escape(out: &mut String, text: &str, attribute: bool) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '"' if attribute => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

fn write_node(out: &mut String, dom: &Document, id: NodeId, raw: bool) {
    match &dom.node(id).kind {
        NodeKind::Document => write_children(out, dom, id),
        NodeKind::Doctype { name, .. } => {
            out.push_str("<!DOCTYPE ");
            out.push_str(name);
            out.push('>');
        }
        NodeKind::Text(text) if raw => out.push_str(text),
        NodeKind::Text(text) => escape(out, text, false),
        NodeKind::Comment(text) => {
            out.push_str("<!--");
            out.push_str(text);
            out.push_str("-->");
        }
        NodeKind::Element(element) if element.tag == FRAGMENT => write_children(out, dom, id),
        NodeKind::Element(element) if element.tag == SHADOW => {}
        NodeKind::Element(element) => {
            out.push('<');
            out.push_str(&element.tag);
            for attribute in &element.attributes {
                out.push(' ');
                out.push_str(&attribute.name);
                out.push_str("=\"");
                escape(out, &attribute.value, true);
                out.push('"');
            }
            out.push('>');
            // The old empty elements too.
            if element.namespace == Namespace::Html
                && (iron_html::is_void(&element.tag)
                    || matches!(
                        element.tag.as_str(),
                        "basefont" | "bgsound" | "frame" | "keygen"
                    ))
            {
                return;
            }
            write_children(out, dom, id);
            out.push_str("</");
            out.push_str(&element.tag);
            out.push('>');
        }
    }
}

fn write_children(out: &mut String, dom: &Document, id: NodeId) {
    let raw = dom.element(id).is_some_and(|e| {
        e.namespace == Namespace::Html
            && matches!(
                e.tag.as_str(),
                "script"
                    | "style"
                    | "xmp"
                    | "iframe"
                    | "noembed"
                    | "noframes"
                    | "noscript"
                    | "plaintext"
            )
    });
    for &child in dom.children(id) {
        write_node(out, dom, child, raw);
    }
}

// ---------------------------------------------------------------- selectors

/// Attribute that marks the element `:scope` stands for during one query.
const SCOPE: &str = "iron-scope";

/// Runs `with` over a test for the selector in `args[0]`; `Undefined` when
/// the selector is not valid.
fn select(
    engine: &mut Engine,
    scope: NodeId,
    args: &[Value],
    with: impl Fn(&Document, &dyn Fn(&Document, NodeId) -> bool) -> Value,
) -> Result<Value, JsError> {
    let mut text = text_arg(engine, args, 0);
    let scoped = text.contains(":scope");
    if scoped {
        text = text.replace(":scope", &format!("[{SCOPE}]"));
    }
    let Some(selectors) = iron_css::parse_selector_list(&text) else {
        return Ok(Value::Undefined);
    };
    let Some(dom) = document_mut(engine) else {
        return Ok(Value::Null);
    };
    if scoped && let NodeKind::Element(element) = &mut dom.node_mut(scope).kind {
        element.attributes.push(Attribute {
            name: String::from(SCOPE),
            value: String::new(),
        });
    }
    let result = with(dom, &|dom, id| {
        selectors
            .iter()
            .any(|selector| selector.pseudo.is_none() && selector.matches(dom, id))
    });
    if scoped && let NodeKind::Element(element) = &mut dom.node_mut(scope).kind {
        element.remove_attr(SCOPE);
    }
    Ok(result)
}

/// `query(selector, first)`: an array, or `undefined` if it is not valid.
fn query(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let first = args.get(1).is_some_and(Value::truthy);
    let Some(root) = node_of(engine, &this) else {
        return Ok(Value::Null);
    };
    let found = core::cell::RefCell::new(Vec::new());
    let valid = select(engine, root, args, |dom, matches| {
        walk(dom, root, |id| {
            if dom.element(id).is_some() && matches(dom, id) {
                found.borrow_mut().push(id);
                return !first;
            }
            true
        });
        Value::Null
    })?;
    if matches!(valid, Value::Undefined) {
        return Ok(valid);
    }
    let found = found.into_inner();
    Ok(if first {
        found
            .first()
            .map_or(Value::Null, |&id| element_object(engine, id))
    } else {
        objects(engine, &found)
    })
}

// ----------------------------------------------------------------- geometry

impl Host {
    /// What the styles and boxes of the document depend on.
    fn now(&self) -> (u64, i32, i32) {
        (self.dom.shown(), self.view.width, self.view.height)
    }
}

pub(crate) fn view_of(engine: &Engine) -> View {
    engine
        .host::<Host>()
        .map(|host| host.view)
        .unwrap_or_default()
}

/// The styles of `id`. The first question after a change is answered for that
/// element alone, as scripts often change something between questions.
fn styled_one(engine: &mut Engine, id: NodeId) -> Option<&StyleMap> {
    let host = engine.host_mut::<Host>()?;
    let of = host.now();
    let known = host.geometry.as_ref().is_some_and(|g| g.of == of);
    let asked = host.single.as_ref().is_some_and(|s| s.0 == of);
    // Sizes of containers come from a first look at the whole document.
    let sized = !host.containers.is_empty()
        || (host.geometry.as_ref()).is_some_and(|g| !g.styles.uses_containers());
    if known || !asked && (!sized || host.layouts >= MAX_LAYOUTS) {
        return styled(engine).map(|g| &g.styles);
    }
    if !asked {
        host.layouts += 1;
        let (_, styles) = make_styles(host, Some(id))?;
        host.single = Some((of, styles));
    }
    if host.single.as_ref()?.1.get(id).is_none() {
        return styled(engine).map(|g| &g.styles);
    }
    engine.host::<Host>()?.single.as_ref().map(|s| &s.1)
}

/// The document with its styles, made again if it changed since the last time.
fn styled(engine: &mut Engine) -> Option<&mut Geometry> {
    let host = engine.host_mut::<Host>()?;
    let of = host.now();
    let fresh = host.geometry.as_ref().is_some_and(|g| g.of == of);
    if fresh || (host.geometry.is_some() && host.layouts >= MAX_LAYOUTS) {
        return host.geometry.as_mut();
    }
    host.layouts += 1;
    let (dom, styles) = make_styles(host, None)?;
    let sheets = host.sheets.as_ref()?.1.clone();
    // The boxes stay if nothing they come from changed.
    let laid = host.geometry.take().and_then(|g| {
        let unchanged = host.kept.follow(Some((&g.dom, &g.styles)), &dom, &styles);
        let same = (g.of.1, g.of.2) == (of.1, of.2) && unchanged;
        // The next copy is made over this one.
        host.spare = Some(g.dom);
        g.laid.filter(|_| same)
    });
    let kept = laid.is_some();
    host.layouts -= usize::from(kept);
    host.geometry = Some(Geometry {
        of,
        dom,
        styles,
        sheets,
        laid,
    });
    #[cfg(test)]
    if kept {
        let kept = host.geometry.as_mut()?.laid.take();
        lay_out(host);
        assert!(kept == host.geometry.as_ref()?.laid, "kept boxes are stale");
    }
    // shortcut: later styles go by the container sizes of the last layout, as
    // scripts mostly read what does not depend on them.
    if host.containers.is_empty() && host.geometry.as_ref()?.styles.uses_containers() {
        lay_out(host);
    }
    host.geometry.as_mut()
}

/// The document as it is shown, with the styles of all or of one element.
fn make_styles(host: &mut Host, only: Option<NodeId>) -> Option<(Document, StyleMap)> {
    // As it is shown: controls are drawn as widgets and shadow trees in place.
    let mut dom = host.spare.take().unwrap_or_default();
    dom.clone_from(&host.dom);
    let forms = crate::forms::extract(&dom);
    crate::forms::present_widgets(&mut dom, &forms, &|_| true, None);
    flatten_shadows(&mut dom);
    let css = iron_css::collect_author_css(&dom);
    let (agent, author, cache) = host.sheets.get_or_insert_with(|| {
        let agent = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
        (agent, Default::default(), Default::default())
    });
    if author.update(&css) {
        *cache = Default::default();
    }
    let sheets = &*author;
    let author = sheets.sheets();
    let env = iron_css::Environment {
        width: host.view.width,
        height: host.view.height,
        reduced_motion: false,
    };
    let sizes = &host.containers;
    let styles = match only {
        Some(id) => iron_css::cascade_of(&dom, agent, author, &env, sizes, id, cache),
        None => {
            // The last styles serve for what did not change since.
            let previous = host.geometry.as_ref().and_then(|g| {
                let same = (g.of.1, g.of.2) == (env.width, env.height);
                Some((g, sheets.since(&g.sheets).filter(|_| same)?))
            });
            let (previous, change) = match previous {
                Some((g, change)) => (Some((&g.dom, &g.styles)), change),
                None => (None, Default::default()),
            };
            iron_css::cascade_after(&dom, agent, author, &env, sizes, previous, &change, cache)
        }
    };
    Some((dom, styles))
}

/// Lays out what [`styled`] left.
fn lay_out(host: &mut Host) -> Option<()> {
    let geometry = host.geometry.as_mut()?;
    let (_, width, height) = geometry.of;
    let dom = &geometry.dom;
    // shortcut: images are not loaded yet when scripts run, so one without
    // `width` and `height` measures nothing.
    let images = &iron_layout::no_images;
    let mut layout = if geometry.styles.uses_containers() {
        let (agent, author, _) = host.sheets.as_ref()?;
        let made = core::mem::take(&mut geometry.styles);
        let (styles, layout) = crate::lay_out(
            dom,
            agent,
            author.sheets(),
            (width, height),
            images,
            &host.fonts,
            (None, &mut host.kept),
            &mut host.containers,
            Some(made),
        );
        geometry.styles = styles;
        layout
    } else {
        let size = (width, height);
        let (styles, fonts) = (&geometry.styles, &host.fonts);
        crate::lay_out_kept(dom, styles, size, images, fonts, &mut host.kept)
    };
    fn measure(b: &LayoutBox, out: &mut BTreeMap<usize, Scrolled>) {
        if let Some(node) = b.node.filter(|_| b.style.clips) {
            let (size, pad) = (b.scroll_size(), b.padding_box());
            let max = ((size.0 - pad.w).max(0), (size.1 - pad.h).max(0));
            out.insert(node.0, ((0, 0), size, max));
        }
        b.children.iter().for_each(|c| measure(c, out));
    }
    let mut scrollers = BTreeMap::new();
    if let Some(root) = &layout.root {
        measure(root, &mut scrollers);
    }
    crate::scrollers::apply(&mut layout, &mut host.boxes);
    for (node, scroller) in &mut scrollers {
        scroller.0 = host.boxes.get(node).copied().unwrap_or_default();
    }
    let mut boxes = BTreeMap::new();
    if let Some(root) = &layout.root {
        collect_boxes(root, &mut boxes);
        let own: Vec<usize> = boxes.keys().copied().collect();
        collect_inline(dom, root, &own, &mut boxes);
    }
    geometry.laid = Some(Laid {
        height: layout.height,
        boxes,
        areas: layout.box_areas(),
        scrollers,
    });
    Some(())
}

/// The boxes of the document as it is now.
fn geometry(engine: &mut Engine) -> Option<&Laid> {
    if styled(engine)?.laid.is_none() {
        lay_out(engine.host_mut::<Host>()?);
    }
    engine.host::<Host>()?.geometry.as_ref()?.laid.as_ref()
}

/// The rects of characters `from..to` (UTF-16) of a text node, or of all
/// the text of an inline element, one per line and text node.
// shortcut: text is matched to fragments by its characters, so `::before`
// text that repeats it can take its place; record source offsets to lift.
fn text_rects(engine: &mut Engine, id: NodeId, (from, to): (usize, usize)) -> Vec<Rect> {
    if geometry(engine).is_none() {
        return Vec::new();
    }
    let Some(host) = engine.host_mut::<Host>() else {
        return Vec::new();
    };
    let Some(geometry) = host.geometry.as_ref() else {
        return Vec::new();
    };
    if host.lines.as_ref().is_none_or(|l| l.0 != geometry.of) {
        let (_, width, height) = geometry.of;
        let (size, face) = ((width, height), iron_layout::Face::Sans);
        let (dom, images) = (&geometry.dom, &iron_layout::no_images);
        let layout =
            iron_layout::layout_fonts(dom, &geometry.styles, size, images, face, &host.fonts);
        host.lines = Some((geometry.of, layout.root));
    }
    let Some((_, Some(root))) = &host.lines else {
        return Vec::new();
    };
    let dom = &geometry.dom;
    // A node made since, outside the page, is not in the kept document.
    if id.0 >= dom.len() {
        return Vec::new();
    }
    let mut own = BTreeMap::new();
    index_boxes(root, &mut own);
    // The nearest box that holds the node: its lines have the node's text.
    let mut at = Some(id);
    while let Some(node) = at.filter(|n| n.0 < dom.len() && !own.contains_key(&n.0)) {
        at = dom.parent(node);
    }
    let Some((block, b)) = at.and_then(|n| Some((n, *own.get(&n.0)?))) else {
        return Vec::new();
    };
    // Every character drawn, with its place; `rect.h` is that of the font.
    let mut drawn = Vec::new();
    drawn_chars(b, &mut drawn);
    // The block's own text in document order, and whether it was asked for.
    let mut text = Vec::new();
    let mut stack = alloc::vec![(block, block == id)];
    while let Some((node, asked)) = stack.pop() {
        match &dom.node(node).kind {
            NodeKind::Text(data) => {
                let mut unit = 0;
                for c in data.chars() {
                    let inside = asked && (node != id || (unit >= from && unit < to));
                    let caret = node == id && from == to && unit == from;
                    text.push((c, node, inside, caret));
                    unit += c.len_utf16();
                }
            }
            _ => {
                let hidden = |n: NodeId| {
                    let style = geometry.styles.get(n);
                    style.is_some_and(|s| s.display == iron_css::Display::None)
                };
                for &child in dom.children(node).iter().rev() {
                    if !own.contains_key(&child.0) && !hidden(child) {
                        stack.push((child, asked || child == id));
                    }
                }
            }
        }
    }
    let lower = |c: char| c.to_lowercase().next();
    let mut next = 0;
    let mut places = Vec::with_capacity(text.len());
    for &(c, ..) in &text {
        let found = (!c.is_whitespace())
            .then(|| {
                let ahead = drawn[next..].iter().take(64);
                ahead.into_iter().position(|d| lower(d.0) == lower(c))
            })
            .flatten();
        places.push(found.map(|i| {
            next += i + 1;
            drawn[next - 1]
        }));
    }
    // A space is as wide as the gap it leaves between its neighbours.
    let mut after: Option<(char, usize, Rect)> = None;
    let mut before = alloc::vec![None; places.len()];
    for (i, place) in places.iter().enumerate() {
        before[i] = after;
        after = place.or(after);
    }
    after = None;
    for i in (0..places.len()).rev() {
        match (places[i], before[i], after) {
            (Some(p), ..) => after = Some(p),
            (None, Some((_, line, l)), Some((_, other, r))) if line == other => {
                let gap = Rect {
                    x: l.x + l.w,
                    w: (r.x - l.x - l.w).max(0),
                    ..l
                };
                places[i] = Some((' ', line, gap));
            }
            _ => {}
        }
    }
    let mut out: Vec<((NodeId, usize), Rect)> = Vec::new();
    for (&(_, node, inside, caret), place) in text.iter().zip(places) {
        let Some((_, line, mut rect)) = place.filter(|_| inside || caret) else {
            continue;
        };
        if caret {
            rect.w = 0;
        }
        match out.last_mut() {
            Some((key, r)) if *key == (node, line) => *r = union(*r, rect),
            _ => out.push(((node, line), rect)),
        }
    }
    out.into_iter().map(|(_, r)| r).collect()
}

fn index_boxes<'a>(b: &'a LayoutBox, out: &mut BTreeMap<usize, &'a LayoutBox>) {
    if let Some(node) = b.node {
        out.entry(node.0).or_insert(b);
    }
    for child in &b.children {
        index_boxes(child, out);
    }
}

/// `(character, line, rect)` for the text of a box and its anonymous ones.
fn drawn_chars(b: &LayoutBox, out: &mut Vec<(char, usize, Rect)>) {
    for line in &b.lines {
        // Lines are told apart by where they start.
        let key = line.rect.y as usize;
        for f in &line.fragments {
            let half = f.style.half_leading();
            let mut x = f.rect.x;
            for (i, c) in f.text.char_indices() {
                let end = f.rect.x + f.style.width(&f.text[..i + c.len_utf8()]);
                let rect = Rect {
                    x,
                    y: f.rect.y + half,
                    w: end - x,
                    h: f.style.line_height() - 2 * half,
                };
                out.push((c, key, rect));
                x = end;
            }
        }
    }
    for child in b.children.iter().filter(|c| c.node.is_none()) {
        drawn_chars(child, out);
    }
}

fn collect_boxes(b: &LayoutBox, out: &mut BTreeMap<usize, (Rect, Rect)>) {
    if let Some(node) = b.node {
        out.entry(node.0)
            .or_insert_with(|| (b.border_box(), b.padding_box()));
    }
    for child in &b.children {
        collect_boxes(child, out);
    }
}

/// Inline elements have no box: theirs is what surrounds their text.
fn collect_inline(
    dom: &Document,
    b: &LayoutBox,
    own: &[usize],
    out: &mut BTreeMap<usize, (Rect, Rect)>,
) {
    for fragment in b.lines.iter().flat_map(|line| &line.fragments) {
        let owner = (fragment.style.owner as usize).checked_sub(1);
        let mut current = owner.map(NodeId).or(fragment.image);
        while let Some(node) = current {
            if own.binary_search(&node.0).is_ok() || node.0 >= dom.len() {
                break;
            }
            let rect = out
                .get(&node.0)
                .map_or(fragment.rect, |(r, _)| union(*r, fragment.rect));
            out.insert(node.0, (rect, rect));
            current = dom.parent(node);
        }
    }
    for child in &b.children {
        collect_inline(dom, child, own, out);
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect {
        x,
        y,
        w: (a.x + a.w).max(b.x + b.w) - x,
        h: (a.y + a.h).max(b.y + b.h) - y,
    }
}

/// Puts every shadow tree where its host's children are, and those in the
/// `<slot>` that takes them.
// shortcut: a slot inside another component's slot is not matched by the
// inner component's `::slotted()`, and `exportparts` does nothing.
pub(crate) fn flatten_shadows(dom: &mut Document) {
    let hosts: Vec<(NodeId, NodeId)> = (0..dom.len())
        .map(NodeId)
        .filter_map(|id| Some((id, dom.child_element(id, SHADOW)?)))
        .collect();
    // Where each element lives, before anything moves.
    for &(host, shadow) in &hosts {
        let tree = shadow.0 as u32;
        dom.set_hosted(host, tree);
        let mut stack = dom.children(shadow).to_vec();
        while let Some(node) = stack.pop() {
            if dom.element(node).is_some_and(|e| e.tag != SHADOW) {
                dom.set_tree(node, tree);
                stack.extend_from_slice(dom.children(node));
            }
        }
    }
    for (host, shadow) in hosts {
        let light: Vec<NodeId> = kids(dom, host).collect();
        for &node in &light {
            dom.detach(node);
        }
        for node in dom.children(shadow).to_vec() {
            dom.insert(host, node);
        }
        dom.detach(shadow);
        let slots: Vec<NodeId> = dom
            .descendants(host)
            .into_iter()
            .filter(|&id| dom.element(id).is_some_and(|e| e.tag == "slot"))
            .collect();
        let name_of = |dom: &Document, id: NodeId, attribute: &str| {
            let name = dom.element(id).and_then(|e| e.attr(attribute));
            String::from(name.unwrap_or_default())
        };
        for slot in slots {
            let name = name_of(dom, slot, "name");
            let taken: Vec<NodeId> = light
                .iter()
                .copied()
                .filter(|&id| dom.parent(id).is_none() && name_of(dom, id, "slot") == name)
                .collect();
            if taken.is_empty() {
                continue; // Its own children are the fallback.
            }
            for old in dom.children(slot).to_vec() {
                dom.detach(old);
            }
            for node in taken {
                dom.insert(slot, node);
            }
        }
    }
}

// ----------------------------------------------------------- computed styles

/// To three decimals and never `-0`, as computed values print.
fn thousandths(n: f64) -> f64 {
    let scaled = n * 1000.0;
    let whole = (scaled + if scaled < 0.0 { -0.5 } else { 0.5 }) as i64;
    whole as f64 / 1000.0
}

fn computed(engine: &mut Engine, id: NodeId, name: &str) -> Option<String> {
    use iron_css::{Align, Display, Position, TextAlign, WhiteSpace};
    // Only these depend on the boxes.
    let measured = ["margin-", "padding-"].iter().any(|n| name.starts_with(n))
        || matches!(name, "width" | "height" | "transform" | "transform-origin");
    let area = match measured {
        true => geometry(engine)?.boxes.get(&id.0).copied(),
        false => None,
    };
    let styles = styled_one(engine, id)?;
    if name.starts_with("--") {
        return styles.custom_property(id, name).map(String::from);
    }
    let style = styles.get(id)?;
    let px = |n: i32| format!("{n}px");
    let color = |c: iron_css::Color| match c.a {
        255 => format!("rgb({}, {}, {})", c.r, c.g, c.b),
        a => {
            let alpha = (f64::from(a) / 255.0 * 100.0 + 0.5) as i32;
            let alpha = f64::from(alpha) / 100.0;
            format!("rgba({}, {}, {}, {alpha})", c.r, c.g, c.b)
        }
    };
    let length = |length: Length, reference: Option<i32>, auto: &str| match length {
        Length::Auto => String::from(auto),
        Length::Px(n) => px(n),
        Length::Percent(n) if reference.is_none() => format!("{}%", f64::from(n) / 1000.0),
        other => px(other.resolve(reference.unwrap_or(0)).unwrap_or(0)),
    };
    let seconds = |ms: i32| Some(format!("{}s", thousandths(f64::from(ms) / 1000.0)));
    let easing = |easing: iron_css::Easing| match easing {
        iron_css::Easing::Linear => String::from("linear"),
        iron_css::Easing::Bezier(p) => match p {
            [250, 100, 250, 1000] => String::from("ease"),
            [420, 0, 1000, 1000] => String::from("ease-in"),
            [0, 0, 580, 1000] => String::from("ease-out"),
            [420, 0, 580, 1000] => String::from("ease-in-out"),
            p => {
                let [a, b, c, d] = p.map(|n| thousandths(f64::from(n) / 1000.0));
                format!("cubic-bezier({a}, {b}, {c}, {d})")
            }
        },
        iron_css::Easing::Steps(n, start) => {
            format!("steps({n}, {})", if start { "start" } else { "end" })
        }
    };
    let sides = ["top", "right", "bottom", "left"];
    let side = |name: &str| sides.iter().position(|s| *s == name);
    let text = |t: &str| Some(String::from(t));
    let align = |a: Align| match a {
        Align::Stretch => "stretch",
        Align::Start => "flex-start",
        Align::End => "flex-end",
        Align::Center => "center",
    };
    if let Some(at) = name.strip_prefix("margin-").and_then(side) {
        return Some(length(style.margin[at], area.map(|(b, _)| b.w), "0px"));
    }
    if let Some(at) = name.strip_prefix("padding-").and_then(side) {
        return Some(length(style.padding[at], area.map(|(b, _)| b.w), "0px"));
    }
    if let Some(at) = side(name) {
        return Some(length(style.offsets[at], None, "auto"));
    }
    if let Some((at, what)) = name
        .strip_prefix("border-")
        .and_then(|rest| rest.split_once('-'))
        .and_then(|(at, what)| Some((side(at)?, what)))
    {
        let border = style.border[at];
        return match what {
            "width" => Some(px(if border.visible { border.width } else { 0 })),
            "style" => text(if border.visible { "solid" } else { "none" }),
            "color" => Some(color(border.color.unwrap_or(style.color))),
            _ => None,
        };
    }
    // Sizes are those of the content box, or of the border box if asked.
    let used = |border: i32, edges: [usize; 2], own: Length| match area {
        Some(_) if style.border_box => px(border),
        Some((whole, _)) => {
            let inner: i32 = edges
                .iter()
                .map(|&at| {
                    let line = if style.border[at].visible {
                        style.border[at].width
                    } else {
                        0
                    };
                    line + style.padding[at].resolve(whole.w).unwrap_or(0)
                })
                .sum();
            px((border - inner).max(0))
        }
        None => length(own, None, "auto"),
    };
    let all = |parts: [String; 4]| {
        if parts.iter().all(|p| *p == parts[0]) {
            parts[0].clone()
        } else {
            parts.join(" ")
        }
    };
    match name {
        "display" => text(match style.display {
            Display::None => "none",
            Display::Inline => "inline",
            Display::InlineBlock if style.flex_container => "inline-flex",
            Display::InlineBlock if style.grid_container => "inline-grid",
            Display::InlineBlock => "inline-block",
            Display::Contents => "contents",
            Display::ListItem => "list-item",
            Display::Table => "table",
            Display::TableRowGroup => "table-row-group",
            Display::TableRow => "table-row",
            Display::TableCell => "table-cell",
            Display::Block if style.flex_container => "flex",
            Display::Block if style.grid_container => "grid",
            Display::Block => "block",
        }),
        "color" => Some(color(style.color)),
        "background-color" => Some(color(style.background)),
        "font-size" => Some(px(style.font_size)),
        "font-weight" => Some(format!("{}", style.weight)),
        "font-family" => Some(style.families.as_ref().map_or_else(
            || String::from("sans-serif"),
            |names| {
                let names = names.iter().map(|n| match n.contains(' ') {
                    true => format!("\"{n}\""),
                    false => n.clone(),
                });
                names.collect::<Vec<_>>().join(", ")
            },
        )),
        "font-style" => text(if style.italic { "italic" } else { "normal" }),
        "letter-spacing" => text("normal")
            .filter(|_| style.letter_spacing == 0)
            .or_else(|| Some(px(style.letter_spacing))),
        "line-height" => Some(length(style.line_height, None, "normal")),
        "width" => {
            let border = area.map_or(0, |(b, _)| b.w);
            Some(used(border, [1, 3], style.width))
        }
        "height" => {
            let border = area.map_or(0, |(b, _)| b.h);
            Some(used(border, [0, 2], style.height))
        }
        "min-width" => Some(length(style.min_size[0], None, "auto")),
        "min-height" => Some(length(style.min_size[1], None, "auto")),
        "max-width" => Some(length(style.max_size[0], None, "none")),
        "max-height" => Some(length(style.max_size[1], None, "none")),
        "margin" => Some(all(style.margin.map(|m| length(m, None, "0px")))),
        "padding" => Some(all(style.padding.map(|p| length(p, None, "0px")))),
        "position" => text(match style.position {
            Position::Static => "static",
            Position::Relative => "relative",
            Position::Absolute => "absolute",
            Position::Fixed => "fixed",
            Position::Sticky => "sticky",
        }),
        "z-index" => Some(
            style
                .z_index
                .map_or(String::from("auto"), |z| z.to_string()),
        ),
        "visibility" => text(if style.visible { "visible" } else { "hidden" }),
        "opacity" => {
            let hundredths = (f64::from(style.opacity) / 255.0 * 100.0 + 0.5) as i32;
            Some(format!("{}", f64::from(hundredths) / 100.0))
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            let clips = match name {
                "overflow-x" => style.clips_x,
                _ => style.clips,
            };
            text(if clips { "hidden" } else { "visible" })
        }
        "table-layout" => text(if style.table_fixed { "fixed" } else { "auto" }),
        "text-align" => text(match style.text_align {
            TextAlign::Left => "start",
            TextAlign::Center => "center",
            TextAlign::Right => "right",
        }),
        "white-space" => text(match style.white_space {
            WhiteSpace::Normal => "normal",
            WhiteSpace::NoWrap => "nowrap",
            WhiteSpace::Pre => "pre",
            WhiteSpace::PreWrap => "pre-wrap",
            WhiteSpace::PreLine => "pre-line",
        }),
        "text-decoration" | "text-decoration-line" => text(match (style.underline, style.strike) {
            (true, true) => "underline line-through",
            (true, false) => "underline",
            (false, true) => "line-through",
            (false, false) => "none",
        }),
        "text-transform" => text(match style.text_transform {
            TextTransform::None => "none",
            TextTransform::Uppercase => "uppercase",
            TextTransform::Lowercase => "lowercase",
            TextTransform::Capitalize => "capitalize",
        }),
        "fill" => Some(match style.fill {
            SvgPaint::Unset => color(Color::BLACK),
            SvgPaint::None => String::from("none"),
            SvgPaint::Color(c) => color(c),
        }),
        "stroke" => Some(match style.stroke {
            SvgPaint::Color(c) => color(c),
            _ => String::from("none"),
        }),
        "float" | "css-float" => text(match style.float {
            Some(TextAlign::Left) => "left",
            Some(TextAlign::Right) => "right",
            _ => "none",
        }),
        "box-sizing" => text(if style.border_box {
            "border-box"
        } else {
            "content-box"
        }),
        "order" => Some(style.order.to_string()),
        "flex-grow" => Some(format!("{}", f64::from(style.grow) / 1000.0)),
        "flex-shrink" => Some(format!("{}", f64::from(style.shrink) / 1000.0)),
        "flex-basis" => Some(length(style.basis, None, "auto")),
        "align-self" => text(style.align_self.map_or("auto", align)),
        "border-width" => Some(all(style
            .border
            .map(|b| px(if b.visible { b.width } else { 0 })))),
        "transform" => {
            let still = style.translate == [Length::Px(0); 2] && style.scale == [1000; 2];
            let effects = style.effects.as_deref();
            let turned = effects.is_some_and(|e| e.matrix.is_some() || e.rotate.is_some());
            if still && !turned {
                return text("none");
            }
            let size = area.map_or((0, 0), |(b, _)| (b.w, b.h));
            let mut m = [1.0, 0.0, 0.0, 1.0];
            let parts = [
                effects.and_then(|e| e.rotate),
                Some([style.scale[0], 0, 0, style.scale[1]]),
                effects.and_then(|e| e.matrix),
            ];
            for part in parts.into_iter().flatten() {
                let [a, b, c, d] = part.map(|n| f64::from(n) / 1000.0);
                m = [
                    m[0] * a + m[2] * b,
                    m[1] * a + m[3] * b,
                    m[0] * c + m[2] * d,
                    m[1] * c + m[3] * d,
                ];
            }
            let [a, b, c, d] = m.map(thousandths);
            let x = style.translate[0].resolve(size.0).unwrap_or(0);
            let y = style.translate[1].resolve(size.1).unwrap_or(0);
            Some(format!("matrix({a}, {b}, {c}, {d}, {x}, {y})"))
        }
        "transform-origin" => {
            let (whole, _) = area?;
            let origin = style
                .effects
                .as_deref()
                .map_or(iron_css::Effects::NONE.origin, |e| e.origin);
            let x = origin[0].resolve(whole.w).unwrap_or(0);
            let y = origin[1].resolve(whole.h).unwrap_or(0);
            Some(format!("{x}px {y}px"))
        }
        "transition-duration" => seconds(style.transition.duration),
        "transition-delay" => seconds(style.transition.delay),
        "animation-duration" => seconds(style.animation.duration),
        "animation-delay" => seconds(style.animation.delay),
        "transition-property" => text(if style.transition.duration > 0 {
            "all"
        } else {
            "none"
        }),
        "transition-timing-function" => Some(easing(style.transition.easing)),
        "animation-timing-function" => Some(easing(style.animation.easing)),
        "animation-iteration-count" => Some(
            style
                .animation
                .iterations
                .map_or(String::from("infinite"), |n| n.to_string()),
        ),
        "animation-direction" => text(match (style.animation.alternate, style.animation.reverse) {
            (true, true) => "alternate-reverse",
            (true, false) => "alternate",
            (false, true) => "reverse",
            _ => "normal",
        }),
        "animation-fill-mode" => text(
            match (style.animation.forwards, style.animation.backwards) {
                (true, true) => "both",
                (true, false) => "forwards",
                (false, true) => "backwards",
                _ => "none",
            },
        ),
        // shortcut: the cascade keeps a hash of the name; pages only compare it.
        "animation-name" => match style.animation.name {
            0 => text("none"),
            name => Some(format!("iron-{name:08x}")),
        },
        "filter" | "backdrop-filter" => {
            use iron_css::Filter;
            let list = style.effects.as_deref().map(|e| {
                if name == "filter" {
                    &e.filter
                } else {
                    &e.backdrop
                }
            });
            let list: Vec<String> = list
                .into_iter()
                .flatten()
                .map(|filter| {
                    let part = |n: i32| thousandths(f64::from(n) / 1000.0);
                    match *filter {
                        Filter::Blur(n) => format!("blur({n}px)"),
                        Filter::Brightness(n) => format!("brightness({})", part(n)),
                        Filter::Contrast(n) => format!("contrast({})", part(n)),
                        Filter::Grayscale(n) => format!("grayscale({})", part(n)),
                        Filter::Invert(n) => format!("invert({})", part(n)),
                        Filter::Opacity(n) => format!("opacity({})", part(n)),
                        Filter::Saturate(n) => format!("saturate({})", part(n)),
                        Filter::DropShadow {
                            dx,
                            dy,
                            blur,
                            color: tint,
                        } => {
                            format!("drop-shadow({} {dx}px {dy}px {blur}px)", color(tint))
                        }
                    }
                })
                .collect();
            Some(if list.is_empty() {
                String::from("none")
            } else {
                list.join(" ")
            })
        }
        "box-shadow" => {
            let list: Vec<String> = style
                .shadows
                .iter()
                .flat_map(|list| list.iter())
                .map(|s| {
                    format!(
                        "{} {}px {}px {}px {}px{}",
                        color(s.color),
                        s.dx,
                        s.dy,
                        s.blur,
                        s.spread,
                        if s.inset { " inset" } else { "" }
                    )
                })
                .collect();
            Some(if list.is_empty() {
                String::from("none")
            } else {
                list.join(", ")
            })
        }
        "background-image" => text("none"),
        "direction" => text("ltr"),
        "pointer-events" | "cursor" => text("auto"),
        "content" => text("normal"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn natives_have_different_names() {
        let mut names = alloc::collections::BTreeSet::new();
        for (name, _) in super::NATIVES {
            assert!(names.insert(name), "{name} is registered twice");
        }
    }

    #[test]
    fn a_large_drawing_is_read_at_its_natural_size() {
        let svg = br#"<svg width="1000" height="600"/>"#;
        let kept = super::Rc::new(iron_image::svg::sharp(svg).unwrap());
        let read = super::readable(&kept);
        assert_eq!((kept.width, read.width, read.height), (512, 1000, 600));
    }
}
