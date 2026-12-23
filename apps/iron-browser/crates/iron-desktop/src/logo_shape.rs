//! The large logo of the empty desktop as outlines, so that its slanted
//! edges are smooth at any size.

use alloc::vec::Vec;

/// Width and height in outline units.
const SIZE: (i32, i32) = (97, 24);
/// Outlines and holes in half units, traced from the logo bitmap.
const OUTLINES: [&[(i32, i32)]; 6] = [
    // The bolt.
    &[
        (14, 0),
        (33, 0),
        (25, 16),
        (34, 22),
        (16, 48),
        (8, 48),
        (12, 28),
        (0, 28),
    ],
    // R and its hole.
    &[
        (50, 0),
        (84, 0),
        (91, 4),
        (90, 12),
        (86, 20),
        (80, 26),
        (73, 32),
        (74, 34),
        (75, 48),
        (62, 48),
        (58, 34),
        (48, 34),
        (44, 48),
        (32, 48),
    ],
    &[(60, 12), (76, 12), (76, 16), (72, 22), (57, 22)],
    // O and its hole.
    &[
        (104, 0),
        (134, 0),
        (139, 6),
        (137, 16),
        (128, 38),
        (120, 48),
        (92, 48),
        (87, 42),
        (89, 34),
        (98, 8),
    ],
    &[(110, 12), (126, 12), (116, 36), (100, 36)],
    // N.
    &[
        (150, 0),
        (162, 0),
        (171, 22),
        (180, 0),
        (194, 0),
        (178, 48),
        (166, 48),
        (156, 26),
        (146, 48),
        (134, 48),
    ],
];
/// Samples per pixel in each direction.
const SUB: i32 = 4;

/// Coverage, 0..=255, of each pixel at `scale` pixels per unit, row by row;
/// with the width and height.
pub fn coverage(scale: i32) -> (i32, i32, Vec<u8>) {
    let (w, h) = (SIZE.0 * scale, SIZE.1 * scale);
    let mut count = alloc::vec![0u8; (w * h) as usize];
    let mut crossings = Vec::new();
    // Work in eighths of a pixel, where sample centres are odd numbers.
    let unit = SUB * 2 * scale / 2;
    for line in 0..h * SUB {
        let y = line * 2 + 1;
        crossings.clear();
        for outline in OUTLINES {
            for (i, &(ax, ay)) in outline.iter().enumerate() {
                let (bx, by) = outline[(i + 1) % outline.len()];
                let (ax, ay, bx, by) = (ax * unit, ay * unit, bx * unit, by * unit);
                if (ay <= y) != (by <= y) {
                    crossings.push(ax + (bx - ax) * (y - ay) / (by - ay));
                }
            }
        }
        crossings.sort_unstable();
        // Even-odd: holes are just more outlines.
        for span in crossings.as_chunks::<2>().0 {
            let (first, end) = (span[0] / 2, span[1] / 2);
            for sample in first.max(0)..end.min(w * SUB) {
                count[((line / SUB) * w + sample / SUB) as usize] += 1;
            }
        }
    }
    for c in &mut count {
        *c = (u32::from(*c) * 255 / (SUB * SUB) as u32) as u8;
    }
    (w, h, count)
}
