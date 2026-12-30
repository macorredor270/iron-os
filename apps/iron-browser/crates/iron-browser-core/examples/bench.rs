//! Times each rendering phase on the fixture pages, best of N runs:
//! `cargo run --release -p iron-browser-core --example bench [runs [copies]]`
//! `copies` repeats each page's body to make it as large as a real one.

use std::hint::black_box;
use std::time::Instant;

use iron_css::Color;
use iron_paint::{Canvas, build_display_list};

fn best<T>(runs: usize, mut work: impl FnMut() -> T) -> (f64, T) {
    let mut fastest = f64::MAX;
    let mut last = None;
    for _ in 0..runs {
        let start = Instant::now();
        let out = black_box(work());
        fastest = fastest.min(start.elapsed().as_secs_f64() * 1e3);
        last = Some(out);
    }
    (fastest, last.expect("at least one run"))
}

fn repeat_body(html: &str, copies: usize) -> String {
    let open = html
        .find("<body")
        .and_then(|at| Some(at + html[at..].find('>')? + 1));
    let close = html.rfind("</body>");
    match (open, close) {
        (Some(open), Some(close)) => format!(
            "{}{}{}",
            &html[..open],
            html[open..close].repeat(copies),
            &html[close..]
        ),
        _ => html.repeat(copies),
    }
}

fn main() {
    let mut args = std::env::args().skip(1).filter_map(|a| a.parse().ok());
    let runs: usize = args.next().unwrap_or(20).max(1);
    let copies: usize = args.next().unwrap_or(1).max(1);
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures");
    let mut pages: Vec<_> = std::fs::read_dir(dir)
        .expect("fixtures")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "html"))
        .collect();
    pages.sort();
    println!("runs={runs} copies={copies}, milliseconds");
    println!(
        "{:<20}{:>7}{:>9}{:>9}{:>9}{:>9}{:>9}{:>9}",
        "page", "nodes", "html", "css", "cascade", "layout", "list", "paint"
    );
    let mut totals = [0.0; 6];
    for page in pages {
        let html = repeat_body(&std::fs::read_to_string(&page).expect("page"), copies);
        let (parse, doc) = best(runs, || iron_html::parse(&html).expect("html"));
        let (css, (ua, author)) = best(runs, || {
            (
                iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS),
                [iron_css::parse_stylesheet(&iron_css::collect_author_css(
                    &doc,
                ))],
            )
        });
        let (cascade, styles) = best(runs, || {
            iron_css::cascade_with(&doc, &ua, &author, 1024, 768)
        });
        let (layout_ms, layout) = best(runs, || iron_layout::layout(&doc, &styles, 1024, 768));
        let (list_ms, list) = best(runs, || build_display_list(&layout));
        let (paint, canvas) = best(runs, || {
            let mut canvas = Canvas::new(1024, 768, Color::WHITE).expect("canvas");
            canvas.paint(&list);
            canvas
        });
        let row = [parse, css, cascade, layout_ms, list_ms, paint];
        for (total, ms) in totals.iter_mut().zip(row) {
            *total += ms;
        }
        // The checksum tells whether a speed change left the pixels alone.
        println!(
            "{:<20}{:>7}{}  {:016x}",
            page.file_stem().expect("name").to_string_lossy(),
            doc.descendants(iron_dom::Document::ROOT).len(),
            row.map(|ms| format!("{ms:>9.3}")).concat(),
            canvas.checksum()
        );
    }
    println!(
        "{:<27}{}",
        "total",
        totals.map(|ms| format!("{ms:>9.3}")).concat()
    );
}
