//! From laid out boxes to the display list.

use alloc::rc::Rc;
use alloc::vec::Vec;

use iron_layout::{
    BackgroundImage, BackgroundLayer, BackgroundSize, BoxShadow, Color, Display, Face, Layers,
    Layout, LayoutBox, Length, LineStyle, ListStyle, Marker, ObjectFit, Position, Rect,
    TextFragment, column_boxes,
};

use crate::{Backgrounds, DisplayItem, Images, no_images};

/// Most tiles one background layer paints.
const MAX_TILES: i64 = 1024;
/// Farther than any document reaches, for clipping on one axis only.
const FAR: i32 = 1 << 21;

struct Painter<'a> {
    images: Images<'a>,
    backgrounds: Backgrounds<'a>,
    /// The box whose background covers the whole canvas.
    canvas: Option<&'a LayoutBox>,
    /// See [`Layout::fills`].
    fills: &'a [(u32, Rc<Layers>)],
    /// The root box, which stacks everything not stacked elsewhere.
    root: Option<&'a LayoutBox>,
}

/// Whether `b` paints all it holds as one, keeping their `z-index` inside.
// shortcut: a flex or grid item with a `z-index` but no `position` does not.
fn context(b: &LayoutBox) -> bool {
    let s = &b.style;
    let placed = match s.position {
        Position::Fixed | Position::Sticky => true,
        Position::Static => false,
        _ => s.z_index.is_some(),
    };
    placed
        || s.opacity < 255
        || s.stacks
        || s.mask.is_some()
        || s.effects.as_ref().is_some_and(|e| e.layered())
}

/// Whether the stacking context around `b` paints it, after the flow or
/// before it.
fn lifted(b: &LayoutBox) -> bool {
    b.style.position != Position::Static || context(b)
}

fn level(b: &LayoutBox) -> i32 {
    let placed = b.style.position != Position::Static;
    b.style.z_index.filter(|_| placed).unwrap_or(0)
}

/// A lifted box and the boxes between it and its context that clip it.
type Lifted<'a> = (&'a LayoutBox, Vec<&'a LayoutBox>);

fn gather<'a>(b: &'a LayoutBox, clips: &mut Vec<&'a LayoutBox>, found: &mut Vec<Lifted<'a>>) {
    for child in &b.children {
        if lifted(child) {
            found.push((child, clips.clone()));
        }
        if context(child) || child.style.clipped_away {
            continue;
        }
        let clipping = child.style.clips || child.style.clips_x;
        if clipping {
            clips.push(child);
        }
        gather(child, clips, found);
        if clipping {
            clips.pop();
        }
    }
}

fn push_rect(list: &mut Vec<DisplayItem>, rect: Rect, color: Color) {
    if !color.is_transparent() && rect.w > 0 && rect.h > 0 {
        list.push(DisplayItem::Rect { rect, color });
    }
}

