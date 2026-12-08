use iron_font::truetype::Face;

const TINY: &[u8] = include_bytes!("data/tiny.ttf");

#[test]
fn parses_metrics_and_character_map() {
    let face = Face::parse(TINY).expect("parse tiny.ttf");
    assert_eq!(face.units_per_em(), 1000);
    assert_eq!(face.glyph_index('A'), Some(1));
    assert_eq!(face.glyph_index('B'), Some(2));
    assert_eq!(face.glyph_index('Z'), None);
    assert_eq!(face.text_width("AB", 100), 120);
    let metrics = face.line_metrics(100);
    assert_eq!((metrics.ascent, metrics.descent), (80, 20));
}

#[test]
fn rasterizes_simple_and_curved_glyphs() {
    let face = Face::parse(TINY).expect("parse tiny.ttf");
    let a = face.rasterize('A', 100).expect("glyph A");
    assert!(a.width >= 35 && a.height >= 65, "{a:?}");
    assert!(a.alpha.iter().any(|&v| v > 200));
    assert_eq!(a.width * a.height, a.alpha.len());

    let b = face.rasterize('B', 100).expect("glyph B");
    assert!(b.width >= 40 && b.height >= 65, "{b:?}");
    assert!(b.alpha.iter().any(|&v| v > 200));
}

#[test]
fn rejects_non_sfnt_bytes() {
    assert!(Face::parse(b"not a font").is_none());
}
