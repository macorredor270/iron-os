//! Inline layout: line building, text styles and inline images.

use super::*;

// ---------------------------------------------------------------------------
// Inline layout
// ---------------------------------------------------------------------------

pub(super) struct LineBuilder<'a> {
    width: i32,
    align: TextAlign,
    lines: Vec<LineBox>,
    fragments: Vec<TextFragment>,
    x: i32,
    /// A collapsible space is waiting before the next word.
    pending_space: bool,
    /// Its width: that of the font it is written in, not of the next word.
    gap: i32,
    /// Metrics for an empty line produced by `<br>`.
    empty: TextStyle,
    /// Unseen text is on the line, which still has the block's height.
    strut: bool,
    /// The text before this point does not wrap, nor does a break fit here.
    joined: bool,
    fonts: Fonts<'a>,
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
    /// `x` and line top of each [`Inline::Static`] met.
    statics: Vec<((NodeId, Option<bool>), i32, i32)>,
    /// Block-level ones written after words: they go under that line.
    under: Vec<((NodeId, Option<bool>), usize)>,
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

impl<'a> LineBuilder<'a> {
    fn new(width: i32, align: TextAlign, empty: TextStyle, fonts: Fonts<'a>) -> Self {
        Self {
            width,
            align,
            lines: Vec::new(),
            fragments: Vec::new(),
            x: 0,
            pending_space: false,
            gap: 0,
            strut: false,
            joined: false,
            fonts,
            empty,
            box_ascent: Vec::new(),
            floats: Vec::new(),
            y: 0,
            lo: 0,
            hi: width,
            lead: Vec::new(),
            statics: Vec::new(),
            under: Vec::new(),
            anchors: Vec::new(),
            ruled: Vec::new(),
            segments: Vec::new(),
        }
    }

    fn start_line(&mut self) {
        self.fit_floats();
        self.x = self.lo;
    }

