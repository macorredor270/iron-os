//! Renders what `--png` cannot yet: `url()` backgrounds and a repaint
//! without layout. `cargo run -p iron-paint --example effects <out-dir> <width>`

use std::rc::Rc;

use iron_css::{Color, Length};
use iron_image::Image;
use iron_paint::{Canvas, build_display_list_with_backgrounds};

fn main() {
    let mut args = std::env::args().skip(1);
    let out = args.next().expect("output directory");
    let width: i32 = args.next().and_then(|w| w.parse().ok()).expect("width");
    let html = include_str!("../../../fixtures/css-effects.html");
    let doc = iron_html::parse(html).expect("fixture");
    let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
    let author = iron_css::parse_stylesheet(&iron_css::collect_author_css(&doc));
    let mut styles = iron_css::cascade_with(&doc, &ua, &[author], width, 600);
    // A 16×16 orange and blue checker stands in for tile.png.
    let rgba = (0..256)
        .flat_map(|i| {
            if (i % 16 < 8) == (i / 16 < 8) {
                [240, 140, 20, 255]
            } else {
                [30, 60, 160, 255]
            }
        })
        .collect();
    let tile = Rc::new(Image {
        width: 16,
        height: 16,
        rgba,
        density: 1,
        vector: None,
        kept: None,
    });
    let mut layout = iron_layout::layout(&doc, &styles, width, 600);
    for name in ["before", "after"] {
        let list = build_display_list_with_backgrounds(&layout, &|_| None, &|_| Some(tile.clone()));
        let mut canvas =
            Canvas::new(width, layout.height.max(1), Color::WHITE).expect("canvas size");
        canvas.paint(&list);
        let path = format!("{out}/effects-{name}-{width}.png");
        std::fs::write(path, canvas.to_png()).expect("write png");
        let node = doc
            .descendants(iron_dom::Document::ROOT)
            .into_iter()
            .find(|&n| doc.element(n).is_some_and(|e| e.attr("id") == Some("move")))
            .expect("#move");
        let style = styles.get_mut(node).expect("style");
        style.color = Color {
            r: 200,
            g: 0,
            b: 0,
            a: 255,
        };
        style.background = Color {
            r: 255,
            g: 240,
            b: 150,
            a: 255,
        };
        for side in &mut style.border {
            side.color = Some(style.color);
        }
        style.translate = [Length::Px(60), Length::Px(0)];
        let style = Rc::new(style.clone());
        if name == "before" {
            let path = layout.paths(&[node.0].into()).remove(&node.0).expect("box");
            println!("repainted in place: {}", layout.repaint(&path, &style));
        }
    }
}
