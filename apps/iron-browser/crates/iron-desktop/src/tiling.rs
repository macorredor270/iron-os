//! Master and stack tiling.

use alloc::vec::Vec;
use iron_layout::Rect;

/// Rectangles for `n` windows in `area`: the first one in the master column
/// (`master` percent wide), the rest stacked on its right, `gap` pixels
/// apart and from the edges.
pub fn tile(area: Rect, n: usize, gap: i32, master: i32) -> Vec<Rect> {
    let inner = Rect {
        x: area.x + gap,
        y: area.y + gap,
        w: (area.w - 2 * gap).max(1),
        h: (area.h - 2 * gap).max(1),
    };
    let mut out = Vec::with_capacity(n);
    if n == 0 {
        return out;
    }
    if n == 1 {
        out.push(inner);
        return out;
    }
    let left = ((inner.w - gap) * master / 100).max(1);
    out.push(Rect { w: left, ..inner });
    let k = (n - 1) as i32;
    let free = (inner.h - gap * (k - 1)).max(k);
    for i in 0..k {
        // Split so the pixels of the division add up to the whole height.
        let (a, b) = (free * i / k, free * (i + 1) / k);
        out.push(Rect {
            x: inner.x + left + gap,
            y: inner.y + a + gap * i,
            w: (inner.w - left - gap).max(1),
            h: b - a,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn master_and_stack_fill_the_area_with_gaps() {
        let area = r(0, 0, 1000, 700);
        assert!(tile(area, 0, 8, 50).is_empty());
        assert_eq!(tile(area, 1, 8, 50), [r(8, 8, 984, 684)]);
        assert_eq!(
            tile(area, 3, 8, 50),
            [
                r(8, 8, 488, 684),
                r(504, 8, 488, 338),
                r(504, 354, 488, 338)
            ]
        );
    }
}