impl Painter<'_> {
    fn fragment(&self, list: &mut Vec<DisplayItem>, f: &TextFragment) {
        // The background covers the text, not the space between lines.
        let lead = f.style.half_leading();
        let text = Rect {
            y: f.rect.y + lead,
            h: f.rect.h - 2 * lead,
            ..f.rect
        };
        push_rect(list, text, f.style.background);
        if let Some(node) = f.image {
            if let Some(image) = (self.images)(node) {
                list.push(DisplayItem::Image {
                    rect: f.rect,
                    image,
                    fit: f.style.object_fit,
                    position: f.style.object_position,
                });
            }
            return;
        }
        if f.inline_box.is_some() {
            // The inline-block paints itself as a child box.
            return;
        }
        let extras = &f.style.extras;
        let shadows = extras.shadows.as_deref().unwrap_or_default();
        // The first shadow is the topmost, so it is painted last.
        for shadow in shadows.iter().rev() {
            // A blur is a few faint copies around the offset: nine at most.
            let r = ((shadow.blur + 1) / 2).min(MAX_SPREAD);
            let around: &[(i32, i32)] = if r == 0 { &[(0, 0)] } else { &AROUND };
            let mut color = shadow.color;
            if r > 0 {
                color.a = (u16::from(color.a) / 5) as u8;
            }
            for &(across, down) in around {
                list.push(DisplayItem::Text {
                    x: f.rect.x + shadow.x + (across * r + across.signum()) / 2,
                    y: text.y + shadow.y + (down * r + down.signum()) / 2,
                    text: f.text.clone(),
                    color,
                    scale: f.style.scale,
                    bold: f.style.bold,
                    px: match f.style.face {
                        Face::Mono => 0,
                        Face::Sans => f.style.px.max(1),
                    },
                    font: f.style.font.clone(),
                    spacing: f.style.spacing,
                });
            }
        }
        list.push(DisplayItem::Text {
            x: f.rect.x,
            y: text.y,
            text: f.text.clone(),
            color: f.style.color,
            scale: f.style.scale,
            bold: f.style.bold,
            px: match f.style.face {
                Face::Mono => 0,
                Face::Sans => f.style.px.max(1),
            },
            font: f.style.font.clone(),
            spacing: f.style.spacing,
        });
        let stroke = f.style.stroke();
        let gap = match f.style.face {
            Face::Mono => 0,
            Face::Sans => stroke,
        };
        let thick = match i32::from(extras.thickness) {
            0 => stroke,
            t => t.max(1),
        };
        let lines = [
            f.style
                .underline
                .then_some(f.style.ascent() + gap + i32::from(extras.offset)),
            // About half the height of the small letters.
            f.style.strike.then_some(f.style.ascent() * 2 / 3),
        ];
        let color = extras.line_color.unwrap_or(f.style.color);
        for y in lines.into_iter().flatten() {
            let line = Rect {
                y: f.rect.y + y,
                h: thick,
                ..f.rect
            };
            decoration(list, line, color, extras.line_style);
        }
    }

    fn tree(&self, list: &mut Vec<DisplayItem>, b: &LayoutBox) {
        let Some(effect) = b.style.effects.as_ref().filter(|e| e.layered()) else {
            return self.group(list, b);
        };
        // A box nobody sees filters nothing of what is behind it.
        if b.style.opacity == 0 || b.style.clipped_away {
            return;
        }
        let mut effect = effect.clone();
        if !b.style.visible {
            alloc::rc::Rc::make_mut(&mut effect).backdrop.clear();
        }
        let mut items = Vec::new();
        self.group(&mut items, b);
        let bb = b.border_box();
        let at = |l: Length, size: i32| l.resolve(size).unwrap_or(0);
        let origin = (
            bb.x + at(effect.origin[0], bb.w),
            bb.y + at(effect.origin[1], bb.h),
        );
        let half = (bb.w.min(bb.h) / 2).max(0);
        let radius = b
            .style
            .radius
            .map(|r| r.resolve(bb.w.min(bb.h)).unwrap_or(0).clamp(0, half));
        // Outer shadows are part of the layer.
        let source = ink(b);
        list.push(DisplayItem::Layer {
            rect: crate::effects::bounds(source, origin, &effect),
            source,
            origin,
            area: (bb, radius),
            effect,
            items,
        });
    }

    fn lifted(&self, list: &mut Vec<DisplayItem>, found: &[Lifted<'_>]) {
        for (b, clips) in found {
            let mut open = 0;
            for clip in clips {
                open += usize::from(push_clip(list, clip));
            }
            self.tree(list, b);
            for _ in 0..open {
                list.push(DisplayItem::ClipEnd);
            }
        }
    }

    /// One box and its subtree, with its opacity and mask.
    fn group(&self, list: &mut Vec<DisplayItem>, b: &LayoutBox) {
        // Fully transparent boxes vanish.
        let alpha = b.style.opacity;
        if alpha == 0 || b.style.clipped_away {
            return;
        }
        if alpha < 255 {
            list.push(DisplayItem::Clip {
                rect: ink(b),
                alpha,
                radius: [0; 4],
            });
        }
        let mask = b.style.mask.as_ref().filter(|m| m.iter().next().is_some());
        if let Some(mask) = mask {
            let rect = b.border_box();
            let mut items = Vec::new();
            self.layers(&mut items, mask, rect, [0; 4], [0; 4]);
            list.push(DisplayItem::Mask { rect, items });
        }
        if b.style.visible {
            if let Some(layers) = b.style.layers.as_ref().filter(|_| b.style.clip_text) {
                self.gradient_text(list, layers, b);
            }
            self.own(list, b);
        }
        let mut found = Vec::new();
        if context(b) || self.root.is_some_and(|root| core::ptr::eq(root, b)) {
            gather(b, &mut Vec::new(), &mut found);
            found.sort_by_key(|(c, _)| (level(c), c.style.position == Position::Sticky, c.order));
        }
        let above = found.split_off(found.partition_point(|(c, _)| level(c) < 0));
        if !found.is_empty() {
            let clip = push_clip(list, b);
            self.lifted(list, &found);
            if clip {
                list.push(DisplayItem::ClipEnd);
            }
        }
        if b.style.visible {
            self.content(list, b);
            column_rules(list, b);
        }
        let clip = push_clip(list, b);
        if floats_within(b) {
            self.around_floats(list, b);
        } else {
            for child in b.children.iter().filter(|c| !lifted(c)) {
                self.tree(list, child);
            }
        }
        self.lifted(list, &above);
        let open = usize::from(clip) + usize::from(mask.is_some());
        for _ in 0..open + usize::from(alpha < 255) {
            list.push(DisplayItem::ClipEnd);
        }
    }

    /// What is inside `b` in the order of CSS 2 appendix E: the backgrounds
    /// of its in-flow blocks, then the floats, then the text.
    fn around_floats(&self, list: &mut Vec<DisplayItem>, b: &LayoutBox) {
        let mut found = Found::default();
        found.walk(b);
        for (child, plain) in &found.flow {
            if *plain && child.style.visible {
                self.own(list, child);
            }
        }
        for child in &found.floats {
            self.tree(list, child);
        }
        for (child, plain) in &found.flow {
            if !plain {
                self.tree(list, child);
            } else if child.style.visible {
                self.content(list, child);
            }
        }
    }

    /// `background-clip: text`: the background seen through the text of the box.
    fn gradient_text(&self, list: &mut Vec<DisplayItem>, layers: &Layers, b: &LayoutBox) {
        let mut all = Vec::new();
        self.words(&mut all, b);
        let area = b.border_box();
        list.push(DisplayItem::Mask {
            rect: area,
            items: all,
        });
        self.layers(list, layers, area, [0; 4], [0; 4]);
        list.push(DisplayItem::ClipEnd);
    }

    /// Every run of text under `b`, as opaque shapes.
    fn words(&self, list: &mut Vec<DisplayItem>, b: &LayoutBox) {
        for f in b.lines.iter().flat_map(|line| &line.fragments) {
            let from = list.len();
            self.fragment(list, f);
            for item in &mut list[from..] {
                if let DisplayItem::Text { color, .. } = item {
                    *color = Color::WHITE;
                }
            }
        }
        for child in b.paint_order() {
            self.words(list, child);
        }
    }

    /// Images and gradients behind a box, from the lowest one up.
    fn layers(
        &self,
        list: &mut Vec<DisplayItem>,
        layers: &Layers,
        border_box: Rect,
        corners: [i32; 4],
        border: [i32; 4],
    ) {
        let area = border_box;
        if area.w <= 0 || area.h <= 0 {
            return;
        }
        for layer in layers.iter().rev() {
            let (natural, image) = match layer.image {
                BackgroundImage::None => continue,
                BackgroundImage::Gradient(_) => (None, None),
                BackgroundImage::Url(key) => {
                    let found = (self.backgrounds)(key);
                    let Some(image) = found.filter(|i| i.width > 0 && i.height > 0) else {
                        continue;
                    };
                    let (w, h) = image.natural();
                    (Some((w as i64, h as i64)), Some(image))
                }
            };
            let (mut area, mut radius) = (border_box, corners);
            if layer.padded {
                let [top, right, bottom, left] = border;
                area = Rect {
                    x: area.x + left,
                    y: area.y + top,
                    w: area.w - left - right,
                    h: area.h - top - bottom,
                };
                let widest = border.into_iter().max().unwrap_or(0);
                radius = radius.map(|r| (r - widest).max(0));
            }
            let (w, h) = tile_size(layer.size, area, natural);
            if w > 0 && h > 0 {
                let tile = |rect: Rect, radius: [i32; 4]| match (&image, layer.image) {
                    (Some(image), _) => DisplayItem::Image {
                        rect,
                        image: Rc::clone(image),
                        fit: ObjectFit::Fill,
                        position: [Length::Px(0); 2],
                    },
                    (None, BackgroundImage::Gradient(gradient)) => DisplayItem::RoundRect {
                        rect,
                        radius,
                        fill: Color::TRANSPARENT,
                        border: 0,
                        border_color: Color::TRANSPARENT,
                        gradient: Some(gradient),
                    },
                    (None, _) => DisplayItem::ClipEnd,
                };
                push_tiles(list, &layer, area, (w, h), radius, tile);
            }
        }
    }

    /// Background, borders, marker and text of one box.
    fn own(&self, list: &mut Vec<DisplayItem>, b: &LayoutBox) {
        let bb = b.border_box();
        let half = (bb.w.min(bb.h) / 2).max(0);
        let resolved = |r: Length| r.resolve(bb.w.min(bb.h)).unwrap_or(0);
        let radius = b.style.radius.map(|r| resolved(r).clamp(0, half));
        // shortcut: a shadow uses the largest corner for all four.
        let widest = radius.into_iter().max().unwrap_or(0);
        if bb.w <= 0 || bb.h <= 0 {
            return;
        }
        let shadows = b.style.shadows.as_deref().map_or(&[][..], |s| &s[..]);
        // The first shadow is the topmost, so it is painted last.
        for shadow in shadows.iter().rev().filter(|s| !s.inset) {
            list.push(DisplayItem::Shadow {
                hole: (bb, radius),
                rect: Rect {
                    x: bb.x + shadow.dx - shadow.spread,
                    y: bb.y + shadow.dy - shadow.spread,
                    w: bb.w + shadow.spread * 2,
                    h: bb.h + shadow.spread * 2,
                },
                radius: (widest + shadow.spread).max(0),
                blur: shadow.blur,
                color: shadow.color,
                inset: false,
            });
        }
        let ring = b.style.outline.used_width();
        let offset = b.style.outline_offset;
        let outline = (ring > 0).then(|| {
            // A negative offset draws it inside the box, down to its middle.
            let out = offset.max(-(bb.w.min(bb.h) / 2)) + ring;
            DisplayItem::RoundRect {
                rect: Rect {
                    x: bb.x - out,
                    y: bb.y - out,
                    w: bb.w + out * 2,
                    h: bb.h + out * 2,
                },
                radius: radius.map(|r| if r > 0 { (r + out).max(0) } else { 0 }),
                fill: Color::TRANSPARENT,
                border: ring,
                border_color: b.style.outline.color.unwrap_or(b.style.color),
                gradient: None,
            }
        });
        // Outside the box it goes under the background, inside over it.
        let (under, over) = match offset < 0 {
            true => (None, outline),
            false => (outline, None),
        };
        list.extend(under);
        let shape = |fill, border, border_color| DisplayItem::RoundRect {
            rect: bb,
            radius,
            fill,
            border,
            border_color,
            gradient: None,
        };
        // What went to the canvas is not painted again on the box: it would
        // cover what has a negative `z-index`.
        let propagated = self.canvas.is_some_and(|c| core::ptr::eq(c, b));
        let layers = b.style.layers.as_ref();
        let layers = layers.filter(|_| !b.style.clip_text && !propagated);
        let fill = match b.style.clip_text || propagated {
            true => Color::TRANSPARENT,
            false => b.style.background,
        };
        let e = b.border;
        let widths = [e.top, e.right, e.bottom, e.left];
        let color = |i: usize| b.style.border[i].color.unwrap_or(b.style.color);
        if widest > 0 {
            let side = (0..4).max_by_key(|&i| widths[i]).unwrap_or(0);
            // One ring does for four equal solid sides.
            let same = (0..4).all(|i| {
                widths[i] == widths[side] && color(i) == color(side) && b.style.border[i].dash == 0
            });
            let ring = same && widths[side] > 0 && !color(side).is_transparent();
            let border = if ring { widths[side] } else { 0 };
            if let Some(layers) = layers {
                if !fill.is_transparent() {
                    list.push(shape(fill, 0, fill));
                }
                self.layers(list, layers, bb, radius, widths);
                if ring {
                    list.push(shape(Color::TRANSPARENT, border, color(side)));
                }
            } else if ring || !fill.is_transparent() {
                list.push(shape(fill, border, color(side)));
            }
            if !same {
                let dashes = b.style.border.map(|s| s.dash);
                let colors = [0, 1, 2, 3].map(color);
                if radius == [0; 4] && dashes == [0; 4] {
                    push_mitred(list, bb, widths, colors);
                } else {
                    push_ring(list, bb, radius, widths, colors, dashes);
                }
            }
        } else {
            push_rect(list, bb, fill);
            if let Some(layers) = layers {
                self.layers(list, layers, bb, radius, widths);
            }
            let right = bb.x + bb.w - e.right;
            let bottom = bb.y + bb.h - e.bottom;
            let sides = [
                Rect { h: e.top, ..bb },
                Rect {
                    x: right,
                    w: e.right,
                    ..bb
                },
                Rect {
                    y: bottom,
                    h: e.bottom,
                    ..bb
                },
                Rect { w: e.left, ..bb },
            ];
            let drawn = || (0..4).filter(|&i| widths[i] > 0);
            let mixed = drawn().any(|i| drawn().any(|j| color(i) != color(j)));
            if mixed && drawn().all(|i| b.style.border[i].dash == 0) {
                push_mitred(list, bb, widths, [0, 1, 2, 3].map(color));
            } else {
                for (i, side) in sides.into_iter().enumerate() {
                    push_side(list, side, color(i), b.style.border[i].dash, i % 2 == 0);
                }
            }
        }
        for shadow in shadows.iter().rev().filter(|s| s.inset) {
            push_inset(list, b.padding_box(), radius, widths, shadow);
        }
        list.extend(over);
    }

    fn content(&self, list: &mut Vec<DisplayItem>, b: &LayoutBox) {
        match &b.marker {
            Some(Marker::Bullet { rect, color, kind }) if *kind == ListStyle::Square => {
                push_rect(list, *rect, *color);
            }
            Some(Marker::Bullet { rect, color, kind }) => {
                let hollow = *kind == ListStyle::Circle;
                list.push(DisplayItem::RoundRect {
                    rect: *rect,
                    radius: [rect.w / 2; 4],
                    fill: if hollow { Color::TRANSPARENT } else { *color },
                    border: i32::from(hollow),
                    border_color: *color,
                    gradient: None,
                });
            }
            Some(Marker::Text(f)) => self.fragment(list, f),
            None => {}
        }
        if b.lines.is_empty() {
            return;
        }
        let clip = push_clip(list, b);
        for f in b.lines.iter().flat_map(|line| &line.fragments) {
            self.fragment(list, f);
        }
        for (owner, layers) in self.fills {
            self.inline_fill(list, b, *owner, layers);
        }
        if clip {
            list.push(DisplayItem::ClipEnd);
        }
    }

    /// The background of an inline element seen through its text in `b`,
    /// stretched over all of its fragments there.
    fn inline_fill(&self, list: &mut Vec<DisplayItem>, b: &LayoutBox, owner: u32, layers: &Layers) {
        let mut shapes = Vec::new();
        let mut area: Option<Rect> = None;
        let fragments = b.lines.iter().flat_map(|line| &line.fragments);
        for f in fragments.filter(|f| f.style.owner == owner) {
            self.fragment(&mut shapes, f);
            let a = area.unwrap_or(f.rect);
            let (x, y) = (a.x.min(f.rect.x), a.y.min(f.rect.y));
            area = Some(Rect {
                x,
                y,
                w: (a.x + a.w).max(f.rect.x + f.rect.w) - x,
                h: (a.y + a.h).max(f.rect.y + f.rect.h) - y,
            });
        }
        let Some(area) = area else {
            return;
        };
        for item in &mut shapes {
            if let DisplayItem::Text { color, .. } = item {
                *color = Color::WHITE;
            }
        }
        list.push(DisplayItem::Mask {
            rect: area,
            items: shapes,
        });
        self.layers(list, layers, area, [0; 4], [0; 4]);
        list.push(DisplayItem::ClipEnd);
    }
}

