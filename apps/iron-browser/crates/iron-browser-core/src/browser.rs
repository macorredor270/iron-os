//! Interactive text-mode browser, shared by the IRON OS and Linux
//! executables: key decoding, addresses, search engines, history, forms,
//! built-in `iron://` pages and full-screen ANSI drawing. Platform adapters
//! provide a [`Loader`] (files and, where the platform has networking,
//! HTTP/HTTPS through `iron-net`) and feed terminal bytes to [`KeyDecoder`].

use crate::scrollers::Offsets;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_css::{ComputedStyle, Display, Length, StyleMap, SvgPaint};
use iron_dom::{Document, Namespace, NodeId, NodeKind};
use iron_font::{Font, FontBook, FontFace};
use iron_image::Image;
use iron_net::url::{self, Url};

use crate::forms::{self, Form, Kind};
use crate::page_dom::{self, View};
use crate::scripts::{self, Asked, Input};
use crate::settings;
use crate::tabs::SharedPlaces;
use crate::text::{self, Cell, TextPage};

/// Error text of loaders without networking.
pub const NO_NETWORK: &str = "sin red";

/// A document received from the network.
#[derive(Debug, Clone)]
pub struct Fetched {
    /// Final URL after redirects.
    pub url: String,
    pub status: u16,
    pub content_type: String,
    /// Body converted to UTF-8 when it is text.
    pub body: Vec<u8>,
    /// Connection security summary ("TLS 1.3 · …" or "sin cifrar").
    pub security: String,
    /// Response headers (lowercased names).
    pub headers: Vec<(String, String)>,
}

/// A form submitted with POST.
#[derive(Debug, Clone)]
pub struct Post {
    pub method: String,
    pub content_type: String,
    pub body: Vec<u8>,
    /// Extra request headers (`fetch`/XHR), lowercased names.
    pub headers: Vec<(String, String)>,
}

/// What [`Browser::tick`] did and when it wants to be called again.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Tick {
    pub redrawn: bool,
    /// Milliseconds until the next timer; `None` when there is none.
    pub next: Option<u64>,
}

/// Reads documents for the browser.
pub trait Loader {
    /// Reads a local file.
    fn load(&mut self, path: &str) -> Result<Vec<u8>, String>;
    /// Fetches an absolute http(s) URL (GET, or POST with `post`).
    fn fetch(&mut self, _url: &str, _post: Option<&Post>) -> Result<Fetched, String> {
        Err(String::from(NO_NETWORK))
    }
    /// Fills `buffer` from the system's random source; `false` when there is
    /// none, and then `crypto` in pages throws.
    fn random(&mut self, _buffer: &mut [u8]) -> bool {
        false
    }
    /// Cookies visible to JavaScript for `url` (the `Cookie` header value).
    fn cookies(&mut self, _url: &str) -> String {
        String::new()
    }
    /// Stores one `document.cookie = …` assignment for `url`.
    fn set_cookie(&mut self, _url: &str, _cookie: &str) {}
    /// Shows a progress message while a slow operation runs.
    fn progress(&mut self, _message: &str) {}
    /// The page now being loaded or shown; network caches are partitioned
    /// by its origin.
    fn top_level(&mut self, _url: &str) {}
    /// `new WebSocket(url, protocols)` on `page`. The front end keeps the
    /// sockets (`websocket::JsSocket`) by the script's `id`.
    fn websocket(
        &mut self,
        _id: u32,
        _page: &str,
        _url: &str,
        _protocols: &[&str],
    ) -> Result<(), String> {
        Err(String::from("WebSocket no disponible"))
    }
    fn websocket_send(&mut self, _id: u32, _text: &str) {}
    fn websocket_send_binary(&mut self, _id: u32, _data: &[u8]) {}
    /// Starts a GET of `url`. `Some` is the answer at once (the default);
    /// `None` means ask `poll_fetch(id)` until it answers.
    fn start_fetch(&mut self, _id: u32, url: &str) -> Option<Result<Fetched, String>> {
        Some(self.fetch(url, None))
    }
    /// Holds an answer brought ahead of its page: the tab's next GET of `url`
    /// takes it from here. Loaders whose `start_fetch` never waits need not.
    fn keep(&mut self, _url: &str, _result: Result<Fetched, String>) {}
    /// Drops the answers of the tab that nobody took.
    fn forget(&mut self) {}
    /// `start_fetch` with a method, body and headers (forms, XHR).
    fn start_post(&mut self, _id: u32, url: &str, post: &Post) -> Option<Result<Fetched, String>> {
        Some(self.fetch(url, Some(post)))
    }
    fn poll_fetch(&mut self, _id: u32) -> Option<Result<Fetched, String>> {
        None
    }
    /// A front end that draws between calls to [`Browser::tick`]: a page is
    /// then shown before its scripts run.
    fn progressive(&self) -> bool {
        false
    }
    /// The clock of `Date`: milliseconds since 1970.
    fn wall_clock(&self) -> Option<fn() -> u64> {
        None
    }
    /// Stack the scripts may use, when the host runs them on more than the
    /// engine assumes; see `iron_js::Limits::stack_bytes`.
    fn stack_bytes(&self) -> Option<usize> {
        None
    }
    /// Monotonic milliseconds. Without them, page timers stay still once the
    /// page has loaded.
    fn now_ms(&mut self) -> Option<u64> {
        None
    }
    /// Called between polls while every fetch is still in flight; a front end
    /// can sleep here until a socket is readable.
    fn wait_fetch(&mut self) {
        core::hint::spin_loop();
    }
    /// Drops the fetch or socket `id` of a page that is going away.
    fn cancel(&mut self, _id: u32) {}
    /// Keeps the ids of what follows apart from those of other tabs. A loader
    /// that returns `false` cannot, and a tab's scripts stop when it is left.
    fn scope(&mut self, _tab: u32) -> bool {
        false
    }
    /// What [`Loader::store`] kept in an earlier session.
    fn stored(&mut self) -> Option<String> {
        None
    }
    fn store(&mut self, _text: &str) {}
    /// Whether there is a cookie jar that [`Loader::clear_cookies`] empties.
    fn has_cookies(&mut self) -> bool {
        false
    }
    fn clear_cookies(&mut self) {}
    fn websocket_close(&mut self, _id: u32, _code: u16) {}
    /// `readyState`, `protocol` and the events since the last call, without
    /// blocking.
    fn websocket_poll(&mut self, _id: u32) -> (u8, String, Vec<crate::websocket::Event>) {
        (crate::websocket::CLOSED, String::new(), Vec::new())
    }
    /// Lists a local folder (`None`: not a folder, or not supported).
    fn list(&mut self, _path: &str) -> Option<Vec<DirEntry>> {
        None
    }
}

/// An entry of a local folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub dir: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Backspace,
    Escape,
    Interrupt,
}

/// Turns terminal bytes (UTF-8, ANSI escape sequences) into [`Key`]s.
#[derive(Debug, Default)]
pub struct KeyDecoder {
    pending: Vec<u8>,
}

impl KeyDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, byte: u8) -> Option<Key> {
        if self.pending.is_empty() {
            return match byte {
                0x1b => {
                    self.pending.push(byte);
                    None
                }
                b'\r' | b'\n' => Some(Key::Enter),
                b'\t' => Some(Key::Tab),
                0x7f | 0x08 => Some(Key::Backspace),
                0x03 => Some(Key::Interrupt),
                0x00..=0x1f => None,
                0x20..=0x7e => Some(Key::Char(byte as char)),
                0xc0..=0xf7 => {
                    self.pending.push(byte);
                    None
                }
                _ => None,
            };
        }
        self.pending.push(byte);
        let first = self.pending[0];
        if first == 0x1b {
            let key = match self.pending.as_slice() {
                [0x1b, 0x1b] => Some(Key::Escape),
                [0x1b, b'[' | b'O'] => return None,
                [0x1b, b'[' | b'O', rest @ ..] => {
                    let last = *rest.last().unwrap_or(&0);
                    if !(0x40..=0x7e).contains(&last) {
                        if self.pending.len() > 8 {
                            self.pending.clear();
                        }
                        return None;
                    }
                    match rest {
                        [b'A'] => Some(Key::Up),
                        [b'B'] => Some(Key::Down),
                        [b'H'] | [b'1', b'~'] => Some(Key::Home),
                        [b'F'] | [b'4', b'~'] => Some(Key::End),
                        [b'Z'] => Some(Key::BackTab),
                        [b'5', b'~'] => Some(Key::PageUp),
                        [b'6', b'~'] => Some(Key::PageDown),
                        _ => None,
                    }
                }
                _ => Some(Key::Escape),
            };
            self.pending.clear();
            return key;
        }
        let need = match first {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            _ => 4,
        };
        if self.pending.len() < need {
            return None;
        }
        let key = core::str::from_utf8(&self.pending)
            .ok()
            .and_then(|s| s.chars().next())
            .map(Key::Char);
        self.pending.clear();
        key
    }
}

pub const HOME: &str = "iron://inicio";

/// What an address refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Internal(String),
    File(String),
    /// Absolute http(s) URL.
    Network(String),
    Search(String),
    Fragment,
    /// A form control (`iron-form:F:C`).
    Control(usize, usize),
    /// A link the browser cannot follow (javascript:, mailto:…).
    Unsupported(String),
}

fn looks_like_domain(s: &str) -> bool {
    !s.contains(' ')
        && !s.starts_with('.')
        && s.split('/').next().is_some_and(|host| {
            let host = host.split(':').next().unwrap_or(host);
            host == "localhost"
                || host.contains('.')
                    && host.rsplit('.').next().is_some_and(|tld| {
                        tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphanumeric())
                    })
        })
}

/// Search URL for a query. Prefixes choose the engine: `!g` Google,
/// `!b` Bing, `!w` Wikipedia (es), `!d` DuckDuckGo Lite; the default is Brave
/// Search, which serves its results as plain HTML.
pub fn search_url(query: &str) -> String {
    let query = query.trim();
    let (base, q) = if let Some(q) = query.strip_prefix("!g ") {
        ("https://www.google.com/search?hl=es&q=", q)
    } else if let Some(q) = query.strip_prefix("!b ") {
        ("https://www.bing.com/search?q=", q)
    } else if let Some(q) = query.strip_prefix("!w ") {
        ("https://es.wikipedia.org/w/index.php?search=", q)
    } else if let Some(q) = query.strip_prefix("!d ") {
        ("https://lite.duckduckgo.com/lite/?q=", q)
    } else {
        ("https://search.brave.com/search?q=", query)
    };
    format!("{base}{}", url::form_encode(q.trim()))
}

/// Classifies text typed in the address bar.
pub fn classify_input(input: &str) -> Target {
    let input = input.trim();
    if input.is_empty() {
        return Target::Internal(String::from(HOME));
    }
    if let Some(page) = input.strip_prefix("iron://") {
        return Target::Internal(format!("iron://{page}"));
    }
    if let Some(path) = input.strip_prefix("file://") {
        return Target::File(normalize(path));
    }
    if input.starts_with("http://") || input.starts_with("https://") {
        return match Url::parse(input) {
            Some(u) => Target::Network(u.to_string()),
            None => Target::Unsupported(String::from(input)),
        };
    }
    if looks_like_domain(input)
        && let Some(u) = Url::parse(&format!("https://{input}"))
    {
        return Target::Network(u.to_string());
    }
    if input.starts_with('/') || input.starts_with("./") || input.starts_with("../") {
        return Target::File(normalize(input));
    }
    Target::Search(String::from(input))
}

/// Resolves a link `href` found on the page at `base`.
/// Images per page, bytes downloaded per page and per image, decoded pixels
/// per page (64 MiB of RGBA), cached images.
/// Downloads in flight at once.
const MAX_PARALLEL: usize = 6;

/// One request through the non-blocking calls, sleeping in `wait_fetch`.
pub(crate) fn fetch_now(
    loader: &mut dyn Loader,
    url: &str,
    post: Option<&Post>,
) -> Result<Fetched, String> {
    const ID: u32 = u32::MAX; // `Prefetched` counts up from 0x8000_0000.
    let started = match post {
        Some(post) => loader.start_post(ID, url, post),
        None => loader.start_fetch(ID, url),
    };
    if let Some(result) = started {
        return result;
    }
    loop {
        if let Some(result) = loader.poll_fetch(ID) {
            return result;
        }
        loader.wait_fetch();
    }
}

/// A page that has arrived and waits for its sheets, scripts and pictures, so
/// that showing it, in the order it always had, does not wait for the network.
// shortcut: what only shows up while showing still blocks (`@import`, fonts,
// backgrounds, modules' imports, what scripts add). Bringing those in without
// blocking needs `show` cut into steps that can stop and go on: styles, then
// each script in order, then pictures.
struct Arriving {
    page: Result<Fetched, String>,
    queue: Vec<String>,
    flying: Vec<(u32, String)>,
    next_id: u32,
}

/// The first of the ids of the requests made for an arriving page.
const AHEAD_ID: u32 = 0x4000_0000;
/// More are fetched when the page is shown, as before.
const MAX_AHEAD: usize = 48;

/// Responses to GETs made ahead of their use, by URL.
#[derive(Default)]
pub(crate) struct Prefetched(Vec<(String, Result<Fetched, String>)>);

impl Prefetched {
    /// Downloads `urls` side by side through `start_fetch`/`poll_fetch`.
    pub(crate) fn new(loader: &mut dyn Loader, mut urls: Vec<String>) -> Prefetched {
        let mut seen = alloc::collections::BTreeSet::new();
        urls.retain(|url| seen.insert(url.clone()));
        let mut done = Vec::with_capacity(urls.len());
        let mut flying: Vec<(u32, String)> = Vec::new();
        let mut rest = urls.into_iter().zip(0x8000_0000u32..).peekable();
        while rest.peek().is_some() || !flying.is_empty() {
            while flying.len() < MAX_PARALLEL
                && let Some((url, id)) = rest.next()
            {
                let started = loader.start_fetch(id, &url);
                match started {
                    Some(result) => done.push((url, result)),
                    None => flying.push((id, url)),
                }
            }
            let before = done.len();
            flying.retain(|(id, url)| match loader.poll_fetch(*id) {
                Some(result) => {
                    done.push((url.clone(), result));
                    false
                }
                None => true,
            });
            if !flying.is_empty() && before == done.len() {
                loader.wait_fetch();
            }
        }
        Prefetched(done)
    }

    /// The response for `url`, fetching it now if it was not fetched ahead.
    pub(crate) fn fetch(&mut self, loader: &mut dyn Loader, url: &str) -> Result<Fetched, String> {
        match self.0.iter().position(|(own, _)| own == url) {
            Some(at) => self.0.swap_remove(at).1,
            None => fetch_now(loader, url, None),
        }
    }
}

pub(crate) const MAX_IMAGES: usize = 64;
/// Different inline `<svg>`s drawn in a page: they are not downloads, and an
/// icon-laden page has hundreds.
const MAX_DRAWINGS: usize = 1024;
const MAX_IMAGE_TOTAL: usize = 16 << 20;
pub(crate) const MAX_IMAGE_BYTES: usize = 4 << 20;
const MAX_IMAGE_PIXELS: usize = 16 << 20;
const IMAGE_CACHE: usize = 128;
const MAX_FONTS: usize = 24;
const MAX_FONT_BYTES: usize = 4 << 20;
const MAX_FONT_TOTAL: usize = 16 << 20;
const FONT_CACHE: usize = 64;

/// The index of a local folder: a link up, thumbnails of its images, then
/// every entry (folders first).
fn folder_page(path: &str, mut entries: Vec<DirEntry>) -> String {
    entries.retain(|e| e.name != "." && e.name != "..");
    entries.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let title = escape_html(&format!("Índice de {path}"));
    let mut html = format!("<h1>{title}</h1>");
    if path != "/" {
        let parent = &path[..path[..path.len() - 1].rfind('/').map_or(1, |i| i + 1)];
        html.push_str(&format!(
            "<p><a href=\"{}\">← Carpeta superior</a></p>",
            escape_html(parent)
        ));
    }
    let images: Vec<&DirEntry> = entries
        .iter()
        .filter(|e| !e.dir && looks_like_image(&e.name.to_ascii_lowercase(), &[]))
        .collect();
    if !images.is_empty() {
        html.push_str("<div class=images>");
        for e in images {
            let href = escape_html(&format!("{path}{}", e.name));
            let name = escape_html(&e.name);
            html.push_str(&format!(
                "<a href=\"{href}\"><img src=\"{href}\" alt=\"\">{name}</a> "
            ));
        }
        html.push_str("</div>");
    }
    html.push_str("<ul class=files>");
    for e in &entries {
        let slash = if e.dir { "/" } else { "" };
        let href = escape_html(&format!("{path}{}{slash}", e.name));
        html.push_str(&format!(
            "<li><a href=\"{href}\">{} {}{slash}</a></li>",
            if e.dir { "📁" } else { "📄" },
            escape_html(&e.name)
        ));
    }
    if entries.is_empty() {
        html.push_str("<li>(carpeta vacía)</li>");
    }
    html.push_str("</ul>");
    internal_page(&title, &html)
}

