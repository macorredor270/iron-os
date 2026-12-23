//! IRON Browser engine pipeline, shared by the Linux and IRON OS executables:
//! bytes → HTML parser → DOM → CSS cascade → layout → display list → pixels.
//! `#![no_std]` + `alloc`; no host types, paths or system calls.
//!
//! The browser chrome (monochrome bar with the IRON logo and the address)
//! is painted by the same display list and rasterizer as the page.

#![no_std]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub mod browser;
mod bytes;
pub mod forms;
pub mod gui;
mod page_dom;
pub mod scripts;
pub mod text;
pub mod websocket;

pub use iron_css as css;
pub use iron_dom as dom;
pub use iron_html as html;
pub use iron_layout as layout;
pub use iron_paint as paint;
pub use page_dom::View;

use iron_layout::{Color, Layout, Rect};
use iron_paint::{Canvas, DisplayItem, PaintError};

pub const VERSION: &str = "0.1.0";

/// Height of the browser chrome bar, in pixels.
pub const CHROME_HEIGHT: i32 = 44;

/// The B1 fixture: identical bytes in the Linux binary and the IRON OS ELF.
pub const SELF_TEST_HTML: &str = include_str!("../../../fixtures/basic.html");
pub const SELF_TEST_ADDRESS: &str = "iron://self-test";
pub const SELF_TEST_VIEWPORT: (i32, i32) = (640, 480);
/// FNV-1a 64 of the self-test framebuffer (chrome + page), fixed by the
/// `self_test_is_stable` test. Any rendering change must update it.
pub const SELF_TEST_CHECKSUM: u64 = 0x21b3_78f5_5d8e_49e7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Page viewport (below the chrome).
    pub width: i32,
    pub height: i32,
    /// Paint the IRON chrome bar on top of the page.
    pub chrome: bool,
    /// Text shown in the address field.
    pub address: String,
}

impl Options {
    pub fn new(width: i32, height: i32, address: &str) -> Self {
        Self {
            width,
            height,
            chrome: true,
            address: String::from(address),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    Html(iron_html::ParseError),
    Paint(PaintError),
    BadViewport { width: i32, height: i32 },
}

impl core::fmt::Display for EngineError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Html(e) => write!(f, "html: {e}"),
            Self::Paint(e) => write!(f, "paint: {e}"),
            Self::BadViewport { width, height } => write!(f, "invalid viewport {width}x{height}"),
        }
    }
}

/// Everything the pipeline produced for one document.
pub struct Page {
    pub dom: iron_dom::Document,
    pub layout: Layout,
    pub display_list: Vec<DisplayItem>,
    pub canvas: Canvas,
}

const CHROME_BG: Color = Color::rgb(0, 0, 0);
const CHROME_FG: Color = Color::rgb(255, 255, 255);
const CHROME_FIELD: Color = Color::rgb(24, 24, 24);

/// Display items for the chrome bar of `width` pixels.
pub fn chrome_items(width: i32, address: &str) -> Vec<DisplayItem> {
    let mut items = Vec::new();
    let rect = |x, y, w, h, color| DisplayItem::Rect {
        rect: Rect { x, y, w, h },
        color,
    };
    items.push(rect(0, 0, width, CHROME_HEIGHT, CHROME_BG));
    let logo_y = (CHROME_HEIGHT - iron_paint::logo::HEIGHT as i32) / 2;
    items.push(DisplayItem::Logo {
        x: 12,
        y: logo_y,
        color: CHROME_FG,
    });
    let fx = 12 + iron_paint::logo::WIDTH as i32 + 16;
    let fw = width - fx - 12;
    if fw > 24 {
        let (fy, fh) = (8, CHROME_HEIGHT - 16);
        items.push(rect(fx, fy, fw, fh, CHROME_FG));
        items.push(rect(fx + 1, fy + 1, fw - 2, fh - 2, CHROME_FIELD));
        let scale = 2;
        let advance = iron_layout::ADVANCE * scale;
        let room = ((fw - 20) / advance).max(0) as usize;
        let mut text: String = address.chars().take(room).collect();
        if address.chars().count() > room && room > 3 {
            text = address.chars().take(room - 3).collect();
            text.push_str("...");
        }
        let line = iron_layout::LINE * scale;
        items.push(DisplayItem::Text {
            x: fx + 10,
            y: fy + (fh - line) / 2,
            text,
            color: CHROME_FG,
            scale,
            bold: false,
            px: 0,
            font: None,
            spacing: 0,
        });
    }
    items.push(rect(0, CHROME_HEIGHT - 1, width, 1, CHROME_FG));
    items
}

