//! `cargo run --example specimen -- FONT OUT.pgm [TEXT] [WEIGHT]`: a line of
//! text at 12, 16 and 40 px, to check a font by eye.

use iron_font::Font;
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [font, out, rest @ ..] = &args[..] else {
        panic!("usage: specimen FONT OUT.pgm [TEXT] [WEIGHT]");
    };
    let bytes = std::fs::read(font).expect("read the font");
    let mut font = Font::decode(&bytes).expect("decode the font");
    if let Some(weight) = rest.get(1) {
        font = font.at_weight(weight.parse().expect("weight"));
    }
    let text = rest
        .first()
        .map_or("AVATAR Toy, fi: ¿Qué? ágil 0123 @&{}", |t| t);
    let (width, height) = (900usize, 120usize);
    let mut image = vec![255u8; width * height];
    let mut baseline = 0;
    for px in [12, 16, 40] {
        let metrics = font.line_metrics(px);
        baseline += metrics.ascent;
        let (mut pen, mut previous) = (10.0f32, None);
        for c in text.chars() {
            pen += previous.map_or(0.0, |p| font.kerning(p, c, px as f32));
            if let Some(glyph) = font.rasterize(c, px) {
                for y in 0..glyph.height {
                    for x in 0..glyph.width {
                        let ix = pen.round() as i32 + glyph.x + x as i32;
                        let iy = baseline + glyph.y + y as i32;
                        if (0..width as i32).contains(&ix) && (0..height as i32).contains(&iy) {
                            let slot = &mut image[iy as usize * width + ix as usize];
                            *slot = (*slot).min(255 - glyph.at(x, y));
                        }
                    }
                }
            }
            pen += font.advance(c, px as f32);
            previous = Some(c);
        }
        baseline += metrics.descent + 4;
    }
    let mut file = std::fs::File::create(out).expect("create the image");
    write!(file, "P5\n{width} {height}\n255\n").expect("write");
    file.write_all(&image).expect("write");
    let kern = font.kerning('A', 'V', 1000.0);
    println!(
        "weight axis {}, AV {kern}, A {}",
        font.has_weight_axis(),
        font.advance('A', 1000.0)
    );
}