/// Whether a local file is an image: by extension, or by the signature of a
/// binary format (a text file that mentions `<svg` stays text).
fn looks_like_image(lower_path: &str, data: &[u8]) -> bool {
    let ext = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif", ".svg"];
    ext.iter().any(|e| lower_path.ends_with(e))
        || iron_image::png::is_png(data)
        || iron_image::jpeg::is_jpeg(data)
        || iron_image::gif::is_gif(data)
        || iron_image::webp::is_webp(data)
        || iron_image::avif::is_avif(data)
}

fn inside_svg(dom: &Document, id: NodeId) -> bool {
    let mut p = dom.node(id).parent;
    while let Some(n) = p {
        if dom.element(n).is_some_and(|e| e.tag == "svg") {
            return true;
        }
        p = dom.node(n).parent;
    }
    false
}

/// The subtree of an inline `<svg>` as SVG markup, painted as the page's
/// styles say. `named` are the page's drawings by `id`, for `<use>`.
fn svg_markup(
    dom: &Document,
    styles: &StyleMap,
    named: &BTreeMap<&str, NodeId>,
    root: NodeId,
) -> String {
    fn escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('"', "&quot;")
    }
    struct Writer<'a> {
        dom: &'a Document,
        styles: &'a StyleMap,
        /// What `<use>` elements ask for.
        wanted: Vec<&'a str>,
        out: String,
    }
    impl<'a> Writer<'a> {
        fn style(&self, id: NodeId, root: bool) -> String {
            let Some(style) = self.styles.get(id) else {
                return String::new();
            };
            let parent = self.dom.parent(id).and_then(|p| self.styles.get(p));
            let parent = parent.filter(|_| !root);
            let e = self.dom.element(id);
            let has = |name| e.is_some_and(|e| e.attr(name).is_some());
            let mut css = String::new();
            for (name, paint, above) in [
                ("fill", style.fill, parent.map(|p| p.fill)),
                ("stroke", style.stroke, parent.map(|p| p.stroke)),
            ] {
                if above == Some(paint) && !has(name) {
                    continue;
                }
                match paint {
                    SvgPaint::Unset => {}
                    SvgPaint::None => css.push_str(&format!(";{name}:none")),
                    SvgPaint::Color(c) => {
                        css.push_str(&format!(";{name}:rgb({},{},{})", c.r, c.g, c.b));
                        if c.a < 255 {
                            let alpha = u32::from(c.a) * 1000 / 255;
                            css.push_str(&format!(";{name}-opacity:0.{alpha:03}"));
                        }
                    }
                }
            }
            if root || parent.is_some_and(|p| p.color != style.color) {
                let c = style.color;
                css.push_str(&format!(";color:rgb({},{},{})", c.r, c.g, c.b));
            }
            if parent.is_some_and(|p| p.visible != style.visible) {
                let value = if style.visible { "visible" } else { "hidden" };
                css.push_str(&format!(";visibility:{value}"));
            }
            css
        }

        fn walk(&mut self, id: NodeId, root: bool, depth: usize) {
            if depth > 64 || self.out.len() > 1 << 20 {
                return;
            }
            let e = match &self.dom.node(id).kind {
                NodeKind::Text(t) => return self.out.push_str(&escape(t)),
                NodeKind::Element(e) => e,
                _ => return,
            };
            let style = self.styles.get(id);
            if !root && style.is_some_and(|s| s.display == Display::None) {
                return;
            }
            if e.tag == "use" {
                let to = e.attributes.iter().filter(|a| a.name.ends_with("href"));
                self.wanted
                    .extend(to.filter_map(|a| a.value.strip_prefix('#')));
            }
            // The box of the drawing itself is the page's to size and fade.
            let size = style.filter(|_| root).map(|s| {
                [s.width, s.height].map(|l| match l {
                    Length::Px(px) => Some(px.max(1)),
                    _ => None,
                })
            });
            self.out.push('<');
            self.out.push_str(&e.tag);
            for a in &e.attributes {
                let boxed = matches!(
                    a.name.as_str(),
                    "width" | "height" | "opacity" | "transform"
                );
                if a.name != "style" && !(root && boxed) {
                    let value = escape(&a.value);
                    self.out.push_str(&format!(" {}=\"{value}\"", a.name));
                }
            }
            for (name, px) in ["width", "height"]
                .into_iter()
                .zip(size.unwrap_or_default())
            {
                if let Some(px) = px {
                    self.out.push_str(&format!(" {name}=\"{px}\""));
                }
            }
            let own = e.attr("style").unwrap_or("").split(';');
            let own: Vec<&str> = own
                .filter(|d| !root || ["fill", "stroke"].iter().any(|n| d.trim().starts_with(n)))
                .collect();
            let css = format!("{}{}", own.join(";"), self.style(id, root));
            if !css.is_empty() {
                self.out.push_str(&format!(" style=\"{}\"", escape(&css)));
            }
            self.out.push('>');
            for &c in self.dom.children(id) {
                self.walk(c, false, depth + 1);
            }
            if !root {
                self.close(id);
            }
        }

        fn close(&mut self, id: NodeId) {
            if let Some(e) = self.dom.element(id) {
                self.out.push_str(&format!("</{}>", e.tag));
            }
        }
    }
    let mut w = Writer {
        dom,
        styles,
        wanted: Vec::new(),
        out: String::new(),
    };
    w.walk(root, true, 0);
    // Shapes that live in another drawing of the page come along.
    let mut brought = Vec::new();
    while let Some(name) = w.wanted.pop() {
        let Some(&id) = named.get(name) else { continue };
        let inside = core::iter::successors(Some(id), |&n| dom.parent(n)).any(|n| n == root);
        if inside || brought.contains(&id) {
            continue;
        }
        brought.push(id);
        w.out.push_str("<defs>");
        w.walk(id, false, 1);
        w.out.push_str("</defs>");
    }
    w.close(root);
    w.out
}

/// The address of the picture that `<img>` `id` shows in a page of that size:
/// of the `<source>`s before it in a `<picture>`, else its own.
pub(crate) fn image_source(dom: &Document, id: NodeId, view: View) -> Option<String> {
    let first = |e: &iron_dom::ElementData| {
        // A `data:` address holds commas: a candidate ends at white space.
        let address = e.attr("srcset")?.split_whitespace().next()?;
        Some(String::from(address.trim_end_matches(',')))
    };
    let picture = dom
        .parent(id)
        .filter(|&p| dom.element(p).is_some_and(|e| e.tag == "picture"));
    let sources = picture.map_or(&[][..], |p| dom.children(p));
    let source = sources
        .iter()
        .take_while(|&&n| n != id)
        .filter_map(|&n| dom.element(n).filter(|e| e.tag == "source"))
        .filter(|e| {
            let kind = e.attr("type").unwrap_or("").trim();
            let media = iron_css::parse_media_list(e.attr("media").unwrap_or(""));
            let known = [
                "",
                "image/png",
                "image/jpeg",
                "image/gif",
                "image/webp",
                "image/avif",
                "image/svg+xml",
            ];
            known.contains(&kind) && media.matches(view.width, view.height)
        })
        .find_map(first);
    let e = dom.element(id)?;
    let src = e.attr("src").map(str::trim).filter(|s| !s.is_empty());
    source
        .or_else(|| src.map(String::from))
        .or_else(|| first(e))
}

/// Bytes of a `data:` URL body (`image/png;base64,....` or percent-encoded).
pub(crate) fn decode_data_url(data: &str) -> Option<Vec<u8>> {
    let (meta, body) = data.split_once(',')?;
    if meta.ends_with(";base64") {
        iron_net::x509::base64_decode(body.trim())
    } else {
        let mut out = Vec::new();
        let b = body.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                let hex = core::str::from_utf8(&b[i + 1..i + 3]).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        Some(out)
    }
}

pub fn resolve_href(base: &str, href: &str) -> Target {
    let href = href.trim();
    if let Some((f, c)) = forms::parse_ref(href) {
        return Target::Control(f, c);
    }
    if href.is_empty() || href.starts_with('#') {
        return Target::Fragment;
    }
    let lower = href.to_ascii_lowercase();
    if ["javascript:", "mailto:", "tel:", "data:", "blob:", "about:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
    {
        return Target::Unsupported(String::from(href));
    }
    // A site must not open the files of this machine.
    if href.starts_with("file://") && Url::parse(base).is_some() {
        return Target::Unsupported(String::from(href));
    }
    if href.starts_with("iron://") || href.starts_with("file://") {
        return classify_input(href);
    }
    if let Some(base_url) = Url::parse(base) {
        return match base_url.join(href) {
            Some(u) => Target::Network(u.to_string()),
            None => Target::Unsupported(String::from(href)),
        };
    }
    if href.contains("://") {
        return classify_input(href);
    }
    if href.starts_with('/') {
        return Target::File(normalize(href.split('#').next().unwrap_or("")));
    }
    let href = href.split('#').next().unwrap_or("");
    match base.strip_prefix("file://") {
        Some(path) => {
            let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
            Target::File(normalize(&format!("{dir}{href}")))
        }
        None => Target::File(normalize(&format!("/{href}"))),
    }
}
/// Normalizes `.` and `..` in an absolute path.
pub fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let mut out = String::new();
    for p in &parts {
        out.push('/');
        out.push_str(p);
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

pub(crate) fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// One of the browser's own pages, in its own style.
pub(crate) fn internal_page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><title>{title}</title><style id=iron>{}</style>{body}",
        include_str!("internal.css")
    )
}

fn help_page() -> String {
    internal_page(
        "Ayuda",
        "<body><h1>Teclas</h1><ul>\
         <li><b>j</b> / <b>k</b> o flechas: bajar / subir una línea</li>\
         <li><b>Espacio</b> / <b>u</b>: bajar / subir una página</li>\
         <li><b>Tab</b> / <b>Mayús+Tab</b>: siguiente / anterior enlace o campo</li>\
         <li><b>Enter</b>: abrir el enlace, escribir en el campo o pulsar el botón</li>\
         <li><b>g</b>: dirección, archivo o búsqueda (<b>Esc Esc</b> cancela)</li>\
         <li><b>b</b>: atrás · <b>r</b>: recargar · <b>h</b>: inicio</li>\
         <li><b>q</b> o <b>Ctrl-C</b>: salir</li></ul>\
         <h2>Ventana gráfica</h2><ul>\
         <li><b>Ctrl+T</b> pestaña nueva · <b>Ctrl+W</b> cerrar · <b>Ctrl+Mayús+T</b> reabrir</li>\
         <li><b>Ctrl+Tab</b> / <b>Ctrl+Mayús+Tab</b> y <b>Ctrl+1…9</b>: cambiar de pestaña</li>\
         <li><b>Ctrl+L</b> dirección · <b>Ctrl+F</b> buscar en la página · <b>F10</b> menú</li>\
         <li><b>Ctrl +</b> / <b>Ctrl −</b> / <b>Ctrl 0</b>: tamaño de la página</li>\
         <li><b>Ctrl+D</b> marcador · <b>Ctrl+H</b> historial · <b>Ctrl+Mayús+O</b> marcadores</li></ul>\
         <h2>Direcciones y búsquedas</h2><ul>\
         <li><b>https://…</b>, <b>http://…</b> o un dominio (<b>wikipedia.org</b>)</li>\
         <li>Cualquier otro texto busca en Brave Search; <b>!d texto</b> en DuckDuckGo Lite, \
         <b>!g texto</b> en Google, \
         <b>!b texto</b> en Bing, <b>!w texto</b> en Wikipedia</li>\
         <li><b>/ruta/archivo.html</b>: archivo local (.html como página, el resto como texto)</li>\
         <li><b>iron://ajustes</b>, <b>iron://inicio</b>, <a href='iron://demo'>iron://demo</a>, <b>iron://ayuda</b>: páginas internas</li></ul>\
         <p><a href='iron://inicio'>Volver al inicio</a></p></body>",
    )
}

fn offline_page(what: &str) -> String {
    problem_page(
        "Sin conexión",
        "Sin conexión a Internet",
        what,
        "No hay red en este momento. Comprueba el cable o la tarjeta de red y \
         vuelve a intentarlo. Los archivos locales y las páginas internas siguen disponibles.",
    )
}

/// A frameset page as a list of links to what its frames show.
fn frame_links(dom: &Document) -> Option<String> {
    let links: String = dom
        .descendants(Document::ROOT)
        .into_iter()
        .filter_map(|id| dom.element(id))
        .filter(|e| e.tag == "frame")
        .filter_map(|e| e.attr("src"))
        .map(|src| {
            let src = escape_html(src);
            format!("<li><a href=\"{src}\">{src}</a></li>")
        })
        .collect();
    (!links.is_empty()).then(|| format!("<p>Esta página usa marcos:</p><ul>{links}</ul>"))
}

fn error_page(what: &str, error: &str) -> String {
    problem_page("Error", "No se puede abrir", what, error)
}

fn problem_page(title: &str, heading: &str, what: &str, detail: &str) -> String {
    let what = escape_html(what).replace('\'', "&#39;");
    let body = format!(
        "<body class=problem><h1>{heading}</h1>\
         <p class=address>Dirección: {what}</p><p>{}</p>\
         <p class=actions><a class=primary href='{what}'>Reintentar</a> \
         <a href='iron://inicio'>Ir al inicio</a></p></body>",
        escape_html(detail)
    );
    internal_page(title, &body)
}

/// The history or the bookmarks, the latest first.
fn places_page(title: &str, list: &[(String, String)], empty: &str) -> String {
    let mut rows = String::new();
    for (url, name) in list.iter().rev() {
        let url = escape_html(url).replace('\'', "&#39;");
        let name = if name.is_empty() {
            url.clone()
        } else {
            escape_html(name)
        };
        rows.push_str(&format!(
            "<li><a href='{url}'>{name} <small>{url}</small></a></li>"
        ));
    }
    if rows.is_empty() {
        rows = format!("<li>{empty}</li>");
    }
    let body = format!(
        "<body><h1>{title}</h1><ul class=files>{rows}</ul>\
         <p><a href='iron://inicio'>Volver al inicio</a></p></body>"
    );
    internal_page(title, &body)
}

fn plain_text_page(path: &str, data: &[u8]) -> String {
    format!(
        "<title>{}</title><body style='margin: 1px 8px'><pre>{}</pre></body>",
        escape_html(path),
        escape_html(&String::from_utf8_lossy(data))
    )
}

/// A favicon: any picture the decoders know, also inside an `.ico`.
// shortcut: of the bitmap kind of `.ico` only 24 and 32 bits; palettes keep
// the letter.
fn decode_icon(data: &[u8]) -> Option<Rc<Image>> {
    let number = |at: usize| {
        let bytes = data.get(at..at + 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?) as usize)
    };
    let data = if data.starts_with(&[0, 0, 1, 0]) {
        let count = usize::from(*data.get(4)?).min(16);
        let entry = |i: usize| {
            let (len, at) = (number(14 + 16 * i)?, number(18 + 16 * i)?);
            data.get(at..at.checked_add(len)?)
        };
        let png = (0..count)
            .filter_map(entry)
            .find(|e| e.starts_with(b"\x89PNG"));
        match png {
            Some(png) => png,
            None => {
                return (0..count)
                    .filter_map(entry)
                    .filter_map(decode_dib)
                    .max_by_key(|i| i.width)
                    .map(Rc::new);
            }
        }
    } else {
        data
    };
    let image = if data.starts_with(b"<") {
        iron_image::svg::render(data, None).ok()?
    } else {
        iron_image::decode(data).ok()?
    };
    Some(Rc::new(image))
}

/// An uncompressed 24 or 32 bit bitmap as `.ico` files hold them: a header
/// that says twice the height, the colors from the bottom row up and then one
/// bit per pixel that says which are see-through.
fn decode_dib(data: &[u8]) -> Option<Image> {
    let short = |at: usize| Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let header = long(0)? as usize;
    let (width, doubled) = (long(4)? as usize, long(8)? as usize);
    let (bits, height) = (usize::from(short(14)?), doubled / 2);
    if !(40..=124).contains(&header)
        || !(1..=256).contains(&width)
        || !(1..=256).contains(&height)
        || !matches!(bits, 24 | 32)
        || long(16)? != 0
        || long(32)? != 0
    {
        return None;
    }
    let row = (width * bits).div_ceil(32) * 4;
    let mask_row = width.div_ceil(32) * 4;
    let colors = data.get(header..header + row * height)?;
    // Some leave the mask out.
    let mask = data.get(header + row * height..header + (row + mask_row) * height);
    let mut rgba = Vec::with_capacity(width * height * 4);
    for line in colors.chunks_exact(row).rev() {
        for p in line[..width * bits / 8].chunks_exact(bits / 8) {
            rgba.extend([p[2], p[1], p[0], p.get(3).copied().unwrap_or(255)]);
        }
    }
    // With 32 bits the fourth byte rules, unless nobody wrote it.
    if bits == 24 || rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i % width, i / width);
            let clear = mask
                .is_some_and(|m| m[(height - 1 - y) * mask_row + x / 8] & (0x80 >> (x % 8)) != 0);
            p[3] = if clear { 0 } else { 255 };
        }
    }
    Some(Image {
        width,
        height,
        rgba,
        density: 1,
        vector: None,
        kept: None,
    })
}

