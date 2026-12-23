use iron_font::{Font, brotli};

const TINY: &[u8] = include_bytes!("data/tiny.ttf");

#[test]
fn reads_metrics_and_character_map() {
    let font = Font::decode(TINY).expect("decode tiny.ttf");
    assert!(font.has('A') && font.has('B') && !font.has('Z'));
    assert_eq!(font.advance('A', 100.0) + font.advance('B', 100.0), 120.0);
    let metrics = font.line_metrics(100);
    assert_eq!((metrics.ascent, metrics.descent), (80, 20));
    assert!(!font.has_weight_axis() && font.at_weight(700) == font);
}

#[test]
fn rasterizes_simple_and_curved_glyphs() {
    let font = Font::decode(TINY).expect("decode tiny.ttf");
    for c in ['A', 'B'] {
        let glyph = font.rasterize(c, 100).expect("glyph");
        assert!(glyph.width >= 35 && glyph.height >= 65);
        assert!(glyph.alpha.iter().any(|&v| v > 200));
        assert_eq!(glyph.width * glyph.height, glyph.alpha.len());
    }
}

#[test]
fn rejects_what_is_not_a_font() {
    assert!(Font::decode(b"not a font").is_none());
    assert!(Font::decode(b"wOF2").is_none());
    for end in 0..TINY.len() {
        let _ = Font::decode(&TINY[..end]).map(|f| f.rasterize('A', 20));
    }
}

#[test]
fn brotli_empty_and_truncated_streams() {
    // `printf '' | brotli` and `printf 'abc' | brotli`.
    assert_eq!(brotli::decompress(&[0x3b], 10), Some(Vec::new()));
    let abc = [0x0b, 0x01, 0x80, b'a', b'b', b'c', 0x03];
    assert_eq!(brotli::decompress(&abc, 10).as_deref(), Some(&b"abc"[..]));
    assert_eq!(brotli::decompress(&abc, 2), None);
    assert_eq!(brotli::decompress(&abc[..4], 10), None);
}