/// An in-flow block that paints nothing as one piece: its background, floats
/// and text can be interleaved with its neighbours'.
fn plain(b: &LayoutBox) -> bool {
    let s = &b.style;
    matches!(s.display, Display::Block | Display::ListItem)
        && s.position == Position::Static
        && s.float.is_none()
        && !(s.flex_container || s.grid_container || s.clips || s.clips_x)
        && !(s.clip_text || s.clipped_away)
        && s.opacity == 255
        && s.mask.is_none()
        && !s.effects.as_ref().is_some_and(|e| e.layered())
}

fn floats_within(b: &LayoutBox) -> bool {
    b.children
        .iter()
        .any(|c| c.style.float.is_some() || (plain(c) && floats_within(c)))
}

/// What is inside a box, apart by the step that paints it.
#[derive(Default)]
struct Found<'a> {
    /// In tree order, and whether each is [`plain`].
    flow: Vec<(&'a LayoutBox, bool)>,
    floats: Vec<&'a LayoutBox>,
}

impl<'a> Found<'a> {
    fn walk(&mut self, b: &'a LayoutBox) {
        for child in &b.children {
            if lifted(child) {
                continue;
            } else if child.style.float.is_some() {
                self.floats.push(child);
            } else {
                let plain = plain(child);
                self.flow.push((child, plain));
                if plain {
                    self.walk(child);
                }
            }
        }
    }
}