/// `<meta http-equiv="refresh" content="N; url=…">` with a short delay.
fn meta_refresh(dom: &Document) -> Option<String> {
    for id in dom.descendants(Document::ROOT) {
        let Some(e) = dom.element(id) else { continue };
        if e.tag == "meta"
            && e.attr("http-equiv")
                .is_some_and(|v| v.eq_ignore_ascii_case("refresh"))
        {
            let content = e.attr("content")?;
            let (delay, rest) = content.split_once(';').unwrap_or((content, ""));
            if delay.trim().parse::<u32>().ok()? > 5 {
                return None;
            }
            let rest = rest.trim();
            let target = rest
                .strip_prefix("url=")
                .or_else(|| rest.strip_prefix("URL="))
                .or_else(|| rest.strip_prefix("Url="))?;
            return Some(
                target
                    .trim()
                    .trim_matches(|c| c == '\'' || c == '"')
                    .to_string(),
            );
        }
    }
    None
}

/// Request ids of a tab's own page and picture, above those of its scripts.
const PAGE_ID: u32 = u32::MAX - 1;
const ICON_ID: u32 = u32::MAX - 2;

/// At most this many external sheets per page, each and all together under
/// these sizes; the last `CSS_CACHE` sheets are kept for back/reload.
const MAX_STYLESHEETS: usize = 64;
const MAX_CSS_SHEET: usize = 4 << 20;
const MAX_CSS_TOTAL: usize = 8 << 20;
const CSS_CACHE: usize = 64;

/// `<link>` with a stylesheet that may apply on screens.
fn is_screen_stylesheet(e: &iron_dom::ElementData) -> bool {
    let rel = e.attr("rel").unwrap_or("").to_ascii_lowercase();
    let mut words = rel.split_ascii_whitespace();
    if !words.clone().any(|w| w == "stylesheet") || words.any(|w| w == "alternate") {
        return false;
    }
    let media = e.attr("media").unwrap_or("").to_ascii_lowercase();
    e.attr("disabled").is_none()
        && media.split(',').any(|m| {
            let kind = m.trim().trim_start_matches("only ");
            !["print", "speech", "not all", "not screen"]
                .iter()
                .any(|other| kind.starts_with(other))
        })
}

/// What the addresses in `dom` are relative to: `<base href>` or `page`.
pub(crate) fn document_base(dom: &Document, page: &str) -> String {
    let href = dom
        .descendants(Document::ROOT)
        .into_iter()
        .filter_map(|id| dom.element(id))
        .filter(|e| e.tag == "base")
        .find_map(|e| e.attr("href"));
    let joined = href.and_then(|href| match Url::parse(page) {
        Some(url) => url.join(href).map(|url| url.to_string()),
        None if page.starts_with("file://") => match resolve_href(page, href) {
            Target::Network(url) => Some(url),
            // The slash says the last part is a directory, not a file.
            Target::File(path) if href.ends_with('/') => {
                Some(format!("file://{}/", path.trim_end_matches('/')))
            }
            Target::File(path) => Some(format!("file://{path}")),
            _ => None,
        },
        None => None,
    });
    joined.unwrap_or_else(|| String::from(page))
}

/// The pictures of `dom`: the address of each `<img>`, the markup of each
/// inline `<svg>` (outermost only) that is shown.
fn pictures(dom: &Document, styles: &StyleMap, view: View) -> Vec<(NodeId, String)> {
    let nodes = dom.descendants(Document::ROOT);
    let named: BTreeMap<&str, NodeId> = nodes
        .iter()
        .rev()
        .filter_map(|&id| {
            let e = dom.element(id).filter(|e| e.namespace == Namespace::Svg)?;
            Some((e.attr("id")?, id))
        })
        .collect();
    let mut hidden = BTreeMap::new();
    nodes
        .into_iter()
        .filter_map(|id| {
            // Parents come first.
            let above = dom.parent(id).is_some_and(|p| hidden.contains_key(&p));
            if above || styles.get(id).is_some_and(|s| s.display == Display::None) {
                hidden.insert(id, ());
            }
            let e = dom.element(id)?;
            match e.tag.as_str() {
                "img" => Some((id, image_source(dom, id, view)?)),
                "svg" if !hidden.contains_key(&id) && !inside_svg(dom, id) => {
                    Some((id, svg_markup(dom, styles, &named, id)))
                }
                _ => None,
            }
        })
        .collect()
}

/// A font as a style asks for it: families, weight, italic.
type FontUse = (Rc<[String]>, u16, bool);

/// The fonts that visible text asks for, each with its characters.
fn font_uses(dom: &Document, styles: &StyleMap) -> BTreeMap<FontUse, BTreeSet<char>> {
    let mut used: BTreeMap<FontUse, BTreeSet<char>> = BTreeMap::new();
    let mut add = |style: &ComputedStyle, text: &str| {
        let Some(families) = &style.families else {
            return;
        };
        let key = (Rc::clone(families), style.weight, style.italic);
        let chars = used.entry(key).or_default();
        for c in text.chars().filter(|c| !c.is_whitespace()) {
            // `text-transform` may ask for the other case.
            if chars.insert(c) && c.is_alphabetic() {
                chars.extend(c.to_uppercase().chain(c.to_lowercase()));
            }
        }
    };
    let mut hidden = BTreeSet::new();
    for id in dom.descendants(Document::ROOT) {
        let parent = dom.parent(id);
        // Parents come first.
        if parent.is_some_and(|p| hidden.contains(&p)) {
            hidden.insert(id);
            continue;
        }
        if let NodeKind::Text(text) = &dom.node(id).kind {
            if let Some(style) = parent.and_then(|p| styles.get(p)) {
                add(style, text);
            }
            continue;
        }
        let Some(style) = styles.get(id) else {
            continue;
        };
        if style.display == Display::None {
            hidden.insert(id);
            continue;
        }
        for (style, text) in [false, true].iter().filter_map(|&a| styles.pseudo(id, a)) {
            add(style, text);
        }
        for name in ["value", "placeholder"] {
            if let Some(text) = dom.element(id).and_then(|e| e.attr(name)) {
                add(style, text);
            }
        }
    }
    used
}

/// A page kept in the history (no refetch when going back).
struct Visited {
    url: String,
    html: String,
    security: String,
    scroll: usize,
    /// Pixels above the window of graphical front ends.
    top: i32,
}

/// Editing state of a text control.
pub struct Editing {
    pub form: usize,
    pub control: usize,
    pub value: String,
}

/// The scripts [`Browser::show`] left for after the first paint.
struct Deferred {
    hops: usize,
    drawn: bool,
}

/// The interactive browser state.
/// The styles that told which pictures and fonts the page uses.
struct Look {
    agent: iron_css::Stylesheet,
    author: iron_css::PageSheets,
    rules: iron_css::RuleCache,
    /// What they were worked out for.
    dom: Document,
    styles: StyleMap,
    size: (i32, i32),
}

pub struct Browser {
    cols: usize,
    rows: usize,
    pub url: String,
    /// The text presentation, laid out when first asked for: the graphical
    /// view never draws it. See [`Browser::page`].
    text: core::cell::OnceCell<TextPage>,
    /// Parsed document and form state of the current page.
    pub dom: Document,
    pub forms: Vec<Form>,
    html: String,
    pub security: String,
    history: Vec<Visited>,
    /// What "back" left, the next one last.
    ahead: Vec<Visited>,
    pub scroll: usize,
    pub focus: Option<usize>,
    /// Address bar contents while typing.
    pub input: Option<String>,
    /// Text control being edited.
    pub editing: Option<Editing>,
    pub message: String,
    /// A page on screen whose scripts have not run yet.
    deferred: Option<Deferred>,
    /// Increases whenever the displayed document or its form state changes
    /// (graphical front ends re-run layout then).
    pub generation: u64,
    /// Canvas changes: the page is painted again without a new layout.
    pub paints: u64,
    /// Pictures a redirect brought from another origin.
    redirected: BTreeSet<String>,
    /// Recently fetched external stylesheets (URL, text).
    css_cache: Vec<(String, String)>,
    /// Download and decode `<img>` images (graphical front ends).
    pub load_images: bool,
    /// Decoded images of the current page.
    images: Vec<(NodeId, Rc<Image>)>,
    /// The addresses `images` and `backgrounds` were loaded for.
    pictured: (Vec<(NodeId, String)>, Vec<String>),
    look: Option<Box<Look>>,
    /// Decoded CSS background images of the current page, by their resolved
    /// `url()`.
    backgrounds: Vec<(String, Rc<Image>)>,
    /// The document base those were resolved against.
    background_base: String,
    /// Recently fetched images (URL, image or `None` if it failed).
    image_cache: Vec<(String, Option<Rc<Image>>)>,
    /// The fonts of the current page.
    fonts: Rc<FontBook>,
    /// Recently fetched fonts (URL, font or `None` if it failed).
    font_cache: Vec<(String, Option<Font>)>,
    /// What the page's scripts did during the last load (diagnostics).
    pub script_report: crate::scripts::ScriptReport,
    /// The page's scripts, alive to receive events.
    js: Option<iron_js::Engine>,
    /// The window over the page, for its scripts and media queries.
    view: View,
    /// Pages shown so far: a new one starts at its top.
    pub loads: u64,
    /// Where the page asked to be scrolled to; the front end takes it.
    pub scroll_to: Option<i32>,
    /// The element an `#anchor` asked to see; the view, which knows where it
    /// is, takes it.
    pub scroll_node: Option<NodeId>,
    /// How far the boxes that scroll by themselves are scrolled.
    pub boxes: Offsets,
    /// History, bookmarks and theme, shared with the other tabs.
    pub places: SharedPlaces,
    /// Links with `target=_blank` ask for a tab instead of being followed.
    pub tabbed: bool,
    /// The [`Loader::scope`] of this tab's requests.
    pub(crate) tab: u32,
    /// The address such a link asked for; the front end takes it.
    pub new_tab: Option<String>,
    /// The address being waited for.
    pending: Option<String>,
    arriving: Option<Arriving>,
    /// The site whose picture is being fetched.
    icon: Option<String>,
}

impl Browser {
    /// A browser for a `cols`×`rows` terminal, opening `start`.
    pub fn new(cols: usize, rows: usize, start: &str, loader: &mut dyn Loader) -> Self {
        Self::with_images(cols, rows, start, loader, false)
    }

    /// Like [`Browser::new`]; `images` loads `<img>` pictures (graphical
    /// front ends).
    pub fn with_images(
        cols: usize,
        rows: usize,
        start: &str,
        loader: &mut dyn Loader,
        images: bool,
    ) -> Self {
        Self::with_view(cols, rows, View::default(), start, loader, images)
    }

    /// Like [`Browser::with_images`], with the pixels the page is seen in.
    pub fn with_view(
        cols: usize,
        rows: usize,
        view: View,
        start: &str,
        loader: &mut dyn Loader,
        images: bool,
    ) -> Self {
        let places = SharedPlaces::default();
        Self::with_places((cols, rows), view, start, loader, images, places)
    }

    /// [`Browser::with_view`] for one more tab of a window.
    pub(crate) fn with_places(
        (cols, rows): (usize, usize),
        view: View,
        start: &str,
        loader: &mut dyn Loader,
        images: bool,
        places: SharedPlaces,
    ) -> Self {
        let mut b = Browser {
            places,
            tabbed: false,
            tab: 0,
            new_tab: None,
            pending: None,
            deferred: None,
            arriving: None,
            icon: None,
            cols: cols.clamp(20, 400),
            rows: rows.clamp(5, 200),
            url: String::new(),
            text: Default::default(),
            dom: Document::new(),
            forms: Vec::new(),
            html: String::new(),
            security: String::new(),
            history: Vec::new(),
            ahead: Vec::new(),
            scroll: 0,
            focus: None,
            input: None,
            editing: None,
            message: String::new(),
            generation: 0,
            paints: 0,
            redirected: BTreeSet::new(),
            css_cache: Vec::new(),
            load_images: images,
            images: Vec::new(),
            pictured: Default::default(),
            look: None,
            backgrounds: Vec::new(),
            background_base: String::new(),
            image_cache: Vec::new(),
            fonts: Rc::default(),
            font_cache: Vec::new(),
            script_report: crate::scripts::ScriptReport::default(),
            js: None,
            view,
            loads: 0,
            scroll_to: None,
            scroll_node: None,
            boxes: Offsets::new(),
        };
        b.open(classify_input(start), loader, false);
        b
    }

    fn body_rows(&self) -> usize {
        self.rows - 2
    }

    /// Re-renders the current DOM with the current form state.
    fn render(&mut self) {
        self.text = Default::default();
        self.generation += 1;
    }

    /// The document as text, as of the last change.
    pub fn page(&self) -> &TextPage {
        self.text
            .get_or_init(|| text::render_dom(&self.presented(), self.cols))
    }

    /// The current document with form controls turned into links.
    pub fn presented(&self) -> Document {
        let mut dom = self.dom.clone();
        page_dom::flatten_shadows(&mut dom);
        forms::present(&mut dom, &self.forms, &|id| self.image(id).is_some());
        self.svg_as_images(&mut dom);
        dom
    }

    /// The style sheets that the page's scripts work with.
    pub(crate) fn script_sheets(&self) -> Option<&iron_css::PageSheets> {
        crate::page_dom::sheets(self.js.as_ref()?)
    }

    /// The current document for the graphical view: form controls drawn
    /// as widgets (the one being edited shows its text and a caret).
    pub fn presented_graphical(&self) -> Document {
        let mut dom = self.dom.clone();
        page_dom::flatten_shadows(&mut dom);
        let editing = self
            .editing
            .as_ref()
            .map(|e| (e.form, e.control, e.value.as_str()));
        forms::present_widgets(
            &mut dom,
            &self.forms,
            &|id| self.image(id).is_some(),
            editing,
        );
        self.svg_as_images(&mut dom);
        dom
    }

    fn svg_as_images(&self, dom: &mut Document) {
        // Loaded inline <svg> elements are laid out as images.
        for (id, _) in &self.images {
            if let NodeKind::Element(e) = &dom.node(*id).kind
                && e.tag == "svg"
            {
                dom.node_mut(*id).children.clear();
            }
        }
    }

    /// Follows `href` (relative to the page) as a click would.
    pub fn follow(&mut self, href: &str, loader: &mut dyn Loader) {
        if let Some(name) = href.strip_prefix('#') {
            return self.show_anchor(name);
        }
        let target = resolve_href(&self.link_base(), href);
        self.open_link(target, href, loader);
    }

    /// Opens `target`; a file path loses the fragment, so it is applied here.
    fn open_link(&mut self, target: Target, href: &str, loader: &mut dyn Loader) {
        let anchor = match (&target, href.split_once('#')) {
            (Target::File(_), Some((_, name))) => Some(name),
            _ => None,
        };
        self.open(target, loader, true);
        // With scripts the page does its own scrolling on load.
        if let Some(name) = anchor {
            self.show_anchor(name);
        }
    }

    pub fn can_go_back(&self) -> bool {
        !self.history.is_empty()
    }

    /// Goes back in the history.
    pub fn back(&mut self, loader: &mut dyn Loader) {
        self.stop(loader);
        self.go_back(loader);
    }

    pub fn can_go_forward(&self) -> bool {
        !self.ahead.is_empty()
    }

    /// Undoes [`Browser::back`].
    pub fn forward(&mut self, loader: &mut dyn Loader) {
        self.stop(loader);
        let Some(v) = self.ahead.pop() else {
            return;
        };
        let left = Visited {
            url: self.url.clone(),
            html: core::mem::take(&mut self.html),
            security: self.security.clone(),
            scroll: self.scroll,
            top: self.view.scroll,
        };
        self.history.push(left);
        self.message.clear();
        self.show(v.url, v.html, v.security, loader, 3);
        self.scroll = v.scroll.min(self.max_scroll());
        self.scroll_page(Some(v.top));
    }

    /// Reloads the current address.
    pub fn reload(&mut self, loader: &mut dyn Loader) {
        self.stop(loader);
        let url = self.url.clone();
        self.navigate(classify_input(&url), None, loader, 0);
    }

    /// Displays `html` as the page at `url`; follows a script navigation or
    /// a short meta refresh.
    fn show(
        &mut self,
        url: String,
        html: String,
        security: String,
        loader: &mut dyn Loader,
        hops: usize,
    ) {
        loader.top_level(&url); // the final URL, after redirects
        let light = self.places.borrow().light() && html.contains("<style id=iron>");
        let themed = light.then(|| {
            let css = include_str!("light.css");
            format!("{html}<style>{css}</style>")
        });
        let mut dom = match iron_html::parse(themed.as_deref().unwrap_or(&html)) {
            Ok(dom) => dom,
            Err(e) => iron_html::parse(&error_page(&url, &format!("{e:?}"))).unwrap_or_default(),
        };
        // shortcut: frames are listed as links, lay them out when a real site needs it.
        if let Some(page) = frame_links(&dom) {
            dom = iron_html::parse(&page).unwrap_or_default();
        }
        // Scripts run once parsed and styled, before the pictures.
        self.loads += 1;
        self.view.scroll = 0;
        self.scroll_to = None;
        self.scroll_node = None;
        self.boxes.clear();
        self.load_stylesheets(&mut dom, &url, loader);
        self.leave(loader);
        if loader.progressive() && html.contains("<script") {
            // Draw what is there; the second tick from now runs the scripts.
            self.url = url;
            self.dom = dom;
            self.html = html;
            self.security = security;
            self.scroll = 0;
            self.focus = None;
            self.editing = None;
            self.images.clear();
            self.pictured = Default::default();
            self.refresh(loader);
            self.deferred = Some(Deferred { hops, drawn: false });
            return;
        }
        self.run_scripts(url, html, security, dom, loader, hops, true);
    }

