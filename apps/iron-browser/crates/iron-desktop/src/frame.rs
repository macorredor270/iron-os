//! Composing damaged rectangles into the screen.

use super::*;

impl Desktop {
    /// The large logo, over the wallpaper, inside `clip`.
    pub(crate) fn compose_mark(
        frame: &mut Canvas,
        mark: &(i32, i32, Vec<u8>),
        color: Color,
        clip: Rect,
    ) {
        let &(w, h, ref coverage) = mark;
        let at = Rect {
            x: (frame.width as i32 - w) / 2,
            y: (frame.height as i32 - h) / 2,
            w,
            h,
        };
        let Some(seen) = damage::intersect(at, clip) else {
            return;
        };
        for y in seen.y..seen.y + seen.h {
            for x in seen.x..seen.x + seen.w {
                let a = u32::from(coverage[((y - at.y) * w + x - at.x) as usize]);
                if a == 0 || x < 0 || y < 0 || x >= frame.width as i32 || y >= frame.height as i32 {
                    continue;
                }
                let i = (y as usize * frame.width + x as usize) * 3;
                for (p, c) in frame.pixels[i..i + 3]
                    .iter_mut()
                    .zip([color.r, color.g, color.b])
                {
                    *p = ((u32::from(*p) * (255 - a) + u32::from(c) * a) / 255) as u8;
                }
            }
        }
    }

    /// Draws again everything inside `clip`.
    /// Composes with the opening window still on its way up.
    pub(crate) fn compose(&mut self, clip: Rect) {
        let moving = self.opening.and_then(|(id, start)| {
            let i = self.windows.iter().position(|w| w.id == id)?;
            Some((i, self.rise(start)))
        });
        if let Some((i, by)) = moving {
            self.windows[i].rect.y += by;
        }
        self.compose_still(clip);
        if let Some((i, by)) = moving {
            self.windows[i].rect.y -= by;
        }
    }

    fn compose_still(&mut self, clip: Rect) {
        let (sw, sh) = (self.width, self.height);
        let stack = self.stack();
        let focused = self.focused();
        // Nothing below a window that covers the whole rectangle shows
        // (rounded corners aside).
        let inset = self.config.radius.max(self.config.border);
        let cover = stack.iter().rposition(|&i| {
            let r = self.windows[i].rect;
            let inner = Rect {
                x: r.x + inset,
                y: r.y + inset,
                w: r.w - 2 * inset,
                h: r.h - 2 * inset,
            };
            damage::intersect(inner, clip) == Some(clip)
        });
        // Text is clipped by the canvas, fills by `damage::fill`.
        self.frame.paint(&[DisplayItem::Clip {
            rect: clip,
            alpha: 255,
            radius: [0; 4],
        }]);
        let theme = self.config.theme.clone();
        // What the windows will paint anyway: their rectangles but for the
        // rounded corners. Neither background nor shadow is drawn under it.
        let r = self.config.radius;
        self.holes.clear();
        let dock = self.bars().iter().find(|b| b.2).map(|b| b.0);
        let dock = dock.map(|rect| (rect, self.bar_radius()));
        for (w, r) in stack.iter().map(|&i| (self.windows[i].rect, r)).chain(dock) {
            if w.w > 2 * r && w.h > 2 * r {
                self.holes.push(Rect {
                    y: w.y + r,
                    h: w.h - 2 * r,
                    ..w
                });
                self.holes.push(Rect {
                    x: w.x + r,
                    w: w.w - 2 * r,
                    ..w
                });
            }
        }
        let c = &mut self.frame;
        if cover.is_none() {
            wallpaper::draw(c, clip, &theme, &self.holes, &mut self.wallpaper);
            if stack.is_empty() {
                let color = ui::blend(theme.surface, theme.text, 2);
                Self::compose_mark(c, &self.mark, color, clip);
                let ly = (sh - self.mark.1) / 2;
                let lh = self.mark.1;
                let hint = "Terminal (Super+Intro) · Navegador (Super+N) · Imágenes (Super+I)";
                let x = (sw - ui::width(hint, false)) / 2;
                ui::text(c, x, ly + lh + GAP_L, CELL_H, hint, theme.muted, false);
            }
        }
        let shown = &stack[cover.unwrap_or(0)..];
        let mut tiled: Vec<usize> = shown
            .iter()
            .copied()
            .filter(|&i| !self.floats(&self.windows[i]))
            .collect();
        tiled.sort_unstable_by_key(|&i| self.windows[i].id);
        for &i in &tiled {
            let rect = self.windows[i].rect;
            self.shadow.draw(&mut self.frame, clip, rect, &self.holes);
        }
        let c = &mut self.frame;
        for &i in shown {
            let w = &self.windows[i];
            if damage::intersect(shadow::reach(w.rect), clip).is_none() {
                continue;
            }
            if w.floating || !self.config.tiling {
                self.shadow.draw(c, clip, w.rect, &[]);
            }
            damage::save_corners(c, clip, w.rect, self.config.radius, &mut self.corners);
            w.draw(c, clip, &self.config, focused == Some(i));
            let edge = window_edge(&theme, focused == Some(i));
            damage::round_corners(c, w.rect, &self.mask, edge, &self.corners);
        }
        self.compose_bars(clip);
        self.compose_popup(clip);
        self.compose_notices(clip);
        self.frame.paint(&[DisplayItem::ClipEnd]);
    }

    /// True when the pointer is over a link in a browser window.
    pub(crate) fn pointer_on_link(&self) -> bool {
        let (x, y) = self.pointer;
        self.window_at(x, y).is_some_and(|i| {
            let w = &self.windows[i];
            w.shown.as_ref().is_some_and(|s| s.0 == Hover::Link)
                && contains(content_rect(w.rect, self.config.border), x, y)
        })
    }

    /// The screen, and the rectangles that changed since the last call
    /// (empty: nothing to copy).
    pub fn frame(&mut self) -> (&Canvas, Vec<Rect>) {
        // Anything drawn while a window moves repaints all of it.
        if let Some((id, _)) = self.opening {
            self.damage_opening(id);
        }
        let screen = self.screen();
        let mut titled = false;
        for i in self.stack() {
            let w = &mut self.windows[i];
            if w.dirty {
                let title = w.title.clone();
                w.update(
                    self.config.border,
                    screen,
                    &mut self.damage,
                    &mut self.scratch,
                    &self.config_text,
                );
                titled |= title != w.title;
            }
        }
        if titled {
            self.damage_bars();
        }
        let pointer = (self.pointer.0, self.pointer.1, self.pointer_on_link());
        if self.damage.is_empty() && self.drawn == Some(pointer) {
            return (&self.frame, Vec::new());
        }
        let dirty = core::mem::take(&mut self.damage);
        let mut out = dirty.clone();
        let under = |x, y| {
            let r = Rect {
                x,
                y,
                w: POINTER_W,
                h: POINTER_H,
            };
            damage::intersect(r, screen)
        };
        // Take the old pointer off before drawing below it.
        if let Some((x, y, _)) = self.drawn
            && let Some(r) = under(x, y)
        {
            damage::restore(&mut self.frame, r, &self.under);
            damage::add(&mut out, screen, r);
        }
        for r in dirty {
            self.compose(r);
        }
        if let Some(r) = under(pointer.0, pointer.1) {
            damage::save(&self.frame, r, &mut self.under);
            gui::draw_pointer(&mut self.frame, pointer.0, pointer.1, pointer.2);
            damage::add(&mut out, screen, r);
        }
        self.drawn = Some(pointer);
        (&self.frame, out)
    }
}