/// One border side, broken into dashes of `dash` widths when not solid.
fn push_side(list: &mut Vec<DisplayItem>, side: Rect, color: Color, dash: u8, across: bool) {
    let (length, width) = if across {
        (side.w, side.h)
    } else {
        (side.h, side.w)
    };
    if dash == 0 || width <= 0 {
        return push_rect(list, side, color);
    }
    let on = width.saturating_mul(i32::from(dash));
    // Past this many dashes the rest of the side is left out.
    for at in (0..length)
        .step_by(on.saturating_mul(2).max(1) as usize)
        .take(2000)
    {
        let run = on.min(length - at);
        let dash = if across {
            Rect {
                x: side.x + at,
                w: run,
                ..side
            }
        } else {
            Rect {
                y: side.y + at,
                h: run,
                ..side
            }
        };
        push_rect(list, dash, color);
    }
}

/// An `inset` shadow of the padding box `inside`.
fn push_inset(
    list: &mut Vec<DisplayItem>,
    inside: Rect,
    radius: [i32; 4],
    border: [i32; 4],
    shadow: &BoxShadow,
) {
    let widest = border.into_iter().max().unwrap_or(0);
    let radius = radius.map(|r| (r - widest).max(0));
    let corner = radius.into_iter().max().unwrap_or(0);
    list.push(DisplayItem::Shadow {
        rect: Rect {
            x: inside.x + shadow.dx + shadow.spread,
            y: inside.y + shadow.dy + shadow.spread,
            w: inside.w - shadow.spread * 2,
            h: inside.h - shadow.spread * 2,
        },
        radius: (corner - shadow.spread).max(0),
        blur: shadow.blur,
        color: shadow.color,
        hole: (inside, radius),
        inset: true,
    });
}

