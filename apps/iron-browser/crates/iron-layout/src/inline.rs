//! Inline layout: line building, text styles and inline images.

use super::*;

// ---------------------------------------------------------------------------
// Inline layout
// ---------------------------------------------------------------------------

pub(super) struct LineBuilder {
    width: i32,
    align: TextAlign,
    lines: Vec<LineBox>,
    fragments: Vec<TextFragment>,
    x: i32,
    /// A collapsible space is waiting before the next word.
    pending_space: bool,
    /// Metrics for an empty line produced by `<br>`.
    empty: TextStyle,
    face: Face,
    /// Ascent of each inline-block placeholder, by box index.
    box_ascent: Vec<i32>,
    /// Floats to wrap around, relative to the content box.
    floats: Vec<(Rect, bool)>,
    /// Top of the current line, and the room floats leave it.
    y: i32,
    lo: i32,
    hi: i32,
    /// Opening edges that go wherever the next word goes.
    lead: Vec<Edge>,
    /// The area covered by each positioned inline.
    anchors: Vec<(NodeId, Rect)>,
    /// Inline elements with top or bottom borders still open: where each
    /// starts on this line.
    ruled: Vec<(i32, Rules, TextStyle)>,
    /// Their finished pieces on this line.
    segments: Vec<(i32, i32, Rules, TextStyle)>,
}

type Rules = [(i32, Color); 2];

struct Edge {
    width: i32,
    anchor: Option<NodeId>,
    rules: Option<Rules>,
    style: TextStyle,
}

impl LineBuilder {
    fn new(width: i32, align: TextAlign, empty: TextStyle) -> Self {
        Self {
            width,
            align,
            lines: Vec::new(),
            fragments: Vec::new(),
            x: 0,
            pending_space: false,
            face: empty.face,
            empty,
            box_ascent: Vec::new(),
            floats: Vec::new(),
            y: 0,
            lo: 0,
            hi: width,
            lead: Vec::new(),
            anchors: Vec::new(),
            ruled: Vec::new(),
            segments: Vec::new(),
        }
    }

    fn start_line(&mut self) {
        let bottom = self.y + self.empty.line_height();
        let (mut lo, mut hi) = (0, self.width);
        for (f, right) in &self.floats {
            if f.y < bottom && f.y + f.h > self.y {
                if *right {
                    hi = hi.min(f.x);
                } else {
                    lo = lo.max(f.x + f.w);
                }
            }
        }
        (self.lo, self.hi, self.x) = (lo, hi.max(lo), lo);
    }

    /// Moves an empty line down until `w` fits beside the floats.
    fn make_room(&mut self, w: i32) {
        while self.fragments.is_empty()
            && self.x + w > self.hi
            && (self.lo > 0 || self.hi < self.width)
        {
            let next = self
                .floats
                .iter()
                .map(|(f, _)| f.y + f.h)
                .filter(|&b| b > self.y)
                .min();
            let Some(next) = next else { break };
            self.y = next;
            self.start_line();
        }
    }

    /// Puts a laid out float beside the current line, or hands it back.
    fn place_float(
        &mut self,
        mut bx: LayoutBox,
        origin: (i32, i32),
    ) -> Result<LayoutBox, LayoutBox> {
        let mb = bx.margin_box();
        self.make_room(mb.w);
        if !self.fragments.is_empty() && self.x + mb.w > self.hi {
            return Err(bx);
        }
        let right = bx.style.float == Some(TextAlign::Right);
        let x = if right {
            self.hi -= mb.w;
            self.hi
        } else {
            for f in &mut self.fragments {
                f.rect.x += mb.w;
            }
            self.lo += mb.w;
            self.x += mb.w;
            self.lo - mb.w
        };
        translate(&mut bx, origin.0 + x - mb.x, origin.1 + self.y - mb.y);
        let at = Rect { x, y: self.y, ..mb };
        self.floats.push((at, right));
        Ok(bx)
    }

    fn lead_width(&self) -> i32 {
        self.lead.iter().map(|e| e.width).sum()
    }

    fn put_edge(&mut self, width: i32, style: TextStyle) {
        if width < 0 {
            self.x += width;
        } else if width > 0 {
            self.fragments.push(TextFragment {
                rect: Rect {
                    x: self.x,
                    y: 0,
                    w: width,
                    h: style.line_height(),
                },
                text: String::new(),
                style,
                image: None,
                inline_box: None,
            });
            self.x += width;
        }
    }

    fn put_lead(&mut self) {
        for edge in core::mem::take(&mut self.lead) {
            if let Some(node) = edge.anchor {
                let h = edge.style.line_height();
                let at = Rect {
                    x: self.x,
                    y: self.y,
                    w: 0,
                    h,
                };
                self.anchors.push((node, at));
            }
            if let Some(rules) = edge.rules {
                self.ruled.push((self.x, rules, edge.style));
            }
            self.put_edge(edge.width, edge.style);
        }
    }

