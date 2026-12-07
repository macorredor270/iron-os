//! Interactive text-mode browser, shared by the IRON OS and Linux
//! executables: key decoding, addresses, search engines, history, forms,
//! built-in `iron://` pages and full-screen ANSI drawing. Platform adapters
//! provide a [`Loader`] (files and, where the platform has networking,
//! HTTP/HTTPS through `iron-net`) and feed terminal bytes to [`KeyDecoder`].

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_dom::Document;
use iron_net::url::{self, Url};

use crate::forms::{self, Form, Kind};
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
}

/// A form submitted with POST.
#[derive(Debug, Clone)]
pub struct Post {
    pub content_type: String,
    pub body: Vec<u8>,
}

/// Reads documents for the browser.
pub trait Loader {
    /// Reads a local file.
    fn load(&mut self, path: &str) -> Result<Vec<u8>, String>;
    /// Fetches an absolute http(s) URL (GET, or POST with `post`).
    fn fetch(&mut self, _url: &str, _post: Option<&Post>) -> Result<Fetched, String> {
        Err(String::from(NO_NETWORK))
    }
    /// Shows a progress message while a slow operation runs.
    fn progress(&mut self, _message: &str) {}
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
/// `!b` Bing, `!w` Wikipedia (es); the default is DuckDuckGo Lite, which
/// works without JavaScript.
pub fn search_url(query: &str) -> String {
    let query = query.trim();
    let (base, q) = if let Some(q) = query.strip_prefix("!g ") {
        ("https://www.google.com/search?hl=es&q=", q)
    } else if let Some(q) = query.strip_prefix("!b ") {
        ("https://www.bing.com/search?q=", q)
    } else if let Some(q) = query.strip_prefix("!w ") {
        ("https://es.wikipedia.org/w/index.php?search=", q)
    } else {
        ("https://lite.duckduckgo.com/lite/?q=", query)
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
    if looks_like_domain(input) {
        if let Some(u) = Url::parse(&format!("https://{input}")) {
            return Target::Network(u.to_string());
        }
    }
    if input.starts_with('/') || input.starts_with("./") || input.starts_with("../") {
        return Target::File(normalize(input));
    }
    Target::Search(String::from(input))
}

/// Resolves a link `href` found on the page at `base`.
pub fn resolve_href(base: &str, href: &str) -> Target {
    let href = href.trim();
    if let Some((f, c)) = forms::parse_ref(href) {
        return Target::Control(f, c);
    }
    if href.is_empty() || href.starts_with('#') {
        return Target::Fragment;
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("javascript:") || lower.starts_with("mailto:") || lower.starts_with("tel:") {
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

fn escape_html(text: &str) -> String {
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

fn home_page() -> String {
    let mut logo = String::new();
    for row in text::logo_text() {
        logo.push_str(&row);
        logo.push('\n');
    }
    format!(
        "<title>Inicio</title><body style='margin: 1px 16px'>\
         <pre>{logo}</pre>\
         <h1>IRON Browser {version}</h1>\
         <p>Navegador propio de IRON OS, escrito desde cero en Rust: HTML, CSS, \
         TLS 1.3 y HTTP sin código de terceros.</p>\
         <form action='iron://buscar'><input name=q size=40> <input type=submit value=Buscar></form>\
         <p>Pulsa <b>g</b> para escribir una dirección o una búsqueda. \
         <b>Tab</b> recorre los enlaces y <b>Enter</b> los abre.</p>\
         <ul><li><a href='https://es.wikipedia.org/'>Wikipedia</a></li>\
         <li><a href='https://lite.duckduckgo.com/lite/'>DuckDuckGo Lite</a></li>\
         <li><a href='https://www.google.com/'>Google</a></li>\
         <li><a href='iron://demo'>Página de demostración</a> · <a href='iron://ayuda'>Ayuda y teclas</a></li></ul>\
         <p>Sin JavaScript todavía: las webs que lo exigen pueden no funcionar.</p></body>",
        version = crate::VERSION
    )
}

fn help_page() -> String {
    String::from(
        "<title>Ayuda</title><body style='margin: 1px 16px'><h1>Teclas</h1><ul>\
         <li><b>j</b> / <b>k</b> o flechas: bajar / subir una línea</li>\
         <li><b>Espacio</b> / <b>u</b>: bajar / subir una página</li>\
         <li><b>Tab</b> / <b>Mayús+Tab</b>: siguiente / anterior enlace o campo</li>\
         <li><b>Enter</b>: abrir el enlace, escribir en el campo o pulsar el botón</li>\
         <li><b>g</b>: dirección, archivo o búsqueda (<b>Esc Esc</b> cancela)</li>\
         <li><b>b</b>: atrás · <b>r</b>: recargar · <b>h</b>: inicio</li>\
         <li><b>q</b> o <b>Ctrl-C</b>: salir</li></ul>\
         <h2>Direcciones y búsquedas</h2><ul>\
         <li><b>https://…</b>, <b>http://…</b> o un dominio (<b>wikipedia.org</b>)</li>\
         <li>Cualquier otro texto busca en DuckDuckGo Lite; <b>!g texto</b> en Google, \
         <b>!b texto</b> en Bing, <b>!w texto</b> en Wikipedia</li>\
         <li><b>/ruta/archivo.html</b>: archivo local (.html como página, el resto como texto)</li>\
         <li><b>iron://inicio</b>, <b>iron://demo</b>, <b>iron://ayuda</b>: páginas internas</li></ul>\
         <p><a href='iron://inicio'>Volver al inicio</a></p></body>",
    )
}

fn offline_page(what: &str) -> String {
    format!(
        "<title>Sin conexión</title><body style='margin: 1px 16px'><h1>Sin conexión a Internet</h1>\
         <p>Dirección: <b>{}</b></p>\
         <p>Este sistema todavía no da red a IRON Browser. El navegador ya tiene \
         TLS 1.3 y HTTP propios (funcionan en Linux); en IRON OS falta la pila \
         de red del kernel (driver de red, TCP/IP, DNS y sockets, hito H10).</p>\
         <p>Mientras tanto puedes abrir archivos locales y las páginas internas.</p>\
         <p><a href='iron://inicio'>Volver al inicio</a></p></body>",
        escape_html(what)
    )
}

fn error_page(what: &str, error: &str) -> String {
    format!(
        "<title>Error</title><body style='margin: 1px 16px'><h1>No se puede abrir</h1>\
         <p><b>{}</b></p><p>{}</p><p><a href='iron://inicio'>Volver al inicio</a></p></body>",
        escape_html(what),
        escape_html(error)
    )
}

fn plain_text_page(path: &str, data: &[u8]) -> String {
    format!(
        "<title>{}</title><body style='margin: 1px 8px'><pre>{}</pre></body>",
        escape_html(path),
        escape_html(&String::from_utf8_lossy(data))
    )
}

/// `<meta http-equiv="refresh" content="N; url=…">` with a short delay.
fn meta_refresh(dom: &Document) -> Option<String> {
    for id in dom.descendants(Document::ROOT) {
        let Some(e) = dom.element(id) else { continue };
        if e.tag == "meta" && e.attr("http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("refresh")) {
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
            return Some(target.trim().trim_matches(|c| c == '\'' || c == '"').to_string());
        }
    }
    None
}

/// `<base href>` of the document, if any.
fn base_href(dom: &Document) -> Option<String> {
    dom.descendants(Document::ROOT)
        .into_iter()
        .filter_map(|id| dom.element(id))
        .find(|e| e.tag == "base")
        .and_then(|e| e.attr("href"))
        .map(String::from)
}

/// A page kept in the history (no refetch when going back).
struct Visited {
    url: String,
    html: String,
    security: String,
    scroll: usize,
}

/// Editing state of a text control.
pub struct Editing {
    pub form: usize,
    pub control: usize,
    pub value: String,
}

/// The interactive browser state.
pub struct Browser {
    cols: usize,
    rows: usize,
    pub url: String,
    pub page: TextPage,
    /// Parsed document and form state of the current page.
    dom: Document,
    pub forms: Vec<Form>,
    html: String,
    pub security: String,
    history: Vec<Visited>,
    pub scroll: usize,
    pub focus: Option<usize>,
    /// Address bar contents while typing.
    pub input: Option<String>,
    /// Text control being edited.
    pub editing: Option<Editing>,
    pub message: String,
}

impl Browser {
    /// A browser for a `cols`×`rows` terminal, opening `start`.
    pub fn new(cols: usize, rows: usize, start: &str, loader: &mut dyn Loader) -> Self {
        let mut b = Browser {
            cols: cols.clamp(20, 400),
            rows: rows.clamp(5, 200),
            url: String::new(),
            page: TextPage { title: String::new(), cols, rows: Vec::new(), links: Vec::new() },
            dom: Document::new(),
            forms: Vec::new(),
            html: String::new(),
            security: String::new(),
            history: Vec::new(),
            scroll: 0,
            focus: None,
            input: None,
            editing: None,
            message: String::new(),
        };
        b.open(classify_input(start), loader, false);
        b
    }

    fn body_rows(&self) -> usize {
        self.rows - 2
    }

    /// Re-renders the current DOM with the current form state.
    fn render(&mut self) {
        let mut dom = self.dom.clone();
        forms::present(&mut dom, &self.forms);
        self.page = text::render_dom(&dom, self.cols);
    }

    /// Displays `html` as the page at `url`; follows a short meta refresh.
    fn show(&mut self, url: String, html: String, security: String, loader: &mut dyn Loader, hops: usize) {
        let dom = match iron_html::parse(&html) {
            Ok(dom) => dom,
            Err(e) => iron_html::parse(&error_page(&url, &format!("{e:?}"))).unwrap_or_default(),
        };
        if hops < 3 {
            if let Some(target) = meta_refresh(&dom) {
                let next = resolve_href(&url, &target);
                if matches!(next, Target::Network(_) | Target::File(_)) {
                    return self.navigate(next, None, loader, hops + 1);
                }
            }
        }
        self.url = url;
        self.forms = forms::extract(&dom);
        self.dom = dom;
        self.html = html;
        self.security = security;
        self.render();
        self.scroll = 0;
        self.focus = None;
        self.editing = None;
    }

    /// Base for resolving links: `<base href>` or the page URL.
    fn link_base(&self) -> String {
        base_href(&self.dom)
            .and_then(|b| Url::parse(&self.url).and_then(|u| u.join(&b)))
            .map_or_else(|| self.url.clone(), |u| u.to_string())
    }

    /// Opens `target`, pushing the current page to the history if asked.
    pub fn open(&mut self, target: Target, loader: &mut dyn Loader, push: bool) {
        match target {
            Target::Fragment => return,
            Target::Control(f, c) => return self.activate(f, c, loader),
            Target::Unsupported(href) => {
                self.message = format!("Enlace no soportado (sin JavaScript): {href}");
                return;
            }
            _ => {}
        }
        if push && !self.url.is_empty() {
            self.history.push(Visited {
                url: self.url.clone(),
                html: core::mem::take(&mut self.html),
                security: self.security.clone(),
                scroll: self.scroll,
            });
        }
        self.message.clear();
        self.navigate(target, None, loader, 0);
    }

    fn navigate(&mut self, target: Target, post: Option<Post>, loader: &mut dyn Loader, hops: usize) {
        match target {
            Target::Internal(url) => {
                if let Some(q) = url.strip_prefix("iron://buscar?q=") {
                    let query = url::percent_decode(q, true);
                    return self.navigate(Target::Search(query), None, loader, hops);
                }
                let html = match url.as_str() {
                    "iron://" | "iron://inicio" | "iron://home" => home_page(),
                    "iron://ayuda" | "iron://help" => help_page(),
                    "iron://demo" => String::from(crate::SELF_TEST_HTML),
                    _ => error_page(&url, "Página interna desconocida."),
                };
                let url = if url == "iron://" || url == "iron://home" { String::from(HOME) } else { url };
                self.show(url, html, String::from("página interna"), loader, hops);
            }
            Target::File(path) => {
                let url = format!("file://{path}");
                let html = match loader.load(&path) {
                    Ok(data) => {
                        let lower = path.to_ascii_lowercase();
                        if lower.ends_with(".html") || lower.ends_with(".htm") {
                            String::from_utf8_lossy(&data).into_owned()
                        } else {
                            plain_text_page(&path, &data)
                        }
                    }
                    Err(e) => error_page(&path, &e),
                };
                self.show(url, html, String::from("archivo local"), loader, hops);
            }
            Target::Search(query) => {
                let target = Target::Network(search_url(&query));
                self.navigate(target, None, loader, hops);
            }
            Target::Network(url) => {
                loader.progress(&format!("Cargando {url} …"));
                match loader.fetch(&url, post.as_ref()) {
                    Ok(f) => {
                        let ct = f.content_type.to_ascii_lowercase();
                        let html = if ct.is_empty() || ct.contains("html") || ct.contains("xml") {
                            String::from_utf8_lossy(&f.body).into_owned()
                        } else if ct.starts_with("text/") {
                            plain_text_page(&f.url, &f.body)
                        } else {
                            error_page(
                                &f.url,
                                &format!("Tipo de contenido no soportado todavía: {ct} ({} bytes).", f.body.len()),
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
                    Err(e) => self.show(url.clone(), error_page(&url, &e), String::new(), loader, hops),
                }
            }
            Target::Fragment | Target::Control(..) | Target::Unsupported(_) => {}
        }
    }

    /// Activates form control `c` of form `f`.
    fn activate(&mut self, f: usize, c: usize, loader: &mut dyn Loader) {
        let Some(control) = self.forms.get(f).and_then(|form| form.controls.get(c)) else {
            return;
        };
        match &control.kind {
            Kind::Text | Kind::Password | Kind::TextArea => {
                self.editing = Some(Editing { form: f, control: c, value: control.value.clone() });
            }
            Kind::Checkbox => {
                let ctl = &mut self.forms[f].controls[c];
                ctl.checked = !ctl.checked;
                self.render();
            }
            Kind::Radio => {
                self.forms[f].select_radio(c);
                self.render();
            }
            Kind::Select(options) => {
                if !options.is_empty() {
                    let i = options.iter().position(|(v, _)| *v == control.value).map_or(0, |i| (i + 1) % options.len());
                    let v = options[i].0.clone();
                    self.forms[f].controls[c].value = v;
                    self.render();
                }
            }
            Kind::Submit => self.submit(f, Some(c), loader),
            Kind::Hidden => {}
        }
    }

    /// Submits form `f` (GET query or POST body).
    pub fn submit(&mut self, f: usize, submitter: Option<usize>, loader: &mut dyn Loader) {
        let Some(form) = self.forms.get(f) else { return };
        let data = url::form_data(&form.data(submitter));
        let base = self.link_base();
        let action = if form.action.trim().is_empty() { base.clone() } else { form.action.clone() };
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
            let post = Post { content_type: String::from("application/x-www-form-urlencoded"), body: data.into_bytes() };
            self.history.push(Visited {
                url: self.url.clone(),
                html: core::mem::take(&mut self.html),
                security: self.security.clone(),
                scroll: self.scroll,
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
        if let Some(link) = self.focus.and_then(|i| self.page.links.get(i)) {
            let body = self.body_rows();
            if link.row < self.scroll {
                self.scroll = link.row;
            } else if link.row >= self.scroll + body {
                self.scroll = link.row + 1 - body;
            }
        }
    }

    fn max_scroll(&self) -> usize {
        self.page.rows.len().saturating_sub(self.body_rows())
    }

    fn go_back(&mut self, loader: &mut dyn Loader) {
        match self.history.pop() {
            Some(v) => {
                self.message.clear();
                self.show(v.url, v.html, v.security, loader, 3);
                self.scroll = v.scroll.min(self.max_scroll());
            }
            None => self.message = String::from("No hay páginas anteriores."),
        }
    }

    /// Handles one key. Returns `false` when the user quits.
    pub fn handle(&mut self, key: Key, loader: &mut dyn Loader) -> bool {
        if let Some(edit) = &mut self.editing {
            match key {
                Key::Enter | Key::Tab => {
                    let (f, c) = (edit.form, edit.control);
                    let value = core::mem::take(&mut edit.value);
                    self.editing = None;
                    self.forms[f].controls[c].value = value;
                    self.render();
                    if key == Key::Enter && self.forms[f].controls[c].kind != Kind::TextArea {
                        let button = self.forms[f].default_button();
                        self.submit(f, button, loader);
                    }
                }
                Key::Escape | Key::Interrupt => self.editing = None,
                Key::Backspace => {
                    edit.value.pop();
                }
                Key::Char(ch) if edit.value.chars().count() < 2000 => edit.value.push(ch),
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
        let links = self.page.links.len();
        match key {
            Key::Char('q') | Key::Interrupt => return false,
            Key::Char('j') | Key::Down => self.scroll = (self.scroll + 1).min(self.max_scroll()),
            Key::Char('k') | Key::Up => self.scroll = self.scroll.saturating_sub(1),
            Key::Char(' ') | Key::PageDown => {
                self.scroll = (self.scroll + self.body_rows().saturating_sub(1)).min(self.max_scroll())
            }
            Key::Char('u') | Key::PageUp => self.scroll = self.scroll.saturating_sub(self.body_rows().saturating_sub(1)),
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
                if let Some(link) = self.focus.and_then(|i| self.page.links.get(i)) {
                    let target = resolve_href(&self.link_base(), &link.href);
                    self.open(target, loader, true);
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
        self.focus.and_then(|i| self.page.links.get(i)).map(|l| l.href.as_str())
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
        let title = if self.page.title.is_empty() { String::new() } else { format!(" — {}", self.page.title) };
        out.push_str(&pad(&format!(" IRON │ {}{}", self.url, title), self.cols));
        out.push_str(RESET);
        // Page body.
        for screen_row in 0..self.body_rows() {
            out.push_str(&format!("\x1b[{};1H", screen_row + 2));
            let mut current = String::from(RESET);
            out.push_str(RESET);
            let row = self.page.rows.get(self.scroll + screen_row);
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
            let shown: String = if self.forms[edit.form].controls[edit.control].kind == Kind::Password {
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
            let total = self.page.rows.len().max(1);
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


#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;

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
        assert_eq!(classify_input("google.com"), Target::Network("https://google.com/".into()));
        assert_eq!(search_url("!g pan"), "https://www.google.com/search?hl=es&q=pan");
        assert_eq!(
            resolve_href("https://a.org/x/y.html", "../z?q=1#f"),
            Target::Network("https://a.org/z?q=1#f".into())
        );
        assert_eq!(resolve_href("https://a.org/", "javascript:void(0)"), Target::Unsupported("javascript:void(0)".into()));
        assert_eq!(resolve_href("https://a.org/", "iron-form:2:3"), Target::Control(2, 3));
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
        assert_eq!(resolve_href("iron://inicio", "http://x.org"), Target::Network("http://x.org/".into()));
    }

    #[test]
    fn home_page_has_logo_and_links() {
        let mut l = files();
        let b = Browser::new(80, 25, HOME, &mut l);
        assert_eq!(b.url, HOME);
        let text = b.page.plain();
        assert!(text.contains('█'));
        assert!(text.contains("IRON Browser"));
        assert!(b.page.links.iter().any(|l| l.href == "iron://demo"));
        let screen = b.screen();
        assert!(screen.contains(" IRON │ iron://inicio — Inicio"));
        assert!(screen.contains("q salir"));
    }

    #[test]
    fn navigates_links_history_and_files() {
        let mut l = files();
        let mut b = Browser::new(80, 25, "/www/a.html", &mut l);
        assert_eq!(b.url, "file:///www/a.html");
        assert_eq!(b.page.title, "A");
        keys(&mut b, &mut l, &[Key::Tab, Key::Enter]);
        assert_eq!(b.url, "file:///www/sub/b.html");
        assert!(b.page.plain().contains("Pagina B"));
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
        assert!(b.page.plain().contains("iron <host>"));
        // Missing files give an error page.
        let typed: Vec<Key> = "g/nada.html"
            .chars()
            .map(Key::Char)
            .chain([Key::Enter])
            .collect();
        keys(&mut b, &mut l, &typed);
        assert!(b.page.plain().contains("No such file or directory"));
    }

    #[test]
    fn without_network_searches_and_sites_are_reported_honestly() {
        let mut l = files();
        let mut b = Browser::new(80, 25, HOME, &mut l);
        let typed: Vec<Key> = "gpan de masa madre".chars().map(Key::Char).chain([Key::Enter]).collect();
        keys(&mut b, &mut l, &typed);
        assert_eq!(b.url, "https://lite.duckduckgo.com/lite/?q=pan+de+masa+madre");
        assert!(b.page.plain().contains("Sin conexión a Internet"));
        let typed: Vec<Key> = "ggoogle.com".chars().map(Key::Char).chain([Key::Enter]).collect();
        keys(&mut b, &mut l, &typed);
        assert_eq!(b.url, "https://google.com/");
        assert!(b.page.plain().contains("H10"));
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
            self.requests.push((url.to_string(), post.map(|p| String::from_utf8_lossy(&p.body).into_owned())));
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
            })
        }
    }

    #[test]
    fn forms_redirects_and_relative_links_over_the_network() {
        let mut w = Web { requests: Vec::new() };
        let mut b = Browser::new(80, 25, "https://consent.example/ml", &mut w);
        assert_eq!(b.page.title, "Consent");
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
                Some(String::from("continue=https%3A%2F%2Fwww.example%2Fsearch%3Fq%3Dx"))
            )
        );
        assert_eq!(b.url, "https://www.example/search?q=x");
        assert_eq!(b.page.title, "Resultados");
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
        // The home page search box goes through iron://buscar to DuckDuckGo.
        let mut b = Browser::new(80, 25, HOME, &mut w);
        let first_field = b.page.links.iter().position(|l| l.href.starts_with("iron-form:")).unwrap();
        b.focus = Some(first_field);
        for k in [Key::Enter].into_iter().chain("rust".chars().map(Key::Char)).chain([Key::Enter]) {
            assert!(b.handle(k, &mut w));
        }
        assert_eq!(b.url, "https://lite.duckduckgo.com/lite/?q=rust");
    }

    #[test]
    fn scrolls_and_draws_status() {
        let mut l = files();
        let mut b = Browser::new(80, 10, "iron://demo", &mut l);
        assert!(b.page.rows.len() > 8);
        keys(&mut b, &mut l, &[Key::Char(' ')]);
        assert_eq!(b.scroll, 7);
        keys(&mut b, &mut l, &[Key::End, Key::Down]);
        assert_eq!(b.scroll, b.page.rows.len() - 8);
        keys(&mut b, &mut l, &[Key::Home, Key::Char('g'), Key::Char('x')]);
        assert!(b.screen().contains("Ir a / buscar: x_"));
        keys(&mut b, &mut l, &[Key::Escape]);
        assert!(b.input.is_none());
    }
}