/// A rounded border whose sides differ: each is the ring of its own width and
/// colour, seen through the band of that side, in pieces when dashed.
/// Square borders whose sides differ: each meets the next along the
/// diagonal of their corner, antialiased, which also draws the triangles of
/// boxes without content.
fn push_mitred(list: &mut Vec<DisplayItem>, bb: Rect, widths: [i32; 4], colors: [Color; 4]) {
    let [top, right, bottom, left] = widths.map(|w| w.max(0));
    let top = top.min(bb.h);
    let bottom = bottom.min(bb.h - top);
    let mut fill = |x: i32, y: i32, w: i32, h: i32, color: Color| {
        if w > 0 && h > 0 && !color.is_transparent() {
            push_rect(list, Rect { x, y, w, h }, color);
        }
    };
    fill(bb.x, bb.y + top, left, bb.h - top - bottom, colors[3]);
    let far = bb.x + bb.w - right;
    fill(far, bb.y + top, right, bb.h - top - bottom, colors[1]);
    for (side, band, from) in [(0, top, bb.y), (2, bottom, bb.y + bb.h - bottom)] {
        for row in 0..band {
            // How far into the corner the middle of this row is, of 256.
            let depth = if side == 0 { row } else { band - 1 - row };
            let at =
                |w: i32| (i64::from(w) * i64::from(2 * depth + 1) * 128 / i64::from(band)) as i32;
            let (a, b) = (at(left), (bb.w * 256 - at(right)).max(at(left)));
            let y = from + row;
            let mut x = 0;
            // The two diagonals cut the row; the pixel on a cut is shared.
            for (cut, before, after) in [(a, colors[3], colors[side]), (b, colors[side], colors[1])]
            {
                let whole = (cut / 256).clamp(x, bb.w);
                fill(bb.x + x, y, whole - x, 1, before);
                x = whole;
                if cut % 256 != 0 && x < bb.w {
                    fill(bb.x + x, y, 1, 1, mix(before, after, cut % 256));
                    x += 1;
                }
            }
            fill(bb.x + x, y, bb.w - x, 1, colors[1]);
        }
    }
}

