//! IRON Browser layout: box tree, box model and block/inline flow.
//! `#![no_std]` + `alloc`, integer pixels only.
//!
//! B1 model:
//! - block boxes stack vertically; `width`/`height` (px, %, auto), margins
//!   (including `auto` centring), borders and padding follow the CSS box model;
//!   adjacent sibling vertical margins collapse (positive margins: maximum);
//!   parent/child margins do not collapse;
//! - block containers with mixed content wrap inline runs in anonymous blocks;
//! - inline content flows into line boxes with word wrapping, `<br>`,
//!   `white-space: pre`, `text-align` and baseline alignment of mixed sizes;
//!   inline elements contribute text style and background, not box edges;
//! - list items get a square (`ul`) or `N.` (`ol`) marker;
//! - tables use an automatic column layout: each column gets its cells'
//!   minimum (longest word) and maximum (unwrapped) widths, the table shrinks
//!   to fit or fills its width, and the free space is shared in proportion to
//!   what each column can still grow; `colspan`, `border-spacing`, row heights
//!   and `vertical-align` of cells are honoured (`rowspan` is not yet);
//! - text uses the IRON bitmap font metrics below (monospaced, integer scale).
//!
//! Limits: block nesting deeper than [`MAX_BLOCK_DEPTH`] is laid out as inline
//! content.

#![no_std]

extern crate alloc;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
pub use iron_css::{
    Align, BackgroundImage, BackgroundLayer, BackgroundSize, Blend, BoxShadow, ClipPath, Color,
    ComputedStyle, Display, Effects, Filter, Gradient, GridTrack, Justify, Layers, Length,
    LineStyle, ListStyle, MAX_TRACKS, ObjectFit, Position, Shape, Style, StyleMap, TextAlign,
    TextExtras, TextShadow, TextTransform, VerticalAlign, WhiteSpace, restyle,
};
use iron_dom::{Document, NodeId, NodeKind};
pub use iron_font::{FontBook, FontSet};

mod areas;
mod kept;
pub use areas::transformed;
pub use kept::{Kept, same_kind};
mod flex;
mod grid;
mod inline;
mod positioned;
mod table;

use flex::*;
use inline::*;
use positioned::*;
use table::*;

/// Deepest nesting of block boxes (keeps recursion inside a 256 KiB stack).
pub const MAX_BLOCK_DEPTH: usize = 64;
/// Largest document height that will be laid out, in pixels.
pub const MAX_HEIGHT: i32 = 1 << 20;

// ---------------------------------------------------------------------------
// Font metrics (shared with the rasterizer)
// ---------------------------------------------------------------------------

/// Glyphs are 5×7 cells inside a 6×10 advance box, scaled by an integer.
pub const GLYPH_W: i32 = 5;
pub const GLYPH_H: i32 = 7;
pub const ADVANCE: i32 = 6;
pub const LINE: i32 = 10;
/// Rows above the glyph top inside the line box.
pub const ASCENT_PAD: i32 = 1;
/// Baseline offset from the top of a text fragment, in font units.
pub const BASELINE: i32 = ASCENT_PAD + GLYPH_H;

/// Integer scale for a CSS font size (16px → 2, 32px → 4, 11px → 1).
pub fn font_scale(font_size: i32) -> i32 {
    ((font_size + 4) / 8).max(1)
}

pub fn text_width(text: &str, scale: i32) -> i32 {
    text.chars().count() as i32 * ADVANCE * scale
}

/// Typeface used to measure and draw text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Face {
    /// The 5×7 bitmap font on a fixed grid, scaled by an integer (text
    /// mode and the deterministic test layouts).
    #[default]
    Mono,
    /// IRON Sans (`iron-font`): proportional and antialiased, at the real
    /// CSS pixel size (graphical mode).
    Sans,
}

/// The face to measure with, and the fonts that the page brings.
#[derive(Clone, Copy)]
struct Fonts<'a> {
    face: Face,
    book: &'a FontBook,
}

impl Fonts<'_> {
    fn choose(&self, style: &ComputedStyle) -> Option<Rc<FontSet>> {
        if self.face == Face::Mono {
            return None;
        }
        let families = style.families.clone().unwrap_or_default();
        self.book.choose(&families, style.weight, style.italic)
    }
}

// ---------------------------------------------------------------------------
// Geometry and results
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Edges {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

impl Edges {
    fn from(v: [i32; 4]) -> Self {
        Self {
            top: v[0],
            right: v[1],
            bottom: v[2],
            left: v[3],
        }
    }
}

/// Text style relevant to painting a fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextStyle {
    pub color: Color,
    /// Integer scale of the monospace face.
    pub scale: i32,
    /// CSS font size in pixels (used by [`Face::Sans`]).
    pub px: i32,
    pub face: Face,
    /// The fonts of the page, instead of IRON Sans.
    pub font: Option<Rc<FontSet>>,
    /// `letter-spacing`, in thousandths of a pixel.
    pub spacing: i32,
    pub bold: bool,
    pub underline: bool,
    pub strike: bool,
    pub extras: TextExtras,
    /// `object-fit` of the image fragment this style belongs to.
    pub object_fit: ObjectFit,
    pub object_position: [Length; 2],
    pub background: Color,
    /// CSS `line-height` in pixels; `None` for the font's natural metrics.
    pub line_height: Option<i32>,
    /// The `<a href>` element this text belongs to, if any.
    pub link: Option<NodeId>,
    /// Index plus one of the element whose `color` this is; 0 for none.
    pub owner: u32,
    /// How far `position: relative` inlines move it from its place in the line.
    pub shift: [i32; 2],
    /// `vertical-align: middle`, for the box or image carrying this style.
    pub middle: bool,
}

impl TextStyle {
    /// Natural ascent and descent of the font, without CSS leading.
    fn metrics(&self) -> (i32, i32) {
        match self.face {
            Face::Mono => (BASELINE * self.scale, (LINE - BASELINE) * self.scale),
            Face::Sans => {
                let m = match &self.font {
                    Some(font) => font.line_metrics(self.px),
                    None => iron_font::line_metrics(self.px),
                };
                (m.ascent, m.descent)
            }
        }
    }

    /// Space added above the text to fill `line-height`, half of the total;
    /// negative when the lines are closer than the font asks.
    pub fn half_leading(&self) -> i32 {
        let (ascent, descent) = self.metrics();
        let natural = ascent + descent;
        (self.line_height.unwrap_or(natural) - natural).div_euclid(2)
    }

    /// From the top of the line slot to the baseline.
    pub fn ascent(&self) -> i32 {
        self.metrics().0 + self.half_leading()
    }

    /// From the baseline to the bottom of the line slot.
    pub fn descent(&self) -> i32 {
        self.line_height() - self.ascent()
    }

    pub fn line_height(&self) -> i32 {
        let (ascent, descent) = self.metrics();
        self.line_height.unwrap_or(ascent + descent)
    }

