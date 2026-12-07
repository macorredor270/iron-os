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
//! Positioned boxes (`position: absolute | fixed`) are left out; with
//! `overflow: hidden` and a fixed height, lines and children starting below
//! the box are dropped (no pixel clipping yet).
//!
//! Limits: block nesting deeper than [`MAX_BLOCK_DEPTH`] is laid out as inline
//! content; percentage heights are treated as `auto`; floats, positioning
//! and replaced elements (images) are not implemented.

#![no_std]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
pub use iron_css::{
    Color, ComputedStyle, Display, Length, StyleMap, TextAlign, VerticalAlign, WhiteSpace,
};
use iron_dom::{Document, NodeId, NodeKind};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextStyle {
    pub color: Color,
    pub scale: i32,
    pub bold: bool,
    pub underline: bool,
    pub background: Color,
    /// The `<a href>` element this text belongs to, if any.
    pub link: Option<NodeId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFragment {
    pub rect: Rect,
    pub text: String,
    pub style: TextStyle,
    /// The `<img>` element drawn in `rect` (then `text` is empty).
    pub image: Option<NodeId>,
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
    Square { rect: Rect, color: Color },
    Text(TextFragment),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutBox {
    /// `None` for anonymous block boxes.
    pub node: Option<NodeId>,
    /// Debug label: `<tag#id.class>` or `anonymous`.
    pub label: String,
    pub style: ComputedStyle,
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
}

impl InlinePaint {
    const NONE: InlinePaint = InlinePaint {
        background: Color::TRANSPARENT,
        link: None,
    };
}

/// One inline-level item inside an inline formatting context.
#[derive(Debug, Clone)]
enum Inline {
    Text {
        text: String,
        style: ComputedStyle,
        paint: InlinePaint,
    },
    Break(ComputedStyle),
    /// A loaded `<img>`: its natural size and its own style (CSS size).
    Image {
        node: NodeId,
        natural: (i32, i32),
        style: ComputedStyle,
        paint: InlinePaint,
    },
}

#[derive(Debug, Clone)]
enum Child {
    Block(NodeId, usize),
    InlineRun(Vec<Inline>),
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
    !matches!(style.display, Display::Inline | Display::None)
}

/// Collects inline items from `node` (an inline element or text) into `out`.
fn collect_inline(
    ctx: &Ctx<'_>,
    node: NodeId,
    parent_style: &ComputedStyle,
    paint: InlinePaint,
    out: &mut Vec<Inline>,
) {
    let (doc, styles) = (ctx.doc, ctx.styles);
    match &doc.node(node).kind {
        NodeKind::Text(t) => out.push(Inline::Text {
            text: t.clone(),
            style: *parent_style,
            paint,
        }),
        NodeKind::Element(e) => {
            let Some(style) = styles.get(node) else {
                return;
            };
            if style.display == Display::None || style.out_of_flow {
                return;
            }
            if e.tag == "br" {
                out.push(Inline::Break(*style));
                return;
            }
            if e.tag == "img" {
                if let Some(natural) = (ctx.images)(node) {
                    out.push(Inline::Image {
                        node,
                        natural,
                        style: *style,
                        paint,
                    });
                    return;
                }
            }
            let paint = InlinePaint {
                background: if style.background.is_transparent() {
                    paint.background
                } else {
                    style.background
                },
                link: if e.tag == "a" && e.attr("href").is_some() {
                    Some(node)
                } else {
                    paint.link
                },
            };
            for &child in doc.children(node) {
                collect_inline(ctx, child, style, paint, out);
            }
        }
        _ => {}
    }
}

fn is_collapsible_whitespace(items: &[Inline]) -> bool {
    items.iter().all(|i| match i {
        Inline::Text { text, style, .. } => {
            style.white_space == WhiteSpace::Normal && text.chars().all(|c| c.is_ascii_whitespace())
        }
        Inline::Break(_) | Inline::Image { .. } => false,
    })
}

/// Splits the children of a block container into blocks and inline runs.
fn classify_children(ctx: &Ctx<'_>, node: NodeId, depth: usize) -> Vec<Child> {
    let (doc, styles) = (ctx.doc, ctx.styles);
    let style = styles.get(node).copied().unwrap_or(ComputedStyle::INITIAL);
    let mut out: Vec<Child> = Vec::new();
    let mut run: Vec<Inline> = Vec::new();
    let flush = |run: &mut Vec<Inline>, out: &mut Vec<Child>| {
        if !run.is_empty() && !is_collapsible_whitespace(run) {
            out.push(Child::InlineRun(core::mem::take(run)));
        }
        run.clear();
    };
    for &child in doc.children(node) {
        if styles.get(child).is_some_and(|s| s.out_of_flow) {
            continue;
        }
        let block = styles
            .get(child)
            .is_some_and(|s| is_block(s) && depth < MAX_BLOCK_DEPTH);
        if block {
            flush(&mut run, &mut out);
            out.push(Child::Block(child, depth + 1));
        } else if depth >= MAX_BLOCK_DEPTH && styles.get(child).is_some_and(is_block) {
            // Too deep: lay the subtree out as inline text.
            let mut flat = Vec::new();
            let s = *styles.get(child).unwrap_or(&style);
            for &c in doc.children(child) {
                collect_inline(ctx, c, &s, InlinePaint::NONE, &mut flat);
            }
            run.extend(flat);
        } else {
            collect_inline(ctx, child, &style, InlinePaint::NONE, &mut run);
        }
    }
    flush(&mut run, &mut out);
    out
}

// ---------------------------------------------------------------------------
// Inline layout
// ---------------------------------------------------------------------------

struct LineBuilder {
    width: i32,
    align: TextAlign,
    lines: Vec<LineBox>,
    fragments: Vec<TextFragment>,
    x: i32,
    /// A collapsible space is waiting before the next word.
    pending_space: bool,
    /// Height for an empty line produced by `<br>`.
    empty_scale: i32,
}

impl LineBuilder {
    fn new(width: i32, align: TextAlign, scale: i32) -> Self {
        Self {
            width,
            align,
            lines: Vec::new(),
            fragments: Vec::new(),
            x: 0,
            pending_space: false,
            empty_scale: scale,
        }
    }

    fn finish_line(&mut self) {
        let fragments = core::mem::take(&mut self.fragments);
        let (ascent, descent) = if fragments.is_empty() {
            (
                BASELINE * self.empty_scale,
                (LINE - BASELINE) * self.empty_scale,
            )
        } else {
            fragments.iter().fold((0, 0), |(a, d), f| {
                if f.image.is_some() {
                    // Images sit on the baseline.
                    (a.max(f.rect.h), d)
                } else {
                    (
                        a.max(BASELINE * f.style.scale),
                        d.max((LINE - BASELINE) * f.style.scale),
                    )
                }
            })
        };
        let used = fragments.last().map_or(0, |f| f.rect.x + f.rect.w);
        let shift = match self.align {
            TextAlign::Left => 0,
            TextAlign::Center => ((self.width - used) / 2).max(0),
            TextAlign::Right => (self.width - used).max(0),
        };
        let mut fragments = fragments;
        for f in &mut fragments {
            f.rect.x += shift;
            f.rect.y = if f.image.is_some() {
                ascent - f.rect.h
            } else {
                ascent - BASELINE * f.style.scale
            };
        }
        self.lines.push(LineBox {
            rect: Rect {
                x: 0,
                y: 0,
                w: self.width,
                h: ascent + descent,
            },
            fragments,
        });
        self.x = 0;
        self.pending_space = false;
    }

    fn push_word(&mut self, word: &str, style: TextStyle) {
        let space = ADVANCE * style.scale;
        let w = text_width(word, style.scale);
        let need_space = self.pending_space && !self.fragments.is_empty();
        if !self.fragments.is_empty()
            && self.x + if need_space { space } else { 0 } + w > self.width
        {
            self.finish_line();
        }
        let need_space = self.pending_space && !self.fragments.is_empty();
        self.pending_space = false;
        if let Some(last) = self.fragments.last_mut()
            && last.style == style
            && last.image.is_none()
        {
            if need_space {
                last.text.push(' ');
                last.rect.w += space;
                self.x += space;
            }
            last.text.push_str(word);
            last.rect.w += w;
            self.x += w;
            return;
        }
        if need_space {
            self.x += space;
        }
        self.fragments.push(TextFragment {
            rect: Rect {
                x: self.x,
                y: 0,
                w,
                h: LINE * style.scale,
            },
            text: String::from(word),
            style,
            image: None,
        });
        self.x += w;
    }

    /// Places an image of `w`×`h` like a word.
    fn push_image(&mut self, node: NodeId, w: i32, h: i32, style: TextStyle) {
        let space = ADVANCE * style.scale;
        let need_space = self.pending_space && !self.fragments.is_empty();
        if !self.fragments.is_empty()
            && self.x + if need_space { space } else { 0 } + w > self.width
        {
            self.finish_line();
        }
        if self.pending_space && !self.fragments.is_empty() {
            self.x += space;
        }
        self.pending_space = false;
        self.fragments.push(TextFragment {
            rect: Rect {
                x: self.x,
                y: 0,
                w,
                h,
            },
            text: String::new(),
            style: TextStyle {
                underline: false,
                ..style
            },
            image: Some(node),
        });
        self.x += w;
    }

    fn push_text(&mut self, text: &str, style: &ComputedStyle, paint: InlinePaint) {
        let ts = text_style(style, paint);
        if style.white_space == WhiteSpace::Pre {
            let mut first = true;
            for segment in text.split('\n') {
                if !first {
                    self.empty_scale = ts.scale;
                    self.finish_line();
                }
                first = false;
                let expanded = segment.replace('\t', "    ").replace('\r', "");
                if !expanded.is_empty() {
                    // Preserved spaces are part of the word: no wrapping in `pre`.
                    self.pending_space = false;
                    let saved = self.width;
                    self.width = i32::MAX;
                    self.push_word(&expanded, ts);
                    self.width = saved;
                }
            }
            return;
        }
        let mut word = String::new();
        for c in text.chars() {
            if c.is_ascii_whitespace() {
                if !word.is_empty() {
                    self.push_word(&word, ts);
                    word.clear();
                }
                self.pending_space = true;
            } else {
                word.push(if c == '\u{a0}' { ' ' } else { c });
            }
        }
        if !word.is_empty() {
            self.push_word(&word, ts);
        }
    }
}

fn text_style(style: &ComputedStyle, paint: InlinePaint) -> TextStyle {
    TextStyle {
        color: style.color,
        scale: font_scale(style.font_size),
        bold: style.bold,
        underline: style.underline,
        background: paint.background,
        link: paint.link,
    }
}

/// Used size of an image: CSS `width`/`height` (keeping the aspect ratio
/// when only one is given), else its natural size; wider than the line
/// it shrinks to fit (as `max-width: 100%`, which most sites set).
fn image_size(natural: (i32, i32), style: &ComputedStyle, line: i32) -> (i32, i32) {
    let (nw, nh) = (natural.0.max(1), natural.1.max(1));
    let (w, h) = match (style.width.resolve(line), style.height.resolve(line)) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, w * nh / nw),
        (None, Some(h)) => (h * nw / nh, h),
        (None, None) => (nw, nh),
    };
    let (w, h) = (w.clamp(0, 1 << 14), h.clamp(0, 1 << 14));
    // Table measurement passes a 1-pixel line: keep the full width there.
    if w > line && line >= 64 {
        (line, h * line / w.max(1))
    } else {
        (w, h)
    }
}