    /// Takes the room the floats leave the current line, moving its text along.
    fn fit_floats(&mut self) {
        let h = self.empty.line_height();
        let (lo, hi, _) = band(&self.floats, (0, self.width), self.y, h);
        for f in &mut self.fragments {
            f.rect.x += lo - self.lo;
        }
        self.x += lo - self.lo;
        (self.lo, self.hi) = (lo, hi.max(lo));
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
    #[allow(clippy::result_large_err)] // `Err` is the same box, not an error.
    fn place_float(
        &mut self,
        mut bx: LayoutBox,
        origin: (i32, i32),
    ) -> Result<LayoutBox, LayoutBox> {
        let mb = bx.margin_box();
        let style = &bx.style;
        let (right, clear) = (style.float == Some(TextAlign::Right), style.clear);
        // Beside text already on the line, or else below it.
        let lower = self.floats.iter().map(|f| f.0.y).max() > Some(self.y)
            || floats_bottom(&self.floats, clear) > Some(self.y);
        if !self.fragments.is_empty() && (lower || self.x + mb.w > self.hi) {
            return Err(bx);
        }
        let size = (mb.w, mb.h);
        let range = (0, self.width);
        let at = place_beside(&mut self.floats, range, self.y, size, right, clear);
        translate(&mut bx, origin.0 + at.x - mb.x, origin.1 + at.y - mb.y);
        relative(&mut bx, self.width);
        self.fit_floats();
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
                self.ruled.push((self.x, rules, edge.style.clone()));
            }
            self.put_edge(edge.width, edge.style);
        }
    }

    fn close_edge(&mut self, edge: Edge) {
        self.put_lead();
        let height = edge.style.line_height();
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
            r.h = self.y + height - r.y;
        }
    }

    fn finish_line(&mut self) {
        let fragments = core::mem::take(&mut self.fragments);
        self.strut = false;
        // A box sits on the baseline, or its middle a quarter of the font
        // size (half an x-height) above it.
        let lift = self.empty.px / 4;
        let rise = |f: &TextFragment, on_baseline: i32| match f.style.middle {
            true => f.rect.h / 2 + lift,
            false => on_baseline,
        };
        let (ascent, descent) = if fragments.is_empty() {
            (self.empty.ascent(), self.empty.descent())
        } else {
            fragments.iter().fold((0, 0), |(a, d), f| {
                if let Some(i) = f.inline_box {
                    let up = rise(f, self.box_ascent[i]);
                    (a.max(up), d.max(f.rect.h - up))
                } else if f.image.is_some() {
                    let up = rise(f, f.rect.h);
                    (a.max(up), d.max(f.rect.h - up))
                } else {
                    (a.max(f.style.ascent()), d.max(f.style.descent()))
                }
            })
        };
        // A line holding a box is never shorter than the block's own text.
        let (ascent, descent) = if fragments.iter().any(|f| f.inline_box.is_some()) {
            let strut = (self.empty.ascent(), self.empty.descent());
            (ascent.max(strut.0), descent.max(strut.1))
        } else {
            (ascent, descent)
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
        for (_, x, _) in self.statics.iter_mut().filter(|s| s.2 == self.y) {
            *x += shift;
        }
        for (start, rules, style) in &self.ruled {
            self.segments.push((*start, used, *rules, style.clone()));
        }
        for f in &mut fragments {
            f.rect.x += shift;
            f.rect.y = if let Some(i) = f.inline_box {
                ascent - rise(f, self.box_ascent[i])
            } else if f.image.is_some() {
                ascent - rise(f, f.rect.h)
            } else {
                ascent - f.style.ascent()
            };
            f.rect.x += f.style.shift[0];
            f.rect.y += f.style.shift[1];
        }
        // Borders go outside the text, so they do not cover it.
        for (start, end, rules, mut style) in core::mem::take(&mut self.segments) {
            let (up, down) = style.metrics();
            style.line_height = None;
            for ((h, color), y) in rules
                .into_iter()
                .zip([ascent - up - rules[0].0, ascent + down])
            {
                if h > 0 && end > start {
                    style.background = color;
                    fragments.push(TextFragment {
                        rect: Rect {
                            x: start + shift + style.shift[0],
                            y: y + style.shift[1],
                            w: end - start,
                            h,
                        },
                        text: String::new(),
                        style: style.clone(),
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

    /// Runs `put` without breaking the line if neither the text before it nor
    /// its own (`wraps`) allows a break.
    fn unbroken(&mut self, wraps: bool, put: impl FnOnce(&mut Self)) {
        let held = (!wraps && self.joined).then(|| core::mem::replace(&mut self.hi, i32::MAX / 2));
        put(self);
        if let Some(hi) = held {
            self.hi = hi;
        }
        self.joined = !wraps;
    }

    fn push_word(&mut self, word: &str, style: &TextStyle) {
        let space = self.gap;
        let w = style.width(word);
        let lead = self.lead_width();
        self.make_room(w + lead);
        let need_space = self.pending_space && !self.fragments.is_empty();
        // A closing mark stays with the word before it.
        let glued = !self.pending_space
            && word
                .chars()
                .all(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']'))
            && self.fragments.last().is_some_and(|f| !f.text.is_empty());
        // A run is painted as one string, so it is measured as one: rounding
        // word by word would eat the space before the next run.
        let mut joined = self
            .fragments
            .last()
            .filter(|f| self.lead.is_empty() && !f.text.is_empty())
            .filter(|f| f.style == *style && f.image.is_none())
            .map(|f| {
                let mut text = f.text.clone();
                if need_space {
                    text.push(' ');
                }
                text.push_str(word);
                (style.width(&text), f.rect.w, text)
            });
        let step = match &joined {
            Some((all, before, _)) => all - before,
            None => w + if need_space { space } else { 0 },
        };
        if !self.fragments.is_empty() && !glued && self.x + step > self.hi {
            self.finish_line();
            joined = None;
        }
        let need_space = self.pending_space && !self.fragments.is_empty();
        self.pending_space = false;
        let edged = !self.lead.is_empty();
        if edged {
            if need_space {
                self.x += space;
            }
            self.put_lead();
        } else if let (Some((all, before, text)), Some(last)) = (joined, self.fragments.last_mut())
        {
            (last.text, last.rect.w) = (text, all);
            self.x += all - before;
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
            style: style.clone(),
            image: None,
            inline_box: None,
        });
        self.x += w;
    }

    /// A word in `small-caps`: its lower case letters as smaller capitals,
    /// never broken between the two sizes.
    // shortcut: the line breaks by the first run's width; synthesized from
    // the capitals, not the font's own small ones.
    fn push_small_caps(&mut self, word: &str, style: &TextStyle) {
        let mut small = style.clone();
        small.px = (style.px * 4 / 5).max(1);
        let mut rest = word;
        let mut first = true;
        while let Some(c) = rest.chars().next() {
            let lower = c.is_lowercase();
            let end = rest.find(|c: char| c.is_lowercase() != lower);
            let (run, tail) = rest.split_at(end.unwrap_or(rest.len()));
            let text = run.to_uppercase();
            let ts = if lower { &small } else { style };
            if first {
                self.push_breakable(&text, ts);
                self.joined = true;
            } else {
                self.unbroken(false, |line| line.push_word(&text, ts));
            }
            (first, rest) = (false, tail);
        }
        self.joined = false;
    }

    /// Puts what fits of a word that has soft hyphens, ending those lines
    /// with a hyphen, and returns what is left for the next one.
    fn hyphenate<'w>(&mut self, mut word: &'w str, style: &TextStyle) -> &'w str {
        const SOFT: char = '\u{ad}';
        let plain = |w: &str| w.chars().filter(|&c| c != SOFT).collect::<String>();
        while word.contains(SOFT) {
            let space = match self.pending_space && !self.fragments.is_empty() {
                true => self.gap,
                false => 0,
            };
            let room = self.hi - self.x - space;
            if style.width(&plain(word)) <= room {
                break;
            }
            let cut = word
                .rmatch_indices(SOFT)
                .find(|&(i, _)| i > 0 && style.width(&(plain(&word[..i]) + "-")) <= room);
            if let Some((i, _)) = cut {
                self.push_word(&(plain(&word[..i]) + "-"), style);
                word = &word[i + SOFT.len_utf8()..];
            } else if self.fragments.is_empty() {
                // Not even the first syllable fits a whole line.
                break;
            }
            self.finish_line();
        }
        word
    }

    /// A word wider than the line, cut into pieces that fit when
    /// `overflow-wrap` or `word-break` allows it.
    fn push_breakable(&mut self, word: &str, style: &TextStyle) {
        let room = self.hi - self.lo;
        // Measuring min-content lays out in a line of no width, where only
        // `anywhere` may break.
        let allowed = match style.extras.wrap.max(style.extras.word_break) {
            0 => false,
            1 => room > 1,
            _ => true,
        };
        if !allowed || style.width(word) <= room {
            return self.push_word(word, style);
        }
        let (mut start, mut used) = (0, 0);
        for (i, c) in word.char_indices() {
            let w = style.width(c.encode_utf8(&mut [0; 4]));
            if i > start && used + w > room {
                self.push_word(&word[start..i], style);
                self.finish_line();
                (start, used) = (i, 0);
            }
            used += w;
        }
        self.push_word(&word[start..], style);
    }

    /// Places an image of `w`×`h` like a word.
    fn push_image(&mut self, node: NodeId, w: i32, h: i32, style: TextStyle) {
        self.put_lead();
        self.make_room(w);
        let space = self.gap;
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
                strike: false,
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
        let space = self.gap;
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
                strike: false,
                background: Color::TRANSPARENT,
                ..style
            },
            image: None,
            inline_box: Some(index),
        });
        self.x += w;
    }

    fn push_text(&mut self, text: &str, style: &ComputedStyle, paint: InlinePaint) {
        let ts = text_style(style, paint, self.fonts);
        let space = style.white_space;
        let cased = transform(text, style.text_transform);
        let text = cased.as_deref().unwrap_or(text);
        let text = icon(text, style).unwrap_or(text);
        if !space.keeps_breaks() {
            return self.push_words(text, &ts, space.wraps());
        }
        for (index, segment) in text.split('\n').enumerate() {
            if index > 0 {
                self.empty = ts.clone();
                self.finish_line();
                self.joined = false;
            }
            if space.collapses() {
                self.push_words(segment, &ts, true);
                continue;
            }
            let kept = segment.replace('\t', "    ").replace('\r', "");
            if kept.is_empty() {
                continue;
            }
            // Preserved spaces are part of the words.
            self.pending_space = false;
            if !space.wraps() {
                self.joined = true;
                self.unbroken(false, |line| line.push_word(&kept, &ts));
                continue;
            }
            for word in kept.split_inclusive(' ') {
                self.push_word(word, &ts);
            }
            self.joined = false;
        }
    }

    /// Notes a space before the next word; of several the first one counts.
    fn wait_space(&mut self, ts: &TextStyle) {
        if !self.pending_space {
            (self.pending_space, self.gap) = (true, ts.space());
        }
    }

    /// Text whose runs of white space count as one space.
    fn push_words(&mut self, text: &str, ts: &TextStyle, wraps: bool) {
        let blank = |c: char| c.is_ascii_whitespace();
        let shown = |c: char| match c {
            '\u{a0}' | '\u{202f}' => Some(' '),
            // Soft hyphens and joiners have no width.
            '\u{ad}' | '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}' => None,
            c => Some(c),
        };
        if text.starts_with(blank) {
            self.wait_space(ts);
        }
        let words = text.split(blank).filter(|w| !w.is_empty());
        if wraps {
            for (index, word) in words.enumerate() {
                if index > 0 {
                    self.wait_space(ts);
                }
                for part in word.split('\u{200b}') {
                    let rest = self.hyphenate(part, ts);
                    let part: String = rest.chars().filter_map(shown).collect();
                    if !part.is_empty() {
                        match ts.extras.small_caps {
                            true => self.push_small_caps(&part, ts),
                            false => self.push_breakable(&part, ts),
                        }
                        self.joined = false;
                    }
                }
            }
        } else {
            let mut run = String::new();
            for word in words {
                if !run.is_empty() {
                    run.push(' ');
                }
                run.extend(word.chars().filter_map(shown));
            }
            if !run.is_empty() {
                self.unbroken(false, |line| line.push_word(&run, ts));
            }
        }
        if text.ends_with(blank) {
            self.wait_space(ts);
        }
    }
}