/// `part` of 256 of `a` and the rest of `b`.
fn mix(a: Color, b: Color, part: i32) -> Color {
    let (wa, wb) = (i32::from(a.a) * part, i32::from(b.a) * (256 - part));
    let channel = |x: u8, y: u8| ((i32::from(x) * wa + i32::from(y) * wb) / (wa + wb).max(1)) as u8;
    Color {
        r: channel(a.r, b.r),
        g: channel(a.g, b.g),
        b: channel(a.b, b.b),
        a: ((wa + wb) / 256) as u8,
    }
}

fn push_ring(
    list: &mut Vec<DisplayItem>,
    bb: Rect,
    radius: [i32; 4],
    widths: [i32; 4],
    colors: [Color; 4],
    dashes: [u8; 4],
) {
    let corner = radius.into_iter().max().unwrap_or(0);
    // Top and bottom take the corners, as far as the middle.
    let top = corner.max(widths[0]).min(bb.h / 2);
    let bottom = corner.max(widths[2]).min(bb.h - top);
    let middle = Rect {
        y: bb.y + top,
        h: bb.h - top - bottom,
        ..bb
    };
    let bands = [
        Rect { h: top, ..bb },
        Rect {
            x: bb.x + bb.w - widths[1],
            w: widths[1],
            ..middle
        },
        Rect {
            y: bb.y + bb.h - bottom,
            h: bottom,
            ..bb
        },
        Rect {
            w: widths[3],
            ..middle
        },
    ];
    for (i, band) in bands.into_iter().enumerate() {
        if widths[i] <= 0 || colors[i].is_transparent() {
            continue;
        }
        let across = i % 2 == 0;
        let length = if across { band.w } else { band.h };
        let on = widths[i].saturating_mul(i32::from(dashes[i]));
        let (on, period) = match on {
            0 => (length, length),
            on => (on, on.saturating_mul(2)),
        };
        for at in (0..length).step_by(period.max(1) as usize).take(500) {
            let run = on.min(length - at);
            let rect = if across {
                Rect {
                    x: band.x + at,
                    w: run,
                    ..band
                }
            } else {
                Rect {
                    y: band.y + at,
                    h: run,
                    ..band
                }
            };
            list.push(DisplayItem::Clip {
                rect,
                alpha: 255,
                radius: [0; 4],
            });
            list.push(DisplayItem::RoundRect {
                rect: bb,
                radius,
                fill: Color::TRANSPARENT,
                border: widths[i],
                border_color: colors[i],
                gradient: None,
            });
            list.push(DisplayItem::ClipEnd);
        }
    }
}

/// The `column-rule` in the middle of each gap, between two columns that
/// hold something, apart for what each spanning child parts.
fn column_rules(list: &mut Vec<DisplayItem>, b: &LayoutBox) {
    let rule = b.style.column_rule;
    let wide = rule.used_width();
    if wide == 0 {
        return;
    }
    let area = b.content;
    let Some((count, column, gap)) = column_boxes(&b.style, area.w) else {
        return;
    };
    // Where the columns' content was moved to, as `flow_columns` does.
    let mut holder = b;
    while holder.lines.is_empty()
        && let [only] = holder.children.as_slice()
        && !only.style.column_span
        && !only.children.is_empty()
    {
        holder = only;
    }
    let pieces: Vec<(Rect, bool)> = match holder.children.is_empty() {
        true => holder.lines.iter().map(|l| (l.rect, false)).collect(),
        false => holder
            .children
            .iter()
            .map(|c| (c.margin_box(), c.style.column_span))
            .collect(),
    };
    let color = rule.color.unwrap_or(b.style.color);
    let step = (column + gap).max(1);
    for part in pieces.split(|p| p.1) {
        let Some(top) = part.iter().map(|p| p.0.y).min() else {
            continue;
        };
        let bottom = part.iter().map(|p| p.0.y + p.0.h).max().unwrap_or(top);
        // Columns fill from the left, so the last one used says which rules.
        let used = part.iter().map(|p| (p.0.x - area.x + gap / 2) / step).max();
        for i in 1..=used.unwrap_or(0).min(count - 1).min(64) {
            let side = Rect {
                x: area.x + i * step - (gap + wide) / 2,
                y: top,
                w: wide,
                h: bottom - top,
            };
            // shortcut: `push_side` draws dashes as wide as they are long
            // times `dash`, the same as for borders.
            push_side(list, side, color, rule.dash, false);
        }
    }
}