    /// The rest of [`Browser::show`]: the scripts, and what they ask.
    #[allow(clippy::too_many_arguments)]
    fn run_scripts(
        &mut self,
        url: String,
        html: String,
        security: String,
        mut dom: Document,
        loader: &mut dyn Loader,
        hops: usize,
        fresh: bool,
    ) {
        let (report, js) = scripts::run_live(&mut dom, &url, self.view, loader);
        self.js = js;
        let asked = report.asked.clone();
        let note = report.note();
        self.script_report = report;
        if hops < 3
            && let Some(target) = asked.navigate.clone().or_else(|| meta_refresh(&dom))
        {
            let next = resolve_href(&document_base(&dom, &url), &target);
            if matches!(next, Target::Network(_) | Target::File(_)) {
                return self.navigate(next, None, loader, hops + 1);
            }
        }
        self.url = url;
        if let Some(pushed) = &asked.pushed {
            self.push_url(pushed);
        }
        self.dom = dom;
        self.html = html;
        self.security = security;
        if let Some(note) = note {
            self.message = note;
        }
        self.scroll = 0;
        self.focus = None;
        self.editing = None;
        if fresh {
            self.images.clear();
            self.pictured = Default::default();
        }
        self.refresh(loader);
        if !self.security.is_empty() {
            let title = text::document_title(&self.dom);
            self.places.borrow_mut().visit(&self.url, &title);
        }
        self.scroll_page(asked.scroll);
        // With scripts, their `load` scrolls to the address's anchor.
        if self.js.is_none()
            && let Some((_, name)) = self.url.clone().split_once('#')
        {
            self.show_anchor(name);
        }
        if hops < 3
            && let Some((f, c)) = asked.submit.and_then(|node| self.form_of(node))
        {
            self.send_form(f, c, loader);
        }
    }

    /// Brings what the document names now (style sheets, pictures) and draws
    /// it again.
    fn refresh(&mut self, loader: &mut dyn Loader) {
        self.take_pictures();
        let mut dom = core::mem::take(&mut self.dom);
        let url = self.url.clone();
        self.load_stylesheets(&mut dom, &url, loader);
        if self.load_images {
            self.fetch_images(&dom, loader);
            self.lend_images(&dom);
        }
        self.dom = dom;
        // The control being typed into may have moved.
        let editing = self.editing.as_ref();
        let node = editing.and_then(|e| self.control_node(e.form, e.control));
        self.forms = forms::extract(&self.dom);
        let now = node.and_then(|node| self.control_at(node));
        self.editing = self.editing.take().zip(now).map(|(edit, (f, c))| Editing {
            form: f,
            control: c,
            ..edit
        });
        self.render();
    }

    pub(crate) fn parent_of(&self, node: NodeId) -> Option<NodeId> {
        self.dom.parent(node)
    }

