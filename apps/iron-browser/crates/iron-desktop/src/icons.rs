//! Small 12 by 12 icons, one bit per pixel.

use crate::damage;
use iron_layout::{Color, Rect};
use iron_paint::Canvas;

pub const SIZE: i32 = 12;
pub type Icon = [u16; 12];

pub const CLOSE: Icon = [
    0, 0x606, 0x70e, 0x39c, 0x1f8, 0x0f0, 0x0f0, 0x1f8, 0x39c, 0x70e, 0x606, 0,
];
pub const MINIMIZE: Icon = [0, 0, 0, 0, 0, 0, 0, 0, 0x7fe, 0x7fe, 0, 0];
pub const TERMINAL: Icon = [
    0xfff, 0x801, 0xa01, 0x901, 0x881, 0x901, 0xa01, 0x801, 0x8f9, 0x801, 0xfff, 0,
];
pub const BROWSER: Icon = [
    0x1f8, 0x264, 0x462, 0x861, 0xfff, 0x861, 0x861, 0xfff, 0x861, 0x462, 0x264, 0x1f8,
];
pub const IMAGE: Icon = [
    0xfff, 0x801, 0x831, 0x831, 0x801, 0x881, 0x9c1, 0xbe5, 0xffd, 0xfff, 0xfff, 0,
];
pub const FOLDER: Icon = [
    0, 0xf80, 0x840, 0xfff, 0x801, 0x801, 0x801, 0x801, 0x801, 0xfff, 0, 0,
];

pub fn draw(c: &mut Canvas, clip: Rect, icon: &Icon, x: i32, y: i32, color: Color) {
    for (dy, bits) in icon.iter().enumerate() {
        for dx in 0..SIZE {
            if bits & (0x800 >> dx) != 0 {
                let dot = Rect {
                    x: x + dx,
                    y: y + dy as i32,
                    w: 1,
                    h: 1,
                };
                damage::fill(c, clip, dot, color);
            }
        }
    }
}
