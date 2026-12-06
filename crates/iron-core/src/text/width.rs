//! Terminal column width of a scalar value (wcwidth-like).
//!
//! Approximation built from Unicode's East_Asian_Width (W/F) and
//! Emoji_Presentation properties plus the main combining-mark blocks. It is
//! good enough for terminal editing; exact tables can be generated later.

/// Sorted, non-overlapping inclusive ranges with width 0.
const ZERO_WIDTH: &[(u32, u32)] = &[
    (0x0300, 0x036f), // combining diacritical marks
    (0x0483, 0x0489),
    (0x0591, 0x05bd),
    (0x0610, 0x061a),
    (0x064b, 0x065f),
    (0x0e31, 0x0e31),
    (0x0e34, 0x0e3a),
    (0x0e47, 0x0e4e),
    (0x1ab0, 0x1aff),
    (0x1dc0, 0x1dff),
    (0x200b, 0x200f), // zero-width space, ZWNJ, ZWJ, marks
    (0x2028, 0x202e),
    (0x2060, 0x2064),
    (0x20d0, 0x20ff),
    (0xfe00, 0xfe0f), // variation selectors
    (0xfe20, 0xfe2f),
    (0xfeff, 0xfeff),   // BOM / ZWNBSP
    (0x1f3fb, 0x1f3ff), // emoji skin-tone modifiers
    (0xe0001, 0xe007f), // tags
    (0xe0100, 0xe01ef), // variation selectors supplement
];

/// Sorted, non-overlapping inclusive ranges with width 2.
const WIDE: &[(u32, u32)] = &[
    (0x1100, 0x115f), // Hangul Jamo initial consonants
    (0x231a, 0x231b),
    (0x2329, 0x232a),
    (0x23e9, 0x23ec),
    (0x23f0, 0x23f0),
    (0x23f3, 0x23f3),
    (0x25fd, 0x25fe),
    (0x2614, 0x2615),
    (0x2648, 0x2653),
    (0x267f, 0x267f),
    (0x2693, 0x2693),
    (0x26a1, 0x26a1),
    (0x26aa, 0x26ab),
    (0x26bd, 0x26be),
    (0x26c4, 0x26c5),
    (0x26ce, 0x26ce),
    (0x26d4, 0x26d4),
    (0x26ea, 0x26ea),
    (0x26f2, 0x26f3),
    (0x26f5, 0x26f5),
    (0x26fa, 0x26fa),
    (0x26fd, 0x26fd),
    (0x2705, 0x2705),
    (0x270a, 0x270b),
    (0x2728, 0x2728),
    (0x274c, 0x274c),
    (0x274e, 0x274e),
    (0x2753, 0x2755),
    (0x2757, 0x2757),
    (0x2795, 0x2797),
    (0x27b0, 0x27b0),
    (0x27bf, 0x27bf),
    (0x2b1b, 0x2b1c),
    (0x2b50, 0x2b50),
    (0x2b55, 0x2b55),
    (0x2e80, 0x303e), // CJK radicals, punctuation
    (0x3041, 0x33ff), // kana, bopomofo, CJK compatibility
    (0x3400, 0x4dbf), // CJK extension A
    (0x4e00, 0x9fff), // CJK unified ideographs
    (0xa000, 0xa4cf), // Yi
    (0xa960, 0xa97f),
    (0xac00, 0xd7a3), // Hangul syllables
    (0xf900, 0xfaff), // CJK compatibility ideographs
    (0xfe10, 0xfe19),
    (0xfe30, 0xfe6f),
    (0xff00, 0xff60), // fullwidth forms
    (0xffe0, 0xffe6),
    (0x16fe0, 0x16fe4),
    (0x17000, 0x18cd5), // Tangut
    (0x1b000, 0x1b2fb), // kana supplement
    (0x1f004, 0x1f004),
    (0x1f0cf, 0x1f0cf),
    (0x1f18e, 0x1f18e),
    (0x1f191, 0x1f19a),
    (0x1f200, 0x1f202),
    (0x1f210, 0x1f23b),
    (0x1f240, 0x1f248),
    (0x1f250, 0x1f251),
    (0x1f260, 0x1f265),
    (0x1f300, 0x1f3fa), // emoji (skin tones 1f3fb..1f3ff are zero width)
    (0x1f400, 0x1f64f),
    (0x1f680, 0x1f6ff),
    (0x1f7e0, 0x1f7eb),
    (0x1f90c, 0x1f9ff),
    (0x1fa70, 0x1faff),
    (0x20000, 0x2fffd), // CJK extensions B..F
    (0x30000, 0x3fffd), // CJK extension G..
];

fn in_table(table: &[(u32, u32)], value: u32) -> bool {
    table
        .binary_search_by(|&(start, end)| {
            if end < value {
                core::cmp::Ordering::Less
            } else if start > value {
                core::cmp::Ordering::Greater
            } else {
                core::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Columns occupied by `ch`: 0 for controls and combining marks, 2 for wide
/// characters, 1 otherwise.
pub fn char_width(ch: char) -> usize {
    let value = ch as u32;
    if value < 0x20 || (0x7f..0xa0).contains(&value) {
        return 0;
    }
    if value < 0x300 {
        return 1;
    }
    if in_table(ZERO_WIDTH, value) {
        0
    } else if in_table(WIDE, value) {
        2
    } else {
        1
    }
}

/// Columns occupied by a string.
pub fn str_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

#[cfg(test)]
mod tests {
    use super::{WIDE, ZERO_WIDTH, char_width, str_width};

    #[test]
    fn tables_are_sorted_and_disjoint() {
        for table in [ZERO_WIDTH, WIDE] {
            for window in table.windows(2) {
                assert!(window[0].0 <= window[0].1);
                assert!(window[0].1 < window[1].0, "{window:x?}");
            }
        }
        for &(start, end) in ZERO_WIDTH {
            for &(wide_start, wide_end) in WIDE {
                assert!(end < wide_start || start > wide_end);
            }
        }
    }

    #[test]
    fn common_widths() {
        assert_eq!(char_width('a'), 1);
        assert_eq!(char_width('ñ'), 1);
        assert_eq!(char_width('€'), 1);
        assert_eq!(char_width('\u{0301}'), 0); // combining acute
        assert_eq!(char_width('\u{200d}'), 0); // ZWJ
        assert_eq!(char_width('\n'), 0);
        assert_eq!(char_width('日'), 2);
        assert_eq!(char_width('한'), 2);
        assert_eq!(char_width('Ａ'), 2); // fullwidth A
        assert_eq!(char_width('😀'), 2);
        assert_eq!(char_width('🚀'), 2);
        assert_eq!(str_width("n\u{0303}"), 1); // decomposed ñ
        assert_eq!(str_width("IRON OS 日本 😀"), 15);
    }
}