/// Starts the clip of `overflow`, if `b` has one.
fn push_clip(list: &mut Vec<DisplayItem>, b: &LayoutBox) -> bool {
    let (across, down) = (b.style.clips_x, b.style.clips);
    if !across && !down {
        return false;
    }
    let mut rect = b.padding_box();
    let bb = b.border_box();
    let e = b.border;
    let edges = [e.top.max(e.left), e.top.max(e.right), e.bottom.max(e.right)];
    let edges = [edges[0], edges[1], edges[2], e.bottom.max(e.left)];
    let mut radius = b.style.radius.map(|r| {
        let r = r.resolve(bb.w.min(bb.h)).unwrap_or(0);
        r.min(bb.w.min(bb.h) / 2)
    });
    for (r, edge) in radius.iter_mut().zip(edges) {
        *r = (*r - edge).max(0);
    }
    if !across {
        (rect.x, rect.w, radius) = (-FAR, 2 * FAR, [0; 4]);
    }
    if !down {
        (rect.y, rect.h, radius) = (-FAR, 2 * FAR, [0; 4]);
    }
    list.push(DisplayItem::Clip {
        rect,
        alpha: 255,
        radius,
    });
    true
}

/// The farthest a blurred text shadow spreads its copies: farther than the
/// strokes are thick, they show as copies.
const MAX_SPREAD: i32 = 3;
/// Where the copies go, in halves of the spread: the middle, then two rings.
const AROUND: [(i32, i32); 9] = [
    (0, 0),
    (1, 1),
    (-1, 1),
    (1, -1),
    (-1, -1),
    (2, 0),
    (-2, 0),
    (0, 2),
    (0, -2),
];

/// Most dots or dashes one line decoration takes.
const MAX_PIECES: usize = 2048;

/// One underline or line-through, as a row of rectangles.
fn decoration(list: &mut Vec<DisplayItem>, line: Rect, color: Color, style: LineStyle) {
    let t = line.h;
    // Length of a piece, distance to the next.
    let (dash, step) = match style {
        LineStyle::Solid => return push_rect(list, line, color),
        LineStyle::Double => {
            push_rect(list, line, color);
            let second = Rect {
                y: line.y + t * 2,
                ..line
            };
            return push_rect(list, second, color);
        }
        LineStyle::Dotted => (t, t * 2),
        LineStyle::Dashed => (t * 3, t * 5),
        LineStyle::Wavy => (t * 2, t * 2),
    };
    let right = line.x.saturating_add(line.w);
    let pieces = (line.x..right).step_by(step.max(1) as usize);
    // A line wider than any screen stops being dotted there.
    for (i, x) in pieces.take(MAX_PIECES).enumerate() {
        let rect = Rect {
            x,
            w: dash.min(right - x),
            // A wave as a zigzag of short steps.
            y: line.y
                + if style == LineStyle::Wavy {
                    t * (i as i32 % 2)
                } else {
                    0
                },
            ..line
        };
        push_rect(list, rect, color);
    }
}

/// The smallest rectangle holding everything the subtree of `b` paints.
fn ink(b: &LayoutBox) -> Rect {
    let union = |a: Rect, c: Rect| {
        let (x, y) = (a.x.min(c.x), a.y.min(c.y));
        Rect {
            x,
            y,
            w: (a.x + a.w).max(c.x + c.w) - x,
            h: (a.y + a.h).max(c.y + c.h) - y,
        }
    };
    let own = b.border_box();
    // Room for shadows and for glyphs that overhang their fragment.
    let spread = b
        .style
        .shadows
        .as_deref()
        .and_then(|s| s.first())
        .map_or(2, |s| {
            2 + s.blur.abs() + s.spread.abs() + s.dx.abs() + s.dy.abs()
        });
    let mut all = Rect {
        x: own.x - spread,
        y: own.y - spread,
        w: own.w + 2 * spread,
        h: own.h + 2 * spread,
    };
    for line in &b.lines {
        for f in &line.fragments {
            all = union(all, f.rect);
        }
    }
    if let Some(Marker::Text(f)) = &b.marker {
        all = union(all, f.rect);
    }
    b.children.iter().map(ink).fold(all, union)
}