fn layout_inline(items: &[Inline], style: &ComputedStyle, width: i32) -> (Vec<LineBox>, i32) {
    let mut b = LineBuilder::new(width, style.text_align, font_scale(style.font_size));
    for item in items {
        match item {
            Inline::Text { text, style, paint } => b.push_text(text, style, *paint),
            Inline::Image {
                node,
                natural,
                style,
                paint,
            } => {
                let (w, h) = image_size(*natural, style, width);
                b.push_image(*node, w, h, text_style(style, *paint));
            }
            Inline::Break(s) => {
                b.empty_scale = font_scale(s.font_size);
                b.finish_line();
            }
        }
    }
    if !b.fragments.is_empty() {
        b.finish_line();
    }
    // Stack lines vertically (y relative to the content box).
    let mut y = 0;
    for line in &mut b.lines {
        line.rect.y = y;
        y += line.rect.h;
    }
    (b.lines, y)
}

// ---------------------------------------------------------------------------
// Block layout
// ---------------------------------------------------------------------------

struct Ctx<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    images: ImageSizes<'a>,
}

fn resolve4(values: [Length; 4], cb: i32) -> [Option<i32>; 4] {
    values.map(|l| l.resolve(cb))
}

/// Lays out a block box whose margin box starts at (`x`, `y`) in a containing
/// block of width `cb`.
fn layout_block(
    ctx: &Ctx<'_>,
    node: Option<NodeId>,
    style: ComputedStyle,
    content: BlockContent<'_>,
    x: i32,
    y: i32,
    cb: i32,
    depth: usize,
) -> LayoutBox {
    let margin = resolve4(style.margin, cb);
    let padding = Edges::from(resolve4(style.padding, cb).map(|v| v.unwrap_or(0).max(0)));
    let border = Edges::from(style.border.map(|b| b.used_width()));
    let mut ml = margin[3];
    let mut mr = margin[1];
    let edges = padding.left + padding.right + border.left + border.right;
    let width = match style.width.resolve(cb) {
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
        None => (cb - ml.unwrap_or(0) - mr.unwrap_or(0) - edges).max(0),
    };
    let margin = Edges {
        top: margin[0].unwrap_or(0),
        right: mr.unwrap_or(0),
        bottom: margin[2].unwrap_or(0),
        left: ml.unwrap_or(0),
    };
    let cx = x + margin.left + border.left + padding.left;
    let cy = y + margin.top + border.top + padding.top;
    let mut lb = LayoutBox {
        node,
        label: node.map_or_else(|| String::from("anonymous"), |n| label(ctx.doc, n)),
        style,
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
    if let (Display::Table, BlockContent::Element(table)) = (style.display, &content) {
        if depth < MAX_BLOCK_DEPTH {
            let h = layout_table(ctx, *table, &mut lb, cb, depth);
            lb.content.h = match style.height {
                Length::Px(px) => px.max(h),
                _ => h,
            };
            return lb;
        }
    }
    let children = match content {
        BlockContent::Element(element) => classify_children(ctx, element, depth),
        BlockContent::Inline(_) => Vec::new(),
    };
    // A block whose children are all inline-level establishes the inline
    // formatting context itself; otherwise inline runs get anonymous blocks.
    let inline_items: Option<&[Inline]> = match (&content, children.as_slice()) {
        (BlockContent::Inline(items), _) => Some(items),
        (_, [Child::InlineRun(items)]) => Some(items),
        _ => None,
    };
    let auto_height = if let Some(items) = inline_items {
        let (mut lines, h) = layout_inline(items, &style, width);
        for line in &mut lines {
            line.rect.x += cx;
            line.rect.y += cy;
            for f in &mut line.fragments {
                f.rect.x += cx;
                f.rect.y += line.rect.y;
            }
        }
        lb.lines = lines;
        h
    } else {
        let mut cursor = cy;
        let mut prev_margin = 0;
        for child in &children {
            let child_box = match child {
                Child::Block(id, d) => {
                    let s = ctx
                        .styles
                        .get(*id)
                        .copied()
                        .unwrap_or(ComputedStyle::INITIAL);
                    let mt = s.margin[0].resolve(width).unwrap_or(0);
                    let gap = collapse(prev_margin, mt);
                    layout_block(
                        ctx,
                        Some(*id),
                        s,
                        BlockContent::Element(*id),
                        cx,
                        cursor + gap - mt,
                        width,
                        *d,
                    )
                }
                Child::InlineRun(items) => {
                    let anon = ComputedStyle {
                        display: Display::Block,
                        ..ComputedStyle::inherit_from(&style)
                    };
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
            lb.children.push(child_box);
        }
        cursor + prev_margin - cy
    };
    lb.content.h = match style.height {
        Length::Px(h) => h,
        _ => auto_height.max(0),
    };
    if style.clips && auto_height > lb.content.h {
        // Hidden overflow: drop what starts below the padding box.
        let bottom = lb.content.y + lb.content.h + lb.padding.bottom;
        lb.lines.retain(|l| l.rect.y < bottom);
        lb.children.retain(|c| c.border_box().y < bottom);
    }
    if style.display == Display::ListItem {
        lb.marker = Some(marker(ctx, &lb));
    }
    lb
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

struct TableRow {
    node: NodeId,
    /// Cells and their `colspan`.
    cells: Vec<(NodeId, usize)>,
}

fn display_of(ctx: &Ctx<'_>, node: NodeId) -> Option<Display> {
    ctx.doc.element(node)?;
    ctx.styles.get(node).map(|s| s.display)
}

/// Rows of `table` (directly, in row groups, or inside wrappers such as a
/// stray `<form>`), and its captions.
fn table_rows(ctx: &Ctx<'_>, table: NodeId) -> (Vec<NodeId>, Vec<TableRow>) {
    fn walk(
        ctx: &Ctx<'_>,
        node: NodeId,
        level: usize,
        caps: &mut Vec<NodeId>,
        rows: &mut Vec<TableRow>,
    ) {
        for &child in ctx.doc.children(node) {
            match display_of(ctx, child) {
                Some(Display::TableRow) => {
                    let mut cells = Vec::new();
                    cells_of(ctx, child, 0, &mut cells);
                    rows.push(TableRow { node: child, cells });
                }
                Some(Display::None) | None => {}
                Some(_) if ctx.doc.element(child).is_some_and(|e| e.tag == "caption") => {
                    caps.push(child)
                }
                Some(Display::Table) => {}
                Some(_) if level < 3 => walk(ctx, child, level + 1, caps, rows),
                Some(_) => {}
            }
        }
    }
    fn cells_of(ctx: &Ctx<'_>, row: NodeId, level: usize, out: &mut Vec<(NodeId, usize)>) {
        for &child in ctx.doc.children(row) {
            match display_of(ctx, child) {
                Some(Display::TableCell) => {
                    let span = ctx
                        .doc
                        .element(child)
                        .and_then(|e| e.attr("colspan"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(1)
                        .clamp(1, 64);
                    out.push((child, span));
                }
                Some(Display::None) | Some(Display::Table) | None => {}
                Some(_) if level < 2 => cells_of(ctx, child, level + 1, out),
                Some(_) => {}
            }
        }
    }
    let mut caps = Vec::new();
    let mut rows = Vec::new();
    walk(ctx, table, 0, &mut caps, &mut rows);
    (caps, rows)
}

/// Width the content of a laid-out box needs (widest line or child).
fn extent(lb: &LayoutBox) -> i32 {
    if lb.style.display == Display::Table {
        return lb.content.w;
    }
    let mut w = 0;
    for line in &lb.lines {
        if let (Some(first), Some(last)) = (line.fragments.first(), line.fragments.last()) {
            w = w.max(last.rect.x + last.rect.w - first.rect.x);
        }
    }
    for c in &lb.children {
        let inner = match c.style.width {
            Length::Px(px) => px,
            _ => extent(c),
        };
        let side = |l: Length, used: i32| if l == Length::Auto { 0 } else { used.max(0) };
        w = w.max(
            side(c.style.margin[3], c.margin.left)
                + c.border.left
                + c.padding.left
                + inner
                + c.padding.right
                + c.border.right
                + side(c.style.margin[1], c.margin.right),
        );
    }
    w
}

/// A cell's style as laid out inside its column: no margins, width from the
/// column.
fn cell_style(ctx: &Ctx<'_>, cell: NodeId) -> ComputedStyle {
    let s = ctx
        .styles
        .get(cell)
        .copied()
        .unwrap_or(ComputedStyle::INITIAL);
    ComputedStyle {
        display: Display::Block,
        margin: [Length::Px(0); 4],
        width: Length::Auto,
        ..s
    }
}

/// Minimum and maximum border-box widths of a cell.
fn cell_widths(ctx: &Ctx<'_>, cell: NodeId, depth: usize) -> (i32, i32) {
    let style = cell_style(ctx, cell);
    let measure = |cb: i32| {
        let lb = layout_block(
            ctx,
            Some(cell),
            style,
            BlockContent::Element(cell),
            0,
            0,
            cb,
            depth,
        );
        extent(&lb) + lb.padding.left + lb.padding.right + lb.border.left + lb.border.right
    };
    let min = measure(1);
    let max = measure(1 << 16).max(min);
    match ctx.styles.get(cell).map(|s| s.width) {
        // An explicit width fixes the column (but never below the content).
        Some(Length::Px(px)) => {
            let edges = style
                .padding
                .iter()
                .filter_map(|p| p.resolve(0))
                .sum::<i32>()
                + style.border[1].used_width()
                + style.border[3].used_width();
            let w = (px + edges).max(min);
            (w, w)
        }
        _ => (min, max),
    }
}

/// Moves a laid-out box and everything inside it.
fn translate(lb: &mut LayoutBox, dx: i32, dy: i32) {
    lb.content.x += dx;
    lb.content.y += dy;
    translate_inside(lb, dx, dy);
}

fn translate_inside(lb: &mut LayoutBox, dx: i32, dy: i32) {
    for line in &mut lb.lines {
        line.rect.x += dx;
        line.rect.y += dy;
        for f in &mut line.fragments {
            f.rect.x += dx;
            f.rect.y += dy;
        }
    }
    match &mut lb.marker {
        Some(Marker::Square { rect, .. }) => {
            rect.x += dx;
            rect.y += dy;
        }
        Some(Marker::Text(f)) => {
            f.rect.x += dx;
            f.rect.y += dy;
        }
        None => {}
    }
    for c in &mut lb.children {
        translate(c, dx, dy);
    }
}

/// Lays out the rows and cells of `table` inside `lb`, a box sized for a
/// containing block `cb` wide; returns the content height. Shrinks `lb` to its columns when its width is `auto`.
fn layout_table(ctx: &Ctx<'_>, table: NodeId, lb: &mut LayoutBox, cb: i32, depth: usize) -> i32 {
    let style = lb.style;
    let sp = style.border_spacing;
    let (captions, rows) = table_rows(ctx, table);
    let ncols = rows
        .iter()
        .map(|r| r.cells.iter().map(|c| c.1).sum::<usize>())
        .max()
        .unwrap_or(0)
        .min(256);
    // Column minimum and maximum widths.
    let mut min = alloc::vec![0i32; ncols];
    let mut max = alloc::vec![0i32; ncols];
    let mut spanning = Vec::new();
    for row in &rows {
        let mut col = 0;
        for &(cell, span) in &row.cells {
            if col >= ncols {
                break;
            }
            let span = span.min(ncols - col);
            let (lo, hi) = cell_widths(ctx, cell, depth + 2);
            if span == 1 {
                min[col] = min[col].max(lo);
                max[col] = max[col].max(hi);
            } else {
                spanning.push((col, span, lo, hi));
            }
            col += span;
        }
    }
    // Spanning cells widen their columns evenly when they need more room.
    for (col, span, lo, hi) in spanning {
        let gaps = sp * (span as i32 - 1);
        for (w, need) in [(&mut min, lo), (&mut max, hi)] {
            let have: i32 = w[col..col + span].iter().sum::<i32>() + gaps;
            if need > have {
                let extra = need - have;
                for (i, c) in w[col..col + span].iter_mut().enumerate() {
                    *c += extra / span as i32 + i32::from((i as i32) < extra % span as i32);
                }
            }
        }
    }
    for i in 0..ncols {
        max[i] = max[i].max(min[i]);
    }
    let spacing = sp * (ncols as i32 + 1);
    let total_min: i32 = min.iter().sum::<i32>() + spacing;
    let total_max: i32 = max.iter().sum::<i32>() + spacing;
    // Table content width: explicit, or shrink-to-fit inside the space.
    let available = lb.content.w;
    let explicit = style.width != Length::Auto;
    let width = if explicit {
        available.max(total_min)
    } else {
        total_max.min(available).max(total_min)
    };
    let mut cols = min.clone();
    if width >= total_max {
        cols.clone_from(&max);
        let extra = width - total_max;
        let weight: i64 = max.iter().map(|&m| i64::from(m.max(1))).sum();
        if extra > 0 && weight > 0 {
            let mut given = 0;
            for i in 0..ncols {
                let share = (i64::from(extra) * i64::from(max[i].max(1)) / weight) as i32;
                cols[i] += share;
                given += share;
            }
            if let Some(last) = cols.last_mut() {
                *last += extra - given;
            }
        }
    } else if total_max > total_min {
        let free = i64::from(width - total_min);
        let range = i64::from(total_max - total_min);
        for i in 0..ncols {
            cols[i] += (i64::from(max[i] - min[i]) * free / range) as i32;
        }
    }
    let table_w = if ncols == 0 {
        width.min(available)
    } else {
        cols.iter().sum::<i32>() + spacing
    };
    // Auto margins centre the table in its containing block; so does a
    // centring parent (`<center>`, `align=center`), as in other browsers.
    let parent_centres = ctx
        .doc
        .parent(table)
        .and_then(|p| ctx.styles.get(p))
        .is_some_and(|p| p.text_align == TextAlign::Center);
    let edges = lb.padding.left + lb.padding.right + lb.border.left + lb.border.right;
    let auto = (
        style.margin[3] == Length::Auto,
        style.margin[1] == Length::Auto,
    );
    let left = if auto.1 && !auto.0 {
        lb.margin.left
    } else if auto.0 && !auto.1 {
        cb - table_w - edges - lb.margin.right
    } else if auto.0 || parent_centres {
        (cb - table_w - edges) / 2
    } else {
        lb.margin.left
    }
    .max(0);
    lb.content.x += left - lb.margin.left;
    lb.margin.left = left;
    lb.margin.right = cb - table_w - edges - left;
    lb.content.w = table_w;
    let (cx, cy) = (lb.content.x, lb.content.y);
    let mut y = cy;
    for cap in captions {
        let s = ctx
            .styles
            .get(cap)
            .copied()
            .unwrap_or(ComputedStyle::INITIAL);
        let s = ComputedStyle {
            display: Display::Block,
            ..s
        };
        let b = layout_block(
            ctx,
            Some(cap),
            s,
            BlockContent::Element(cap),
            cx,
            y,
            table_w,
            depth + 1,
        );
        let m = b.margin_box();
        y = m.y + m.h;
        lb.children.push(b);
    }
    y += sp;
    for row in &rows {
        let row_style = ctx
            .styles
            .get(row.node)
            .copied()
            .unwrap_or(ComputedStyle::INITIAL);
        let mut cells = Vec::new();
        let mut x = cx + sp;
        let mut col = 0;
        let mut height = match row_style.height {
            Length::Px(px) => px,
            _ => 0,
        };
        for &(cell, span) in &row.cells {
            if col >= ncols {
                break;
            }
            let span = span.min(ncols - col);
            let w = cols[col..col + span].iter().sum::<i32>() + sp * (span as i32 - 1);
            let s = cell_style(ctx, cell);
            let b = layout_block(
                ctx,
                Some(cell),
                s,
                BlockContent::Element(cell),
                x,
                y,
                w,
                depth + 2,
            );
            height = height.max(b.border_box().h);
            cells.push(b);
            x += w + sp;
            col += span;
        }
        // Cells stretch to the row; their content moves by vertical-align.
        for b in &mut cells {
            let extra = height - b.border_box().h;
            let dy = match b.style.vertical_align {
                VerticalAlign::Middle => extra / 2,
                VerticalAlign::Bottom => extra,
                VerticalAlign::Top | VerticalAlign::Baseline => 0,
            };
            translate_inside(b, 0, dy);
            b.content.h += extra;
        }
        lb.children.push(LayoutBox {
            node: Some(row.node),
            label: label(ctx.doc, row.node),
            style: ComputedStyle {
                display: Display::Block,
                margin: [Length::Px(0); 4],
                padding: [Length::Px(0); 4],
                border: ComputedStyle::INITIAL.border,
                ..row_style
            },
            content: Rect {
                x: cx,
                y,
                w: table_w,
                h: height,
            },
            padding: Edges::default(),
            border: Edges::default(),
            margin: Edges::default(),
            children: cells,
            lines: Vec::new(),
            marker: None,
        });
        y = (y + height + sp).min(MAX_HEIGHT);
    }
    y - cy
}

/// Collapses two adjacent vertical margins.
fn collapse(a: i32, b: i32) -> i32 {
    match (a >= 0, b >= 0) {
        (true, true) => a.max(b),
        (false, false) => a.min(b),
        _ => a + b,
    }
}

enum BlockContent<'a> {
    Element(NodeId),
    Inline(&'a [Inline]),
}

fn first_baseline(lb: &LayoutBox) -> Option<(i32, i32)> {
    if let Some(line) = lb.lines.first() {
        let f = line.fragments.first()?;
        return Some((f.rect.y + BASELINE * f.style.scale, f.style.scale));
    }
    lb.children.iter().find_map(first_baseline)
}

fn marker(ctx: &Ctx<'_>, lb: &LayoutBox) -> Marker {
    let scale = font_scale(lb.style.font_size);
    let (baseline, _) = first_baseline(lb).unwrap_or((lb.content.y + BASELINE * scale, scale));
    let ordinal = lb.node.and_then(|n| {
        let parent = ctx.doc.parent(n)?;
        if ctx.doc.element(parent)?.tag != "ol" {
            return None;
        }
        let index = ctx
            .doc
            .children(parent)
            .iter()
            .filter(|&&c| {
                ctx.styles
                    .get(c)
                    .is_some_and(|s| s.display == Display::ListItem)
            })
            .position(|&c| c == n)?;
        Some(index + 1)
    });
    let style = TextStyle {
        color: lb.style.color,
        scale,
        bold: lb.style.bold,
        underline: false,
        background: Color::TRANSPARENT,
        link: None,
    };
    match ordinal {
        Some(n) => {
            let text = format!("{n}.");
            let w = text_width(&text, scale);
            Marker::Text(TextFragment {
                rect: Rect {
                    x: lb.border_box().x - w - ADVANCE * scale,
                    y: baseline - BASELINE * scale,
                    w,
                    h: LINE * scale,
                },
                text,
                style,
                image: None,
            })
        }
        None => {
            let size = 2 * scale;
            Marker::Square {
                rect: Rect {
                    x: lb.border_box().x - 3 * ADVANCE * scale / 2,
                    y: baseline - 4 * scale,
                    w: size,
                    h: size,
                },
                color: lb.style.color,
            }
        }
    }
}

/// Lays out the document's root element in a `width`×`height` viewport.
pub fn layout(doc: &Document, styles: &StyleMap, width: i32, height: i32) -> Layout {
    layout_with_images(doc, styles, width, height, &no_images)
}

/// Like [`layout`], with the natural sizes of the loaded `<img>` elements
/// (the others are laid out as their `alt` text by the caller's DOM).
pub fn layout_with_images(
    doc: &Document,
    styles: &StyleMap,
    width: i32,
    height: i32,
    images: ImageSizes<'_>,
) -> Layout {
    let width = width.max(1);
    let ctx = Ctx {
        doc,
        styles,
        images,
    };
    let root = doc
        .children(Document::ROOT)
        .iter()
        .copied()
        .find(|&n| doc.element(n).is_some())
        .and_then(|html| {
            let style = *styles.get(html)?;
            if style.display == Display::None {
                return None;
            }
            let style = ComputedStyle {
                display: Display::Block,
                ..style
            };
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
    let doc_height = root.as_ref().map_or(0, |r| {
        let m = r.margin_box();
        m.y + m.h
    });
    Layout {
        viewport: (width, height),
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
            Marker::Square { rect, .. } => {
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
mod tests {
    use super::*;
    use iron_css::{USER_AGENT_CSS, cascade, collect_author_css, parse_stylesheet};

    fn run(html: &str, width: i32) -> Layout {
        let doc = iron_html_like(html);
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet(&collect_author_css(&doc));
        let styles = cascade(&doc, &ua, &[author]);
        layout(&doc, &styles, width, 100)
    }

    /// Tiny builder so the layout tests do not depend on the HTML crate:
    /// `tag[.class]{children}` is overkill; we construct trees directly.
    fn iron_html_like(html: &str) -> Document {
        // Accepts a restricted syntax: `<tag style="...">text</tag>` sequences
        // nested properly, enough for unit tests.
        let mut doc = Document::new();
        let mut stack = alloc::vec![Document::ROOT];
        let mut rest = html;
        while !rest.is_empty() {
            if let Some(r) = rest.strip_prefix("</") {
                let end = r.find('>').unwrap();
                stack.pop();
                rest = &r[end + 1..];
            } else if let Some(r) = rest.strip_prefix('<') {
                let end = r.find('>').unwrap();
                let inner = &r[..end];
                let (tag, attrs) = inner.split_once(' ').unwrap_or((inner, ""));
                // Attributes: `name="value"` pairs separated by spaces.
                let mut attributes = Vec::new();
                let mut a = attrs.trim();
                while let Some((name, r)) = a.split_once("=\"") {
                    let (value, r) = r.split_once('"').unwrap();
                    attributes.push(iron_dom::Attribute {
                        name: name.trim().into(),
                        value: value.into(),
                    });
                    a = r.trim();
                }
                let id = doc.append_element(*stack.last().unwrap(), tag, attributes);
                if tag != "br" {
                    stack.push(id);
                }
                rest = &r[end + 1..];
            } else {
                let end = rest.find('<').unwrap_or(rest.len());
                doc.append_text(*stack.last().unwrap(), &rest[..end]);
                rest = &rest[end..];
            }
        }
        doc
    }

    fn table_of(l: &Layout) -> &LayoutBox {
        &body(l).children[0]
    }

    fn run_images(html: &str, width: i32) -> Layout {
        let doc = iron_html_like(html);
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet(&collect_author_css(&doc));
        let styles = cascade(&doc, &ua, &[author]);
        // Every <img> is a loaded 100x50 picture.
        layout_with_images(&doc, &styles, width, 100, &|_| Some((100, 50)))
    }

    fn images_of(b: &LayoutBox, out: &mut Vec<Rect>) {
        for line in &b.lines {
            out.extend(
                line.fragments
                    .iter()
                    .filter(|f| f.image.is_some())
                    .map(|f| f.rect),
            );
        }
        for c in &b.children {
            images_of(c, out);
        }
    }

    #[test]
    fn images_are_sized_and_sit_on_the_baseline() {
        let l = run_images(
            "<html><body><p>ab<img></img>cd<img width=\"40\"></img></p></body></html>",
            800,
        );
        let mut rects = Vec::new();
        images_of(l.root.as_ref().unwrap(), &mut rects);
        assert_eq!(rects.len(), 2);
        // Natural size, then 40 wide keeping the 2:1 ratio.
        assert_eq!((rects[0].w, rects[0].h), (100, 50));
        assert_eq!((rects[1].w, rects[1].h), (40, 20));
        // Bottoms on the same baseline; the line is as tall as the image
        // plus the text descent.
        assert_eq!(rects[0].y + 50, rects[1].y + 20);
        // Too wide for the line: shrinks to fit.
        let l = run_images(
            "<html><body><p><img width=\"2000\"></img></p></body></html>",
            600,
        );
        let mut rects = Vec::new();
        images_of(l.root.as_ref().unwrap(), &mut rects);
        assert_eq!(rects[0].w, 600 - 16);
        assert_eq!(rects[0].h, (600 - 16) / 2);
    }

    #[test]
    fn table_shrinks_to_its_columns() {
        let l = run(
            "<html><body><table><tr><td>aa</td><td>bbbb</td></tr></table></body></html>",
            800,
        );
        let t = table_of(&l);
        // Columns 2+24 and 2+48 (padding 1px), border-spacing 2px.
        assert_eq!(t.content.w, 26 + 50 + 3 * 2);
        assert_eq!(t.content.h, 2 + 22 + 2);
        let row = &t.children[0];
        assert_eq!(row.children.len(), 2);
        assert_eq!(
            row.children[0].border_box(),
            Rect {
                x: 10,
                y: 10,
                w: 26,
                h: 22
            }
        );
        assert_eq!(row.children[1].border_box().x, 10 + 26 + 2);
        assert_eq!(row.children[1].lines[0].fragments[0].text, "bbbb");
    }

    #[test]
    fn narrow_table_wraps_and_centres_cells_vertically() {
        let l = run(
            "<html><body><table><tr><td>aa bb</td><td>cccc</td></tr></table></body></html>",
            116,
        );
        let t = table_of(&l);
        let row = &t.children[0];
        // min 26/50, max 62/50: the 18px left over go to the first column.
        assert_eq!(row.children[0].border_box().w, 44);
        assert_eq!(row.children[1].border_box().w, 50);
        assert_eq!(row.children[0].lines.len(), 2);
        assert_eq!(row.content.h, 42);
        // The one-line cell is stretched and its text moved to the middle.
        let c = &row.children[1];
        assert_eq!(c.border_box().h, 42);
        assert_eq!(c.lines[0].rect.y, row.content.y + 1 + 10);
    }

    #[test]
    fn colspan_widens_the_spanned_columns() {
        let l = run(
            "<html><body><table><tr><td colspan=\"2\">wide wide wide</td></tr>\
             <tr><td>a</td><td>b</td></tr></table></body></html>",
            800,
        );
        let t = table_of(&l);
        assert_eq!(t.children[0].children[0].border_box().w, 170);
        assert_eq!(t.children[1].children[0].border_box().w, 84);
        assert_eq!(t.children[1].children[1].border_box().x, 10 + 84 + 2);
        assert_eq!(t.content.w, 84 + 84 + 3 * 2);
    }

    #[test]
    fn explicit_width_table_in_centred_parent_is_centred() {
        let l = run(
            "<html><body><center><table style=\"width: 50%\"><tr><td>x</td></tr></table></center></body></html>",
            216,
        );
        let t = &body(&l).children[0].children[0];
        assert_eq!(t.content.w, 100);
        assert_eq!(t.content.x, 8 + 50);
    }

    #[test]
    fn positioned_boxes_are_left_out_and_hidden_overflow_is_dropped() {
        let l = run(
            "<html><body><div style=\"position: absolute\">menu</div>\
             <p style=\"margin: 0\">a<span style=\"position: fixed\">X</span>b</p>\
             <div style=\"height: 20px; overflow: hidden\"><p style=\"margin: 0\">uno</p>\
             <p style=\"margin: 0\">dos</p></div></body></html>",
            400,
        );
        let b = body(&l);
        assert_eq!(b.children.len(), 2);
        assert_eq!(b.children[0].lines[0].fragments[0].text, "ab");
        let clipped = &b.children[1];
        assert_eq!(clipped.content.h, 20);
        assert_eq!(clipped.children.len(), 1);
    }

    fn body(l: &Layout) -> &LayoutBox {
        &l.root.as_ref().unwrap().children[0]
    }

    #[test]
    fn font_metrics() {
        assert_eq!(font_scale(16), 2);
        assert_eq!(font_scale(32), 4);
        assert_eq!(font_scale(11), 1);
        assert_eq!(font_scale(1), 1);
        assert_eq!(text_width("abc", 2), 36);
    }

    #[test]
    fn block_box_model_and_auto_margins() {
        let l = run(
            "<html><body><div style=\"width: 100px; margin: 10px auto; padding: 5px; border: 2px solid red\">x</div></body></html>",
            400,
        );
        let b = body(&l);
        assert_eq!(
            b.content,
            Rect {
                x: 8,
                y: 8,
                w: 384,
                h: 54
            }
        );
        let div = &b.children[0];
        assert_eq!(div.content.w, 100);
        // (384 - 100 - 14) / 2 = 135 on each side.
        assert_eq!(div.margin.left, 135);
        assert_eq!(
            div.border_box(),
            Rect {
                x: 143,
                y: 18,
                w: 114,
                h: 34
            }
        );
        assert_eq!(
            div.lines[0].fragments[0].rect,
            Rect {
                x: 150,
                y: 25,
                w: 12,
                h: 20
            }
        );
    }

    #[test]
    fn sibling_margins_collapse() {
        let l = run(
            "<html><body style=\"margin: 0\"><p>a</p><p>b</p></body></html>",
            200,
        );
        let b = body(&l);
        assert_eq!(b.children[0].border_box().y, 16);
        // 16 + 20 (line) + max(16, 16) = 52.
        assert_eq!(b.children[1].border_box().y, 52);
        assert_eq!(b.content.h, 88);
    }

    #[test]
    fn inline_text_wraps_and_merges_styles() {
        let l = run(
            "<html><body style=\"margin: 0\"><div>aa bb <b>cc</b> dd   ee</div></body></html>",
            100,
        );
        let div = &body(&l).children[0];
        let lines: Vec<Vec<&str>> = div
            .lines
            .iter()
            .map(|line| line.fragments.iter().map(|f| f.text.as_str()).collect())
            .collect();
        // 100px = 8 characters at scale 2: "aa bb cc" fits exactly (96px).
        assert_eq!(lines, [alloc::vec!["aa bb", "cc"], alloc::vec!["dd ee"]]);
        assert!(div.lines[0].fragments[1].style.bold);
        assert_eq!(div.lines[0].fragments[1].rect.x, 72);
        assert_eq!(div.lines[1].rect.y, 20);
    }

    #[test]
    fn mixed_content_gets_anonymous_blocks_and_breaks() {
        let l = run(
            "<html><body style=\"margin: 0\">top<div>mid</div>a<br>b<span style=\"display: none\">x</span></body></html>",
            300,
        );
        let b = body(&l);
        assert_eq!(b.children.len(), 3);
        assert!(b.children[0].node.is_none());
        assert_eq!(b.children[2].lines.len(), 2);
        assert_eq!(b.children[2].lines[1].fragments[0].text, "b");
    }

    #[test]
    fn text_align_and_baselines() {
        let l = run(
            "<html><body style=\"margin: 0\"><div style=\"text-align: center\">ab<span style=\"font-size: 32px\">C</span></div><div style=\"text-align: right\">r</div></body></html>",
            200,
        );
        let b = body(&l);
        let line = &b.children[0].lines[0];
        assert_eq!(line.rect.h, 40);
        let (small, big) = (&line.fragments[0], &line.fragments[1]);
        assert_eq!(small.rect.y + BASELINE * 2, big.rect.y + BASELINE * 4);
        // used width 24 + 24 = 48 → shift (200 - 48) / 2 = 76.
        assert_eq!(small.rect.x, 76);
        assert_eq!(b.children[1].lines[0].fragments[0].rect.x, 188);
    }

    #[test]
    fn pre_preserves_spaces_and_newlines() {
        let l = run(
            "<html><body style=\"margin: 0\"><pre>a  b\nc</pre></body></html>",
            50,
        );
        let pre = &body(&l).children[0];
        assert_eq!(pre.lines.len(), 2);
        assert_eq!(pre.lines[0].fragments[0].text, "a  b");
    }

    #[test]
    fn list_markers() {
        let l = run(
            "<html><body><ol><li>a</li><li>b</li></ol><ul><li>c</li></ul></body></html>",
            300,
        );
        let b = body(&l);
        match &b.children[0].children[1].marker {
            Some(Marker::Text(f)) => assert_eq!(f.text, "2."),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            b.children[1].children[0].marker,
            Some(Marker::Square { .. })
        ));
    }

    #[test]
    fn display_none_root_and_dump() {
        let l = run("<html style=\"display: none\"></html>", 10);
        assert!(l.root.is_none());
        assert_eq!(l.dump(), "layout viewport=10x100 document-height=100\n");
    }
}