/// Runs the whole pipeline on a document.
pub fn render(source: &[u8], options: &Options) -> Result<Page, EngineError> {
    let (w, h) = (options.width, options.height);
    if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
        return Err(EngineError::BadViewport {
            width: w,
            height: h,
        });
    }
    let text = String::from_utf8_lossy(source);
    let mut dom = iron_html::parse(&text).map_err(EngineError::Html)?;
    // Page scripts run before the cascade, so what they build is laid out.
    let view = View {
        width: w,
        height: h,
        scroll: 0,
    };
    scripts::run_inline(&mut dom, &options.address, view);
    page_dom::flatten_shadows(&mut dom);
    compose(dom, None, options)
}

/// [`render`] for a document a [`browser::Browser`] has loaded, with its
/// stylesheets, images, backgrounds and form controls.
pub fn render_browser(browser: &browser::Browser, options: &Options) -> Result<Page, EngineError> {
    let (w, h) = (options.width, options.height);
    if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
        return Err(EngineError::BadViewport {
            width: w,
            height: h,
        });
    }
    compose(browser.presented_graphical(), Some(browser), options)
}

/// Styles and layout of `dom`. Where `@container` asks for the size of a box
/// both are made again with the sizes found, until they agree; `known` starts
/// with those of the last time and `first` with the styles they gave, if made.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lay_out(
    dom: &iron_dom::Document,
    ua: &iron_css::Stylesheet,
    author: &[iron_css::Stylesheet],
    (width, height): (i32, i32),
    images: iron_layout::ImageSizes<'_>,
    fonts: &iron_font::FontBook,
    known: &mut BTreeMap<usize, (i32, i32)>,
    mut first: Option<iron_css::StyleMap>,
) -> (iron_css::StyleMap, Layout) {
    fn measure(b: &iron_layout::LayoutBox, out: &mut BTreeMap<usize, (i32, i32)>) {
        if let Some(node) = b.node
            && b.style.container != iron_css::Container::None
        {
            out.insert(node.0, (b.content.w, b.content.h));
        }
        b.children.iter().for_each(|c| measure(c, out));
    }
    let env = iron_css::Environment {
        width,
        height,
        reduced_motion: false,
    };
    let mut passes = 0;
    loop {
        let styles = first
            .take()
            .unwrap_or_else(|| iron_css::cascade_sized(dom, ua, author, &env, known));
        let face = iron_layout::Face::Sans;
        let layout = iron_layout::layout_fonts(dom, &styles, (width, height), images, face, fonts);
        let mut found = BTreeMap::new();
        if styles.uses_containers()
            && let Some(root) = &layout.root
        {
            measure(root, &mut found);
        }
        passes += 1;
        let settled = found == *known || passes == 3;
        *known = found;
        if settled {
            return (styles, layout);
        }
    }
}