    fn close_edge(&mut self, edge: Edge) {
        self.put_lead();
        self.put_edge(edge.width, edge.style);
        if edge.rules.is_some()
            && let Some((start, rules, style)) = self.ruled.pop()
        {
            self.segments.push((start, self.x, rules, style));
        }
        if let Some(node) = edge.anchor
            && let Some((_, r)) = self.anchors.iter_mut().rev().find(|a| a.0 == node)
        {
            r.w = (self.x - r.x).max(0);
            r.h = self.y + edge.style.line_height() - r.y;
        }
    }

    fn finish_line(&mut self) {
        let fragments = core::mem::take(&mut self.fragments);
        let (ascent, descent) = if fragments.is_empty() {
            (self.empty.ascent(), self.empty.descent())
        } else {
            fragments.iter().fold((0, 0), |(a, d), f| {
                if let Some(i) = f.inline_box {
                    let up = self.box_ascent[i];
                    (a.max(up), d.max(f.rect.h - up))
                } else if f.image.is_some() {
                    // Images sit on the baseline.
                    (a.max(f.rect.h), d)
                } else {
                    (a.max(f.style.ascent()), d.max(f.style.descent()))
                }
            })
        };
        let used = fragments.last().map_or(0, |f| f.rect.x + f.rect.w);
        let shift = match self.align {
            TextAlign::Left => 0,
            TextAlign::Center => ((self.hi - used) / 2).max(0),
            TextAlign::Right => (self.hi - used).max(0),
        };
        let mut fragments = fragments;
        // Containing blocks of this line move with its text.
        for (_, r) in self.anchors.iter_mut().filter(|a| a.1.y == self.y) {
            r.x += shift;
        }
        for &(start, rules, style) in &self.ruled {
            self.segments.push((start, used, rules, style));
        }
        for f in &mut fragments {
            f.rect.x += shift;
            f.rect.y = if let Some(i) = f.inline_box {
                ascent - self.box_ascent[i]
            } else if f.image.is_some() {
                ascent - f.rect.h
            } else {
                ascent - f.style.ascent()
            };
        }
        // Borders go outside the text, so they do not cover it.
        for (start, end, rules, mut style) in core::mem::take(&mut self.segments) {
            let (up, down) = style.metrics();
            for ((h, color), y) in rules
                .into_iter()
                .zip([ascent - up - rules[0].0, ascent + down])
            {
                if h > 0 && end > start {
                    style.background = color;
                    fragments.push(TextFragment {
                        rect: Rect {
                            x: start + shift,
                            y,
                            w: end - start,
                            h,
                        },
                        text: String::new(),
                        style,
                        image: None,
                        inline_box: None,
                    });
                }
            }
        }
        self.lines.push(LineBox {
            rect: Rect {
                x: 0,
                y: self.y,
                w: self.width,
                h: ascent + descent,
            },
            fragments,
        });
        self.y += ascent + descent;
        self.start_line();
        for open in &mut self.ruled {
            open.0 = self.lo;
        }
        self.pending_space = false;
    }

    fn push_word(&mut self, word: &str, style: TextStyle) {
        let space = style.space();
        let w = style.width(word);
        let lead = self.lead_width();
        self.make_room(w + lead);
        let need_space = self.pending_space && !self.fragments.is_empty();
        if !self.fragments.is_empty() && self.x + if need_space { space } else { 0 } + w > self.hi {
            self.finish_line();
        }
        let need_space = self.pending_space && !self.fragments.is_empty();
        self.pending_space = false;
        let edged = !self.lead.is_empty();
        if edged {
            if need_space {
                self.x += space;
            }
            self.put_lead();
        } else if let Some(last) = self.fragments.last_mut()
            && !last.text.is_empty()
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
        if need_space && !edged {
            self.x += space;
        }
        self.fragments.push(TextFragment {
            rect: Rect {
                x: self.x,
                y: 0,
                w,
                h: style.line_height(),
            },
            text: String::from(word),
            style,
            image: None,
            inline_box: None,
        });
        self.x += w;
    }