/// Repeats `tile` over `area` as the layer says.
fn push_tiles(
    list: &mut Vec<DisplayItem>,
    layer: &BackgroundLayer,
    area: Rect,
    (mut w, mut h): (i32, i32),
    radius: [i32; 4],
    tile: impl Fn(Rect, [i32; 4]) -> DisplayItem,
) {
    // Where tiles start and how many reach across one axis.
    let axis = |start: i32, length: i32, tile: i32, position: Length, repeat: bool| {
        let at = i64::from(start)
            + i64::from(position.resolve(length.saturating_sub(tile)).unwrap_or(0));
        if !repeat {
            return (at, 1);
        }
        let tile = i64::from(tile);
        let first = at - (at - i64::from(start) + tile - 1).div_euclid(tile) * tile;
        let count = (i64::from(start) + i64::from(length) - first + tile - 1) / tile;
        (first, count.clamp(0, MAX_TILES))
    };
    let (mut x, mut columns) = axis(area.x, area.w, w, layer.position[0], layer.repeat[0]);
    let (mut y, mut rows) = axis(area.y, area.h, h, layer.position[1], layer.repeat[1]);
    if columns * rows > MAX_TILES {
        // A tiny pattern over a huge box: stretch one instead.
        (x, y, columns, rows, w, h) = (area.x.into(), area.y.into(), 1, 1, area.w, area.h);
    }
    let whole = Rect {
        x: x as i32,
        y: y as i32,
        w,
        h,
    };
    if whole == area && radius == [0; 4] {
        list.push(tile(area, radius));
        return;
    }
    list.push(DisplayItem::Clip {
        rect: area,
        alpha: 255,
        radius,
    });
    for row in 0..rows {
        for column in 0..columns {
            let rect = Rect {
                x: (x + column * i64::from(w)) as i32,
                y: (y + row * i64::from(h)) as i32,
                w,
                h,
            };
            list.push(tile(rect, [0; 4]));
        }
    }
    list.push(DisplayItem::ClipEnd);
}

/// Size of one tile; a gradient has no `natural` size and fills the area.
fn tile_size(size: BackgroundSize, area: Rect, natural: Option<(i64, i64)>) -> (i32, i32) {
    let (bw, bh) = (i64::from(area.w), i64::from(area.h));
    let (iw, ih) = natural.unwrap_or((bw, bh));
    match size {
        BackgroundSize::Cover | BackgroundSize::Contain => {
            // By width when that is the larger (cover) or smaller (contain).
            let wider = bw * ih > bh * iw;
            if wider == (size == BackgroundSize::Cover) {
                (area.w, (ih * bw / iw) as i32)
            } else {
                ((iw * bh / ih) as i32, area.h)
            }
        }
        BackgroundSize::Lengths([w, h]) => match (w.resolve(area.w), h.resolve(area.h)) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) if natural.is_none() => (w, area.h),
            (Some(w), None) => (w, (i64::from(w) * ih / iw) as i32),
            (None, Some(h)) if natural.is_none() => (area.w, h),
            (None, Some(h)) => ((i64::from(h) * iw / ih) as i32, h),
            (None, None) => (iw as i32, ih as i32),
        },
    }
}

/// The box whose background covers the canvas: the root, or else the body.
fn canvas_box(layout: &Layout) -> Option<&LayoutBox> {
    let root = layout.root.as_ref()?;
    let painted = |b: &&LayoutBox| {
        !b.style.background.is_transparent()
            || b.style
                .layers
                .as_ref()
                .is_some_and(|l| l.iter().next().is_some())
    };
    Some(root).filter(painted).or_else(|| {
        let mut children = root.children.iter();
        let body = children.find(|c| c.label.starts_with("<body"));
        body.filter(painted)
    })
}

/// Background colour of the whole page; white when it sets none.
pub fn canvas_background(layout: &Layout) -> Color {
    canvas_box(layout)
        .map(|b| b.style.background)
        .filter(|c| !c.is_transparent())
        .unwrap_or_else(
            || match layout.root.as_ref().is_some_and(|b| b.style.dark) {
                true => Color::rgb(0x12, 0x12, 0x12),
                false => Color::WHITE,
            },
        )
}

/// Builds the display list for a layout, in painting order.
pub fn build_display_list(layout: &Layout) -> Vec<DisplayItem> {
    build_display_list_with_images(layout, &no_images)
}

/// Like [`build_display_list`], drawing the loaded `<img>` elements.
pub fn build_display_list_with_images(layout: &Layout, images: Images<'_>) -> Vec<DisplayItem> {
    build_display_list_with_backgrounds(layout, images, &|_| None)
}

/// [`build_display_list_with_images`] with `url()` backgrounds too.
pub fn build_display_list_with_backgrounds(
    layout: &Layout,
    images: Images<'_>,
    backgrounds: Backgrounds<'_>,
) -> Vec<DisplayItem> {
    let mut list = Vec::new();
    let painter = Painter {
        images,
        backgrounds,
        canvas: canvas_box(layout),
        fills: &layout.fills,
        root: layout.root.as_ref(),
    };
    let page = Rect {
        x: 0,
        y: 0,
        w: layout.viewport.0,
        h: layout.height,
    };
    push_rect(&mut list, page, canvas_background(layout));
    if let Some(layers) = painter.canvas.and_then(|b| b.style.layers.as_ref()) {
        painter.layers(&mut list, layers, page, [0; 4], [0; 4]);
    }
    if let Some(root) = &layout.root {
        painter.tree(&mut list, root);
    }
    list
}