fn compose(
    dom: iron_dom::Document,
    browser: Option<&browser::Browser>,
    options: &Options,
) -> Result<Page, EngineError> {
    let (w, h) = (options.width, options.height);
    let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
    let author = iron_css::parse_stylesheet(&iron_css::collect_author_css(&dom));
    let image = |id| browser.and_then(|b| b.image(id));
    let sizes = |id| {
        image(id)
            .map(|i| i.natural())
            .map(|(w, h)| (w as i32, h as i32))
    };
    let fonts = browser.map(browser::Browser::fonts).unwrap_or_default();
    let (styles, layout) = lay_out(
        &dom,
        &ua,
        &[author],
        (w, h),
        &sizes,
        &fonts,
        &mut BTreeMap::new(),
        None,
    );
    let background = |key| {
        let (_, url) = styles.image_urls().find(|(own, _)| *own == key)?;
        browser?.background(url)
    };
    let mut display_list = Vec::new();
    let top = if options.chrome { CHROME_HEIGHT } else { 0 };
    if options.chrome {
        display_list.extend(chrome_items(w, &options.address));
    }
    for mut item in iron_paint::build_display_list_with_backgrounds(&layout, &image, &background) {
        item.translate(0, top);
        display_list.push(item);
    }
    let canvas_height = top.saturating_add(layout.height);
    let mut canvas = Canvas::new(w, canvas_height, Color::WHITE).map_err(EngineError::Paint)?;
    canvas.paint(&display_list);
    Ok(Page {
        dom,
        layout,
        display_list,
        canvas,
    })
}

/// Counts of display-list items: (rects, texts, logos).
pub fn display_counts(list: &[DisplayItem]) -> (usize, usize, usize) {
    list.iter().fold((0, 0, 0), |(r, t, l), item| match item {
        DisplayItem::Rect { .. } | DisplayItem::RoundRect { .. } | DisplayItem::Shadow { .. } => {
            (r + 1, t, l)
        }
        DisplayItem::Text { .. } => (r, t + 1, l),
        DisplayItem::Logo { .. } => (r, t, l + 1),
        DisplayItem::Image { .. } => (r, t, l),
        DisplayItem::Clip { .. } | DisplayItem::Mask { .. } | DisplayItem::ClipEnd => (r, t, l),
        DisplayItem::Layer { items, .. } => {
            let (a, b, c) = display_counts(items);
            (r + a, t + b, l + c)
        }
    })
}

/// Human-readable report for `--dump-layout`.
pub fn report(name: &str, source_len: usize, page: &Page) -> String {
    let (rects, texts, logos) = display_counts(&page.display_list);
    let png = page.canvas.to_png();
    let mut out = format!(
        "IRON Browser {VERSION}\ndocument: {name} ({source_len} bytes)\ndom: {} nodes\n",
        page.dom.len()
    );
    out.push_str(&page.layout.dump());
    out.push_str(&format!(
        "display-list: {} items ({rects} rects, {texts} texts, {logos} logos)\n",
        page.display_list.len()
    ));
    out.push_str(&format!(
        "canvas: {}x{} rgb checksum=fnv1a64:{:016x}\npng: {} bytes fnv1a64:{:016x}\n",
        page.canvas.width,
        page.canvas.height,
        page.canvas.checksum(),
        png.len(),
        iron_paint::fnv1a(&png)
    ));
    out
}