    /// Places an image of `w`×`h` like a word.
    fn push_image(&mut self, node: NodeId, w: i32, h: i32, style: TextStyle) {
        self.put_lead();
        self.make_room(w);
        let space = style.space();
        let need_space = self.pending_space && !self.fragments.is_empty();
        if !self.fragments.is_empty() && self.x + if need_space { space } else { 0 } + w > self.hi {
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
            inline_box: None,
        });
        self.x += w;
    }

    /// Places an inline-block whose margin box is `w`×`h`, with its
    /// baseline `ascent` below the top, like a word.
    fn push_box(&mut self, index: usize, w: i32, h: i32, ascent: i32, style: TextStyle) {
        self.put_lead();
        self.make_room(w);
        let space = style.space();
        let need_space = self.pending_space && !self.fragments.is_empty();
        if !self.fragments.is_empty() && self.x + if need_space { space } else { 0 } + w > self.hi {
            self.finish_line();
        }
        if self.pending_space && !self.fragments.is_empty() {
            self.x += space;
        }
        self.pending_space = false;
        if self.box_ascent.len() <= index {
            self.box_ascent.resize(index + 1, 0);
        }
        self.box_ascent[index] = ascent;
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
                background: Color::TRANSPARENT,
                ..style
            },
            image: None,
            inline_box: Some(index),
        });
        self.x += w;
    }

    fn push_text(&mut self, text: &str, style: &ComputedStyle, paint: InlinePaint) {
        let ts = text_style(style, paint, self.face);
        if style.white_space == WhiteSpace::Pre {
            let mut first = true;
            for segment in text.split('\n') {
                if !first {
                    self.empty = ts;
                    self.finish_line();
                }
                first = false;
                let expanded = segment.replace('\t', "    ").replace('\r', "");
                if !expanded.is_empty() {
                    // Preserved spaces are part of the word: no wrapping in `pre`.
                    self.pending_space = false;
                    let saved = self.hi;
                    self.hi = i32::MAX;
                    self.push_word(&expanded, ts);
                    self.hi = saved;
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

pub(super) fn text_style(style: &ComputedStyle, paint: InlinePaint, face: Face) -> TextStyle {
    TextStyle {
        color: style.color,
        scale: font_scale(style.font_size),
        px: style.font_size,
        face,
        bold: style.bold,
        underline: style.underline,
        object_fit: style.object_fit,
        object_position: style.object_position,
        background: paint.background,
        line_height: match style.line_height {
            Length::Px(px) => px,
            _ => 0,
        },
        link: paint.link,
        owner: paint.owner,
    }
}

/// Used size of an image: CSS `width`/`height` (keeping the aspect ratio
/// when only one is given), else its natural size; wider than the line
/// it shrinks to fit (as `max-width: 100%`, which most sites set).
pub(super) fn image_size(natural: (i32, i32), style: &ComputedStyle, line: i32) -> (i32, i32) {
    let (nw, nh) = (natural.0.max(1), natural.1.max(1));
    let content = |l: Length, axis| {
        l.resolve(line)
            .map(|v| (v - outset(&style, axis, line)).max(0))
    };
    let (w, h) = match (content(style.width, 0), content(style.height, 1)) {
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

/// Lines, their height, inline-block boxes, positioned inlines, floats.
type Inlined = (
    Vec<LineBox>,
    i32,
    Vec<LayoutBox>,
    Vec<(NodeId, Rect)>,
    Vec<LayoutBox>,
);

pub(super) fn layout_inline(
    ctx: &Ctx<'_>,
    items: &[Inline],
    style: &ComputedStyle,
    origin: (i32, i32),
    width: i32,
    depth: usize,
) -> Inlined {
    let face = ctx.face;
    let mut boxes = Vec::new();
    let mut b = LineBuilder::new(
        width,
        style.text_align,
        text_style(style, InlinePaint::NONE, face),
    );
    b.floats = ctx
        .floats
        .borrow()
        .iter()
        .map(|&(f, right)| {
            let moved = Rect {
                x: f.x - origin.0,
                y: f.y - origin.1,
                ..f
            };
            (moved, right)
        })
        .collect();
    b.start_line();
    let (mut floats, mut waiting) = (Vec::new(), Vec::new());
    for item in items {
        for bx in core::mem::take(&mut waiting) {
            match b.place_float(bx, origin) {
                Ok(bx) => floats.push(bx),
                Err(bx) => waiting.push(bx),
            }
        }
        match item {
            Inline::Text { text, style, paint } => b.push_text(text, style, *paint),
            Inline::Image {
                node,
                natural,
                style,
                paint,
            } => {
                let (w, h) = image_size(*natural, style, width);
                b.push_image(*node, w, h, text_style(style, *paint, face));
            }
            Inline::Atomic { node, style } => {
                if depth >= MAX_BLOCK_DEPTH {
                    continue;
                }
                let bx = inline_block(ctx, *node, style.clone(), width, depth);
                let mb = bx.margin_box();
                // Baseline: its first line's, else the bottom margin edge.
                let ascent = first_baseline(&bx).map_or(mb.h, |(y, _)| y - mb.y);
                let ts = text_style(style, InlinePaint::NONE, face);
                b.push_box(boxes.len(), mb.w, mb.h, ascent.clamp(0, mb.h.max(0)), ts);
                boxes.push(bx);
            }
            Inline::Box { style, items } => {
                if depth >= MAX_BLOCK_DEPTH {
                    continue;
                }
                let margin = resolve4(style.margin, width).map(|v| v.unwrap_or(0));
                let mut st = restyle(style, |new| {
                    new.margin = margin.map(Length::Px);
                });
                if style.width.resolve(width).is_none() {
                    let content = BlockContent::Inline(items);
                    let (_, max) = content_widths(ctx, None, st.clone(), content, depth + 1);
                    let (eh, _) = edges_of(style, width);
                    let room = (width - margin[1] - margin[3] - eh).max(0);
                    let w = (max - eh).clamp(0, room);
                    Rc::make_mut(&mut st).width = Length::Px(w + outset(style, 0, width));
                }
                let content = BlockContent::Inline(items);
                let bx = layout_block(ctx, None, st, content, 0, 0, width, depth + 1);
                let mb = bx.margin_box();
                let ascent = first_baseline(&bx).map_or(mb.h, |(y, _)| y - mb.y);
                let ts = text_style(style, InlinePaint::NONE, face);
                b.push_box(boxes.len(), mb.w, mb.h, ascent.clamp(0, mb.h.max(0)), ts);
                boxes.push(bx);
            }
            Inline::Space {
                width,
                fill,
                open,
                anchor,
                rules,
                style,
                paint,
            } => {
                let mut ts = text_style(style, *paint, face);
                ts.background = *fill;
                let edge = Edge {
                    width: *width,
                    anchor: *anchor,
                    rules: *rules,
                    style: ts,
                };
                if *open {
                    b.lead.push(edge);
                } else {
                    b.close_edge(edge);
                }
            }
            Inline::Float(node, d) => {
                if depth >= MAX_BLOCK_DEPTH {
                    continue;
                }
                let one = [Child::Block(*node, *d)];
                let (laid, _) = layout_floats(ctx, &one, origin.0, origin.1, width);
                for bx in laid {
                    match b.place_float(bx, origin) {
                        Ok(bx) => floats.push(bx),
                        Err(bx) => waiting.push(bx),
                    }
                }
            }
            Inline::Break(s) => {
                b.empty = text_style(s, InlinePaint::NONE, face);
                b.finish_line();
            }
        }
    }
    b.put_lead();
    if !b.fragments.is_empty() {
        b.finish_line();
    }
    for bx in waiting {
        // The last line is closed, so there is nothing left to share it with.
        if let Ok(bx) = b.place_float(bx, origin) {
            floats.push(bx);
        }
    }
    (b.lines, b.y, boxes, b.anchors, floats)
}

/// Lays out an `inline-block` at the origin, shrink-to-fit when its width
/// is `auto`.
fn inline_block(ctx: &Ctx<'_>, node: NodeId, style: Style, line: i32, depth: usize) -> LayoutBox {
    let m = resolve4(style.margin, line).map(|v| v.unwrap_or(0));
    let mut st = restyle(&style, |new| {
        new.display = Display::Block;
        new.margin = m.map(Length::Px);
    });
    // A text field (`<input size>`, `<textarea cols>`) is as wide as its
    // character count, like the replaced element it stands for.
    let field = ctx
        .doc
        .element(node)
        .filter(|e| e.tag == "iron-field")
        .map(|e| {
            e.attr("size")
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(20)
        });
    if let (Some(chars), None) = (field, style.width.resolve(line)) {
        let (eh, _) = edges_of(&style, line);
        let w = chars.clamp(1, 200) * style.font_size * 55 / 100;
        let w = w.min((line - m[1] - m[3] - eh).max(0));
        Rc::make_mut(&mut st).width = Length::Px(w + outset(&st, 0, line));
    } else if style.width.resolve(line).is_none() {
        let (eh, _) = edges_of(&style, line);
        let (min, max) = content_widths(
            ctx,
            Some(node),
            st.clone(),
            BlockContent::Element(node),
            depth + 1,
        );
        let avail = (line - m[1] - m[3]).max(min);
        let w = (max.min(avail) - eh).max(0);
        Rc::make_mut(&mut st).width = Length::Px(w + outset(&st, 0, line));
    }
    let mut bx = layout_block(
        ctx,
        Some(node),
        st,
        BlockContent::Element(node),
        0,
        0,
        line,
        depth + 1,
    );
    // Form widgets centre their text vertically, like browsers do.
    if field.is_some()
        || ctx
            .doc
            .element(node)
            .is_some_and(|e| e.tag == "iron-button")
    {
        let used: i32 = bx.lines.iter().map(|l| l.rect.h).sum();
        let shift = (bx.content.h - used) / 2;
        if shift > 0 {
            translate_inside(&mut bx, 0, shift);
        }
    }
    bx
}