/// What stands for the name an icon font would turn into a drawing: a
/// character like it, or nothing, never the name itself.
// shortcut: only the common arrows and marks, until icon fonts are drawn.
fn icon(text: &str, style: &ComputedStyle) -> Option<&'static str> {
    let families = style.families.as_deref()?;
    let icons = |f: &String| f.starts_with("material icons") || f.starts_with("material symbols");
    let name = text.trim();
    let named = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    if !families.iter().any(icons) || name.is_empty() || !name.chars().all(named) {
        return None;
    }
    Some(match name {
        "arrow_drop_down" | "expand_more" | "keyboard_arrow_down" => "\u{25be}",
        "chevron_right" | "navigate_next" => "\u{203a}",
        "chevron_left" | "navigate_before" => "\u{2039}",
        "arrow_forward" => "\u{2192}",
        "arrow_back" => "\u{2190}",
        "open_in_new" | "launch" => "\u{2197}",
        "close" => "\u{d7}",
        "menu" => "\u{2261}",
        "check" => "\u{2713}",
        _ => "",
    })
}

/// `text` as `text-transform` shows it, if that changes it.
fn transform(text: &str, how: TextTransform) -> Option<String> {
    match how {
        TextTransform::None => None,
        TextTransform::Uppercase => Some(text.to_uppercase()),
        TextTransform::Lowercase => Some(text.to_lowercase()),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(text.len());
            let mut inside = false;
            for c in text.chars() {
                if inside {
                    out.push(c);
                } else {
                    out.extend(c.to_uppercase());
                }
                inside = c.is_alphanumeric() || (inside && c == '\'');
            }
            Some(out)
        }
    }
}