    /// Asks the view for the element with id (or `<a name>`) `name`.
    fn show_anchor(&mut self, name: &str) {
        let name = &url::percent_decode(name, false);
        let found = self
            .dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&id| {
                self.dom.element(id).is_some_and(|e| {
                    e.id() == Some(name) || e.tag == "a" && e.attr("name") == Some(name)
                })
            });
        if found.is_some() {
            self.scroll_node = found;
            self.generation += 1;
        }
    }

    fn scroll_page(&mut self, top: Option<i32>) {
        if let Some(top) = top {
            self.view.scroll = top;
            self.scroll_to = Some(top);
        }
    }

    fn control_node(&self, f: usize, c: usize) -> Option<NodeId> {
        Some(self.forms.get(f)?.controls.get(c)?.node())
    }

    fn control_at(&self, node: NodeId) -> Option<(usize, usize)> {
        self.forms.iter().enumerate().find_map(|(f, form)| {
            let c = form.controls.iter().position(|c| c.node() == node)?;
            Some((f, c))
        })
    }

    /// The form to send for `node`: itself, or the button it is sent with.
    fn form_of(&self, node: NodeId) -> Option<(usize, Option<usize>)> {
        match self.forms.iter().position(|form| form.node == node) {
            Some(f) => Some((f, None)),
            None => self.control_at(node).map(|(f, c)| (f, Some(c))),
        }
    }

    /// Tells the page's videos that they are, or are not, out of sight.
    pub(crate) fn set_hidden(&mut self, hidden: bool) {
        if let Some(js) = self.js.as_mut() {
            crate::media::set_hidden(js, hidden);
        }
    }

    /// The decoded image of `<img>` element `id`, if it was loaded.
    pub fn image(&self, id: NodeId) -> Option<Rc<Image>> {
        if let Some(drawn) = self.js.as_ref().and_then(|js| page_dom::canvas(js, id)) {
            return Some(drawn);
        }
        self.images
            .iter()
            .find(|(n, _)| *n == id)
            .map(|(_, i)| i.clone())
    }

    pub fn dom(&self) -> &Document {
        &self.dom
    }

    pub fn background(&self, url: &str) -> Option<Rc<Image>> {
        // One sheet may name a picture by its path and another by its whole
        // address.
        let find = |url: &str| self.backgrounds.iter().find(|(own, _)| own == url);
        find(url)
            .or_else(|| find(&resolve_href_display(&self.background_base, url)))
            .map(|(_, image)| image.clone())
    }

    /// Downloads and decodes the pictures of `dom` (a `data:` URL counts too),
    /// within the page limits. Those that fail keep their `alt` text.
    fn fetch_images(&mut self, dom: &Document, loader: &mut dyn Loader) {
        let view = self.view;
        let mut look = self.look.take().unwrap_or_else(|| {
            Box::new(Look {
                agent: iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS),
                author: Default::default(),
                rules: Default::default(),
                dom: Document::default(),
                styles: StyleMap::default(),
                size: (0, 0),
            })
        });
        let css = iron_css::collect_author_css(dom);
        let before = look.author.clone();
        if look.author.update_from(&css, self.script_sheets()) {
            look.rules = Default::default();
        }
        let change = look.author.since(&before);
        let author = look.author.sheets();
        let env = iron_css::Environment {
            width: view.width,
            height: view.height,
            reduced_motion: false,
        };
        // The last styles serve for what did not change since.
        let size = (view.width, view.height);
        let previous = (change.is_some() && look.size == size).then_some((&look.dom, &look.styles));
        let sizes = BTreeMap::new();
        let styles = iron_css::cascade_after(
            dom,
            &look.agent,
            author,
            &env,
            &sizes,
            previous,
            &change.unwrap_or_default(),
            &mut look.rules,
        );
        let declared = author
            .iter()
            .flat_map(|s| s.fonts.iter().cloned())
            .collect();
        self.fetch_fonts(dom, &styles, declared, loader);
        let wanted = pictures(dom, &styles, view);
        let css: Vec<String> = styles
            .image_urls()
            .map(|(_, url)| String::from(url))
            .take(MAX_IMAGES)
            .collect();
        look.dom.clone_from(dom);
        (look.styles, look.size) = (styles, size);
        self.look = Some(look);
        if self.pictured.0 == wanted && self.pictured.1 == css {
            return;
        }
        let base = document_base(dom, &self.url);
        let is_svg = |src: &str| src.starts_with('<');
        let ahead = wanted
            .iter()
            .map(|(_, src)| src)
            .filter(|src| !is_svg(src))
            .take(MAX_IMAGES)
            .chain(&css)
            .filter(|src| !src.starts_with("data:"))
            .filter_map(|src| match resolve_href(&base, src) {
                Target::Network(u) => Some(u),
                _ => None,
            })
            .filter(|u| {
                let slot = partitioned(&self.url, u);
                !self.image_cache.iter().any(|(own, _)| *own == slot)
            })
            .collect();
        let mut ahead = Prefetched::new(loader, ahead);
        let (mut bytes, mut pixels) = (0usize, 0usize);
        let before = core::mem::take(&mut self.images);
        let mut out = Vec::new();
        // Icons repeat: one drawing serves every copy of its markup.
        let mut drawings: BTreeMap<&str, Rc<Image>> = BTreeMap::new();
        let mut loaded = 0;
        let mut files = BTreeMap::new();
        for picture in &wanted {
            let (id, src) = picture;
            if bytes >= MAX_IMAGE_TOTAL || pixels >= MAX_IMAGE_PIXELS {
                break;
            }
            if let Some(image) = drawings.get(src.as_str()) {
                out.push((*id, image.clone()));
                continue;
            }
            let svg = is_svg(src);
            if (svg && drawings.len() == MAX_DRAWINGS) || (!svg && loaded == MAX_IMAGES) {
                continue;
            }
            let same = before.iter().find(|(own, _)| own == id);
            let image = if let Some((_, image)) = same.filter(|_| self.pictured.0.contains(picture))
            {
                Some(image.clone())
            } else if svg {
                let whole = self.with_used_files(&base, src, &mut files, loader, &mut bytes);
                bytes += src.len();
                iron_image::svg::sharp(whole.as_bytes()).ok().map(Rc::new)
            } else {
                self.image_at(&base, src, &mut ahead, loader, &mut bytes)
            };
            if let Some(image) = image {
                pixels += image.width * image.height;
                if svg {
                    drawings.insert(src, image.clone());
                } else {
                    loaded += 1;
                }
                out.push((*id, image));
            }
        }
        let mut backgrounds = Vec::new();
        for src in &css {
            if bytes >= MAX_IMAGE_TOTAL || pixels >= MAX_IMAGE_PIXELS {
                break;
            }
            if let Some(image) = self.image_at(&base, src, &mut ahead, loader, &mut bytes) {
                pixels += image.width * image.height;
                backgrounds.push((resolve_href_display(&base, src), image));
            }
        }
        self.images = out;
        self.backgrounds = backgrounds;
        self.background_base = base;
        self.pictured = (wanted, css);
    }

    /// Puts what scripts downloaded in the cache the painter reads.
    fn take_pictures(&mut self) {
        let Some(js) = self.js.as_ref() else {
            return;
        };
        for (url, (image, moved)) in page_dom::pictures(js) {
            let slot = partitioned(&self.url, &url);
            if moved {
                self.redirected.insert(slot.clone());
            }
            if !self.image_cache.iter().any(|(own, _)| *own == slot) {
                if self.image_cache.len() == IMAGE_CACHE {
                    self.image_cache.remove(0);
                }
                self.image_cache.push((slot, image));
            }
        }
    }

    /// Hands the decoded pictures to scripts, marking those they may draw
    /// but not read.
    fn lend_images(&mut self, dom: &Document) {
        let base = document_base(dom, &self.url);
        let images = self
            .images
            .iter()
            .map(|(id, image)| {
                let src = self.pictured.0.iter().find(|(own, _)| own == id);
                let tainted = src.is_some_and(|(_, src)| {
                    !src.starts_with('<') && !src.starts_with("data:") && {
                        match resolve_href(&base, src) {
                            Target::Network(u) => {
                                origin(&u) != origin(&self.url)
                                    || self.redirected.contains(&partitioned(&self.url, &u))
                            }
                            _ => true,
                        }
                    }
                });
                (id.0, (image.clone(), tainted))
            })
            .collect();
        if let Some(js) = self.js.as_mut() {
            page_dom::set_images(js, images);
        }
    }

    /// The fonts of the current page.
    pub fn fonts(&self) -> Rc<FontBook> {
        Rc::clone(&self.fonts)
    }

    /// Downloads those of the `declared` fonts that the text of `dom` uses.
    /// Text whose font fails is shown in the browser's own.
    fn fetch_fonts(
        &mut self,
        dom: &Document,
        styles: &StyleMap,
        declared: Vec<iron_css::FontFace>,
        loader: &mut dyn Loader,
    ) {
        let faces = declared.into_iter().map(|f| FontFace {
            family: f.family,
            sources: f.sources,
            weights: f.weights,
            italic: f.italic,
            ranges: f.ranges,
        });
        let mut book = FontBook::new(faces.collect());
        if book.is_empty() {
            self.fonts = Rc::default();
            return;
        }
        let base = document_base(dom, &self.url);
        let used = font_uses(dom, styles);
        let (mut count, mut bytes) = (0, 0);
        // A face that fails leaves its place to the next nearest.
        for _ in 0..3 {
            let mut wanted: Vec<usize> = Vec::new();
            for ((families, weight, italic), text) in &used {
                let text: Vec<char> = text.iter().copied().collect();
                wanted.extend(book.missing(families, *weight, *italic, &text));
            }
            wanted.sort_unstable();
            wanted.dedup();
            wanted.truncate(MAX_FONTS - count);
            if wanted.is_empty() {
                break;
            }
            count += wanted.len();
            let address = |source: &str| match resolve_href(&base, source) {
                Target::Network(url) => Some(url),
                Target::File(path) => Some(format!("file://{path}")),
                _ => None,
            };
            let cached = |cache: &[(String, Option<Font>)], slot: &str| {
                cache
                    .iter()
                    .find(|(own, _)| own == slot)
                    .map(|(_, f)| f.clone())
            };
            let ahead = wanted
                .iter()
                .filter_map(|&i| book.face(i).sources.first())
                .filter(|source| !source.starts_with("data:"))
                .filter_map(|source| address(source))
                .filter(|url| !url.starts_with("file://"))
                .filter(|url| cached(&self.font_cache, &partitioned(&self.url, url)).is_none())
                .collect();
            let mut ahead = Prefetched::new(loader, ahead);
            for i in wanted {
                let mut font = None;
                for source in &book.face(i).sources {
                    if font.is_some() || bytes >= MAX_FONT_TOTAL {
                        break;
                    }
                    if let Some(data) = source.strip_prefix("data:") {
                        font = decode_data_url(data).and_then(|data| Font::decode(&data));
                        continue;
                    }
                    let Some(url) = address(source) else {
                        continue;
                    };
                    let slot = partitioned(&self.url, &url);
                    if let Some(known) = cached(&self.font_cache, &slot) {
                        font = known;
                        continue;
                    }
                    let data = match url.strip_prefix("file://") {
                        Some(path) => loader.load(path).ok(),
                        None => {
                            let got = ahead.fetch(loader, &url).ok();
                            got.filter(|f| f.status < 400).map(|f| f.body)
                        }
                    };
                    let data = data.filter(|d| d.len() <= MAX_FONT_BYTES);
                    bytes += data.as_ref().map_or(0, Vec::len);
                    font = data.and_then(|data| Font::decode(&data));
                    if self.font_cache.len() == FONT_CACHE {
                        self.font_cache.remove(0);
                    }
                    self.font_cache.push((slot, font.clone()));
                }
                book.loaded(i, font);
            }
        }
        self.fonts = Rc::new(book);
        if let Some(js) = &mut self.js {
            page_dom::set_fonts(js, Rc::clone(&self.fonts));
        }
    }

    /// One image by address, from the cache or the network; adds what it
    /// downloads to `bytes`.
    /// `drawing` with the files its `<use href="file.svg#id">` ask for brought
    /// inside. Only files of the page's own origin, as in any browser.
    /// shortcut: a whole file comes in, so two files sharing an id clash.
    fn with_used_files(
        &self,
        base: &str,
        drawing: &str,
        files: &mut BTreeMap<String, Option<String>>,
        loader: &mut dyn Loader,
        bytes: &mut usize,
    ) -> String {
        let mut out = String::from(drawing);
        let mut brought = Vec::new();
        for tag in drawing.split("<use ").skip(1) {
            let tag = tag.split('>').next().unwrap_or("");
            let Some(value) = tag
                .split_once("href=\"")
                .and_then(|(_, v)| v.split('"').next())
            else {
                continue;
            };
            let Some((file, id)) = value.split_once('#').filter(|v| !v.0.is_empty()) else {
                continue;
            };
            let key = match resolve_href(base, &file.replace("&amp;", "&")) {
                Target::Network(u) if origin(&u) == origin(&self.url) => u,
                Target::File(p) => format!("file://{p}"),
                _ => continue,
            };
            out = out.replace(&format!("href=\"{value}\""), &format!("href=\"#{id}\""));
            if brought.contains(&key) {
                continue;
            }
            if !files.contains_key(&key) && files.len() < MAX_DRAWINGS {
                let data = match key.strip_prefix("file://") {
                    Some(path) => loader.load(path).ok(),
                    None => loader
                        .fetch(&key, None)
                        .ok()
                        .filter(|f| f.status < 400 && origin(&f.url) == origin(&self.url))
                        .map(|f| f.body),
                };
                let text = data
                    .filter(|d| d.len() <= MAX_IMAGE_BYTES)
                    .and_then(|d| String::from_utf8(d).ok())
                    // Past any XML declaration.
                    .and_then(|t| t.find("<svg").map(|at| String::from(&t[at..])));
                files.insert(key.clone(), text);
            }
            if let Some(Some(text)) = files.get(&key)
                && let Some(end) = out.rfind("</svg>")
            {
                *bytes += text.len();
                out.insert_str(end, &format!("<defs>{text}</defs>"));
                brought.push(key);
            }
        }
        out
    }

    fn image_at(
        &mut self,
        base: &str,
        src: &str,
        ahead: &mut Prefetched,
        loader: &mut dyn Loader,
        bytes: &mut usize,
    ) -> Option<Rc<Image>> {
        if let Some(data) = src.strip_prefix("data:") {
            decode_data_url(data).and_then(|d| iron_image::decode(&d).ok().map(Rc::new))
        } else {
            let key = match resolve_href(base, src) {
                Target::Network(u) => u,
                Target::File(p) => format!("file://{p}"),
                _ => return None,
            };
            let slot = partitioned(&self.url, &key);
            if let Some((_, cached)) = self.image_cache.iter().find(|(u, _)| *u == slot) {
                cached.clone()
            } else {
                let data = if let Some(path) = key.strip_prefix("file://") {
                    loader.load(path).ok()
                } else {
                    loader.progress(&format!("Cargando imagen {key} …"));
                    match ahead.fetch(loader, &key) {
                        Ok(f) if f.status < 400 && f.body.len() <= MAX_IMAGE_BYTES => {
                            if origin(&f.url) != origin(&self.url) {
                                self.redirected.insert(slot.clone());
                            }
                            Some(f.body)
                        }
                        _ => None,
                    }
                };
                *bytes += data.as_ref().map_or(0, |d| d.len());
                let image = data.and_then(|d| iron_image::decode(&d).ok().map(Rc::new));
                if self.image_cache.len() == IMAGE_CACHE {
                    self.image_cache.remove(0);
                }
                self.image_cache.push((slot, image.clone()));
                image
            }
        }
    }

    /// A page showing the image at `url` (already downloaded as `data`), or
    /// `None` if it does not decode. The decoded image goes to the cache so
    /// the page's `<img>` does not download it again.
    fn image_document(&mut self, url: &str, data: &[u8]) -> Option<String> {
        let image = Rc::new(iron_image::decode(data).ok()?);
        let name = url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .and_then(|n| n.split(['?', '#']).next())
            .filter(|n| !n.is_empty())
            .unwrap_or(url);
        let title = format!(
            "{} ({}×{})",
            url::percent_decode(name, false),
            image.natural().0,
            image.natural().1
        );
        let slot = partitioned(url, url);
        self.image_cache.retain(|(u, _)| *u != slot);
        if self.image_cache.len() == IMAGE_CACHE {
            self.image_cache.remove(0);
        }
        self.image_cache.push((slot, Some(image)));
        Some(format!(
            "<title>{t}</title><body style='margin: 8px'><img src=\"{u}\" alt=\"{t}\"></body>",
            t = escape_html(&title),
            u = escape_html(url).replace('"', "&quot;"),
        ))
    }

    /// Fetches the page's `<link rel=stylesheet>` sheets that are not there
    /// yet. Each link keeps its sheet as its text, so the cascade sees them in
    /// document order. Print-only and alternate sheets are skipped.
    fn load_stylesheets(&mut self, dom: &mut Document, page: &str, loader: &mut dyn Loader) {
        let base = document_base(dom, page);
        let (filled, links): (Vec<NodeId>, Vec<NodeId>) = dom
            .descendants(Document::ROOT)
            .into_iter()
            .filter(|&id| {
                dom.element(id)
                    .is_some_and(|e| e.tag == "link" && is_screen_stylesheet(e))
            })
            .partition(|&id| !dom.children(id).is_empty());
        let importing: Vec<NodeId> = dom
            .descendants(Document::ROOT)
            .into_iter()
            .filter(|&id| dom.element(id).is_some_and(|e| e.tag == "style"))
            .filter(|&id| dom.text_content(id).contains("@import"))
            .collect();
        if links.is_empty() && importing.is_empty() {
            return;
        }
        let ahead = links
            .iter()
            .filter_map(|&id| dom.element(id)?.attr("href"))
            .take(MAX_STYLESHEETS)
            .filter_map(|href| match resolve_href(&base, href) {
                Target::Network(u) => Some(u),
                _ => None,
            })
            .filter(|u| {
                let slot = partitioned(page, u);
                !self.css_cache.iter().any(|(own, _)| *own == slot)
            })
            .collect();
        let mut ahead = Prefetched::new(loader, ahead);
        let mut total: usize = filled.iter().map(|&id| dom.text_content(id).len()).sum();
        let mut count = filled.len();
        let source = |dom: &Document, id| {
            let e = dom.element(id)?;
            Some((
                String::from(e.attr("href")?),
                e.attr("media").map(String::from),
            ))
        };
        let sources: Vec<_> = links.iter().map(|&id| source(dom, id)).collect();
        for (at, id) in links.into_iter().enumerate() {
            // Of a sheet linked more than once only the last one counts.
            if sources[at].is_some() && sources[at + 1..].contains(&sources[at]) {
                dom.append(id, NodeKind::Text(String::new()));
                continue;
            }
            let Some(e) = dom.element(id) else { continue };
            let media = String::from(e.attr("media").unwrap_or("").trim());
            let Some(href) = e.attr("href") else { continue };
            if count == MAX_STYLESHEETS || total >= MAX_CSS_TOTAL {
                break;
            }
            count += 1;
            let key = match resolve_href(&base, href) {
                Target::Network(u) => u,
                Target::File(p) => format!("file://{p}"),
                Target::Unsupported(u) if u.starts_with("data:") => u,
                _ => continue,
            };
            let Some(css) = self.sheet(page, &key, &mut ahead, loader, 0) else {
                continue;
            };
            total += css.len();
            // Also a sheet that failed: it is not asked for again.
            // shortcut: a script that changes the `href` of a link keeps the
            // old sheet; replacing the link works.
            let css = match media.as_str() {
                "" | "all" | "screen" => css,
                media => format!("@media {media} {{\n{css}\n}}"),
            };
            dom.append(id, NodeKind::Text(css));
        }
        // shortcut: scripts see the imported sheets in the text of `<style>`;
        // keep them beside the document when a page trips on it.
        for id in importing {
            let own = dom.text_content(id);
            let css = self.imported(
                &own,
                &|href| String::from(href),
                &base,
                page,
                &mut ahead,
                loader,
                0,
            );
            for child in dom.children(id).to_vec() {
                dom.detach(child);
            }
            dom.append(id, NodeKind::Text(css));
        }
    }

    /// The sheet at `address`, with the ones it imports in their place and
    /// its addresses made absolute; empty if it failed, `None` if too large.
    fn sheet(
        &mut self,
        page: &str,
        address: &str,
        ahead: &mut Prefetched,
        loader: &mut dyn Loader,
        depth: u8,
    ) -> Option<String> {
        let slot = partitioned(page, address);
        if let Some((_, css)) = self.css_cache.iter().find(|(own, _)| *own == slot) {
            return Some(css.clone());
        }
        let css = match address.strip_prefix("file://") {
            Some(path) => loader.load(path).unwrap_or_default(),
            None if address.starts_with("data:") => {
                decode_data_url(&address[5..]).unwrap_or_default()
            }
            None => {
                loader.progress(&format!("Cargando estilos {address} …"));
                match ahead.fetch(loader, address) {
                    Ok(f) if f.status < 400 && !f.content_type.contains("html") => f.body,
                    _ => Vec::new(),
                }
            }
        };
        if css.len() > MAX_CSS_SHEET {
            return None;
        }
        let css = String::from_utf8_lossy(&css);
        let resolve = |href: &str| resolve_href_display(address, href);
        // Empty while its imports load, so that one that leads back here ends.
        if self.css_cache.len() == CSS_CACHE {
            self.css_cache.remove(0);
        }
        self.css_cache.push((slot.clone(), String::new()));
        let css = self.imported(&css, &resolve, address, page, ahead, loader, depth);
        if let Some(kept) = self.css_cache.iter_mut().find(|(own, _)| *own == slot) {
            kept.1 = css.clone();
        }
        Some(css)
    }

    /// `css` with the sheets it imports in their place.
    #[allow(clippy::too_many_arguments)]
    fn imported(
        &mut self,
        css: &str,
        resolve: &dyn Fn(&str) -> String,
        base: &str,
        page: &str,
        ahead: &mut Prefetched,
        loader: &mut dyn Loader,
        depth: u8,
    ) -> String {
        const MAX_IMPORT_DEPTH: u8 = 4;
        let (mut css, imports) = iron_css::relocate(css, resolve);
        if depth == MAX_IMPORT_DEPTH {
            return css;
        }
        for import in imports.into_iter().take(MAX_STYLESHEETS).rev() {
            let address = match resolve_href(base, &import.url) {
                Target::Network(u) => u,
                Target::File(p) => format!("file://{p}"),
                _ => continue,
            };
            let inner = self.sheet(page, &address, ahead, loader, depth + 1);
            let inner = inner.unwrap_or_default();
            if css.len() + inner.len() < MAX_CSS_TOTAL {
                let text = format!("{}{inner}{}", import.open, import.close);
                css.insert_str(import.at, &text);
            }
        }
        css
    }

    /// Base for resolving links: `<base href>` or the page URL.
    fn link_base(&self) -> String {
        document_base(&self.dom, &self.url)
    }

    /// Opens `target`, pushing the current page to the history if asked.
    pub fn open(&mut self, target: Target, loader: &mut dyn Loader, push: bool) {
        match target {
            Target::Fragment => return,
            Target::Control(f, c) => return self.activate(f, c, loader),
            Target::Unsupported(href) if href.starts_with("javascript:") => return,
            Target::Unsupported(href) => {
                self.message = format!("Enlace no soportado (sin JavaScript): {href}");
                return;
            }
            _ => {}
        }
        self.stop(loader);
        if push && !self.url.is_empty() {
            self.ahead.clear();
            self.history.push(Visited {
                url: self.url.clone(),
                html: core::mem::take(&mut self.html),
                security: self.security.clone(),
                scroll: self.scroll,
                top: self.view.scroll,
            });
        }
        self.message.clear();
        self.navigate(target, None, loader, 0);
    }

    fn navigate(
        &mut self,
        target: Target,
        post: Option<Post>,
        loader: &mut dyn Loader,
        hops: usize,
    ) {
        match target {
            Target::Internal(url) => {
                if let Some(q) = url.strip_prefix("iron://buscar?q=") {
                    let query = url::percent_decode(q, true);
                    return self.navigate(Target::Search(query), None, loader, hops);
                }
                if let Some(query) = url.strip_prefix("iron://ajustes?") {
                    // Only the settings page changes settings: no other may
                    // link or redirect there. (While a page loads `url` is
                    // still the previous one: its redirects have `hops`.)
                    if hops == 0 && self.url == settings::PAGE {
                        if query == "clear=cookies" {
                            loader.clear_cookies();
                        }
                        if query == "clear=history" {
                            self.history.clear();
                            self.ahead.clear();
                        }
                        let mut places = self.places.borrow_mut();
                        settings::apply(&mut places, query);
                        loader.store(&settings::save(&places));
                    }
                    // A change is not a step "back" goes through.
                    if self.history.last().is_some_and(|v| v.url == settings::PAGE) {
                        self.history.pop();
                    }
                    let next = Target::Internal(String::from(settings::PAGE));
                    return self.navigate(next, None, loader, hops);
                }
                if let Some((page, name)) = url.split_once('#') {
                    let page = Target::Internal(String::from(page));
                    self.navigate(page, None, loader, hops);
                    return self.show_anchor(name);
                }
                let html = match url.as_str() {
                    "iron://" | "iron://inicio" | "iron://home" => {
                        settings::home_page(&self.places.borrow())
                    }
                    settings::PAGE => settings::page(&self.places.borrow(), loader.has_cookies()),
                    "iron://ayuda" | "iron://help" => help_page(),
                    "iron://demo" => String::from(crate::SELF_TEST_HTML),
                    "iron://historial" => places_page(
                        "Historial",
                        &self.places.borrow().visited,
                        "Aún no has visitado ninguna página.",
                    ),
                    "iron://marcadores" => places_page(
                        "Marcadores",
                        &self.places.borrow().marks,
                        "Sin marcadores. Pulsa Ctrl+D en una página para guardarla.",
                    ),
                    _ => error_page(&url, "Página interna desconocida."),
                };
                let url = if url == "iron://" || url == "iron://home" {
                    String::from(HOME)
                } else {
                    url
                };
                self.show(url, html, String::from("página interna"), loader, hops);
            }
            Target::File(path) => {
                let url = format!("file://{path}");
                if path.ends_with('/')
                    && let Some(entries) = loader.list(&path)
                {
                    let html = folder_page(&path, entries);
                    self.show(url, html, String::from("carpeta local"), loader, hops);
                    return;
                }
                let html = match loader.load(&path) {
                    Ok(data) => {
                        let lower = path.to_ascii_lowercase();
                        if lower.ends_with(".html") || lower.ends_with(".htm") {
                            String::from_utf8_lossy(&data).into_owned()
                        } else if let Some(page) = looks_like_image(&lower, &data)
                            .then(|| self.image_document(&url, &data))
                            .flatten()
                        {
                            page
                        } else {
                            plain_text_page(&path, &data)
                        }
                    }
                    Err(_) if !path.ends_with('/') && loader.list(&path).is_some() => {
                        let folder = Target::File(format!("{path}/"));
                        return self.navigate(folder, None, loader, hops);
                    }
                    Err(e) => error_page(&path, &e),
                };
                self.show(url, html, String::from("archivo local"), loader, hops);
            }
            Target::Search(query) => {
                let engine = self.places.borrow().settings.engine;
                // A `!x` prefix in the query wins over the setting.
                let prefix = settings::ENGINES[engine].2;
                let prefix = if query.starts_with('!') { "" } else { prefix };
                let target = Target::Network(search_url(&format!("{prefix}{query}")));
                self.navigate(target, None, loader, hops);
            }
            Target::Network(url) => {
                loader.progress(&format!("Cargando {url} …"));
                // Only a tab the user drives waits without blocking; a script's
                // redirect (`hops`) is followed at once.
                let started = if self.tabbed && hops == 0 {
                    // The page being left stops before the new site is set.
                    self.leave(loader);
                    loader.top_level(&url);
                    match &post {
                        Some(post) => loader.start_post(PAGE_ID, &url, post),
                        None => loader.start_fetch(PAGE_ID, &url),
                    }
                } else {
                    loader.top_level(&url);
                    Some(fetch_now(loader, &url, post.as_ref()))
                };
                match started {
                    Some(result) => self.arrive(url, result, loader, hops),
                    None => self.pending = Some(url),
                }
            }
            Target::Fragment | Target::Control(..) | Target::Unsupported(_) => {}
        }
    }

    /// Shows what came of asking for `url`.
    fn arrive(
        &mut self,
        url: String,
        result: Result<Fetched, String>,
        loader: &mut dyn Loader,
        hops: usize,
    ) {
        match result {
            Ok(f) => {
                let ct = f.content_type.to_ascii_lowercase();
                let image = (ct.starts_with("image/")
                    || ct.starts_with("application/octet-stream"))
                .then(|| self.image_document(&f.url, &f.body))
                .flatten();
                let html = if let Some(page) = image {
                    page
                } else if ct.is_empty() || ct.contains("html") || ct.contains("xml") {
                    String::from_utf8_lossy(&f.body).into_owned()
                } else if ct.starts_with("text/")
                    || ct.contains("javascript")
                    || ct.contains("json")
                {
                    plain_text_page(&f.url, &f.body)
                } else {
                    error_page(
                        &f.url,
                        &format!(
                            "Tipo de contenido no soportado todavía: {ct} ({} bytes).",
                            f.body.len()
                        ),
                    )
                };
                let status = f.status;
                let security = f.security.clone();
                self.show(f.url, html, f.security, loader, hops);
                self.message = if status >= 400 {
                    format!("HTTP {status} · {security}")
                } else {
                    security
                };
            }
            Err(e) if e == NO_NETWORK => {
                self.show(url.clone(), offline_page(&url), String::new(), loader, hops);
            }
            Err(e) => self.show(
                url.clone(),
                error_page(&url, &e),
                String::new(),
                loader,
                hops,
            ),
        }
    }

    /// What the page at `url` will ask for that is not cached yet.
    fn ahead_of(&self, url: &str, html: &[u8]) -> Vec<String> {
        let Ok(dom) = iron_html::parse(&String::from_utf8_lossy(html)) else {
            return Vec::new();
        };
        let base = document_base(&dom, url);
        let mut out: Vec<String> = Vec::new();
        for id in dom.descendants(Document::ROOT) {
            let Some(e) = dom.element(id) else {
                continue;
            };
            let (address, cache) = match e.tag.as_str() {
                "link" if is_screen_stylesheet(e) => (e.attr("href"), Some(&self.css_cache)),
                "script" => (e.attr("src"), None),
                "img" => (e.attr("src"), None),
                _ => continue,
            };
            let Some(Target::Network(u)) = address.map(|a| resolve_href(&base, a)) else {
                continue;
            };
            let slot = partitioned(url, &u);
            let cached = cache.is_some_and(|c| c.iter().any(|(own, _)| *own == slot))
                || e.tag == "img" && self.image_cache.iter().any(|(own, _)| *own == slot);
            if !cached && !out.contains(&u) && out.len() < MAX_AHEAD {
                out.push(u);
            }
        }
        out
    }

    /// Takes what has come for the arriving page and asks for more; `true`
    /// when there is nothing left to wait for.
    fn gather(&mut self, arriving: &mut Arriving, loader: &mut dyn Loader) -> bool {
        arriving
            .flying
            .retain(|(id, url)| match loader.poll_fetch(*id) {
                Some(result) => {
                    loader.keep(url, result);
                    false
                }
                None => true,
            });
        let Ok(page) = &arriving.page else {
            return true;
        };
        // They are asked for in the name of the page that wants them.
        loader.top_level(&page.url);
        while arriving.flying.len() < MAX_PARALLEL
            && let Some(url) = arriving.queue.pop()
        {
            let id = arriving.next_id;
            arriving.next_id += 1;
            match loader.start_fetch(id, &url) {
                Some(result) => loader.keep(&url, result),
                None => arriving.flying.push((id, url)),
            }
        }
        loader.top_level(&self.url);
        arriving.flying.is_empty()
    }

    /// The address a tab is waiting for.
    pub fn loading(&self) -> Option<&str> {
        self.pending.as_deref()
    }

    /// The site the tab's requests belong to.
    pub(crate) fn top_url(&self) -> &str {
        self.pending.as_deref().unwrap_or(&self.url)
    }

    /// Whether a tab out of sight still has something to run.
    pub(crate) fn busy(&self) -> bool {
        self.pending.is_some()
            || self.deferred.is_some()
            || self.icon.is_some()
            || self.js.is_some()
    }

    /// Gives up the load in progress; the page shown stays.
    pub fn stop(&mut self, loader: &mut dyn Loader) {
        if self.pending.take().is_none() {
            return;
        }
        loader.cancel(PAGE_ID);
        for (id, _) in self.arriving.take().map_or(Vec::new(), |a| a.flying) {
            loader.cancel(id);
        }
        loader.forget();
        loader.top_level(&self.url);
        // `open` moved the page's source to the history: take it back.
        if self.html.is_empty()
            && self.history.last().is_some_and(|v| v.url == self.url)
            && let Some(v) = self.history.pop()
        {
            self.html = v.html;
        }
        self.message.clear();
    }

    /// Asks for the site's picture, or takes it when it comes; `true` then.
    fn fetch_icon(&mut self, loader: &mut dyn Loader) -> bool {
        let (site, result) = if let Some(site) = self.icon.take() {
            match loader.poll_fetch(ICON_ID) {
                Some(result) => (site, result),
                None => {
                    self.icon = Some(site);
                    return false;
                }
            }
        } else {
            let Some(site) = origin(&self.url).filter(|_| {
                self.tabbed && self.url.starts_with("http") && !self.security.is_empty()
            }) else {
                return false;
            };
            if self.places.borrow().icon_of(&site).is_some() {
                return false;
            }
            let named = self
                .dom
                .descendants(Document::ROOT)
                .into_iter()
                .find_map(|id| {
                    let e = self.dom.element(id)?;
                    let rel = e.attr("rel")?.to_ascii_lowercase();
                    (e.tag == "link" && rel.split_whitespace().any(|r| r == "icon"))
                        .then(|| e.attr("href"))?
                });
            let address = match named.map(|href| resolve_href(&self.link_base(), href)) {
                Some(Target::Network(address)) => address,
                _ => format!("{}/favicon.ico", site.trim_end_matches('/')),
            };
            match loader.start_fetch(ICON_ID, &address) {
                Some(result) => (site, result),
                None => {
                    self.icon = Some(site);
                    return false;
                }
            }
        };
        let image = result
            .ok()
            .filter(|f| f.status < 400 && f.body.len() <= MAX_IMAGE_BYTES)
            .and_then(|f| decode_icon(&f.body));
        self.places.borrow_mut().keep_icon(site, image);
        true
    }

    /// `history.pushState`: the address changes without a load, and only
    /// within the same origin so a page cannot pose as another.
    fn push_url(&mut self, pushed: &str) {
        if let Target::Network(url) = resolve_href(&self.url, pushed)
            && url.split('/').take(3).eq(self.url.split('/').take(3))
        {
            self.url = url;
        }
    }

    /// Sends a user event on a form control to the page. `true` when the page
    /// took it over (`preventDefault` or a navigation of its own).
    fn page_event(
        &mut self,
        f: usize,
        c: usize,
        event: &str,
        key: &str,
        loader: &mut dyn Loader,
    ) -> bool {
        self.control_node(f, c)
            .is_some_and(|node| self.node_event(node, event, key, loader))
    }

    /// Fires `event` on a node of the live page; `true` if the default action
    /// must not happen.
    fn node_event(
        &mut self,
        node: NodeId,
        event: &str,
        key: &str,
        loader: &mut dyn Loader,
    ) -> bool {
        if node.0 >= self.dom.len() {
            return false;
        }
        self.page_input(Input::Event(node, event, key), loader)
    }

    /// The user scrolled the box of `node`.
    pub fn scroll_box(&mut self, node: NodeId, to: (i32, i32), loader: &mut dyn Loader) {
        self.boxes.insert(node.0, to);
        self.paints += 1;
        self.page_input(Input::Boxes(&self.boxes.clone(), node), loader);
    }

    fn page_input(&mut self, input: Input<'_>, loader: &mut dyn Loader) -> bool {
        let Some(engine) = self.js.as_mut() else {
            return false;
        };
        let before = self.dom.version();
        let fired = scripts::fire(engine, &mut self.dom, input, &self.url, loader);
        self.carry_out(fired.asked, &fired.errors, before, true, loader) || fired.prevented
    }

    /// The front end's window moved over the page or changed its size.
    pub fn set_view(&mut self, view: View, loader: &mut dyn Loader) {
        let resized = (view.width, view.height) != (self.view.width, self.view.height);
        if resized || view.scroll != self.view.scroll {
            self.view = view;
            self.page_input(Input::View(view, resized), loader);
        }
    }

    /// Does what scripts asked for; `before` is the version of the document
    /// they found. `true` if the page went elsewhere, which `push` keeps in
    /// the history.
    fn carry_out(
        &mut self,
        asked: Asked,
        errors: &[String],
        before: u64,
        push: bool,
        loader: &mut dyn Loader,
    ) -> bool {
        if let Some(error) = errors.first() {
            let line: String = error.chars().take(120).collect();
            self.message = format!("script: {line}");
        }
        if let Some(pushed) = &asked.pushed {
            self.push_url(pushed);
        }
        self.scroll_page(asked.scroll);
        if let Some(boxes) = asked.boxes {
            self.boxes = boxes;
            self.paints += 1;
        }
        if self.js.as_mut().is_some_and(page_dom::take_drawn) {
            self.paints += 1;
        }
        if self.js.as_mut().is_some_and(crate::media::take_resized) {
            self.render();
        }
        if let Some(target) = &asked.navigate {
            let next = resolve_href(&self.link_base(), target);
            if matches!(next, Target::Network(_) | Target::File(_)) {
                self.open(next, loader, push);
                return true;
            }
        }
        if self.dom.version() != before {
            self.refresh(loader);
        }
        let Some((f, c)) = asked.submit.and_then(|node| self.form_of(node)) else {
            return false;
        };
        let loads = self.loads;
        self.send_form(f, c, loader);
        self.loads != loads
    }

    /// One typed character (`None` is Backspace), as the page sees it:
    /// keydown, the edit, input, keyup.
    fn edit_key(&mut self, f: usize, c: usize, ch: Option<char>, loader: &mut dyn Loader) {
        let Some(node) = self.control_node(f, c) else {
            return;
        };
        let loads = self.loads;
        let name = ch.map_or_else(|| String::from("Backspace"), String::from);
        let prevented = self.node_event(node, "keydown", &name, loader);
        if let Some(edit) = &mut self.editing
            && !prevented
        {
            match ch {
                Some(ch) => edit.value.push(ch),
                None => {
                    edit.value.pop();
                }
            }
            let value = edit.value.clone();
            self.write_value(node, value);
            let typed = ch.map_or_else(String::new, String::from);
            self.node_event(node, "input", &typed, loader);
        }
        if self.loads == loads {
            self.node_event(node, "keyup", &name, loader);
        }
        // A handler may have rewritten the value.
        if let Some(edit) = &mut self.editing
            && self.js.is_some()
            && let Some(control) = self
                .forms
                .get(edit.form)
                .and_then(|x| x.controls.get(edit.control))
        {
            edit.value.clone_from(&control.value);
        }
    }

    /// Leaves `value` in a control, also for the page's scripts.
    fn write_value(&mut self, node: NodeId, value: String) {
        if let Some((f, c)) = self.control_at(node) {
            let control = &mut self.forms[f].controls[c];
            control.value = value;
            control.write(&mut self.dom);
        }
    }

    /// Ends the page's scripts, and with them its fetches and sockets: before
    /// another page, or when its window closes.
    pub fn leave(&mut self, loader: &mut dyn Loader) {
        self.deferred = None;
        loader.scope(self.tab);
        self.stop(loader);
        if self.icon.take().is_some() {
            loader.cancel(ICON_ID);
        }
        if let Some(mut js) = self.js.take() {
            scripts::leave(&mut js, loader);
        }
    }

    /// One turn of the page's event loop while nothing is typed or clicked:
    /// WebSocket messages and due timers. Sleep at most `Tick::next`
    /// milliseconds (and until a socket is readable) before the next call.
    pub fn tick(&mut self, loader: &mut dyn Loader) -> Tick {
        // Front ends with several windows share one loader.
        loader.scope(self.tab);
        let done = Tick {
            redrawn: true,
            next: Some(0),
        };
        if let Some(url) = self.pending.take() {
            let mut arriving = match self.arriving.take() {
                Some(arriving) => arriving,
                None => {
                    let Some(page) = loader.poll_fetch(PAGE_ID) else {
                        self.pending = Some(url);
                        return Tick::default();
                    };
                    let mut queue = match &page {
                        Ok(f) if f.content_type.to_ascii_lowercase().contains("html") => {
                            self.ahead_of(&f.url, &f.body)
                        }
                        _ => Vec::new(),
                    };
                    queue.reverse();
                    Arriving {
                        page,
                        queue,
                        flying: Vec::new(),
                        next_id: AHEAD_ID,
                    }
                }
            };
            if !self.gather(&mut arriving, loader) {
                self.pending = Some(url);
                self.arriving = Some(arriving);
                return Tick::default();
            }
            self.arrive(url, arriving.page, loader, 0);
            loader.forget();
            self.paints += 1;
            return done;
        }
        if let Some(deferred) = &mut self.deferred {
            if !core::mem::replace(&mut deferred.drawn, true) {
                return done;
            }
            let hops = deferred.hops;
            self.deferred = None;
            let url = self.url.clone();
            let (html, security) = (self.html.clone(), self.security.clone());
            let dom = core::mem::take(&mut self.dom);
            loader.top_level(&url);
            self.run_scripts(url, html, security, dom, loader, hops, false);
            self.generation += 1;
            return done;
        }
        if self.fetch_icon(loader) {
            self.paints += 1;
            return done;
        }
        let Some(engine) = self.js.as_mut() else {
            return Tick::default();
        };
        let now = loader.now_ms();
        let (before, generation) = (self.dom.version(), self.generation);
        let paints = self.paints;
        let turn = scripts::poll_page(engine, &mut self.dom, &self.url, loader, now);
        let left = self.carry_out(turn.asked, &turn.errors, before, false, loader);
        Tick {
            redrawn: generation != self.generation
                || paints != self.paints
                || self.scroll_to.is_some(),
            next: if left { Some(0) } else { turn.next },
        }
    }

    /// Runs JavaScript in the page, for tests and tools.
    pub fn evaluate(&mut self, source: &str) -> String {
        match self.js.as_mut() {
            Some(engine) => scripts::evaluate(engine, &mut self.dom, source),
            None => String::from("no scripts here"),
        }
    }

    /// A click on any other element; only the page's scripts care.
    pub fn click_node(&mut self, node: NodeId, loader: &mut dyn Loader) {
        self.node_event(node, "click", "", loader);
    }

    /// A click on a link: the page hears it first and may cancel it.
    pub fn click_link(&mut self, node: Option<NodeId>, href: &str, loader: &mut dyn Loader) {
        let target = resolve_href(&self.link_base(), href);
        // Controls are drawn as links; `activate` fires their click.
        if !matches!(target, Target::Control(..))
            && let Some(node) = node
            && self.node_event(node, "click", "", loader)
        {
            return;
        }
        if let Some(name) = href.strip_prefix('#') {
            return self.show_anchor(name);
        }
        let blank = node.and_then(|n| self.dom.element(n)?.attr("target")) == Some("_blank");
        if self.tabbed
            && blank
            && let Some(address) = self.link_address(href)
        {
            self.new_tab = Some(address);
            return;
        }
        self.open_link(target, href, loader);
    }

    /// The address a link of this page leads to, if it can be opened apart.
    pub(crate) fn link_address(&self, href: &str) -> Option<String> {
        match resolve_href(&self.link_base(), href) {
            Target::Network(s) | Target::Internal(s) | Target::File(s) => Some(s),
            _ => None,
        }
    }

    /// Activates form control `c` of form `f`.
    fn activate(&mut self, f: usize, c: usize, loader: &mut dyn Loader) {
        let Some(node) = self.control_node(f, c) else {
            return;
        };
        if self.node_event(node, "click", "", loader) {
            return;
        }
        // The page's scripts may have moved it.
        let Some((f, c)) = self.control_at(node) else {
            return;
        };
        let control = &mut self.forms[f].controls[c];
        match &control.kind {
            Kind::Text | Kind::Password | Kind::TextArea => {
                self.editing = Some(Editing {
                    form: f,
                    control: c,
                    value: control.value.clone(),
                });
                self.node_event(node, "focus", "", loader);
            }
            // A live page toggles them itself, before its handlers run.
            Kind::Checkbox | Kind::Radio if self.js.is_some() => {}
            Kind::Checkbox => {
                control.checked = !control.checked;
                control.write(&mut self.dom);
                self.render();
            }
            Kind::Radio => {
                self.forms[f].select_radio(c);
                for control in &self.forms[f].controls {
                    if control.kind == Kind::Radio {
                        control.write(&mut self.dom);
                    }
                }
                self.render();
            }
            Kind::Select(options) => {
                if !options.is_empty() {
                    let i = options
                        .iter()
                        .position(|(v, _)| *v == control.value)
                        .map_or(0, |i| (i + 1) % options.len());
                    let value = options[i].0.clone();
                    self.write_value(node, value);
                    self.render();
                    let loads = self.loads;
                    self.node_event(node, "input", "", loader);
                    if self.loads == loads {
                        self.node_event(node, "change", "", loader);
                    }
                }
            }
            Kind::Submit => self.submit(f, Some(c), loader),
            Kind::Hidden | Kind::Button => {}
        }
    }

    /// Submits form `f` (GET query or POST body) unless the page stops it.
    pub fn submit(&mut self, f: usize, submitter: Option<usize>, loader: &mut dyn Loader) {
        let Some(form) = self.forms.get(f).map(|form| form.node) else {
            return;
        };
        let from = submitter.and_then(|c| self.control_node(f, c));
        if form == Document::ROOT || self.node_event(from.unwrap_or(form), "submit", "", loader) {
            return;
        }
        if let Some((f, c)) = self.form_of(from.unwrap_or(form)) {
            self.send_form(f, c, loader);
        }
    }

    fn send_form(&mut self, f: usize, submitter: Option<usize>, loader: &mut dyn Loader) {
        let Some(form) = self.forms.get(f).filter(|f| f.node != Document::ROOT) else {
            return;
        };
        let data = url::form_data(&form.data(submitter));
        let base = self.link_base();
        let action = if form.action.trim().is_empty() {
            base.clone()
        } else {
            form.action.clone()
        };
        if action.starts_with("iron://") {
            let page = action.split('?').next().unwrap_or(&action).to_string();
            return self.open(Target::Internal(format!("{page}?{data}")), loader, true);
        }
        let target = resolve_href(&base, &action);
        let Target::Network(mut url) = target else {
            self.message = format!("Formulario con destino no soportado: {action}");
            return;
        };
        if form.post {
            let post = Post {
                method: String::from("POST"),
                content_type: String::from("application/x-www-form-urlencoded"),
                body: data.into_bytes(),
                headers: Vec::new(),
            };
            self.stop(loader);
            self.history.push(Visited {
                url: self.url.clone(),
                html: core::mem::take(&mut self.html),
                security: self.security.clone(),
                scroll: self.scroll,
                top: self.view.scroll,
            });
            self.message.clear();
            self.navigate(Target::Network(url), Some(post), loader, 0);
        } else {
            if let Some(i) = url.find('?') {
                url.truncate(i);
            }
            if let Some(i) = url.find('#') {
                url.truncate(i);
            }
            url.push('?');
            url.push_str(&data);
            self.open(Target::Network(url), loader, true);
        }
    }

    fn scroll_to_focus(&mut self) {
        if let Some(link) = self.focus.and_then(|i| self.page().links.get(i)) {
            let body = self.body_rows();
            if link.row < self.scroll {
                self.scroll = link.row;
            } else if link.row >= self.scroll + body {
                self.scroll = link.row + 1 - body;
            }
        }
    }

    fn max_scroll(&self) -> usize {
        self.page().rows.len().saturating_sub(self.body_rows())
    }

    fn go_back(&mut self, loader: &mut dyn Loader) {
        match self.history.pop() {
            Some(v) => {
                let left = Visited {
                    url: self.url.clone(),
                    html: core::mem::take(&mut self.html),
                    security: self.security.clone(),
                    scroll: self.scroll,
                    top: self.view.scroll,
                };
                self.ahead.push(left);
                self.message.clear();
                self.show(v.url, v.html, v.security, loader, 3);
                self.scroll = v.scroll.min(self.max_scroll());
                self.scroll_page(Some(v.top));
            }
            None => self.message = String::from("No hay páginas anteriores."),
        }
    }

    /// Handles one key. Returns `false` when the user quits.
    pub fn handle(&mut self, key: Key, loader: &mut dyn Loader) -> bool {
        if let Some(edit) = &mut self.editing {
            let (f, c) = (edit.form, edit.control);
            match key {
                Key::Enter | Key::Tab => {
                    let value = core::mem::take(&mut edit.value);
                    self.editing = None;
                    let Some(node) = self.control_node(f, c) else {
                        return true;
                    };
                    self.write_value(node, value);
                    self.render();
                    let loads = self.loads;
                    let name = if key == Key::Enter { "Enter" } else { "Tab" };
                    let prevented = self.node_event(node, "keydown", name, loader);
                    let after = [
                        (!prevented, "change", ""),
                        (true, "keyup", name),
                        (key == Key::Tab, "blur", ""),
                    ];
                    for (_, event, key) in after.into_iter().filter(|(happens, ..)| *happens) {
                        if self.loads == loads {
                            self.node_event(node, event, key, loader);
                        }
                    }
                    if !prevented
                        && self.loads == loads
                        && key == Key::Enter
                        && let Some((f, c)) = self.control_at(node)
                        && self.forms[f].controls[c].kind != Kind::TextArea
                    {
                        let button = self.forms[f].default_button();
                        self.submit(f, button, loader);
                    }
                }
                Key::Escape | Key::Interrupt => {
                    self.editing = None;
                    self.page_event(f, c, "blur", "", loader);
                }
                Key::Backspace => self.edit_key(f, c, None, loader),
                Key::Char(ch) if edit.value.chars().count() < 2000 => {
                    self.edit_key(f, c, Some(ch), loader)
                }
                _ => {}
            }
            return true;
        }
        if let Some(input) = &mut self.input {
            match key {
                Key::Enter => {
                    let typed = core::mem::take(input);
                    self.input = None;
                    self.open(classify_input(&typed), loader, true);
                }
                Key::Escape | Key::Interrupt => self.input = None,
                Key::Backspace => {
                    input.pop();
                }
                Key::Char(c) if input.chars().count() < 500 => input.push(c),
                _ => {}
            }
            return true;
        }
        let links = self.page().links.len();
        match key {
            Key::Char('q') | Key::Interrupt => return false,
            Key::Char('j') | Key::Down => self.scroll = (self.scroll + 1).min(self.max_scroll()),
            Key::Char('k') | Key::Up => self.scroll = self.scroll.saturating_sub(1),
            Key::Char(' ') | Key::PageDown => {
                self.scroll =
                    (self.scroll + self.body_rows().saturating_sub(1)).min(self.max_scroll())
            }
            Key::Char('u') | Key::PageUp => {
                self.scroll = self
                    .scroll
                    .saturating_sub(self.body_rows().saturating_sub(1))
            }
            Key::Home => self.scroll = 0,
            Key::End => self.scroll = self.max_scroll(),
            Key::Tab if links > 0 => {
                self.focus = Some(self.focus.map_or(0, |f| (f + 1) % links));
                self.scroll_to_focus();
            }
            Key::BackTab if links > 0 => {
                self.focus = Some(self.focus.map_or(links - 1, |f| (f + links - 1) % links));
                self.scroll_to_focus();
            }
            Key::Enter => {
                if let Some(link) = self.focus.and_then(|i| self.page().links.get(i)) {
                    let (node, href) = (link.node, link.href.clone());
                    self.click_link(Some(node), &href, loader);
                }
            }
            Key::Char('g') | Key::Char('/') => self.input = Some(String::new()),
            Key::Char('b') | Key::Backspace => self.go_back(loader),
            Key::Char('r') => {
                let (url, scroll) = (self.url.clone(), self.scroll);
                self.navigate(classify_input(&url), None, loader, 0);
                self.scroll = scroll.min(self.max_scroll());
            }
            Key::Char('h') => self.open(Target::Internal(String::from(HOME)), loader, true),
            _ => {}
        }
        true
    }

    /// The link or control under focus, if any (href).
    pub fn focused_href(&self) -> Option<&str> {
        self.focus
            .and_then(|i| self.page().links.get(i))
            .map(|l| l.href.as_str())
    }

    /// Full-screen ANSI drawing of the current state (monochrome).
    pub fn screen(&self) -> String {
        const INVERSE: &str = "\x1b[0;30;47m";
        const RESET: &str = "\x1b[0m";
        let mut out = String::with_capacity(self.cols * self.rows * 2);
        let pad = |s: &str, width: usize| -> String {
            let mut t: String = s.chars().take(width).collect();
            let len = t.chars().count();
            for _ in len..width {
                t.push(' ');
            }
            t
        };
        // Header: logo word and address.
        out.push_str("\x1b[1;1H");
        out.push_str(INVERSE);
        let title = if self.page().title.is_empty() {
            String::new()
        } else {
            format!(" — {}", self.page().title)
        };
        out.push_str(&pad(&format!(" IRON │ {}{}", self.url, title), self.cols));
        out.push_str(RESET);
        // Page body.
        for screen_row in 0..self.body_rows() {
            out.push_str(&format!("\x1b[{};1H", screen_row + 2));
            let mut current = String::from(RESET);
            out.push_str(RESET);
            let row = self.page().rows.get(self.scroll + screen_row);
            for col in 0..self.cols {
                let cell = row.and_then(|r| r.get(col)).copied().unwrap_or(Cell::BLANK);
                let wanted = match cell.link {
                    Some(i) if Some(i) == self.focus => String::from(INVERSE),
                    Some(_) => String::from("\x1b[0;1;4m"),
                    None if cell.bold && cell.underline => String::from("\x1b[0;1;4m"),
                    None if cell.bold => String::from("\x1b[0;1m"),
                    None if cell.underline => String::from("\x1b[0;4m"),
                    None => String::from(RESET),
                };
                if wanted != current {
                    out.push_str(&wanted);
                    current = wanted;
                }
                out.push(cell.ch);
            }
            out.push_str(RESET);
        }
        // Status bar.
        out.push_str(&format!("\x1b[{};1H", self.rows));
        out.push_str(INVERSE);
        let status = if let Some(edit) = &self.editing {
            let shown: String =
                if self.forms[edit.form].controls[edit.control].kind == Kind::Password {
                    edit.value.chars().map(|_| '*').collect()
                } else {
                    edit.value.clone()
                };
            format!(" Escribe: {shown}_   (Enter enviar · Tab aceptar · Esc cancelar)")
        } else if let Some(input) = &self.input {
            format!(" Ir a / buscar: {input}_")
        } else if !self.message.is_empty() {
            format!(" {}", self.message)
        } else if let Some(href) = self.focused_href() {
            match forms::parse_ref(href) {
                Some(_) => String::from(" Enter: usar el campo o botón del formulario"),
                None => format!(" → {}", resolve_href_display(&self.link_base(), href)),
            }
        } else {
            let total = self.page().rows.len().max(1);
            let last = (self.scroll + self.body_rows()).min(total);
            format!(
                " g ir  Tab enlace  Enter abrir  b atrás  j/k Espacio mover  q salir   {}-{}/{}",
                self.scroll + 1,
                last,
                total
            )
        };
        out.push_str(&pad(&status, self.cols));
        out.push_str(RESET);
        out
    }
}

