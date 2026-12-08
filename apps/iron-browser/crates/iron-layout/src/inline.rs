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

pub(super) fn text_style(style: &ComputedStyle, paint: InlinePaint) -> TextStyle {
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
pub(super) fn image_size(natural: (i32, i32), style: &ComputedStyle, line: i32) -> (i32, i32) {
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

pub(super) fn layout_inline(
    items: &[Inline],
    style: &ComputedStyle,
    width: i32,
) -> (Vec<LineBox>, i32) {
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