pub(super) fn text_style(style: &ComputedStyle, paint: InlinePaint, fonts: Fonts<'_>) -> TextStyle {
    TextStyle {
        color: style.color,
        scale: font_scale(style.font_size),
        px: style.font_size,
        face: fonts.face,
        font: fonts.choose(style),
        spacing: style.letter_spacing,
        bold: style.bold,
        underline: style.underline,
        strike: style.strike,
        extras: style.text_extras.clone(),
        object_fit: style.object_fit,
        object_position: style.object_position,
        background: paint.background,
        line_height: match style.line_height {
            // Text mode has whole rows, one at least.
            Length::Px(px) if fonts.face == Face::Mono => {
                let row = LINE * font_scale(style.font_size);
                Some(((px + row / 2) / row).max(1) * row)
            }
            Length::Px(px) => Some(px),
            _ => None,
        },
        link: paint.link,
        owner: paint.owner,
        shift: paint.shift,
        middle: style.vertical_align == VerticalAlign::Middle,
    }
}

/// Used content size of an image: CSS `width`/`height` and their limits,
/// keeping the proportions when only one is given, else its natural size.
pub(super) fn image_size(natural: (i32, i32), style: &ComputedStyle, cb: i32) -> (i32, i32) {
    let fluid = natural.0 < 0;
    let (nw, nh) = (natural.0.abs().max(1), natural.1.abs().max(1));
    let (rw, rh) = match style.aspect_ratio {
        Some(ratio) if ratio > 0 => (ratio, 1000),
        _ => (nw, nh),
    };
    let scaled = |v: i32, by: i32, of: i32| {
        (i64::from(v) * i64::from(by) / i64::from(of)).clamp(0, 1 << 14) as i32
    };
    let (high, wide) = (|w| scaled(w, rh, rw), |h| scaled(h, rw, rh));
    // Without a limit there is nothing to take a percentage of.
    let width = match style.width {
        Length::Px(_) => style.width.resolve(cb),
        _ if cb >= UNBOUNDED => None,
        l => l.resolve(cb),
    };
    let width = width.map(|w| (w - outset(style, 0, cb)).max(0));
    let limit = |axis, v| limit(style, axis, v, cb).clamp(0, 1 << 14);
    match (width, definite_height(style, cb)) {
        (Some(w), Some(h)) => (limit(0, w), limit(1, h)),
        (Some(w), None) => {
            let w = limit(0, w);
            (w, limit(1, high(w)))
        }
        (None, Some(h)) => {
            let h = limit(1, h);
            (limit(0, wide(h)), h)
        }
        (None, None) => {
            // A ratio without a size fills the width it is offered.
            let w = if fluid && cb < UNBOUNDED {
                (cb - outset(style, 0, cb)).max(0)
            } else {
                nw
            };
            let w = limit(0, w);
            let free = if style.aspect_ratio.is_none() && w == nw && !fluid {
                nh
            } else {
                high(w)
            };
            let h = limit(1, free);
            (if h == free { w } else { limit(0, wide(h)) }, h)
        }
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
    let fonts = ctx.fonts;
    let mut boxes = Vec::new();
    let mut b = LineBuilder::new(
        width,
        style.text_align,
        text_style(style, InlinePaint::NONE, fonts),
        fonts,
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
    // While the content is measured a percentage has nothing to be of.
    let indent = match style.text_indent {
        Length::Px(px) => Some(px),
        l if width < UNBOUNDED => l.resolve(width),
        _ => None,
    };
    b.x += indent.unwrap_or(0);
    let (mut floats, mut waiting) = (Vec::new(), Vec::new());
    for item in items {
        for bx in core::mem::take(&mut waiting) {
            match b.place_float(bx, origin) {
                Ok(bx) => floats.push(bx),
                Err(bx) => waiting.push(bx),
            }
        }
        match item {
            // Text of font-size 0 takes no room and draws nothing, spaces included.
            Inline::Text { text, style, .. } if style.font_size == 0 => {
                // Unless the block's own font has no size either.
                b.strut |= b.empty.px > 0 && !text.trim_ascii().is_empty();
            }
            Inline::Text { text, style, paint } => b.push_text(text, style, *paint),
            Inline::Image {
                node,
                natural,
                style,
                paint,
            } => {
                let (w, h) = image_size(*natural, style, width);
                b.unbroken(style.white_space.wraps(), |line| {
                    line.push_image(*node, w, h, text_style(style, *paint, fonts));
                });
            }
            Inline::Atomic { node, style } => {
                if depth >= MAX_BLOCK_DEPTH {
                    continue;
                }
                let bx = inline_block(ctx, *node, style.clone(), width, depth);
                let mb = bx.margin_box();
                // Baseline: its first line's, else the bottom margin edge.
                let ascent = first_baseline(&bx).map_or(mb.h, |(y, _)| y - mb.y);
                let ts = text_style(style, InlinePaint::NONE, fonts);
                b.unbroken(style.white_space.wraps(), |line| {
                    line.push_box(boxes.len(), mb.w, mb.h, ascent.clamp(0, mb.h.max(0)), ts);
                });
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
                st = settle(ctx, None, st, BlockContent::Inline(items), width, depth + 1);
                if st.width.resolve(width).is_none() {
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
                let ts = text_style(style, InlinePaint::NONE, fonts);
                b.unbroken(style.white_space.wraps(), |line| {
                    line.push_box(boxes.len(), mb.w, mb.h, ascent.clamp(0, mb.h.max(0)), ts);
                });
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
                let mut ts = text_style(style, *paint, fonts);
                ts.background = *fill;
                // Margins, borders and padding take no text decoration.
                (ts.underline, ts.strike) = (false, false);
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
            Inline::Static(node, pseudo) => {
                let gap = b.pending_space && !b.fragments.is_empty();
                let x = b.x + if gap { b.gap } else { 0 };
                let block = match pseudo {
                    Some(after) => ctx
                        .styles
                        .pseudo(*node, *after)
                        .is_some_and(|p| is_block(p.0)),
                    None => ctx.styles.get(*node).is_some_and(|s| is_block(s)),
                };
                if !block {
                    b.statics.push(((*node, *pseudo), x, b.y));
                } else {
                    // As a block it would start a line of its own.
                    b.statics.push(((*node, *pseudo), 0, b.y));
                    if !b.fragments.is_empty() {
                        b.under.push(((*node, *pseudo), b.lines.len()));
                    }
                }
            }
            Inline::Float(node, d) => {
                if depth >= MAX_BLOCK_DEPTH {
                    continue;
                }
                if let Some(bx) = layout_float(ctx, *node, *d, width) {
                    match b.place_float(bx, origin) {
                        Ok(bx) => floats.push(bx),
                        Err(bx) => waiting.push(bx),
                    }
                }
            }
            Inline::Break(s) => {
                b.empty = text_style(s, InlinePaint::NONE, fonts);
                b.finish_line();
            }
        }
    }
    b.put_lead();
    if !b.fragments.is_empty() || b.strut {
        b.finish_line();
    }
    for bx in waiting {
        // The last line is closed, so there is nothing left to share it with.
        if let Ok(bx) = b.place_float(bx, origin) {
            floats.push(bx);
        }
    }
    for &(key, line) in &b.under {
        if let Some(s) = b.statics.iter_mut().find(|s| s.0 == key) {
            let below = b.lines.get(line).map_or(b.y, |l| l.rect.y + l.rect.h);
            (s.1, s.2) = (0, below);
        }
    }
    for p in ctx.pending.borrow_mut().iter_mut() {
        if let Some((_, x, y)) = b.statics.iter().find(|s| s.0 == (p.node, p.pseudo)) {
            p.at = Some((origin.0 + x, origin.1 + y));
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
        // Its floats and `clear` stay inside it.
        new.flow_root = true;
        new.margin = m.map(Length::Px);
    });
    let content = BlockContent::Element(node);
    st = settle(ctx, Some(node), st, content, line, depth + 1);
    let sized = st.width.resolve(line).is_some() || natural_size(ctx, node).is_some();
    if !sized {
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
    layout_block(
        ctx,
        Some(node),
        st,
        BlockContent::Element(node),
        0,
        0,
        line,
        depth + 1,
    )
}