fn resolve_href_display(base: &str, href: &str) -> String {
    match resolve_href(base, href) {
        Target::Network(u) | Target::Internal(u) | Target::Unsupported(u) => u,
        Target::File(p) => format!("file://{p}"),
        _ => String::from(href),
    }
}

/// The cache key of `resource` as used by `page`: one site cannot tell what
/// another has already loaded.
pub(crate) fn origin(url: &str) -> Option<String> {
    Url::parse(url).map(|u| u.origin())
}

fn partitioned(page: &str, resource: &str) -> String {
    let site = Url::parse(page).map_or_else(String::new, |u| u.origin());
    format!("{site} {resource}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;

    #[test]
    fn an_icon_bitmap_is_read_and_a_short_one_refused() {
        // 2x1 at 24 bits: blue, red; the mask hides the second.
        let mut dib = Vec::new();
        for v in [40u32, 2, 2] {
            dib.extend(v.to_le_bytes());
        }
        dib.extend([1, 0, 24, 0]);
        dib.resize(40, 0);
        dib.extend([255, 0, 0, 0, 0, 255, 0, 0]);
        dib.extend([0x40, 0, 0, 0]);
        let image = decode_dib(&dib).unwrap();
        assert_eq!(image.rgba, [0, 0, 255, 255, 255, 0, 0, 0]);
        assert!(decode_dib(&dib[..46]).is_none());
        dib[4] = 0;
        dib[5] = 8;
        assert!(decode_dib(&dib).is_none());
    }

    struct Files(BTreeMap<String, Vec<u8>>);

    impl Loader for Files {
        fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
            self.0
                .get(path)
                .cloned()
                .ok_or_else(|| String::from("No such file or directory"))
        }
    }

    fn files() -> Files {
        let mut m = BTreeMap::new();
        m.insert(
            String::from("/www/a.html"),
            Vec::from(&b"<title>A</title><p>Pagina A <a href='sub/b.html'>ir a B</a> <a href='#x'>ancla</a></p>"[..]),
        );
        m.insert(
            String::from("/www/sub/b.html"),
            Vec::from(&b"<p>Pagina B <a href='../a.html'>volver</a></p>"[..]),
        );
        m.insert(
            String::from("/etc/hostname"),
            Vec::from(&b"iron <host>\n"[..]),
        );
        Files(m)
    }

    #[test]
    fn applies_external_stylesheets_in_order() {
        let mut f = files();
        let page = "<link rel=stylesheet href='css/a.css'>\
                    <link rel='alternate stylesheet' href='css/b.css'>\
                    <link rel=stylesheet media=print href='css/c.css'>\
                    <link rel=stylesheet href='css/missing.css'>\
                    <p class=hidden>oculto</p><p>visible</p>";
        f.0.insert(String::from("/www/s.html"), Vec::from(page.as_bytes()));
        f.0.insert(
            String::from("/www/css/a.css"),
            Vec::from(&b".hidden { display: none }"[..]),
        );
        f.0.insert(
            String::from("/www/css/b.css"),
            Vec::from(&b"p { display: none }"[..]),
        );
        f.0.insert(
            String::from("/www/css/c.css"),
            Vec::from(&b"p { display: none }"[..]),
        );
        let b = Browser::new(60, 10, "/www/s.html", &mut f);
        let css = iron_css::collect_author_css(&b.presented());
        // Each sheet ends in a mark for the CSS parser; the replaced ones are empty.
        assert_eq!(css.replace('\u{1}', "").trim(), ".hidden { display: none }");
        let text: String = b
            .page()
            .rows
            .iter()
            .flat_map(|r| r.iter().map(|c| c.ch))
            .collect();
        assert!(
            text.contains("visible") && !text.contains("oculto"),
            "{text}"
        );
    }

    fn base64(data: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = (c[0] as u32) << 16
                | (*c.get(1).unwrap_or(&0) as u32) << 8
                | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= c.len() {
                    out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    #[test]
    fn large_images_do_not_starve_backgrounds() {
        let large = "data:image/svg+xml,<svg viewBox='0 0 2048 2048'/>";
        let mut f = files();
        let page = format!(
            "<style>p{{background-image:url(a.png)}}</style><p>{}</p>",
            format!("<img src=\"{large}\">").repeat(5)
        );
        f.0.insert(String::from("/www/b.html"), page.into_bytes());
        let png = include_bytes!("../../iron-image/fixtures/rgb.png");
        f.0.insert(String::from("/www/a.png"), png.to_vec());
        let b = Browser::with_images(60, 10, "/www/b.html", &mut f, true);
        assert!(b.background("a.png").is_some());
        // The same picture, named by its whole address.
        assert!(b.background("file:///www/a.png").is_some());
    }

    #[test]
    fn loads_images_from_files_and_data_urls() {
        let png = include_bytes!("../../iron-image/fixtures/rgb.png");
        let gif = include_bytes!("../../iron-image/fixtures/stripes.gif");
        let mut f = files();
        let page = format!(
            "<p><img src='img/a.png' alt='uno'> <img src='data:image/gif;base64,{}' alt='dos'> \
             <img src='img/missing.png' alt='tres'></p>",
            base64(gif)
        );
        f.0.insert(String::from("/www/i.html"), page.into_bytes());
        f.0.insert(String::from("/www/img/a.png"), png.to_vec());
        // Text front ends do not load images.
        let b = Browser::new(60, 10, "/www/i.html", &mut f);
        assert!(b.images.is_empty());
        let b = Browser::with_images(60, 10, "/www/i.html", &mut f, true);
        let sizes: Vec<(usize, usize)> = b.images.iter().map(|(_, i)| i.natural()).collect();
        assert_eq!(sizes, [(10, 7), (40, 30)]);
        // Loaded images are pictures; the missing one keeps its alt text.
        let text: String = b
            .page()
            .rows
            .iter()
            .flat_map(|r| r.iter().map(|c| c.ch))
            .collect();
        assert!(
            text.contains("tres")
                && !text.contains("[tres]")
                && !text.contains("[uno]")
                && !text.contains("[dos]"),
            "{text}"
        );
    }

    #[test]
    fn image_addresses_open_as_image_documents() {
        const PNG: &[u8] = include_bytes!("../../iron-image/fixtures/rgb.png");
        const SVG: &[u8] = b"<svg width='8' height='4'><rect width='8' height='4'/></svg>";
        struct Pics(usize);
        impl Loader for Pics {
            fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
                match path {
                    "/fotos/a.png" => Ok(PNG.to_vec()),
                    "/fotos/notas.txt" => Ok(b"Apuntes: <svg> sin cerrar".to_vec()),
                    _ => Err(String::from("No such file or directory")),
                }
            }
            fn list(&mut self, path: &str) -> Option<Vec<DirEntry>> {
                (path.trim_end_matches('/') == "/fotos").then(|| {
                    ["notas.txt", "a.png", "viejas"]
                        .iter()
                        .map(|n| DirEntry {
                            name: String::from(*n),
                            dir: *n == "viejas",
                        })
                        .collect()
                })
            }
            fn fetch(&mut self, url: &str, _post: Option<&Post>) -> Result<Fetched, String> {
                self.0 += 1;
                let (ct, body) = if url.ends_with(".svg") {
                    ("image/svg+xml", SVG)
                } else {
                    ("image/png", PNG)
                };
                Ok(Fetched {
                    url: url.to_string(),
                    status: 200,
                    content_type: String::from(ct),
                    body: body.to_vec(),
                    security: String::new(),
                    headers: Vec::new(),
                })
            }
        }
        let mut l = Pics(0);
        for (start, size) in [
            ("/fotos/a.png", (10, 7)),
            ("https://img.example/b.png", (10, 7)),
            ("https://img.example/c.svg", (8, 4)),
        ] {
            let b = Browser::with_images(60, 10, start, &mut l, true);
            assert_eq!(b.images.len(), 1, "{start}");
            let img = &b.images[0].1;
            assert_eq!(img.natural(), size, "{start}");
            let dims = format!("{}×{}", size.0, size.1);
            assert!(b.page().title.contains(&dims), "{}", b.page().title);
        }
        // Each network image was downloaded once, not again for the <img>.
        assert_eq!(l.0, 2);
        // A folder is an index with thumbnails of its images.
        let b = Browser::with_images(60, 20, "/fotos/", &mut l, true);
        assert_eq!(b.page().title, "Índice de /fotos/");
        let hrefs: Vec<&str> = b.page().links.iter().map(|l| l.href.as_str()).collect();
        assert!(
            hrefs.contains(&"/fotos/a.png") && hrefs.contains(&"/fotos/notas.txt"),
            "{hrefs:?}"
        );
        assert!(hrefs.contains(&"/"), "{hrefs:?}"); // parent folder
        assert_eq!(b.images.len(), 1);
        // Without a trailing slash, a folder opens the same way.
        let b = Browser::with_images(60, 20, "/fotos", &mut l, true);
        assert_eq!(b.page().title, "Índice de /fotos/");
        // A text file is still text, even if it mentions <svg>.
        let b = Browser::with_images(60, 10, "/fotos/notas.txt", &mut l, true);
        assert!(b.images.is_empty());
        assert!(b.page().plain().contains("Apuntes"));
    }

    #[test]
    fn inline_svg_is_drawn_as_an_image() {
        let mut f = files();
        let page = "<p>logo: <svg width=40 height=20 viewBox='0 0 4 2'>\
                    <linearGradient id=g><stop stop-color='#f00'/></linearGradient>\
                    <rect width=4 height=2 fill='url(#g)'/></svg> fin</p>";
        f.0.insert(String::from("/www/v.html"), Vec::from(page.as_bytes()));
        let b = Browser::with_images(60, 10, "/www/v.html", &mut f, true);
        assert_eq!(b.images.len(), 1);
        let img = &b.images[0].1;
        // viewBox and linearGradient keep their capitals.
        assert_eq!(img.natural(), (40, 20));
        assert_eq!(img.get(20, 10), [255, 0, 0, 255]);
        let dom = b.presented();
        assert_eq!(dom.element(b.images[0].0).unwrap().tag, "svg");
    }

    #[test]
    fn a_shape_used_from_another_file_is_drawn() {
        let mut f = files();
        let page = "<svg width=4 height=2 viewBox='0 0 4 2'><use href='i.svg#r'></use></svg>";
        let icons = "<?xml version='1.0'?><svg xmlns='http://www.w3.org/2000/svg'>\
                     <svg id='r' viewBox='0 0 8 4'><rect width='8' height='4' fill='#f00'/></svg></svg>";
        f.0.insert(String::from("/www/u.html"), Vec::from(page.as_bytes()));
        f.0.insert(String::from("/www/i.svg"), Vec::from(icons.as_bytes()));
        let b = Browser::with_images(60, 10, "/www/u.html", &mut f, true);
        assert_eq!(b.images[0].1.get(2, 1), [255, 0, 0, 255]);
    }

    #[test]
    fn inline_icons_do_not_run_out_like_downloads() {
        let mut f = files();
        let icon = |w| format!("<svg width={w} height=8><rect width=8 height=8 /></svg>");
        // More drawings than the limit on downloads, and then a repeat.
        let mut page: String = (1..=70).map(icon).collect();
        page.push_str(&icon(1));
        f.0.insert(String::from("/www/i.html"), page.into_bytes());
        let b = Browser::with_images(60, 10, "/www/i.html", &mut f, true);
        assert_eq!(b.images.len(), 71);
        assert!(Rc::ptr_eq(&b.images[0].1, &b.images[70].1));
    }

    fn keys(b: &mut Browser, l: &mut Files, keys: &[Key]) {
        for &k in keys {
            assert!(b.handle(k, l));
        }
    }

    #[test]
    fn decodes_keys() {
        let mut d = KeyDecoder::new();
        let mut out = Vec::new();
        for &byte in b"a\r\t\x1b[A\x1b[B\x1b[Z\x1b[5~\x1b\x1b\x7f\x03\xc3\xb1" {
            if let Some(k) = d.feed(byte) {
                out.push(k);
            }
        }
        assert_eq!(
            out,
            [
                Key::Char('a'),
                Key::Enter,
                Key::Tab,
                Key::Up,
                Key::Down,
                Key::BackTab,
                Key::PageUp,
                Key::Escape,
                Key::Backspace,
                Key::Interrupt,
                Key::Char('ñ'),
            ]
        );
    }

    #[test]
    fn classifies_addresses_and_resolves_links() {
        assert_eq!(
            classify_input("google.com"),
            Target::Network("https://google.com/".into())
        );
        assert_eq!(
            search_url("!g pan"),
            "https://www.google.com/search?hl=es&q=pan"
        );
        assert_eq!(
            resolve_href("https://a.org/x/y.html", "../z?q=1#f"),
            Target::Network("https://a.org/z?q=1#f".into())
        );
        assert_eq!(
            resolve_href("https://a.org/", "javascript:void(0)"),
            Target::Unsupported("javascript:void(0)".into())
        );
        assert_eq!(
            resolve_href("https://a.org/", "file:///etc/passwd"),
            Target::Unsupported("file:///etc/passwd".into())
        );
        assert_eq!(
            resolve_href("https://a.org/", "iron-form:2:3"),
            Target::Control(2, 3)
        );
        assert_eq!(
            classify_input("https://www.google.com/"),
            Target::Network("https://www.google.com/".into())
        );
        assert_eq!(
            classify_input("recetas de pan"),
            Target::Search("recetas de pan".into())
        );
        assert_eq!(
            classify_input("/tmp/../etc/./x.html"),
            Target::File("/etc/x.html".into())
        );
        assert_eq!(
            classify_input("iron://ayuda"),
            Target::Internal("iron://ayuda".into())
        );
        assert_eq!(classify_input(""), Target::Internal(HOME.into()));
        assert_eq!(
            resolve_href("file:///www/sub/b.html", "../a.html"),
            Target::File("/www/a.html".into())
        );
        assert_eq!(
            resolve_href("file:///www/a.html", "sub/b.html#top"),
            Target::File("/www/sub/b.html".into())
        );
        assert_eq!(resolve_href("file:///www/a.html", "#x"), Target::Fragment);
        assert_eq!(
            resolve_href("iron://inicio", "http://x.org"),
            Target::Network("http://x.org/".into())
        );
    }

    #[test]
    fn home_page_has_logo_and_links() {
        let mut l = files();
        let b = Browser::new(80, 25, HOME, &mut l);
        assert_eq!(b.url, HOME);
        let text = b.page().plain();
        assert!(text.contains('█'));
        assert!(text.contains("IRON Browser"));
        assert!(
            b.page()
                .links
                .iter()
                .any(|l| l.href == "iron://ajustes#accesos")
        );
        let screen = b.screen();
        assert!(screen.contains(" IRON │ iron://inicio — Inicio"));
        assert!(screen.contains("q salir"));
    }

    #[test]
    fn navigates_links_history_and_files() {
        let mut l = files();
        let mut b = Browser::new(80, 25, "/www/a.html", &mut l);
        assert_eq!(b.url, "file:///www/a.html");
        assert_eq!(b.page().title, "A");
        keys(&mut b, &mut l, &[Key::Tab, Key::Enter]);
        assert_eq!(b.url, "file:///www/sub/b.html");
        assert!(b.page().plain().contains("Pagina B"));
        keys(&mut b, &mut l, &[Key::Tab, Key::Enter]);
        assert_eq!(b.url, "file:///www/a.html");
        keys(&mut b, &mut l, &[Key::Char('b')]);
        assert_eq!(b.url, "file:///www/sub/b.html");
        keys(&mut b, &mut l, &[Key::Char('b'), Key::Char('b')]);
        assert_eq!(b.url, "file:///www/a.html");
        assert_eq!(b.message, "No hay páginas anteriores.");
        // Plain-text files are shown verbatim, escaped.
        let typed: Vec<Key> = "g/etc/hostname"
            .chars()
            .map(Key::Char)
            .chain([Key::Enter])
            .collect();
        keys(&mut b, &mut l, &typed);
        assert!(b.page().plain().contains("iron <host>"));
        // Missing files give an error page.
        let typed: Vec<Key> = "g/nada.html"
            .chars()
            .map(Key::Char)
            .chain([Key::Enter])
            .collect();
        keys(&mut b, &mut l, &typed);
        assert!(b.page().plain().contains("No such file or directory"));
    }

    #[test]
    fn without_network_searches_and_sites_are_reported_honestly() {
        let mut l = files();
        let mut b = Browser::new(80, 25, HOME, &mut l);
        let typed: Vec<Key> = "gpan de masa madre"
            .chars()
            .map(Key::Char)
            .chain([Key::Enter])
            .collect();
        keys(&mut b, &mut l, &typed);
        assert_eq!(b.url, "https://search.brave.com/search?q=pan+de+masa+madre");
        assert!(b.page().plain().contains("Sin conexión a Internet"));
        let typed: Vec<Key> = "ggoogle.com"
            .chars()
            .map(Key::Char)
            .chain([Key::Enter])
            .collect();
        keys(&mut b, &mut l, &typed);
        assert_eq!(b.url, "https://google.com/");
        let text = b.page().plain();
        assert!(text.contains("Sin conexión a Internet"), "{text}");
        assert!(text.contains("Dirección: https://google.com/"), "{text}");
        assert!(!b.handle(Key::Char('q'), &mut l));
    }

    /// A fake web: records requests and serves canned pages.
    struct Web {
        requests: Vec<(String, Option<String>)>,
    }

    impl Loader for Web {
        fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
            Err(String::from("no files"))
        }
        fn fetch(&mut self, url: &str, post: Option<&Post>) -> Result<Fetched, String> {
            self.requests.push((
                url.to_string(),
                post.map(|p| String::from_utf8_lossy(&p.body).into_owned()),
            ));
            let body = if url.starts_with("https://consent.example/save") {
                "<meta http-equiv=refresh content='0; url=https://www.example/search?q=x'>"
            } else if url.starts_with("https://consent.example/") {
                "<title>Consent</title><form action='https://consent.example/save' method=POST>\
                 <input type=hidden name=continue value='https://www.example/search?q=x'>\
                 <input type=submit value='Rechazar todo'></form>"
            } else if url.contains("/search?q=") {
                "<title>Resultados</title><p><a href='/r/1'>Primero</a></p>\
                 <form action='search'><input name=q value=x><input type=submit name=btn value=Buscar></form>"
            } else {
                "<title>Otra</title><p>ok</p>"
            };
            Ok(Fetched {
                url: url.to_string(),
                status: 200,
                content_type: String::from("text/html"),
                body: body.as_bytes().to_vec(),
                security: String::from("TLS 1.3 · prueba"),
                headers: Vec::new(),
            })
        }
    }

    #[test]
    fn forms_redirects_and_relative_links_over_the_network() {
        let mut w = Web {
            requests: Vec::new(),
        };
        let mut b = Browser::new(80, 25, "https://consent.example/ml", &mut w);
        assert_eq!(b.page().title, "Consent");
        assert_eq!(b.message, "TLS 1.3 · prueba");
        // The only focusable item is the submit button: POST, then a meta
        // refresh to the results.
        for k in [Key::Tab, Key::Enter] {
            assert!(b.handle(k, &mut w));
        }
        assert_eq!(
            w.requests[1],
            (
                String::from("https://consent.example/save"),
                Some(String::from(
                    "continue=https%3A%2F%2Fwww.example%2Fsearch%3Fq%3Dx"
                ))
            )
        );
        assert_eq!(b.url, "https://www.example/search?q=x");
        assert_eq!(b.page().title, "Resultados");
        // Relative link.
        for k in [Key::Tab, Key::Enter] {
            assert!(b.handle(k, &mut w));
        }
        assert_eq!(b.url, "https://www.example/r/1");
        // Back uses the cached page (no new request).
        let n = w.requests.len();
        assert!(b.handle(Key::Char('b'), &mut w));
        assert_eq!(b.url, "https://www.example/search?q=x");
        assert_eq!(w.requests.len(), n);
        // Edit the text field and submit with Enter (GET, relative action).
        for k in [Key::Tab, Key::Tab, Key::Enter, Key::Backspace] {
            assert!(b.handle(k, &mut w));
        }
        assert!(b.editing.is_some());
        assert!(b.screen().contains("Escribe: _"));
        for k in "pan ñ".chars().map(Key::Char).chain([Key::Enter]) {
            assert!(b.handle(k, &mut w));
        }
        assert_eq!(b.url, "https://www.example/search?q=pan+%C3%B1&btn=Buscar");
        // The home page search box goes through iron://buscar to Brave Search.
        let mut b = Browser::new(80, 25, HOME, &mut w);
        let first_field = b
            .page()
            .links
            .iter()
            .position(|l| l.href.starts_with("iron-form:"))
            .unwrap();
        b.focus = Some(first_field);
        for k in [Key::Enter]
            .into_iter()
            .chain("rust".chars().map(Key::Char))
            .chain([Key::Enter])
        {
            assert!(b.handle(k, &mut w));
        }
        assert_eq!(b.url, "https://search.brave.com/search?q=rust");
    }

    #[test]
    fn scrolls_and_draws_status() {
        let mut l = files();
        let mut b = Browser::new(80, 10, "iron://demo", &mut l);
        assert!(b.page().rows.len() > 8);
        keys(&mut b, &mut l, &[Key::Char(' ')]);
        assert_eq!(b.scroll, 7);
        keys(&mut b, &mut l, &[Key::End, Key::Down]);
        assert_eq!(b.scroll, b.page().rows.len() - 8);
        keys(&mut b, &mut l, &[Key::Home, Key::Char('g'), Key::Char('x')]);
        assert!(b.screen().contains("Ir a / buscar: x_"));
        keys(&mut b, &mut l, &[Key::Escape]);
        assert!(b.input.is_none());
    }

    #[test]
    fn caches_are_partitioned_by_site() {
        let resource = "https://cdn.test/a.css";
        assert_ne!(
            partitioned("https://one.test/x", resource),
            partitioned("https://two.test/", resource)
        );
        assert_eq!(
            partitioned("https://one.test/x", resource),
            partitioned("https://one.test/y", resource)
        );
    }

    #[test]
    fn a_picture_takes_the_first_source_that_applies() {
        let dom = iron_html::parse(
            "<picture><source type='image/jxl' srcset='a'><source media='(max-width:1px)' \
             srcset='b'><source type='image/png' srcset='c 1x, d 2x'><source srcset='e'>\
             <img src='f'></picture>",
        )
        .unwrap();
        let img = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&id| dom.element(id).is_some_and(|e| e.tag == "img"))
            .unwrap();
        assert_eq!(
            image_source(&dom, img, View::default()).as_deref(),
            Some("c")
        );
    }

    #[test]
    fn hidden_pictures_show_no_alt_text_and_data_sheets_apply() {
        let mut f = files();
        let page = "<link rel=stylesheet href='data:text/css,.no%7Bdisplay:none%7D'>\
                    <p><img class=no src='x.png' alt='oculto'> <span class=no>tapado</span> visto</p>";
        f.0.insert(String::from("/www/h.html"), Vec::from(page.as_bytes()));
        let b = Browser::with_images(60, 10, "/www/h.html", &mut f, true);
        let text = b.page().plain();
        assert!(text.contains("visto"), "{text}");
        assert!(
            !text.contains("oculto") && !text.contains("tapado"),
            "{text}"
        );
    }

    #[test]
    fn base_href_applies_to_file_pages() {
        let dom = iron_html::parse("<base href='sub/'>").unwrap();
        assert_eq!(
            document_base(&dom, "file:///www/a.html"),
            "file:///www/sub/"
        );
    }

    #[test]
    fn an_anchor_asks_for_its_element_without_scripts() {
        let mut f = files();
        let page = "<a href='#end'>go</a><p id=end>end</p>";
        f.0.insert(String::from("/www/n.html"), Vec::from(page.as_bytes()));
        let mut b = Browser::new(60, 10, "/www/n.html", &mut f);
        assert!(b.scroll_node.is_none());
        b.click_link(None, "#end", &mut f);
        let found = b.scroll_node.and_then(|id| b.dom.element(id));
        assert_eq!(found.and_then(|e| e.id()), Some("end"));
    }

    #[test]
    fn a_canvas_drawn_later_asks_for_paint_only() {
        let mut f = files();
        let page = "<canvas id=c></canvas><script>var x = c.getContext('2d');\
                    setTimeout(function () { x.fillRect(0, 0, 9, 9) }, 0)</script>";
        f.0.insert(String::from("/www/c.html"), Vec::from(page.as_bytes()));
        let mut b = Browser::new(60, 10, "/www/c.html", &mut f);
        let (paints, generation) = (b.paints, b.generation);
        assert!(b.tick(&mut f).redrawn);
        assert!(b.paints > paints && b.generation == generation);
    }

    #[test]
    fn a_new_image_loads_before_its_event_fires() {
        let mut f = files();
        let gif =
            "data:image/gif;base64,R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==";
        let page = format!(
            "<p id=o></p><script>var i = new Image(); i.onload = function () {{ \
             o.textContent = 'ok' + i.naturalWidth }}; i.src = '{gif}'</script>"
        );
        f.0.insert(String::from("/www/i.html"), page.into_bytes());
        let b = Browser::with_images(60, 10, "/www/i.html", &mut f, true);
        assert!(b.dom.dump().contains("ok1"), "{}", b.dom.dump());
    }

    #[test]
    fn a_frameset_lists_its_frames() {
        let dom = iron_html::parse("<frameset><frame src='a\"b.html'></frameset>").unwrap();
        let page = frame_links(&dom).unwrap();
        assert!(page.contains("href=\"a&quot;b.html\""), "{page}");
        assert!(frame_links(&iron_html::parse("<p>x").unwrap()).is_none());
    }
}
