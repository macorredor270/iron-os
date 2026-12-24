//! Application icons: a two-tone rounded square with a white glyph, drawn at
//! the size asked for. Each glyph is rasterised once per size and kept as one
//! byte of coverage per pixel.

use crate::damage;
use alloc::format;
use alloc::vec::Vec;
use iron_layout::{Color, Rect};
use iron_paint::Canvas;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum App {
    Browser,
    Terminal,
    Files,
    Images,
    Settings,
    /// A console program.
    Program,
}

/// Glyphs kept at most.
const CACHED: usize = 16;

impl App {
    /// Top and bottom colour of the tile.
    fn tones(self) -> (Color, Color) {
        let c = Color::rgb;
        match self {
            App::Browser => (c(0x4a, 0x8f, 0xd8), c(0x2b, 0x5f, 0xa8)),
            App::Terminal => (c(0x4a, 0x4f, 0x5c), c(0x26, 0x29, 0x32)),
            App::Files => (c(0xf0, 0x9a, 0x45), c(0xc9, 0x66, 0x1c)),
            App::Images => (c(0x4c, 0xb0, 0x8e), c(0x2a, 0x7c, 0x63)),
            App::Settings => (c(0x8d, 0x93, 0xa2), c(0x5b, 0x60, 0x6e)),
            App::Program => (c(0x6b, 0x6f, 0x7a), c(0x45, 0x49, 0x52)),
        }
    }

    /// The glyph, on a 24 by 24 grid.
    fn glyph(self) -> &'static str {
        match self {
            App::Browser => {
                "<g fill='none' stroke='#fff' stroke-width='1.8'><circle cx='12' cy='12' r='9'/>\
                 <ellipse cx='12' cy='12' rx='4' ry='9'/><path d='M3 12h18'/></g>"
            }
            App::Terminal | App::Program => {
                "<g fill='none' stroke='#fff' stroke-width='2.4' stroke-linecap='round' \
                 stroke-linejoin='round'><path d='M5 7l5 5-5 5'/><path d='M13 17h6'/></g>"
            }
            App::Files => "<path fill='#fff' d='M3 6h6l2 2.5h10V19H3z'/>",
            App::Images => {
                "<circle cx='8.5' cy='8.5' r='2.5' fill='#fff'/>\
                 <path fill='#fff' d='M3 19l6-7 4 4 3-3 5 6z'/>"
            }
            App::Settings => {
                "<g fill='none' stroke='#fff'><circle cx='12' cy='12' r='5.5' stroke-width='3'/>\
                 <path stroke-width='3' d='M12 2v4M12 18v4M2 12h4M18 12h4M5 5l2.8 2.8M16.2 16.2L19 \
                 19M19 5l-2.8 2.8M7.8 16.2L5 19'/></g>"
            }
        }
    }

    fn coverage(self, size: i32) -> Vec<u8> {
        let svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24'>{}</svg>",
            self.glyph()
        );
        let size = size as usize;
        match iron_image::svg::render(svg.as_bytes(), Some((size, size))) {
            Ok(image) => (0..size * size)
                .map(|i| image.get(i % size, i / size)[3])
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

#[derive(Default)]
pub struct Icons {
    glyphs: Vec<(App, i32, Vec<u8>)>,
}

impl Icons {
    /// The icon of `app` as a `size` pixel square at (x, y). The canvas clip
    /// applies.
    pub fn draw(&mut self, c: &mut Canvas, x: i32, y: i32, size: i32, app: App) {
        let (top, bottom) = app.tones();
        let radius = size * 2 / 7;
        for row in 0..size {
            let part = (row * 16 / size.max(1)) as u16;
            let color = crate::ui::blend(top, bottom, part);
            // How far into a corner this row is.
            let edge = row.min(size - 1 - row);
            let inset = if edge < radius { radius } else { 0 };
            let line = Rect {
                x: x + inset,
                y: y + row,
                w: size - 2 * inset,
                h: 1,
            };
            c.fill_rect(line, color);
            for i in 0..inset {
                let a = damage::coverage(radius, 1, i, edge).0;
                for px in [x + i, x + size - 1 - i] {
                    dot(c, px, y + row, Color { a, ..color });
                }
            }
        }
        let glyph = size * 5 / 8;
        let at = match self.glyphs.iter().position(|g| g.0 == app && g.1 == glyph) {
            Some(at) => at,
            None => {
                if self.glyphs.len() == CACHED {
                    self.glyphs.remove(0);
                }
                self.glyphs.push((app, glyph, app.coverage(glyph)));
                self.glyphs.len() - 1
            }
        };
        let pad = (size - glyph) / 2;
        for (i, &a) in self.glyphs[at].2.iter().enumerate() {
            if a != 0 {
                let i = i as i32;
                let white = Color {
                    a,
                    ..Color::rgb(255, 255, 255)
                };
                dot(c, x + pad + i % glyph, y + pad + i / glyph, white);
            }
        }
    }
}

fn dot(c: &mut Canvas, x: i32, y: i32, color: Color) {
    c.fill_rect(Rect { x, y, w: 1, h: 1 }, color);
}