/// Renders the built-in fixture; returns the report and whether the
/// framebuffer matches [`SELF_TEST_CHECKSUM`].
pub fn self_test() -> (String, bool) {
    let (w, h) = SELF_TEST_VIEWPORT;
    match render(
        SELF_TEST_HTML.as_bytes(),
        &Options::new(w, h, SELF_TEST_ADDRESS),
    ) {
        Ok(page) => {
            let mut out = report("fixtures/basic.html", SELF_TEST_HTML.len(), &page);
            let ok = page.canvas.checksum() == SELF_TEST_CHECKSUM;
            out.push_str(if ok {
                "IRON-BROWSER-SELFTEST-OK\n"
            } else {
                "IRON-BROWSER-SELFTEST-FAIL checksum mismatch\n"
            });
            (out, ok)
        }
        Err(e) => (format!("IRON-BROWSER-SELFTEST-FAIL {e}\n"), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_and_transparent_overlays_are_not_painted() {
        let html = "<html><body style=\"margin: 0\">\
            <div style=\"position: absolute; top: 0; right: 0; bottom: 0; left: 0; background: #000; opacity: 0\">a</div>\
            <div style=\"position: absolute; top: 0; left: 0; width: 40px; height: 40px; background: #000; visibility: hidden\"></div>\
            <div style=\"position: absolute; top: 50px; left: 0; width: 40px; height: 40px; background: rgba(0, 0, 0, 0.5)\"></div>\
            </body></html>";
        let mut options = Options::new(200, 100, "x");
        options.chrome = false;
        let page = render(html.as_bytes(), &options).unwrap();
        assert_eq!(page.canvas.pixel(100, 30), [255; 3]);
        assert_eq!(page.canvas.pixel(10, 10), [255; 3]);
        // Half-transparent black over white: mid grey.
        assert_eq!(page.canvas.pixel(10, 60), [127; 3]);
    }

    #[test]
    fn self_test_is_stable() {
        let (w, h) = SELF_TEST_VIEWPORT;
        let page = render(
            SELF_TEST_HTML.as_bytes(),
            &Options::new(w, h, SELF_TEST_ADDRESS),
        )
        .unwrap();
        assert_eq!(
            page.canvas.checksum(),
            SELF_TEST_CHECKSUM,
            "update SELF_TEST_CHECKSUM to {:#018x} after reviewing the rendering",
            page.canvas.checksum()
        );
        let (report, ok) = self_test();
        assert!(ok, "{report}");
        assert!(report.ends_with("IRON-BROWSER-SELFTEST-OK\n"));
    }

    #[test]
    fn self_test_layout_matches_golden_dump() {
        let (w, h) = SELF_TEST_VIEWPORT;
        let page = render(
            SELF_TEST_HTML.as_bytes(),
            &Options::new(w, h, SELF_TEST_ADDRESS),
        )
        .unwrap();
        let golden = include_str!("../../../fixtures/basic.layout.txt");
        assert_eq!(page.layout.dump(), golden);
    }

    #[test]
    fn pipeline_produces_dom_styles_layout_and_pixels() {
        let html = b"<style>p { color: #ff0000; background: #000080 }</style><p>Hi</p>";
        let page = render(
            html,
            &Options {
                chrome: false,
                ..Options::new(100, 50, "")
            },
        )
        .unwrap();
        let body = &page.layout.root.as_ref().unwrap().children[0];
        let p = &body.children[0];
        // body margin 8 + p margin 16: parent/child margins do not collapse in B1.
        assert_eq!(
            p.border_box(),
            Rect {
                x: 8,
                y: 24,
                w: 84,
                h: 20
            }
        );
        // Background and red glyph pixels are present.
        assert_eq!(page.canvas.pixel(8, 24), [0, 0, 128]);
        assert!(page.canvas.pixels.chunks(3).any(|px| px == [255, 0, 0]));
        // The canvas grows to the document height (8 + 16 + 20 + 16 + 8).
        assert_eq!(page.canvas.height, 68);
    }

    #[test]
    fn chrome_is_monochrome_with_logo_and_address() {
        let items = chrome_items(400, "iron://una-direccion-muy-larga-que-no-cabe-entera");
        assert!(items.iter().any(|i| matches!(i, DisplayItem::Logo { .. })));
        for item in &items {
            if let DisplayItem::Rect { color, .. } | DisplayItem::Text { color, .. } = item {
                assert!(
                    color.r == color.g && color.g == color.b,
                    "not grey: {color}"
                );
            }
            if let DisplayItem::Text { text, .. } = item {
                assert!(text.ends_with("..."));
            }
        }
        let page = render(b"<p>x</p>", &Options::new(400, 100, "iron://x")).unwrap();
        assert_eq!(page.canvas.height, 144);
        assert_eq!(page.canvas.pixel(0, 0), [0, 0, 0]);
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(
            render(b"", &Options::new(0, 10, "")).err(),
            Some(EngineError::BadViewport {
                width: 0,
                height: 10
            })
        );
        let big = alloc::vec![b'a'; iron_html::MAX_INPUT + 1];
        assert!(matches!(
            render(&big, &Options::new(10, 10, "")),
            Err(EngineError::Html(_))
        ));
        // Invalid UTF-8 is replaced, not rejected.
        assert!(render(b"<p>\xff</p>", &Options::new(50, 50, "")).is_ok());
    }
}