    /// How the text is set in [`Face::Sans`].
    pub fn run(&self) -> iron_font::Run<'_> {
        iron_font::Run {
            font: self.font.as_deref(),
            px: self.px,
            bold: self.bold,
            spacing: self.spacing,
        }
    }

    pub fn width(&self, text: &str) -> i32 {
        match self.face {
            Face::Mono => text_width(text, self.scale),
            Face::Sans => self.run().width(text),
        }
    }

    /// Width of one inter-word space.
    pub fn space(&self) -> i32 {
        match self.face {
            Face::Mono => ADVANCE * self.scale,
            Face::Sans => self.width(" ").max(1),
        }
    }

    /// Thickness of underlines and list bullets' unit.
    pub fn stroke(&self) -> i32 {
        match self.face {
            Face::Mono => self.scale,
            Face::Sans => (self.px + 8) / 16,
        }
        .max(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFragment {
    pub rect: Rect,
    pub text: String,
    pub style: TextStyle,
    /// The `<img>` element drawn in `rect` (then `text` is empty).
    pub image: Option<NodeId>,
    /// Placeholder of an `inline-block` box (index among the boxes the
    /// inline layout produced; the box itself is a child of the block).
    pub inline_box: Option<usize>,
}

/// Natural size of a loaded image (`<img>` element), if any.
pub type ImageSizes<'a> = &'a dyn Fn(NodeId) -> Option<(i32, i32)>;

/// No images loaded (text-only layout).
pub fn no_images(_: NodeId) -> Option<(i32, i32)> {
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineBox {
    pub rect: Rect,
    pub fragments: Vec<TextFragment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marker {
    /// The drawn kinds: disc, circle and square.
    Bullet {
        rect: Rect,
        color: Color,
        kind: ListStyle,
    },
    Text(TextFragment),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutBox {
    /// `None` for anonymous block boxes.
    pub node: Option<NodeId>,
    /// Where it comes in the tree, for painting positioned boxes.
    pub order: u32,
    /// Debug label: `<tag#id.class>` or `anonymous`.
    pub label: String,
    pub style: Style,
    pub content: Rect,
    pub padding: Edges,
    pub border: Edges,
    pub margin: Edges,
    pub children: Vec<LayoutBox>,
    pub lines: Vec<LineBox>,
    pub marker: Option<Marker>,
}

impl LayoutBox {
    pub fn padding_box(&self) -> Rect {
        let c = self.content;
        Rect {
            x: c.x - self.padding.left,
            y: c.y - self.padding.top,
            w: c.w + self.padding.left + self.padding.right,
            h: c.h + self.padding.top + self.padding.bottom,
        }
    }

    pub fn border_box(&self) -> Rect {
        let p = self.padding_box();
        Rect {
            x: p.x - self.border.left,
            y: p.y - self.border.top,
            w: p.w + self.border.left + self.border.right,
            h: p.h + self.border.top + self.border.bottom,
        }
    }

    pub fn margin_box(&self) -> Rect {
        let b = self.border_box();
        Rect {
            x: b.x - self.margin.left,
            y: b.y - self.margin.top,
            w: b.w + self.margin.left + self.margin.right,
            h: b.h + self.margin.top + self.margin.bottom,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub viewport: (i32, i32),
    /// The background of each inline element that fills its text with it, by
    /// the `owner` of its fragments.
    pub fills: Vec<(u32, Rc<Layers>)>,
    /// `None` if the root element has `display: none`.
    pub root: Option<LayoutBox>,
    /// Height of the laid-out document (at least the viewport height).
    pub height: i32,
}

// ---------------------------------------------------------------------------
// Box tree
// ---------------------------------------------------------------------------

/// Painting context inherited through inline elements.
#[derive(Debug, Clone, Copy)]
struct InlinePaint {
    background: Color,
    link: Option<NodeId>,
    owner: u32,
    shift: [i32; 2],
}

impl InlinePaint {
    const NONE: InlinePaint = InlinePaint {
        background: Color::TRANSPARENT,
        link: None,
        owner: 0,
        shift: [0; 2],
    };
}

/// One inline-level item inside an inline formatting context.
#[derive(Debug, Clone)]
enum Inline {
    Text {
        text: String,
        style: Style,
        paint: InlinePaint,
    },
    Break(Style),
    /// The left (`open`) or right margin, border or padding of an inline
    /// element; `anchor` marks a positioned one, a containing block.
    // shortcut: borders show as side bars only, no top or bottom line.
    Space {
        width: i32,
        fill: Color,
        open: bool,
        anchor: Option<NodeId>,
        /// Top and bottom border of the element, on its marker.
        rules: Option<[(i32, Color); 2]>,
        style: Style,
        paint: InlinePaint,
    },
    /// Where an inline-level out-of-flow box (or `::before`, `::after`) would
    /// have been: its place when it has no offsets.
    Static(NodeId, Option<bool>),
    /// A float met after text: it goes beside the current line if it fits.
    Float(NodeId, usize),
    /// A loaded `<img>`: its natural size and its own style (CSS size).
    Image {
        node: NodeId,
        natural: (i32, i32),
        style: Style,
        paint: InlinePaint,
    },
    /// An `inline-block` element: laid out as a block, placed like a word.
    Atomic {
        node: NodeId,
        style: Style,
    },
    /// An `inline-block` `::before` / `::after`: a box without an element.
    Box {
        style: Style,
        items: Vec<Inline>,
    },
}

#[derive(Debug, Clone)]
enum Child {
    Block(NodeId, usize),
    InlineRun(Vec<Inline>),
    /// An absolutely positioned box met between blocks (its static position
    /// is where the next block would start).
    Abs(NodeId),
    /// A `::before` / `::after` box of its own.
    Generated(Style, Vec<Inline>),
}

fn label(doc: &Document, node: NodeId) -> String {
    let Some(e) = doc.element(node) else {
        return String::from("anonymous");
    };
    let mut s = format!("<{}", e.tag);
    if let Some(id) = e.id() {
        s.push('#');
        s.push_str(id);
    }
    for class in e.classes() {
        s.push('.');
        s.push_str(class);
    }
    s.push('>');
    s
}

fn is_block(style: &ComputedStyle) -> bool {
    !matches!(
        style.display,
        Display::Inline | Display::InlineBlock | Display::Contents | Display::None
    ) || style.float.is_some()
}

/// Whether `node` takes lines of its own: a block, or an inline element
/// around one (`<a><div>…</div></a>`).
// shortcut: text next to the block inside such an element does not share a
// line with what is outside it.
fn takes_lines(ctx: &Ctx<'_>, node: NodeId, style: &ComputedStyle) -> bool {
    is_block(style) || (style.display == Display::Inline && holds_block(ctx, node, 0))
}

fn holds_block(ctx: &Ctx<'_>, node: NodeId, level: usize) -> bool {
    if level > MAX_BLOCK_DEPTH || natural_size(ctx, node).is_some() {
        return false;
    }
    if let Some(&known) = ctx.holders.borrow().get(&node.0) {
        return known;
    }
    let found = ctx.doc.children(node).iter().any(|&child| {
        ctx.styles.get(child).is_some_and(|s| {
            !s.out_of_flow()
                && s.float.is_none()
                && match s.display {
                    Display::None | Display::InlineBlock => false,
                    Display::Inline | Display::Contents => holds_block(ctx, child, level + 1),
                    _ => true,
                }
        })
    });
    ctx.holders.borrow_mut().insert(node.0, found);
    found
}

/// The style a block is laid out with; an inline element around blocks keeps
/// only what applies to inline boxes.
fn block_style(ctx: &Ctx<'_>, node: NodeId) -> Style {
    let style = ctx.styles.get(node).cloned().unwrap_or_default();
    if style.display != Display::Inline || style.float.is_some() {
        return style;
    }
    restyle(&style, |new| {
        new.display = Display::Block;
        if natural_size(ctx, node).is_none() {
            (new.width, new.height) = (Length::Auto, Length::Auto);
            (new.min_size, new.max_size) = ([Length::Auto; 2], [Length::Auto; 2]);
            for side in [0, 2] {
                new.margin[side] = Length::Px(0);
                new.padding[side] = Length::Px(0);
            }
        }
    })
}

/// The pixels of the picture `node` shows, if it is a loaded one. Both are
/// negative for an `<svg>` that only has a ratio: a viewBox and no size.
fn natural_size(ctx: &Ctx<'_>, node: NodeId) -> Option<(i32, i32)> {
    let e = ctx
        .doc
        .element(node)
        .filter(|e| matches!(e.tag.as_str(), "img" | "svg" | "canvas" | "video"))?;
    // A video without a picture yet still takes its place.
    let (w, h) = ctx
        .image(node)
        .or((e.tag == "video").then_some((300, 150)))?;
    let fluid = e.tag == "svg"
        && e.attr("viewBox").is_some()
        && e.attr("width").is_none()
        && e.attr("height").is_none();
    Some(if fluid { (-w, -h) } else { (w, h) })
}

/// A child as layout sees it: an element with `display: contents` gives way
/// to its own children and generated boxes.
enum Flat {
    /// The node, and the element whose style its text takes.
    Node(NodeId, NodeId),
    /// `::before` (`false`) or `::after` of an element.
    Pseudo(NodeId, bool),
}

fn flat_children(ctx: &Ctx<'_>, node: NodeId) -> Vec<Flat> {
    fn walk(ctx: &Ctx<'_>, owner: NodeId, level: usize, out: &mut Vec<Flat>) {
        out.push(Flat::Pseudo(owner, false));
        for &child in ctx.doc.children(owner) {
            let style = ctx.styles.get(child);
            if style.is_some_and(|s| s.display == Display::Contents) && level < MAX_BLOCK_DEPTH {
                walk(ctx, child, level + 1, out);
            } else {
                out.push(Flat::Node(child, owner));
            }
        }
        out.push(Flat::Pseudo(owner, true));
    }
    let mut out = Vec::new();
    // A closed `<details>` shows its summary and nothing else.
    let tag = |n| ctx.doc.element(n).map(|e| e.tag.as_str());
    let closed = ctx.doc.element(node);
    if closed.is_some_and(|e| e.tag == "details" && e.attr("open").is_none()) {
        let summary = ctx.doc.children(node).iter().copied();
        let summary = summary.filter(|&c| tag(c) == Some("summary")).take(1);
        out.extend(summary.map(|c| Flat::Node(c, node)));
        return out;
    }
    // Drawings are not text: one that did not load shows nothing.
    if ctx.doc.element(node).is_none_or(|e| e.tag != "svg") {
        walk(ctx, node, 0, &mut out);
    }
    out
}

/// Whether clicking `e` follows an address: a link, or a form control that the
/// browser gave one.
fn is_link(e: &iron_dom::ElementData) -> bool {
    e.attr("href")
        .is_some_and(|h| e.tag == "a" || h.starts_with("iron-form:"))
}

/// Width in characters of a text field, which stands for a replaced element.
fn field_chars(e: &iron_dom::ElementData) -> Option<i32> {
    let number = |name, fallback| {
        e.attr(name)
            .and_then(|v| v.parse().ok())
            .unwrap_or(fallback)
    };
    match e.tag.as_str() {
        "textarea" => Some(number("cols", 30)),
        "input" => match e.attr("type").unwrap_or("text") {
            "checkbox" | "radio" | "range" | "submit" | "button" | "reset" | "image" | "file"
            | "hidden" => None,
            _ => Some(number("size", 20)),
        },
        _ => None,
    }
    .map(|n: i32| n.clamp(1, 200))
}

/// The link element `node` is inside of (or is), if any.
fn link_of(ctx: &Ctx<'_>, node: NodeId) -> Option<NodeId> {
    let mut walked = Vec::new();
    let mut at = Some(node);
    let mut found = None;
    while let Some(n) = at.filter(|_| walked.len() < 256) {
        if let Some(&known) = ctx.links.borrow().get(&n.0) {
            found = known;
            break;
        }
        walked.push(n);
        if ctx.doc.element(n).is_some_and(is_link) {
            found = Some(n);
            break;
        }
        at = ctx.doc.parent(n);
    }
    let mut links = ctx.links.borrow_mut();
    for n in walked {
        links.insert(n.0, found);
    }
    found
}

/// Collects inline items from `node` (an inline element or text) into `out`.
fn collect_inline(
    ctx: &Ctx<'_>,
    node: NodeId,
    parent_style: &Style,
    paint: InlinePaint,
    out: &mut Vec<Inline>,
) {
    let (doc, styles) = (ctx.doc, ctx.styles);
    match &doc.node(node).kind {
        NodeKind::Text(t) => out.push(Inline::Text {
            text: t.clone(),
            style: Rc::clone(parent_style),
            paint: InlinePaint {
                owner: doc.parent(node).map_or(0, |p| p.0 as u32 + 1),
                ..paint
            },
        }),
        NodeKind::Element(e) => {
            let Some(style) = styles.get(node) else {
                return;
            };
            let drawn = e.tag != "svg" || ctx.image(node).is_some();
            if style.display == Display::None || !drawn {
                return;
            }
            if style.display == Display::Contents {
                push_generated(ctx, node, false, paint, out);
                for &child in doc.children(node) {
                    collect_inline(ctx, child, style, paint, out);
                }
                push_generated(ctx, node, true, paint, out);
                return;
            }
            if style.out_of_flow() {
                push_pending(ctx, node, None);
                out.push(Inline::Static(node, None));
                return;
            }
            if style.float.is_some() {
                out.push(Inline::Float(node, 1));
                return;
            }
            if e.tag == "br" {
                out.push(Inline::Break(Rc::clone(style)));
                return;
            }
            // In pixels a picture is a box, with its margins and borders.
            if matches!(e.tag.as_str(), "img" | "svg" | "canvas" | "video")
                && ctx.face == Face::Mono
                && let Some(natural) = natural_size(ctx, node)
            {
                out.push(Inline::Image {
                    node,
                    natural,
                    style: Rc::clone(style),
                    paint,
                });
                return;
            }
            // In the monospace grid (text mode) inline blocks stay inline.
            if (style.display == Display::InlineBlock || natural_size(ctx, node).is_some())
                && ctx.face == Face::Sans
            {
                out.push(Inline::Atomic {
                    node,
                    style: Rc::clone(style),
                });
                return;
            }
            let paint = InlinePaint {
                background: if style.background.is_transparent() {
                    paint.background
                } else {
                    style.background
                },
                link: if is_link(e) { Some(node) } else { paint.link },
                owner: node.0 as u32 + 1,
                shift: shifted(style, paint.shift),
            };
            if let Some(layers) = style.layers.as_ref().filter(|_| style.clip_text) {
                let mut fills = ctx.fills.borrow_mut();
                if !fills.iter().any(|f| f.0 == paint.owner) {
                    fills.push((paint.owner, Rc::clone(layers)));
                }
            }
            let anchor = (style.position != Position::Static).then_some(node);
            // Outermost first: margin, border, padding.
            let edges = |side: usize| {
                let px = |l: Length| l.resolve(0).unwrap_or(0);
                [
                    (px(style.margin[side]), Color::TRANSPARENT),
                    (
                        style.border[side].used_width(),
                        style.border[side].color.unwrap_or(style.color),
                    ),
                    (px(style.padding[side]).max(0), style.background),
                ]
            };
            let color = |side: usize| style.border[side].color.unwrap_or(style.color);
            let rule = |side: usize| (style.border[side].used_width(), color(side));
            let rules = (rule(0).0 > 0 || rule(2).0 > 0).then(|| [rule(0), rule(2)]);
            let space = |(width, fill): (i32, Color), open, anchor, rules| Inline::Space {
                width,
                fill,
                open,
                anchor,
                rules,
                style: Rc::clone(style),
                paint,
            };
            // In the monospace grid a side takes whole character cells, so
            // that text mode keeps its columns.
            let snap = |side: [(i32, Color); 3]| {
                let cell = text_style(style, paint, ctx.fonts).space().max(1);
                let total: i32 = side.iter().map(|e| e.0).sum();
                match ctx.face {
                    Face::Mono => (total + cell / 2).div_euclid(cell) * cell - total,
                    Face::Sans => 0,
                }
            };
            let marked = anchor.is_some() || rules.is_some();
            let [margin, border, padding] = edges(3);
            let extra = snap([margin, border, padding]);
            if margin.0 != 0 {
                out.push(space(margin, true, None, None));
            }
            if marked {
                out.push(space((0, Color::TRANSPARENT), true, anchor, rules));
            }
            for edge in [border, padding].into_iter().filter(|e| e.0 != 0) {
                out.push(space(edge, true, None, None));
            }
            if extra != 0 {
                out.push(space((extra, style.background), true, None, None));
            }
            push_generated(ctx, node, false, paint, out);
            for &child in doc.children(node) {
                collect_inline(ctx, child, style, paint, out);
            }
            push_generated(ctx, node, true, paint, out);
            let [margin, border, padding] = edges(1);
            let extra = snap([margin, border, padding]);
            if extra != 0 {
                out.push(space((extra, style.background), false, None, None));
            }
            for edge in [padding, border].into_iter().filter(|e| e.0 != 0) {
                out.push(space(edge, false, None, None));
            }
            if marked {
                out.push(space((0, Color::TRANSPARENT), false, anchor, rules));
            }
            if margin.0 != 0 {
                out.push(space(margin, false, None, None));
            }
        }
        _ => {}
    }
}

/// `shift`, moved further by an inline's `position: relative` offsets.
// shortcut: pixel offsets only, and atomic boxes inside do not follow.
fn shifted(style: &ComputedStyle, shift: [i32; 2]) -> [i32; 2] {
    if style.position != Position::Relative {
        return shift;
    }
    let [top, right, bottom, left] = style.offsets.map(|l| match l {
        Length::Px(px) => Some(px),
        _ => None,
    });
    let x = left.or(right.map(|r| -r)).unwrap_or(0);
    let y = top.or(bottom.map(|b| -b)).unwrap_or(0);
    [shift[0] + x, shift[1] + y]
}

/// The style and content of `node`'s `::before` or `::after`.
fn generated(ctx: &Ctx<'_>, node: NodeId, after: bool) -> Option<(Style, Vec<Inline>)> {
    let (style, text) = ctx.styles.pseudo(node, after)?;
    if style.display == Display::None {
        return None;
    }
    let mut items = Vec::new();
    if !text.is_empty() {
        items.push(Inline::Text {
            text: String::from(text),
            style: Rc::clone(style),
            paint: InlinePaint::NONE,
        });
    }
    Some((Rc::clone(style), items))
}

/// Adds the text of `node`'s `::before` or `::after` to an inline run.
// An `inline` pseudo-element is its text only, as CSS sizes do not apply to it.
fn push_generated(
    ctx: &Ctx<'_>,
    node: NodeId,
    after: bool,
    mut paint: InlinePaint,
    out: &mut Vec<Inline>,
) {
    let Some((style, mut items)) = generated(ctx, node, after) else {
        return;
    };
    if style.out_of_flow() {
        push_pseudo(ctx, node, after, None);
        out.push(Inline::Static(node, Some(after)));
        return;
    }
    // In the monospace grid (text mode) it stays plain text.
    if style.display == Display::InlineBlock && ctx.face == Face::Sans {
        out.push(Inline::Box { style, items });
        return;
    }
    let block = is_block(&style);
    if block && after && !out.is_empty() {
        out.push(Inline::Break(style.clone()));
    }
    if let Some(Inline::Text { paint: own, .. }) = items.first_mut() {
        if !style.background.is_transparent() {
            paint.background = style.background;
        }
        *own = InlinePaint { owner: 0, ..paint };
    }
    out.append(&mut items);
    if block && !after {
        out.push(Inline::Break(style));
    }
}

/// Whether a flex or grid container leaves `items` out: only white space,
/// even where it is kept.
fn is_blank(items: &[Inline]) -> bool {
    items.iter().all(
        |i| {
            matches!(i, Inline::Static(..))
                || matches!(i, Inline::Text { text, .. } if text.chars().all(|c| c.is_ascii_whitespace()))
        },
    )
}

fn is_collapsible_whitespace(items: &[Inline]) -> bool {
    items.iter().all(|i| match i {
        Inline::Static(..) => true,
        Inline::Text { text, style, .. } => {
            style.white_space.collapses()
                && text.chars().all(|c| {
                    c.is_ascii_whitespace() && (c != '\n' || !style.white_space.keeps_breaks())
                })
        }
        Inline::Break(_)
        | Inline::Space { .. }
        | Inline::Float(..)
        | Inline::Image { .. }
        | Inline::Atomic { .. }
        | Inline::Box { .. } => false,
    })
}

/// Splits the children of a block container into blocks and inline runs.
fn classify_children(ctx: &Ctx<'_>, node: NodeId, depth: usize) -> Vec<Child> {
    let (doc, styles) = (ctx.doc, ctx.styles);
    let style = styles.get(node).cloned().unwrap_or_default();
    let mut out: Vec<Child> = Vec::new();
    let mut run: Vec<Inline> = Vec::new();
    let grid = style.grid_container;
    let flush = |run: &mut Vec<Inline>, out: &mut Vec<Child>| {
        let blank = if grid {
            is_blank(run)
        } else {
            is_collapsible_whitespace(run)
        };
        if !run.is_empty() && !blank {
            out.push(Child::InlineRun(core::mem::take(run)));
        }
        // A dropped run may still say where a positioned box was written.
        out.extend(run.drain(..).filter_map(|i| match i {
            Inline::Static(n, None) => Some(Child::Abs(n)),
            _ => None,
        }));
    };
    let paint = InlinePaint {
        owner: 0,
        background: Color::TRANSPARENT,
        link: link_of(ctx, node),
        shift: [0; 2],
    };
    for flat in flat_children(ctx, node) {
        let (child, owner) = match flat {
            Flat::Node(child, owner) => (child, owner),
            Flat::Pseudo(owner, after) => {
                match generated(ctx, owner, after) {
                    Some((s, items)) if !s.out_of_flow() && (grid || is_block(&s)) => {
                        flush(&mut run, &mut out);
                        out.push(Child::Generated(s, items));
                    }
                    _ => push_generated(ctx, owner, after, paint, &mut run),
                }
                continue;
            }
        };
        let own = styles.get(child).filter(|s| s.display != Display::None);
        if own.is_some_and(|s| s.out_of_flow()) {
            if run.is_empty() || is_collapsible_whitespace(&run) {
                flush(&mut run, &mut out);
                out.push(Child::Abs(child));
            } else {
                push_pending(ctx, child, None);
                run.push(Inline::Static(child, None));
            }
            continue;
        }
        if own.is_some_and(|s| s.float.is_some())
            && !grid
            && !run.is_empty()
            && !is_collapsible_whitespace(&run)
        {
            run.push(Inline::Float(child, depth + 1));
            continue;
        }
        let block = own
            .is_some_and(|s| takes_lines(ctx, child, s) || (grid && doc.element(child).is_some()));
        if block && depth < MAX_BLOCK_DEPTH {
            flush(&mut run, &mut out);
            out.push(Child::Block(child, depth + 1));
        } else if block {
            // Too deep: lay the subtree out as inline text.
            let mut flat = Vec::new();
            let s = own.unwrap_or(&style);
            for &c in doc.children(child) {
                collect_inline(ctx, c, s, paint, &mut flat);
            }
            run.extend(flat);
        } else {
            let s = styles.get(owner).unwrap_or(&style);
            collect_inline(ctx, child, s, paint, &mut run);
        }
    }
    flush(&mut run, &mut out);
    out
}

// ---------------------------------------------------------------------------
// Block layout
// ---------------------------------------------------------------------------

struct Ctx<'a> {
    order: core::cell::OnceCell<BTreeMap<NodeId, (u32, u32)>>,
    doc: &'a Document,
    styles: &'a StyleMap,
    images: ImageSizes<'a>,
    /// The answers of `images`.
    sizes: RefCell<BTreeMap<usize, Option<(i32, i32)>>>,
    viewport: (i32, i32),
    /// Out-of-flow boxes waiting for their containing block to be laid out.
    pending: RefCell<Vec<Pending>>,
    fills: RefCell<Vec<(u32, Rc<Layers>)>>,
    /// Inside a min/max-content measurement (no flexing or justifying).
    measuring: Cell<u32>,
    /// Min/max-content border-box widths by element.
    widths: RefCell<BTreeMap<usize, (i32, i32)>>,
    /// The same for table cells, which honour an explicit width.
    cell_widths: RefCell<BTreeMap<usize, (i32, i32)>>,
    /// `<ol>` numbers by item, filled a whole list at a time.
    ordinals: RefCell<BTreeMap<usize, i32>>,
    /// The `<a href>` around each node already asked about.
    links: RefCell<BTreeMap<usize, Option<NodeId>>>,
    /// Whether each inline element already asked about holds a block.
    holders: RefCell<BTreeMap<usize, bool>>,
    /// Laid-out flex and grid containers, and how many are held.
    boxes: RefCell<(BTreeMap<usize, Vec<Cached>>, usize)>,
    /// Margin boxes of the floats of the current block formatting context,
    /// and whether each is a right float.
    floats: RefCell<Vec<(Rect, bool)>>,
    /// Blocks to remember like flex containers, by node.
    grains: Vec<bool>,
    face: Face,
    fonts: Fonts<'a>,
}

/// An absolutely or fixed positioned element and its static position.
#[derive(Debug, Clone, Copy)]
struct Pending {
    node: NodeId,
    at: Option<(i32, i32)>,
    /// The innermost box around it and where that was when `at` was taken:
    /// `at` moves with it.
    from: Option<(NodeId, i32, i32)>,
    /// The box is `node`'s `::before` (`Some(false)`) or `::after`.
    pseudo: Option<bool>,
    /// The flex or grid container it was written in: its content size and
    /// where its alignment puts the box on each axis (0 start, 1 centre, 2 end).
    within: Option<(i32, i32, u8, u8)>,
}

fn push_pending(ctx: &Ctx<'_>, node: NodeId, at: Option<(i32, i32)>) {
    let mut p = ctx.pending.borrow_mut();
    if p.len() < 4096 {
        p.push(Pending {
            node,
            at,
            from: None,
            within: None,
            pseudo: None,
        });
    }
}

fn push_pseudo(ctx: &Ctx<'_>, node: NodeId, after: bool, at: Option<(i32, i32)>) {
    let mut p = ctx.pending.borrow_mut();
    if p.len() < 4096 {
        p.push(Pending {
            node,
            at,
            from: None,
            within: None,
            pseudo: Some(after),
        });
    }
}

/// Items of a flex or grid container obey `z-index` without a `position`.
fn stack_item(style: &mut ComputedStyle) {
    if style.z_index.is_some() && style.position == Position::Static {
        style.position = Position::Relative;
        style.offsets = [Length::Auto; 4];
    }
}

/// Runs a measurement layout: nothing it queues is kept.
fn measuring<T>(ctx: &Ctx<'_>, f: impl FnOnce() -> T) -> T {
    let mark = ctx.pending.borrow().len();
    ctx.measuring.set(ctx.measuring.get() + 1);
    // What is measured neither wraps around the page's floats nor leaves any.
    let outside = core::mem::take(&mut *ctx.floats.borrow_mut());
    let r = f();
    *ctx.floats.borrow_mut() = outside;
    ctx.measuring.set(ctx.measuring.get() - 1);
    ctx.pending.borrow_mut().truncate(mark);
    r
}

fn edges_of(style: &ComputedStyle, cb: i32) -> (i32, i32) {
    let p = resolve4(style.padding, cb).map(|v| v.unwrap_or(0).max(0));
    let b = style.border.map(|b| b.used_width());
    (p[1] + p[3] + b[1] + b[3], p[0] + p[2] + b[0] + b[2])
}

/// What `width` / `height` (`axis` 0 / 1) count on top of the content:
/// padding and border under `box-sizing: border-box`, else nothing.
fn outset(style: &ComputedStyle, axis: usize, cb: i32) -> i32 {
    if !style.border_box {
        return 0;
    }
    let (horizontal, vertical) = edges_of(style, cb);
    if axis == 0 { horizontal } else { vertical }
}

/// Widths from here on stand for "no limit" in a measurement.
const UNBOUNDED: i32 = 1 << 15;

/// `style` with the widths that follow the contents (`max-content`,
/// `fit-content`…) or the height (`aspect-ratio`) in pixels.
/// Widths in `ch` came in as half an em each; the font's `0` may differ.
fn in_font_ch(ctx: &Ctx<'_>, style: Style) -> Style {
    if style.ch == 0 || ctx.face != Face::Sans || style.font_size <= 0 {
        return style;
    }
    let chosen = ctx.fonts.choose(&style);
    let run = iron_font::Run {
        font: chosen.as_deref(),
        px: style.font_size,
        bold: style.bold,
        spacing: 0,
    };
    // Ten of them, for the fraction.
    let zeros = i64::from(run.width("0000000000"));
    restyle(&style, |new| {
        let lengths = [&mut new.width, &mut new.min_size[0], &mut new.max_size[0]];
        for (bit, length) in lengths.into_iter().enumerate() {
            if let Length::Px(px) = length
                && style.ch & 1 << bit != 0
            {
                *px = (i64::from(*px) * zeros / (5 * i64::from(style.font_size))) as i32;
            }
        }
    })
}

/// A table with no rows, cells or caption: its content still shows.
fn boxless_table(ctx: &Ctx<'_>, table: NodeId) -> bool {
    let (captions, rows) = table::table_rows(ctx, table);
    captions.is_empty() && rows.iter().all(|r| r.cells.is_empty())
}

fn settle(
    ctx: &Ctx<'_>,
    node: Option<NodeId>,
    style: Style,
    content: BlockContent<'_>,
    cb: i32,
    depth: usize,
) -> Style {
    let style = in_font_ch(ctx, style);
    let style = match (style.display, content) {
        // A `::before` or `::after` has no rows either.
        (Display::Table, content) if !matches!(content, BlockContent::Element(t) if !boxless_table(ctx, t)) =>
        {
            let block = restyle(&style, |new| new.display = Display::Block);
            if block.width != Length::Auto {
                block
            } else {
                let (_, max) = content_widths(ctx, node, block.clone(), content, depth + 1);
                let width = (max - edges_of(&block, cb).0).min(cb - edges_of(&block, cb).0);
                restyle(&block, |new| new.width = Length::Px(width.max(0)))
            }
        }
        _ => style,
    };
    let by_content = |l: Length| {
        matches!(
            l,
            Length::MinContent | Length::MaxContent | Length::FitContent
        )
    };
    // Without a limit there is nothing to take a percentage of.
    let relative = matches!(
        style.width,
        Length::Percent(_) | Length::Calc(..) | Length::Math(_)
    );
    let style = if relative && cb >= UNBOUNDED {
        restyle(&style, |new| new.width = Length::Auto)
    } else {
        style
    };
    let sizes = [style.width, style.min_size[0], style.max_size[0]];
    let heights = [style.height, style.min_size[1], style.max_size[1]];
    let picture = node.is_some_and(|n| natural_size(ctx, n).is_some());
    let ratio = style
        .aspect_ratio
        .filter(|_| !picture && style.width == Length::Auto);
    if let (Some(ratio), Length::Px(height)) = (ratio, style.height) {
        let width = (i64::from(height) * i64::from(ratio) / 1000).clamp(0, 1 << 20) as i32;
        return restyle(&style, |new| new.width = Length::Px(width));
    }
    if !sizes.into_iter().chain(heights).any(by_content) {
        return style;
    }
    let plain = restyle(&style, |new| {
        let auto = |l: Length| if by_content(l) { Length::Auto } else { l };
        (new.width, new.height) = (auto(new.width), auto(new.height));
        (new.min_size, new.max_size) = (new.min_size.map(auto), new.max_size.map(auto));
    });
    if picture || style.display == Display::Table || !sizes.into_iter().any(by_content) {
        return plain;
    }
    let (min, max) = content_widths(ctx, node, plain.clone(), content, depth);
    let margin = resolve4(style.margin, cb).map(|m| m.unwrap_or(0));
    let room = (cb - margin[1] - margin[3]).max(min);
    let extra = outset(&style, 0, cb) - edges_of(&style, cb).0;
    let size = |l: Length, plain: Length| match l {
        Length::MinContent => Length::Px(min + extra),
        Length::MaxContent => Length::Px(max + extra),
        Length::FitContent => Length::Px(max.min(room) + extra),
        _ => plain,
    };
    restyle(&plain, |new| {
        new.width = size(style.width, new.width);
        new.min_size[0] = size(style.min_size[0], new.min_size[0]);
        new.max_size[0] = size(style.max_size[0], new.max_size[0]);
    })
}

/// Min-content and max-content border-box widths of a box.
fn content_widths(
    ctx: &Ctx<'_>,
    node: Option<NodeId>,
    style: Style,
    content: BlockContent<'_>,
    depth: usize,
) -> (i32, i32) {
    let key = match content {
        BlockContent::Element(n) if node == Some(n) => Some(n.0),
        _ => None,
    };
    if let Some(v) = key.and_then(|k| ctx.widths.borrow().get(&k).copied()) {
        return v;
    }
    let style = restyle(&style, |new| {
        new.margin = [Length::Px(0); 4];
        new.width = Length::Auto;
        new.position = Position::Static;
        new.float = None;
    });
    let (eh, _) = edges_of(&style, 0);
    if let Some(chars) = node.and_then(|n| ctx.doc.element(n)).and_then(field_chars) {
        let w = chars * style.font_size * 55 / 100 + eh;
        return (w, w);
    }
    // A query container is as wide as if it were empty: what is inside may
    // depend on its width, not the other way round.
    if style.container != iron_css::Container::None {
        return (eh, eh);
    }
    let v = measuring(ctx, || {
        let run = |cb: i32| {
            let lb = layout_block(ctx, node, style.clone(), content, 0, 0, cb, depth);
            // The floats of one trial are not there for the next.
            ctx.floats.borrow_mut().clear();
            extent(&lb) + eh
        };
        let min = run(1);
        (min, run(2 * UNBOUNDED).max(min))
    });
    if let Some(k) = key {
        ctx.widths.borrow_mut().insert(k, v);
    }
    v
}

/// A control that is a block without a width keeps its own, unlike other
/// blocks, which stretch.
fn fit_control(ctx: &Ctx<'_>, id: NodeId, style: Style, room: i32, depth: usize) -> Style {
    let control = ctx
        .doc
        .element(id)
        .is_some_and(|e| matches!(e.tag.as_str(), "input" | "select" | "button" | "textarea"));
    if !control || style.display != Display::Block || style.width != Length::Auto {
        return style;
    }
    let content = BlockContent::Element(id);
    let (_, max) = content_widths(ctx, Some(id), style.clone(), content, depth + 1);
    let (edges, _) = edges_of(&style, room);
    let width = (max.min(room) - edges).max(0) + outset(&style, 0, room);
    restyle(&style, |new| new.width = Length::Px(width))
}

/// `position: relative`: moves the laid-out box by its offsets.
/// Shifts a placed box by its `position: relative` offsets and its
/// `transform`.
// shortcut: not applied to table rows or cells.
fn relative(lb: &mut LayoutBox, cb: i32) {
    let own = lb.border_box();
    let t = lb.style.translate;
    let mut dx = t[0].resolve(own.w).unwrap_or(0);
    let mut dy = t[1].resolve(own.h).unwrap_or(0);
    if lb.style.position == Position::Relative {
        let o = lb.style.offsets;
        dx += o[3]
            .resolve(cb)
            .or_else(|| o[1].resolve(cb).map(|r| -r))
            .unwrap_or(0);
        dy += match (o[0], o[2]) {
            (Length::Px(t), _) => t,
            (_, Length::Px(b)) => -b,
            _ => 0,
        };
    }
    if dx != 0 || dy != 0 {
        translate(lb, dx, dy);
    }
    if lb.style.scale != [1000; 2] {
        if lb.style.scale.contains(&0) && lb.style.rescales() {
            // It will grow: its boxes keep their size until then.
            lb.style = restyle(&lb.style, |s| s.clipped_away = true);
            return;
        }
        let center = lb.origin(
            lb.style
                .effects
                .as_deref()
                .unwrap_or(&iron_css::Effects::NONE),
        );
        scale_box(lb, center, lb.style.scale.map(|s| s.clamp(0, 10_000)));
    }
}

/// `transform: scale()` about `transform-origin`, applied to the geometry so that
/// painting and hit testing agree.
// shortcut: glyph widths follow the vertical factor.
fn scale_box(lb: &mut LayoutBox, center: (i32, i32), scale: [i32; 2]) {
    let size = |v: i32, f: i32| (i64::from(v) * i64::from(f) / 1000) as i32;
    let rect = |r: &mut Rect| {
        r.x = center.0 + size(r.x - center.0, scale[0]);
        r.y = center.1 + size(r.y - center.1, scale[1]);
        r.w = size(r.w, scale[0]);
        r.h = size(r.h, scale[1]);
    };
    let fragment = |f: &mut TextFragment| {
        rect(&mut f.rect);
        if scale.contains(&0) {
            f.text.clear();
        } else {
            f.style.px = size(f.style.px, scale[1]).max(1);
            f.style.scale = size(f.style.scale, scale[1]).max(1);
        }
    };
    rect(&mut lb.content);
    for e in [&mut lb.padding, &mut lb.border, &mut lb.margin] {
        e.top = size(e.top, scale[1]);
        e.bottom = size(e.bottom, scale[1]);
        e.left = size(e.left, scale[0]);
        e.right = size(e.right, scale[0]);
    }
    for line in &mut lb.lines {
        rect(&mut line.rect);
        line.fragments.iter_mut().for_each(fragment);
    }
    match &mut lb.marker {
        Some(Marker::Bullet { rect: r, .. }) => rect(r),
        Some(Marker::Text(f)) => fragment(f),
        None => {}
    }
    for child in &mut lb.children {
        scale_box(child, center, scale);
    }
}

/// The number, width and gap of the columns `width` holds, when there are some.
pub fn column_boxes(style: &ComputedStyle, width: i32) -> Option<(i32, i32, i32)> {
    let (count, ideal) = style.columns;
    if count == 0 && ideal == 0 {
        return None;
    }
    // shortcut: a zero `column-gap` is taken as `normal`, one em.
    let gap = match style.flex.gap[1] {
        Length::Px(0) => style.font_size,
        gap => gap.resolve(width).unwrap_or(0),
    };
    let fit = match ideal {
        0 => i32::from(count),
        _ => (width.saturating_add(gap) / ideal.saturating_add(gap).max(1)).max(1),
    };
    let n = if count == 0 {
        fit
    } else {
        fit.min(count.into())
    };
    let room = width.saturating_sub(gap.saturating_mul(n - 1));
    Some((n, (room / n).max(1), gap))
}

/// Moves what `b` holds, laid out as one column, into `count` columns `step`
/// apart, and returns the height they take. A child with `column-span: all`,
/// already laid out as wide as them all, parts what is balanced.
// shortcut: whole lines, or whole child blocks, move; a lone wrapper is
// looked into, where nothing spans.
fn flow_columns(b: &mut LayoutBox, count: i32, step: i32, spanning: bool) -> i32 {
    let top_of_content = b.content.y;
    if b.lines.is_empty()
        && let [only] = b.children.as_mut_slice()
        && !(spanning && only.style.column_span || only.style.avoid_break)
        && !only.children.is_empty()
    {
        only.content.h = flow_columns(only, count, step, false);
        let area = only.margin_box();
        return area.y + area.h - top_of_content;
    }
    let pieces = column_pieces(b, spanning);
    let Some(top) = pieces.first().map(|p| p.y) else {
        return b.content.h;
    };
    // How far each piece moves.
    let mut moves: Vec<(i32, i32)> = Vec::with_capacity(pieces.len());
    let mut bottom = top;
    for part in pieces.chunk_by(|a, b| !a.span && !b.span) {
        let first = part[0].y;
        if part[0].span {
            moves.push((0, bottom - first));
            bottom += part[0].h;
            continue;
        }
        // The column and upward shift of each piece when columns are `tall`.
        let places = |tall: i32| {
            let (mut column, mut start) = (0, first);
            part.iter()
                .map(|p| {
                    if p.y + p.h - start > tall && p.y > start {
                        (column, start) = (column + 1, p.y);
                    }
                    (column, first - start)
                })
                .collect::<Vec<(i32, i32)>>()
        };
        let total = part.iter().map(|p| p.y + p.h - first).max().unwrap_or(0);
        let mut tall = (total / count).max(1);
        while places(tall).last().is_some_and(|p| p.0 >= count) {
            tall += (tall / 16).max(1);
        }
        let shift = bottom - first;
        for (p, (column, dy)) in part.iter().zip(places(tall)) {
            moves.push((column * step, dy + shift));
            bottom = bottom.max(p.y + dy + shift + p.h);
        }
    }
    if b.children.is_empty() {
        for (line, &(dx, dy)) in b.lines.iter_mut().zip(&moves) {
            move_line(line, dx, dy);
        }
        return bottom - top_of_content;
    }
    let mut at = 0;
    for mut child in core::mem::take(&mut b.children) {
        let index = pieces[at].child;
        let own = pieces[at..].iter().take_while(|p| p.child == index).count();
        let (mine, shifts) = (&pieces[at..at + own], &moves[at..at + own]);
        at += own;
        if shifts.iter().all(|&m| m == shifts[0]) {
            translate(&mut child, shifts[0].0, shifts[0].1);
            b.children.push(child);
            continue;
        }
        // Its lines ended up in several columns: one box for each.
        // shortcut: every one keeps all the edges, and `repaint` and scripts
        // see the first.
        let lines = core::mem::take(&mut child.lines);
        let (mut from, mut piece) = (0, 0);
        while piece < own {
            let shift = shifts[piece];
            let run = shifts[piece..].iter().take_while(|&&m| m == shift).count();
            let to = mine[piece + run - 1].lines;
            let mut part = child.clone();
            part.lines = lines[from..to].to_vec();
            // The margins stay at the ends of the whole.
            if from > 0 {
                part.marker = None;
                part.margin.top = 0;
            }
            if to < lines.len() {
                part.margin.bottom = 0;
            }
            let last = &part.lines[part.lines.len() - 1].rect;
            (part.content.y, part.content.h) =
                (part.lines[0].rect.y, last.y + last.h - part.lines[0].rect.y);
            translate(&mut part, shift.0, shift.1);
            b.children.push(part);
            (from, piece) = (to, piece + run);
        }
    }
    bottom - top_of_content
}

/// What a column box moves as one.
struct Piece {
    child: usize,
    /// Where its lines end, when it is part of a child's.
    lines: usize,
    y: i32,
    h: i32,
    span: bool,
}

/// The lines of `b`, or its children: those that are only text in their
/// lines, keeping two together at each end (`orphans` and `widows`).
fn column_pieces(b: &LayoutBox, spanning: bool) -> Vec<Piece> {
    let piece = |child, lines, y, h, span| Piece {
        child,
        lines,
        y,
        h,
        span,
    };
    if b.children.is_empty() {
        let lines = b.lines.iter().enumerate();
        return lines
            .map(|(i, l)| piece(i, 0, l.rect.y, l.rect.h, false))
            .collect();
    }
    let mut out = Vec::new();
    for (i, child) in b.children.iter().enumerate() {
        let area = child.margin_box();
        let style = &child.style;
        let span = spanning && style.column_span;
        let count = child.lines.len();
        let whole = span
            || count < 4
            || !child.children.is_empty()
            || style.avoid_break
            || style.clips
            || style.clips_x
            || style.height != Length::Auto;
        if whole {
            out.push(piece(i, count, area.y, area.h, span));
            continue;
        }
        let mut from = 0;
        for to in (2..=count - 2).chain([count]) {
            let y = match from {
                0 => area.y,
                _ => child.lines[from].rect.y,
            };
            let last = &child.lines[to - 1].rect;
            let end = if to == count {
                area.y + area.h
            } else {
                last.y + last.h
            };
            out.push(piece(i, to, y, end - y, false));
            from = to;
        }
    }
    out
}

fn move_line(line: &mut LineBox, dx: i32, dy: i32) {
    line.rect.x += dx;
    line.rect.y += dy;
    for f in &mut line.fragments {
        f.rect.x += dx;
        f.rect.y += dy;
    }
}

/// Ends the last line `line-clamp` keeps with `...`.
fn clamp_mark(line: &mut LineBox, width: i32) {
    let Some(f) = line.fragments.iter_mut().rfind(|f| f.image.is_none()) else {
        return;
    };
    f.text.push_str("...");
    f.rect.w = f.style.width(&f.text);
    ellipsize(line, width);
}

/// Cuts a line that passes `right` and ends it with `...`.
fn ellipsize(line: &mut LineBox, right: i32) {
    let fits = |f: &TextFragment| f.rect.x.saturating_add(f.rect.w) <= right;
    if line.fragments.iter().all(fits) {
        return;
    }
    // The last fragment with room for at least the dots takes them.
    let Some(at) = line
        .fragments
        .iter()
        .rposition(|f| f.image.is_none() && f.rect.x.saturating_add(f.style.width("...")) <= right)
    else {
        return;
    };
    line.fragments.truncate(at + 1);
    let f = &mut line.fragments[at];
    let room = right - f.rect.x - f.style.width("...");
    // One pass over the characters: the longest prefix that leaves room.
    let mut used = 0;
    let mut end = 0;
    for (i, c) in f.text.char_indices() {
        used += f.style.width(c.encode_utf8(&mut [0; 4]));
        if used > room {
            break;
        }
        end = i + c.len_utf8();
    }
    f.text.truncate(end);
    f.text.push_str("...");
    f.rect.w = f.style.width(&f.text);
}

/// The content height `style` fixes, if it does.
fn definite_height(style: &ComputedStyle, cb: i32) -> Option<i32> {
    match style.height {
        Length::Px(h) => Some((h - outset(style, 1, cb)).max(0)),
        _ => None,
    }
}

/// Turns percentage heights into pixels when the containing block's height
/// is definite, so that they (and the child's own percentages) resolve.
fn definite(style: Style, parent: Option<i32>) -> Style {
    let Some(parent) = parent else {
        return style;
    };
    let px = |l: Length| match l {
        Length::Percent(_) | Length::Calc(..) | Length::Math(_) => {
            l.resolve(parent).map_or(l, Length::Px)
        }
        l => l,
    };
    restyle(&style, |new| {
        new.height = px(style.height);
        new.min_size = [style.min_size[0], px(style.min_size[1])];
        new.max_size = [style.max_size[0], px(style.max_size[1])];
    })
}

/// Content-box `value` kept within the `min-*` / `max-*` of `axis` (0 width, 1 height).
/// Percentage heights are ignored: the containing height is not known here.
fn limit(style: &ComputedStyle, axis: usize, value: i32, cb: i32) -> i32 {
    let bound = |l: Length| match (axis, l) {
        (_, Length::Px(px)) => Some(px),
        // While the content is being measured a percentage has nothing to be of.
        (0, l) if cb < UNBOUNDED => l.resolve(cb),
        _ => None,
    };
    let out = outset(style, axis, cb);
    let content = |l| bound(l).map(|v| (v - out).max(0));
    let value = content(style.max_size[axis]).map_or(value, |m| value.min(m));
    content(style.min_size[axis]).map_or(value, |m| value.max(m))
}

fn resolve4(values: [Length; 4], cb: i32) -> [Option<i32>; 4] {
    values.map(|l| l.resolve(cb))
}

/// Layouts kept per container, and in all.
const CACHED_PER_NODE: usize = 6;
const CACHED_BOXES: usize = 8192;

/// One layout of a container, and what it left waiting to be positioned.
struct Cached {
    style: Style,
    cb: i32,
    measuring: bool,
    at: (i32, i32),
    laid: LayoutBox,
    pending: Vec<Pending>,
    /// Its place in its list, if it is an item of one.
    number: i32,
}

/// Whether a box keeps its floats to itself and ignores those outside.
fn contains_floats(ctx: &Ctx<'_>, node: Option<NodeId>, style: &ComputedStyle) -> bool {
    style.float.is_some()
        || style.clips
        || style.clips_x
        || style.flex_container
        || style.grid_container
        || style.flow_root
        || matches!(style.position, Position::Absolute | Position::Fixed)
        || matches!(
            style.display,
            Display::Table | Display::TableCell | Display::InlineBlock
        )
        || node.and_then(|n| ctx.doc.parent(n)).is_some_and(|p| {
            p == Document::ROOT
                || ctx
                    .styles
                    .get(p)
                    .is_some_and(|s| s.flex_container || s.grid_container)
        })
}

/// [`layout_cached`] with the floats of outside boxes set aside when they
/// must not reach in.
fn layout_block(
    ctx: &Ctx<'_>,
    node: Option<NodeId>,
    style: Style,
    content: BlockContent<'_>,
    x: i32,
    y: i32,
    cb: i32,
    depth: usize,
) -> LayoutBox {
    if !contains_floats(ctx, node, &style) {
        return layout_cached(ctx, node, style, content, x, y, cb, depth);
    }
    let outside = core::mem::take(&mut *ctx.floats.borrow_mut());
    let laid = layout_cached(ctx, node, style, content, x, y, cb, depth);
    *ctx.floats.borrow_mut() = outside;
    laid
}

/// Whether the floats laid out so far end above a block that starts at `y`.
fn clear_of_floats(ctx: &Ctx<'_>, style: &ComputedStyle, y: i32) -> bool {
    let up = matches!(style.margin[0], Length::Px(px) if px >= 0);
    let floats = ctx.floats.borrow();
    floats.is_empty() || up && floats.iter().all(|(r, _)| r.y + r.h <= y)
}

/// [`layout_fresh`], remembering flex and grid containers: their parents lay
/// them out more than once, which doubles the work at every nesting level.
fn layout_cached(
    ctx: &Ctx<'_>,
    node: Option<NodeId>,
    style: Style,
    content: BlockContent<'_>,
    x: i32,
    y: i32,
    cb: i32,
    depth: usize,
) -> LayoutBox {
    let key = match content {
        BlockContent::Element(n)
            if node == Some(n)
                && (style.flex_container
                    || style.grid_container
                    || ctx.grains.get(n.0) == Some(&true) && clear_of_floats(ctx, &style, y)) =>
        {
            n.0
        }
        _ => return layout_fresh(ctx, node, style, content, x, y, cb, depth),
    };
    let measuring = ctx.measuring.get() > 0;
    let number = match style.display {
        Display::ListItem => ordinal(ctx, NodeId(key)),
        _ => 0,
    };
    if let Some(hit) = ctx.boxes.borrow().0.get(&key).and_then(|held| {
        held.iter()
            .find(|c| (c.cb, c.measuring, c.number) == (cb, measuring, number) && c.style == style)
    }) {
        let (dx, dy) = (x - hit.at.0, y - hit.at.1);
        let mut laid = hit.laid.clone();
        translate(&mut laid, dx, dy);
        ctx.pending
            .borrow_mut()
            .extend(hit.pending.iter().map(|p| Pending {
                at: p.at.map(|(px, py)| (px + dx, py + dy)),
                from: p.from.map(|(n, px, py)| (n, px + dx, py + dy)),
                ..*p
            }));
        return laid;
    }
    let mark = ctx.pending.borrow().len();
    let floats = ctx.floats.borrow().len();
    let laid = layout_fresh(ctx, node, style.clone(), content, x, y, cb, depth);
    // Floats that leave the box are not among what is kept.
    if ctx.floats.borrow().len() != floats {
        return laid;
    }
    let (map, count) = &mut *ctx.boxes.borrow_mut();
    // Full: start again. Refusing new ones would leave every later nest
    // uncached, and its work exponential in its depth.
    if *count >= CACHED_BOXES {
        map.clear();
        *count = 0;
    }
    let held = map.entry(key).or_default();
    if held.len() >= CACHED_PER_NODE {
        held.remove(0);
        *count -= 1;
    }
    held.push(Cached {
        style,
        cb,
        measuring,
        at: (x, y),
        laid: laid.clone(),
        pending: ctx.pending.borrow().get(mark..).unwrap_or(&[]).to_vec(),
        number,
    });
    *count += 1;
    laid
}

/// A flex container that holds only words (a `::before` label) still places
/// them by its alignment, as the anonymous item around them.
// shortcut: not for a generated grid.
fn align_words(style: &ComputedStyle, lb: &mut LayoutBox) {
    let justify = match style.flex.justify {
        Justify::Center | Justify::SpaceAround | Justify::SpaceEvenly => 1,
        Justify::End => 2,
        _ => 0,
    };
    let align = match style.flex.align {
        Align::Center => 1,
        Align::End => 2,
        _ => 0,
    };
    let (across, down) = if style.flex.column {
        (align, justify)
    } else {
        (justify, align)
    };
    let content = lb.content;
    let height: i32 = lb.lines.iter().map(|l| l.rect.h).sum();
    let dy = (content.h - height) * down / 2;
    for line in &mut lb.lines {
        let ends = line
            .fragments
            .iter()
            .map(|f| (f.rect.x, f.rect.x + f.rect.w));
        let (from, to) = ends.fold((i32::MAX, i32::MIN), |a, b| (a.0.min(b.0), a.1.max(b.1)));
        // Wherever `text-align` had put them: one item, packed as a whole.
        let dx = match from <= to {
            true => content.x + (content.w - (to - from)) * across / 2 - from,
            false => 0,
        };
        line.rect.y += dy;
        for f in &mut line.fragments {
            f.rect.x += dx;
            f.rect.y += dy;
        }
    }
}

/// Lays out a block box whose margin box starts at (`x`, `y`) in a containing
/// block of width `cb`.
fn layout_fresh(
    ctx: &Ctx<'_>,
    node: Option<NodeId>,
    style: Style,
    content: BlockContent<'_>,
    x: i32,
    y: i32,
    cb: i32,
    depth: usize,
) -> LayoutBox {
    let style = settle(ctx, node, style, content, cb, depth);
    let picture = match content {
        BlockContent::Element(el) => natural_size(ctx, el).map(|n| (el, image_size(n, &style, cb))),
        BlockContent::Inline(_) => None,
    };
    let margin = resolve4(style.margin, cb);
    let padding = Edges::from(resolve4(style.padding, cb).map(|v| v.unwrap_or(0).max(0)));
    let border = Edges::from(style.border.map(|b| b.used_width()));
    let mut ml = margin[3];
    let mut mr = margin[1];
    let edges = padding.left + padding.right + border.left + border.right;
    let specified = match picture {
        Some((_, (w, _))) => Some(w),
        None => style
            .width
            .resolve(cb)
            .map(|w| (w - outset(&style, 0, cb)).max(0)),
    };
    let stretched = (cb - ml.unwrap_or(0) - mr.unwrap_or(0) - edges).max(0);
    let wanted = specified.unwrap_or(stretched);
    // In a search for the least width a percentage has nothing to be of, and
    // only a picture may shrink to nothing.
    let free = ctx.measuring.get() > 0
        && cb <= 1
        && picture.is_none()
        && !matches!(style.max_size[0], Length::Px(_));
    let limited = if free {
        wanted.max(limit(&style, 0, 0, cb))
    } else {
        limit(&style, 0, wanted, cb)
    };
    // A `min-width` / `max-width` that bites behaves like a given width.
    let width = match (specified.is_some() || limited != wanted).then_some(limited) {
        Some(w) => {
            let free = cb - w - edges;
            match (ml, mr) {
                (None, None) => {
                    ml = Some((free / 2).max(0));
                    mr = Some(free - ml.unwrap_or(0));
                }
                (None, Some(r)) => ml = Some(free - r),
                (Some(l), None) => mr = Some(free - l),
                (Some(_), Some(_)) => {}
            }
            w
        }
        None => stretched,
    };
    // `aspect-ratio`: the height follows the width, but not below the content.
    let ratio = style
        .aspect_ratio
        .filter(|&r| r > 0 && picture.is_none() && !matches!(style.height, Length::Px(_)));
    let style = match ratio {
        Some(ratio) => restyle(&style, |new| {
            let outer = i64::from(width + outset(&style, 0, cb));
            let height = (outer * 1000 / i64::from(ratio)).clamp(0, i64::from(MAX_HEIGHT));
            new.height = Length::Px(height as i32);
        }),
        None => style,
    };
    let margin = Edges {
        top: margin[0].unwrap_or(0),
        right: mr.unwrap_or(0),
        bottom: margin[2].unwrap_or(0),
        left: ml.unwrap_or(0),
    };
    let cx = x + margin.left + border.left + padding.left;
    let cy = y + margin.top + border.top + padding.top;
    let mark = ctx.pending.borrow().len();
    let mut lb = LayoutBox {
        node,
        order: 0,
        label: node.map_or_else(|| String::from("anonymous"), |n| label(ctx.doc, n)),
        style: style.clone(),
        content: Rect {
            x: cx,
            y: cy,
            w: width,
            h: 0,
        },
        padding,
        border,
        margin,
        children: Vec::new(),
        lines: Vec::new(),
        marker: None,
    };
    if let Some((el, (_, h))) = picture {
        lb.content.h = h;
        let paint = InlinePaint {
            owner: el.0 as u32 + 1,
            background: Color::TRANSPARENT,
            link: link_of(ctx, el),
            shift: [0; 2],
        };
        lb.lines.push(LineBox {
            rect: lb.content,
            fragments: alloc::vec![TextFragment {
                rect: lb.content,
                text: String::new(),
                style: TextStyle {
                    underline: false,
                    strike: false,
                    extras: TextExtras::NONE,
                    ..text_style(&style, paint, ctx.fonts)
                },
                image: Some(el),
                inline_box: None,
            }],
        });
        return lb;
    }
    if let (Display::Table, BlockContent::Element(table)) = (style.display, &content)
        && depth < MAX_BLOCK_DEPTH
        && !boxless_table(ctx, *table)
    {
        let h = layout_table(ctx, *table, &mut lb, cb, depth);
        lb.content.h = match style.height {
            Length::Px(px) => (px - outset(&style, 1, cb)).max(h),
            _ => h,
        };
        return lb;
    }
    let columns = column_boxes(&style, width);
    let width_of_all = width;
    let width = columns.map_or(width, |(_, column, _)| column);
    let grid_root = match content {
        BlockContent::Element(el) if style.grid_container && depth < MAX_BLOCK_DEPTH => Some(el),
        _ => None,
    };
    let flex_root = match content {
        BlockContent::Element(el)
            if style.flex_container && !style.grid_container && depth < MAX_BLOCK_DEPTH =>
        {
            Some(el)
        }
        _ => None,
    };
    let children = match (flex_root, content) {
        (None, BlockContent::Element(element)) => classify_children(ctx, element, depth),
        _ => Vec::new(),
    };
    for p in ctx.pending.borrow_mut().iter_mut().skip(mark) {
        p.at.get_or_insert((cx, cy));
    }
    // A block whose children are all inline-level establishes the inline
    // formatting context itself; otherwise inline runs get anonymous blocks.
    let inline_items: Option<&[Inline]> = match (&content, children.as_slice()) {
        (BlockContent::Inline(items), _) => Some(items),
        (_, [Child::InlineRun(items)]) => Some(items),
        _ => None,
    };
    let auto_height = if let Some(el) = grid_root {
        grid::layout_grid(ctx, el, &mut lb, depth)
    } else if let Some(el) = flex_root {
        layout_flex(ctx, el, &mut lb, depth)
    } else if let Some(items) = inline_items {
        let mut laid = layout_inline(ctx, items, &style, (cx, cy), width, depth);
        // Text alone: trying again must not lay out boxes, floats or
        // positioned content once per width.
        let plain = laid.2.is_empty() && laid.3.is_empty() && laid.4.is_empty();
        if style.text_extras.balance && plain && (2..=6).contains(&laid.0.len()) {
            // The narrowest width that keeps as many lines.
            let (mut lo, mut hi) = (width / 2, width);
            while hi - lo > 4 {
                let mid = (lo + hi) / 2;
                let trial = layout_inline(ctx, items, &style, (cx, cy), mid, depth);
                if trial.0.len() > laid.0.len() {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            laid = layout_inline(ctx, items, &style, (cx, cy), hi, depth);
        }
        let (mut lines, mut h, mut boxes, anchors, floats) = laid;
        let clamp = usize::from(style.line_clamp);
        if clamp > 0 && lines.len() > clamp {
            h = lines[clamp].rect.y;
            lines.truncate(clamp);
            clamp_mark(&mut lines[clamp - 1], width);
        }
        for line in &mut lines {
            line.rect.x += cx;
            line.rect.y += cy;
            for f in &mut line.fragments {
                f.rect.x += cx;
                f.rect.y += line.rect.y;
                if let Some(bx) = f.inline_box.and_then(|i| boxes.get_mut(i)) {
                    translate(bx, f.rect.x, f.rect.y);
                    // Offsets and `transform`.
                    relative(bx, width);
                }
            }
        }
        if style.ellipsis && style.clips_x {
            for line in &mut lines {
                ellipsize(line, cx.saturating_add(width));
            }
        }
        lb.lines = lines;
        lb.children.append(&mut boxes);
        ctx.floats.borrow_mut().extend(
            floats
                .iter()
                .map(|b| (b.margin_box(), b.style.float == Some(TextAlign::Right))),
        );
        lb.children.extend(floats);
        for (anchor, mut rect) in anchors {
            rect.x += cx;
            rect.y += cy;
            place_inside_inline(ctx, &mut lb, anchor, rect, depth);
        }
        h
    } else {
        let mut cursor = cy;
        let mut prev_margin = 0;
        let mut i = 0;
        while i < children.len() {
            let child = &children[i];
            i += 1;
            if let Child::Abs(id) = child {
                push_pending(ctx, *id, Some((cx, cursor + prev_margin.max(0))));
                continue;
            }
            // Out of flow: what follows wraps around it.
            if let Child::Block(id, d) = child
                && let Some(float) = ctx.styles.get(*id).filter(|s| s.float.is_some())
            {
                if let Some(mut bx) = layout_float(ctx, *id, *d, width) {
                    let top = cursor.saturating_add(prev_margin.max(0)).min(MAX_HEIGHT);
                    let mb = bx.margin_box();
                    let at = place_beside(
                        &mut ctx.floats.borrow_mut(),
                        (cx, cx.saturating_add(width)),
                        top,
                        (mb.w, mb.h),
                        float.float == Some(TextAlign::Right),
                        float.clear,
                    );
                    translate(&mut bx, at.x - mb.x, at.y - mb.y);
                    relative(&mut bx, width);
                    lb.children.push(bx);
                }
                continue;
            }
            let (mut at_x, mut room) = (cx, width);
            if let Child::Block(id, _) = child
                && let Some(s) = ctx.styles.get(*id)
            {
                // `clear`; a box with its own formatting context narrows to
                // fit beside floats, and drops below them if it cannot.
                let mut top = cursor + prev_margin.max(0);
                if let Some(bottom) = floats_bottom(&ctx.floats.borrow(), s.clear)
                    && bottom > top
                {
                    (cursor, prev_margin, top) = (bottom.min(MAX_HEIGHT), 0, bottom);
                }
                if (s.flex_container
                    || s.grid_container
                    || s.flow_root
                    || s.clips
                    || s.clips_x
                    || s.display == Display::Table)
                    && !ctx.floats.borrow().is_empty()
                {
                    let need = match s.width.resolve(width) {
                        Some(w) => w + edges_of(s, width).0,
                        None => {
                            let content = BlockContent::Element(*id);
                            content_widths(ctx, Some(*id), Rc::clone(s), content, depth + 1).0
                        }
                    };
                    let range = (cx, cx.saturating_add(width));
                    let (lo, hi, y) = fit(&ctx.floats.borrow(), range, top, (need, 1));
                    (at_x, room) = (lo, (hi - lo).max(0));
                    if y > top {
                        (cursor, prev_margin) = (y.min(MAX_HEIGHT), 0);
                    }
                }
            }
            // A generated box clears too: that is how a clearfix holds floats.
            if let Child::Generated(s, _) = child
                && let Some(bottom) = floats_bottom(&ctx.floats.borrow(), s.clear)
                && bottom > cursor + prev_margin.max(0)
            {
                (cursor, prev_margin) = (bottom.min(MAX_HEIGHT), 0);
            }
            let child_box = match child {
                Child::Abs(_) => continue,
                Child::Generated(s, items) => {
                    let mt = s.margin[0].resolve(width).unwrap_or(0);
                    let gap = collapse(prev_margin, mt);
                    layout_block(
                        ctx,
                        None,
                        Rc::clone(s),
                        BlockContent::Inline(items),
                        cx,
                        cursor + gap - mt,
                        width,
                        depth,
                    )
                }
                Child::Block(id, d) => {
                    let s = block_style(ctx, *id);
                    let s = definite(s, definite_height(&style, cb));
                    let s = open_margins(ctx, *id, s, width);
                    let s = fit_control(ctx, *id, s, room, *d);
                    // A spanning child is laid out once, as wide as all the
                    // columns; `flow_columns` only moves it.
                    let room = match columns {
                        Some(_) if s.column_span => width_of_all,
                        _ => room,
                    };
                    let mt = s.margin[0].resolve(width).unwrap_or(0);
                    let outside = style.margin_through
                        && cursor == cy
                        && prev_margin == 0
                        && padding.top == 0
                        && border.top == 0;
                    let gap = if outside {
                        0
                    } else {
                        collapse(prev_margin, mt)
                    };
                    layout_block(
                        ctx,
                        Some(*id),
                        s,
                        BlockContent::Element(*id),
                        at_x,
                        cursor + gap - mt,
                        room,
                        *d,
                    )
                }
                Child::InlineRun(items) => {
                    let mut anon = ComputedStyle {
                        display: Display::Block,
                        ..ComputedStyle::inherit_from(&style)
                    };
                    // Only the first line of the block is indented.
                    if i > 1 {
                        anon.text_indent = Length::Px(0);
                    }
                    let anon = Rc::new(anon);
                    layout_block(
                        ctx,
                        None,
                        anon,
                        BlockContent::Inline(items),
                        cx,
                        cursor + prev_margin,
                        width,
                        depth,
                    )
                }
            };
            let bb = child_box.border_box();
            cursor = (bb.y + bb.h).min(MAX_HEIGHT);
            prev_margin = child_box.margin.bottom;
            let mut child_box = child_box;
            relative(&mut child_box, width);
            lb.children.push(child_box);
        }
        let through = style.margin_through
            && style.height == Length::Auto
            && style.min_size[1] == Length::Auto
            && padding.bottom == 0
            && border.bottom == 0;
        if through && cursor > cy {
            lb.margin.bottom = collapse(lb.margin.bottom, prev_margin);
            cursor - cy
        } else {
            cursor + prev_margin - cy
        }
    };
    let auto_height = match columns {
        Some((count, column, gap)) if grid_root.is_none() && flex_root.is_none() => {
            flow_columns(&mut lb, count, column + gap, true)
        }
        _ => auto_height,
    };
    let auto_height = match floats_bottom(&ctx.floats.borrow(), 3) {
        Some(bottom) if contains_floats(ctx, node, &style) => auto_height.max(bottom - cy),
        _ => auto_height,
    };
    let control = node.and_then(|n| ctx.doc.element(n));
    let rows = control.filter(|e| e.tag == "textarea").map(|e| {
        let rows = e.attr("rows").and_then(|v| v.parse::<i32>().ok());
        rows.unwrap_or(2).clamp(1, 200)
    });
    let text_height = auto_height;
    let auto_height = match rows {
        Some(rows) => {
            let line = style.line_height.resolve(0);
            auto_height.max(rows * line.unwrap_or(style.font_size * 6 / 5))
        }
        None => auto_height,
    };
    let height = match style.height {
        Length::Px(h) if ratio.is_some() && !style.clips => {
            (h - outset(&style, 1, cb)).max(auto_height)
        }
        Length::Px(h) => (h - outset(&style, 1, cb)).max(0),
        _ => auto_height.max(0),
    };
    lb.content.h = limit(&style, 1, height, cb);
    if matches!(content, BlockContent::Inline(_)) && style.flex_container && !style.grid_container {
        align_words(&style, &mut lb);
    }
    // A box that scrolls is cut to its size; the browser scrolls what it holds.
    if style.scrolls {
        lb.style = restyle(&lb.style, |new| new.clips = true);
    }
    // Single-line controls centre their content, like browsers do.
    if control.is_some_and(|e| matches!(e.tag.as_str(), "input" | "button" | "select"))
        && !style.flex_container
        && !style.grid_container
        && lb.content.h > text_height
    {
        let shift = (lb.content.h - text_height) / 2;
        table::translate_inside(&mut lb, 0, shift);
    }
    if style.display == Display::ListItem && style.list_style != ListStyle::None {
        lb.marker = Some(marker(ctx, &lb));
    }
    if let Some(node) = node.filter(|_| style.flex_container || style.grid_container) {
        align_static(ctx, node, &style, lb.content);
    }
    if style.position != Position::Static || style.stacks {
        place_out_of_flow(ctx, &mut lb, mark, depth, false);
    }
    if let Some(n) = node {
        let at = lb.margin_box();
        for p in ctx.pending.borrow_mut().iter_mut().skip(mark) {
            p.from.get_or_insert((n, at.x, at.y));
        }
    }
    lb
}

/// Whether margins of the children of `node` can leave its box: a plain block
/// that does not start a formatting context of its own.
fn open_box(ctx: &Ctx<'_>, node: NodeId, style: &ComputedStyle) -> bool {
    matches!(style.display, Display::Block | Display::ListItem)
        && !style.flex_container
        && !style.grid_container
        && !style.clips
        && !style.clips_x
        && style.columns == (0, 0)
        && style.float.is_none()
        && matches!(style.position, Position::Static | Position::Relative)
        && ctx.doc.element(node).is_some_and(|e| {
            !matches!(
                e.tag.as_str(),
                "button" | "input" | "select" | "textarea" | "td" | "th"
            )
        })
}

/// The first child of `node` when it is a block with nothing before it.
fn first_block(ctx: &Ctx<'_>, node: NodeId) -> Option<NodeId> {
    for child in flat_children(ctx, node) {
        match child {
            Flat::Pseudo(owner, after) => {
                if ctx.styles.pseudo(owner, after).is_some() {
                    return None;
                }
            }
            Flat::Node(child, _) => {
                if let Some(element) = ctx.doc.element(child) {
                    let style = ctx.styles.get(child)?;
                    let gone = style.display == Display::None
                        || matches!(style.position, Position::Absolute | Position::Fixed);
                    if gone {
                        continue;
                    }
                    let block = is_block(style) && style.float.is_none() && style.clear == 0;
                    return (block && element.tag != "br").then_some(child);
                }
                match &ctx.doc.node(child).kind {
                    NodeKind::Text(text) if !text.trim().is_empty() => return None,
                    _ => {}
                }
            }
        }
    }
    None
}

/// `style` for a child in block flow: its top margin takes in the margins of
/// the first children that collapse through it.
fn open_margins(ctx: &Ctx<'_>, node: NodeId, style: Style, cb: i32) -> Style {
    if !open_box(ctx, node, &style) {
        return style;
    }
    let mut margin = style.margin[0].resolve(cb).unwrap_or(0);
    let (mut at, mut outer) = (node, Rc::clone(&style));
    for _ in 0..MAX_BLOCK_DEPTH {
        let edge = outer.padding[0].resolve(cb).unwrap_or(0) != 0
            || (outer.border[0].visible && outer.border[0].width > 0);
        let Some(child) = first_block(ctx, at).filter(|_| !edge) else {
            break;
        };
        let inner = block_style(ctx, child);
        margin = collapse(margin, inner.margin[0].resolve(cb).unwrap_or(0));
        if !open_box(ctx, child, &inner) {
            break;
        }
        (at, outer) = (child, inner);
    }
    restyle(&style, |new| {
        new.margin[0] = Length::Px(margin);
        new.margin_through = true;
    })
}

/// Records where the alignment of a flex or grid container puts the absolute
/// children that have no offsets of their own.
fn align_static(ctx: &Ctx<'_>, node: NodeId, style: &ComputedStyle, content: Rect) {
    let flex = style.flex;
    let justify = |j: Justify| match j {
        Justify::Center | Justify::SpaceAround | Justify::SpaceEvenly => 1,
        Justify::End => 2,
        _ => 0,
    };
    let align = |a: Align| match a {
        Align::Center => 1,
        Align::End => 2,
        _ => 0,
    };
    for p in ctx.pending.borrow_mut().iter_mut() {
        if p.pseudo.is_some() || ctx.doc.parent(p.node) != Some(node) {
            continue;
        }
        let own = ctx.styles.get(p.node);
        let (across, down) = if style.grid_container {
            let across = own.and_then(|s| s.justify_self);
            let down = own.and_then(|s| s.align_self);
            (
                align(across.unwrap_or(flex.justify_items)),
                align(down.unwrap_or(flex.align)),
            )
        } else {
            let cross = align(own.and_then(|s| s.align_self).unwrap_or(flex.align));
            let main = justify(flex.justify);
            if flex.column {
                (cross, main)
            } else {
                (main, cross)
            }
        };
        p.within = Some((content.w, content.h, across, down));
    }
}

/// Collapses two adjacent vertical margins.
fn collapse(a: i32, b: i32) -> i32 {
    match (a >= 0, b >= 0) {
        (true, true) => a.max(b),
        (false, false) => a.min(b),
        _ => a + b,
    }
}

#[derive(Clone, Copy)]
enum BlockContent<'a> {
    Element(NodeId),
    Inline(&'a [Inline]),
}

fn first_baseline(lb: &LayoutBox) -> Option<(i32, i32)> {
    if let Some(line) = lb.lines.first() {
        let f = line.fragments.first().filter(|f| f.image.is_none())?;
        return Some((f.rect.y + f.style.ascent(), f.style.scale));
    }
    lb.children.iter().find_map(first_baseline)
}

fn marker(ctx: &Ctx<'_>, lb: &LayoutBox) -> Marker {
    let scale = font_scale(lb.style.font_size);
    let style = TextStyle {
        underline: false,
        strike: false,
        extras: TextExtras::NONE,
        line_height: None,
        ..text_style(&lb.style, InlinePaint::NONE, ctx.fonts)
    };
    let (baseline, _) = first_baseline(lb).unwrap_or((lb.content.y + style.ascent(), scale));
    let text = match lb.style.list_style {
        ListStyle::None | ListStyle::Disc | ListStyle::Circle | ListStyle::Square => None,
        kind => lb
            .node
            .map(|n| format!("{}.", counted(ordinal(ctx, n), kind))),
    };
    if let Some(text) = text {
        let w = style.width(&text);
        return Marker::Text(TextFragment {
            rect: Rect {
                x: lb.border_box().x - w - style.space(),
                y: baseline - style.ascent(),
                w,
                h: style.line_height(),
            },
            text,
            style,
            image: None,
            inline_box: None,
        });
    }
    let (size, gap, up) = match ctx.face {
        Face::Mono => (2 * scale, 3 * style.space() / 2 - 2 * scale, 4 * scale),
        // Its middle is at half the height of an `x`.
        Face::Sans => {
            let size = (style.px * 5 / 16).max(3);
            (size, style.px / 2, style.px * 27 / 100 + size / 2)
        }
    };
    Marker::Bullet {
        rect: Rect {
            x: lb.border_box().x - gap - size,
            y: baseline - up,
            w: size,
            h: size,
        },
        color: lb.style.color,
        kind: lb.style.list_style,
    }
}

/// The number of a list item among those of its list, by `start`, `reversed`
/// and `value`.
fn ordinal(ctx: &Ctx<'_>, item: NodeId) -> i32 {
    if let Some(&number) = ctx.ordinals.borrow().get(&item.0) {
        return number;
    }
    let Some(list) = ctx.doc.parent(item) else {
        return 1;
    };
    let number = |node: NodeId, name: &str| {
        let value = ctx.doc.element(node)?.attr(name)?;
        value.trim().parse::<i32>().ok()
    };
    let is_item = |c: &&NodeId| {
        let style = ctx.styles.get(**c);
        style.is_some_and(|s| s.display == Display::ListItem)
    };
    let items = || ctx.doc.children(list).iter().filter(is_item);
    let ol = ctx.doc.element(list).filter(|e| e.tag == "ol");
    let ordered = ol.is_some();
    let reversed = ol.is_some_and(|e| e.attr("reversed").is_some());
    let (step, first) = match reversed {
        true => (-1, items().count() as i32),
        false => (1, 1),
    };
    let mut next = number(list, "start").filter(|_| ordered).unwrap_or(first);
    let mut ordinals = ctx.ordinals.borrow_mut();
    for &c in items() {
        next = number(c, "value").unwrap_or(next);
        ordinals.insert(c.0, next);
        next = next.saturating_add(step);
    }
    ordinals.get(&item.0).copied().unwrap_or(1)
}

/// `n` written as `kind` counts, or in digits when it cannot.
fn counted(n: i32, kind: ListStyle) -> String {
    let cased = |text: String, upper: bool| match upper {
        true => text.to_ascii_uppercase(),
        false => text,
    };
    match kind {
        ListStyle::LeadingZero => format!("{n:02}"),
        ListStyle::Alpha { upper } if n > 0 => {
            let (mut n, mut letters) = (n as u32, Vec::new());
            while n > 0 {
                letters.push(char::from(b'a' + ((n - 1) % 26) as u8));
                n = (n - 1) / 26;
            }
            cased(letters.into_iter().rev().collect(), upper)
        }
        ListStyle::Roman { upper } if (1..4000).contains(&n) => {
            let (mut n, mut text) = (n, String::new());
            for (value, digits) in ROMAN {
                while n >= value {
                    text.push_str(digits);
                    n -= value;
                }
            }
            cased(text, upper)
        }
        _ => format!("{n}"),
    }
}

const ROMAN: [(i32, &str); 13] = [
    (1000, "m"),
    (900, "cm"),
    (500, "d"),
    (400, "cd"),
    (100, "c"),
    (90, "xc"),
    (50, "l"),
    (40, "xl"),
    (10, "x"),
    (9, "ix"),
    (5, "v"),
    (4, "iv"),
    (1, "i"),
];

/// Lays out the document's root element in a `width`×`height` viewport.
pub fn layout(doc: &Document, styles: &StyleMap, width: i32, height: i32) -> Layout {
    layout_with_images(doc, styles, width, height, &no_images)
}

/// Like [`layout`], with the natural sizes of the loaded `<img>` elements
/// (the others are laid out as their `alt` text by the caller's DOM).
impl Layout {
    /// Gives the box at `path` (the index of each child on the way from the
    /// root) a style that only repaints (see [`iron_css::needs_layout`]); false
    /// means the page must be laid out again.
    pub fn repaint(&mut self, path: &[usize], style: &Style) -> bool {
        let mut at = self.root.as_mut();
        for &i in path {
            at = at.and_then(|b| b.children.get_mut(i));
        }
        let Some(b) = at.filter(|b| !iron_css::needs_layout(&b.style, style)) else {
            return false;
        };
        let size = b.border_box();
        let moved = |s: &ComputedStyle, axis: usize| {
            let length = if axis == 0 { size.w } else { size.h };
            s.translate[axis].resolve(length).unwrap_or(0)
        };
        let dx = moved(style, 0) - moved(&b.style, 0);
        let dy = moved(style, 1) - moved(&b.style, 1);
        if b.style.color != style.color {
            recolor(b, b.style.color, style.color);
        }
        if (dx, dy) != (0, 0) {
            translate(b, dx, dy);
        }
        let cut = b.style.scrolls && b.style.clips && style.scrolls;
        b.style = Rc::clone(style);
        if cut {
            b.style = restyle(style, |new| new.clips = true);
        }
        true
    }

    /// The way to the first box of each of `nodes`, for [`Layout::repaint`].
    pub fn paths(&self, nodes: &BTreeSet<usize>) -> BTreeMap<usize, Vec<usize>> {
        fn walk(
            b: &LayoutBox,
            nodes: &BTreeSet<usize>,
            path: &mut Vec<usize>,
            out: &mut BTreeMap<usize, Vec<usize>>,
        ) {
            if let Some(node) = b.node
                && nodes.contains(&node.0)
                && !out.contains_key(&node.0)
            {
                out.insert(node.0, path.clone());
            }
            for (i, child) in b.children.iter().enumerate() {
                path.push(i);
                walk(child, nodes, path, out);
                path.pop();
            }
        }
        let mut out = BTreeMap::new();
        if let Some(root) = self.root.as_ref().filter(|_| !nodes.is_empty()) {
            walk(root, nodes, &mut Vec::new(), &mut out);
        }
        out
    }

    /// The box at one of those paths.
    pub fn box_at(&self, path: &[usize]) -> Option<&LayoutBox> {
        let mut at = self.root.as_ref()?;
        for &i in path {
            at = at.children.get(i)?;
        }
        Some(at)
    }
}

/// Gives the text in `b` that has the colour `old` another.
// shortcut: text below that was given the same colour by a rule changes too.
fn recolor(b: &mut LayoutBox, old: Color, color: Color) {
    let marker = match &mut b.marker {
        Some(Marker::Text(f)) => Some(f),
        _ => None,
    };
    for f in b
        .lines
        .iter_mut()
        .flat_map(|l| &mut l.fragments)
        .chain(marker)
    {
        if f.style.color == old {
            f.style.color = color;
        }
    }
    for child in &mut b.children {
        recolor(child, old, color);
    }
}

pub fn layout_with_images(
    doc: &Document,
    styles: &StyleMap,
    width: i32,
    height: i32,
    images: ImageSizes<'_>,
) -> Layout {
    layout_with(doc, styles, width, height, images, Face::Mono)
}

/// Like [`layout_with_images`], measuring text with `face`.
pub fn layout_with(
    doc: &Document,
    styles: &StyleMap,
    width: i32,
    height: i32,
    images: ImageSizes<'_>,
    face: Face,
) -> Layout {
    let book = FontBook::default();
    layout_fonts(doc, styles, (width, height), images, face, &book)
}

/// Like [`layout_fonts`], going on from what the last layout of the page left
/// in `kept`, which must have followed the changes since ([`Kept::follow`]).
pub fn layout_kept(
    doc: &Document,
    styles: &StyleMap,
    size: (i32, i32),
    images: ImageSizes<'_>,
    (face, book): (Face, &Rc<FontBook>),
    kept: &mut Kept,
) -> Layout {
    kept.start(doc, images, size, (face, book));
    lay_out(doc, styles, size, images, (face, book), kept)
}

/// Like [`layout_with`], with the fonts that the page brings.
pub fn layout_fonts(
    doc: &Document,
    styles: &StyleMap,
    (width, height): (i32, i32),
    images: ImageSizes<'_>,
    face: Face,
    book: &FontBook,
) -> Layout {
    let size = (width, height);
    lay_out(
        doc,
        styles,
        size,
        images,
        (face, book),
        &mut Kept::default(),
    )
}

fn lay_out(
    doc: &Document,
    styles: &StyleMap,
    (width, height): (i32, i32),
    images: ImageSizes<'_>,
    (face, book): (Face, &FontBook),
    kept: &mut Kept,
) -> Layout {
    let width = width.max(1);
    let ctx = Ctx {
        order: Default::default(),
        doc,
        styles,
        images,
        viewport: (width, height.max(1)),
        pending: RefCell::new(Vec::new()),
        fills: RefCell::new(core::mem::take(&mut kept.fills)),
        sizes: RefCell::new(core::mem::take(&mut kept.images)),
        measuring: Cell::new(0),
        widths: RefCell::new(core::mem::take(&mut kept.widths)),
        cell_widths: RefCell::new(core::mem::take(&mut kept.cell_widths)),
        ordinals: RefCell::new(BTreeMap::new()),
        links: RefCell::new(BTreeMap::new()),
        holders: RefCell::new(BTreeMap::new()),
        boxes: RefCell::new(core::mem::take(&mut kept.boxes)),
        floats: RefCell::new(Vec::new()),
        grains: core::mem::take(&mut kept.grains),
        face,
        fonts: Fonts { face, book },
    };
    let root = doc
        .children(Document::ROOT)
        .iter()
        .copied()
        .find(|&n| doc.element(n).is_some())
        .and_then(|html| {
            let style = Rc::clone(styles.get(html)?);
            if style.display == Display::None {
                return None;
            }
            let style = restyle(&style, |new| {
                new.display = Display::Block;
            });
            let style = definite(style, Some(height));
            Some(layout_block(
                &ctx,
                Some(html),
                style,
                BlockContent::Element(html),
                0,
                0,
                width,
                0,
            ))
        });
    let mut root = root;
    if let Some(r) = root.as_mut() {
        // Whatever is left (fixed boxes, absolute ones with no positioned
        // ancestor) goes against the viewport.
        for _ in 0..MAX_BLOCK_DEPTH {
            if ctx.pending.borrow().is_empty() {
                break;
            }
            place_out_of_flow(&ctx, r, 0, 0, true);
        }
    }
    let doc_height = root.as_ref().map_or(0, |r| {
        let m = r.margin_box();
        r.children.iter().fold(m.y + m.h, |h, c| {
            let b = c.margin_box();
            h.max(b.y + b.h)
        })
    });
    if let Some(root) = root.as_mut() {
        return_fixed(&ctx, root);
        number(root, ctx.tree_order());
    }
    kept.images = ctx.sizes.take();
    kept.widths = ctx.widths.take();
    kept.cell_widths = ctx.cell_widths.take();
    kept.boxes = ctx.boxes.take();
    kept.fills = ctx.fills.take();
    Layout {
        viewport: (width, height),
        fills: kept.fills.clone(),
        height: doc_height.clamp(height, MAX_HEIGHT),
        root,
    }
}

// ---------------------------------------------------------------------------
// Dump
// ---------------------------------------------------------------------------

fn push_rect(out: &mut String, r: Rect) {
    out.push_str(&format!("x={} y={} w={} h={}", r.x, r.y, r.w, r.h));
}

fn dump_box(b: &LayoutBox, depth: usize, out: &mut String) {
    let indent = "  ".repeat(depth);
    out.push_str(&indent);
    out.push_str(if b.node.is_some() { "block " } else { "" });
    out.push_str(&b.label);
    out.push(' ');
    push_rect(out, b.border_box());
    if !b.style.background.is_transparent() {
        out.push_str(&format!(" bg={}", b.style.background));
    }
    let bd = b.border;
    if bd != Edges::default() {
        out.push_str(&format!(
            " border={},{},{},{}",
            bd.top, bd.right, bd.bottom, bd.left
        ));
    }
    out.push('\n');
    if let Some(m) = &b.marker {
        out.push_str(&indent);
        match m {
            Marker::Bullet { rect, .. } => {
                out.push_str("  marker square ");
                push_rect(out, *rect);
            }
            Marker::Text(f) => {
                out.push_str("  marker ");
                iron_dom::push_quoted(out, &f.text);
                out.push(' ');
                push_rect(out, f.rect);
            }
        }
        out.push('\n');
    }
    for line in &b.lines {
        out.push_str(&indent);
        out.push_str("  line ");
        push_rect(out, line.rect);
        out.push('\n');
        for f in &line.fragments {
            out.push_str(&indent);
            out.push_str("    text ");
            iron_dom::push_quoted(out, &f.text);
            out.push(' ');
            push_rect(out, f.rect);
            out.push_str(&format!(" color={} scale={}", f.style.color, f.style.scale));
            if f.style.bold {
                out.push_str(" bold");
            }
            if f.style.underline {
                out.push_str(" underline");
            }
            if !f.style.background.is_transparent() {
                out.push_str(&format!(" bg={}", f.style.background));
            }
            out.push('\n');
        }
    }
    for child in &b.children {
        dump_box(child, depth + 1, out);
    }
}

impl Layout {
    /// Deterministic text dump of the box tree.
    pub fn dump(&self) -> String {
        let mut out = format!(
            "layout viewport={}x{} document-height={}\n",
            self.viewport.0, self.viewport.1, self.height
        );
        if let Some(root) = &self.root {
            dump_box(root, 0, &mut out);
        }
        out
    }
}

#[cfg(test)]
mod tests;

fn number(b: &mut LayoutBox, order: &BTreeMap<NodeId, (u32, u32)>) {
    if let Some(&(start, _)) = b.node.and_then(|n| order.get(&n)) {
        b.order = start;
    }
    for child in &mut b.children {
        number(child, order);
    }
}

impl Ctx<'_> {
    fn image(&self, node: NodeId) -> Option<(i32, i32)> {
        let size = (self.images)(node);
        self.sizes.borrow_mut().insert(node.0, size);
        size
    }

    /// Where each node starts and ends in the tree, counted only when a box
    /// asks; the gaps are for pseudo-elements.
    fn tree_order(&self) -> &BTreeMap<NodeId, (u32, u32)> {
        self.order.get_or_init(|| {
            let (mut order, mut next) = (BTreeMap::new(), 0);
            let mut todo = alloc::vec![(Document::ROOT, false)];
            while let Some((node, done)) = todo.pop() {
                next += 4;
                if done {
                    order
                        .entry(node)
                        .and_modify(|o: &mut (u32, u32)| o.1 = next);
                    continue;
                }
                order.insert(node, (next, next));
                todo.push((node, true));
                todo.extend(self.doc.children(node).iter().rev().map(|&c| (c, false)));
            }
            order
        })
    }
}
