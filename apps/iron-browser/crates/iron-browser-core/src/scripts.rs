//! Page scripts: collects the document's inline `<script>` elements, runs them
//! with the engine in `iron-js` and gives JavaScript a small DOM surface.
//!
//! Deliberately small and explicit:
//!
//! - inline scripts always; `<script src>` too when the caller has a
//!   [`Loader`] (`Browser` does; the plain `render` path does not);
//! - `document.getElementById`, `querySelector(All)`, `getElementsByTagName`,
//!   `createElement`, `createTextNode` and `addEventListener`;
//! - element `textContent`, `className`, `id` and `tagName`,
//!   `setAttribute`/`getAttribute`, `appendChild`, `removeChild`, `classList`
//!   and `addEventListener`;
//! - `DOMContentLoaded` and `load` callbacks, dispatched after the last script;
//! - `console.log` lines are returned in the report.
//!
//! Limits: at most [`MAX_SCRIPTS`] scripts and [`MAX_SOURCE`] bytes of source
//! per page. A script that fails does not stop the next one.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_dom::{Attribute, Document, NodeId, NodeKind};
use iron_js::{Engine, JsError, Limits, Value};
use iron_net::url::Url;

use crate::browser::Loader;

/// What running a page's scripts produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptReport {
    /// Scripts that ran to completion.
    pub ran: usize,
    /// `<script src>` elements skipped (not fetched here).
    pub external: usize,
    /// One message per script that failed.
    pub errors: Vec<String>,
    /// `console.log` output, in order.
    pub logs: Vec<String>,
}

impl ScriptReport {
    /// Short status line for the browser bar, when a script failed.
    pub fn note(&self) -> Option<String> {
        self.errors.first().map(|error| {
            let mut line: String = error.chars().take(120).collect();
            if error.chars().count() > 120 {
                line.push('…');
            }
            format!("script: {line}")
        })
    }
}

const MAX_SCRIPTS: usize = 48;
const MAX_SOURCE: usize = 2 * 1024 * 1024;

const JAVASCRIPT_TYPES: &[&str] = &[
    "",
    "text/javascript",
    "application/javascript",
    "text/ecmascript",
    "application/ecmascript",
];

/// A script to run, in document order.
enum Source {
    Inline(String),
    External(String),
}

/// Where a `<script src>` points.
enum Resolved {
    Network(String),
    File(String),
}

/// Scripts in document order, plus how many `<script src>` elements the page
/// has (whether or not they will be fetched).
fn collect(dom: &Document, include_external: bool) -> (Vec<Source>, usize) {
    let mut sources = Vec::new();
    let mut external = 0usize;
    let mut total = 0usize;
    for id in dom.descendants(Document::ROOT) {
        let Some(element) = dom.element(id) else {
            continue;
        };
        if element.tag != "script" {
            continue;
        }
        let kind = element
            .attr("type")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !JAVASCRIPT_TYPES.contains(&kind.as_str()) {
            continue;
        }
        if let Some(src) = element.attr("src") {
            let src = src.trim();
            if src.is_empty() {
                continue;
            }
            external += 1;
            if include_external {
                sources.push(Source::External(String::from(src)));
                if sources.len() == MAX_SCRIPTS {
                    break;
                }
            }
            continue;
        }
        let source = dom.text_content(id);
        if source.trim().is_empty() {
            continue;
        }
        total += source.len();
        if total > MAX_SOURCE {
            break;
        }
        sources.push(Source::Inline(source));
        if sources.len() == MAX_SCRIPTS {
            break;
        }
    }
    (sources, external)
}

/// Runs the document's inline scripts in document order. The DOM stays in
/// `dom`; scripts see it through the host value while they run.
/// With scripting enabled the content of `<noscript>` is not in the DOM.
/// Google puts a `meta refresh` to its basic version inside it, so parsing
/// that content sends the browser to a page nobody with JavaScript sees.
fn strip_noscript(dom: &mut Document) {
    let doomed: Vec<NodeId> = dom
        .descendants(Document::ROOT)
        .into_iter()
        .filter(|id| {
            dom.element(*id)
                .is_some_and(|element| element.tag == "noscript")
        })
        .collect();
    for id in doomed {
        detach(dom, id);
    }
}

pub fn run_inline(dom: &mut Document, page_url: &str) -> ScriptReport {
    strip_noscript(dom);
    let (sources, external) = collect(dom, false);
    if sources.is_empty() {
        return ScriptReport {
            external,
            ..ScriptReport::default()
        };
    }
    execute(dom, page_url, sources, external, None)
}

/// Runs inline and external scripts in document order. `loader` supplies the
/// network or file system; without it external scripts are only counted.
pub fn run_page(dom: &mut Document, page_url: &str, loader: &mut dyn Loader) -> ScriptReport {
    strip_noscript(dom);
    let (sources, external) = collect(dom, true);
    if sources.is_empty() {
        return ScriptReport {
            external,
            ..ScriptReport::default()
        };
    }
    execute(dom, page_url, sources, external, Some(loader))
}

fn execute(
    dom: &mut Document,
    page_url: &str,
    sources: Vec<Source>,
    external: usize,
    mut loader: Option<&mut dyn Loader>,
) -> ScriptReport {
    let mut report = ScriptReport {
        external,
        ..ScriptReport::default()
    };
    let mut engine = Engine::new(Limits {
        max_steps: 6_000_000,
        max_memory: 600_000,
    });
    install_globals(&mut engine, dom, page_url);
    engine.set_host(core::mem::take(dom));

    let mut total = 0usize;
    for (index, source) in sources.into_iter().enumerate() {
        let code = match source {
            Source::Inline(code) => code,
            Source::External(src) => {
                let Some(target) = resolve_source(page_url, &src) else {
                    report
                        .errors
                        .push(format!("{}: no se puede resolver {src}", index + 1));
                    continue;
                };
                let fetched = loader
                    .as_mut()
                    .map(|loader| &mut **loader)
                    .and_then(|loader| fetch_script(loader, &target));
                let Some(code) = fetched else {
                    report
                        .errors
                        .push(format!("{}: no se pudo cargar {src}", index + 1));
                    continue;
                };
                code
            }
        };
        total += code.len();
        if total > MAX_SOURCE {
            report
                .errors
                .push(format!("{}: script demasiado grande", index + 1));
            break;
        }
        match engine.eval(&code) {
            Ok(_) => report.ran += 1,
            Err(error) => {
                let mut message = format!("{}: {error}", index + 1);
                if let Some(caught) = engine.take_last_caught() {
                    message.push_str(&format!(" (caught: {caught})"));
                }
                let missing = engine.take_missing();
                if !missing.is_empty() {
                    message.push_str(&format!(" (missing: {})", missing.join(", ")));
                }
                report.errors.push(message);
            }
        }
    }
    report
        .errors
        .extend(dispatch(&mut engine, "DOMContentLoaded"));
    report.errors.extend(dispatch(&mut engine, "load"));
    // Time does not pass for the host: every pending timer is due. Run a few
    // rounds so a callback that schedules another one still gets a turn.
    for _ in 0..4 {
        match engine.run_timers() {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                let mut message = format!("timer: {error}");
                if let Some(caught) = engine.take_last_caught() {
                    message.push_str(&format!(" (caught: {caught})"));
                }
                let missing = engine.take_missing();
                if !missing.is_empty() {
                    message.push_str(&format!(" (missing: {})", missing.join(", ")));
                }
                report.errors.push(message);
                break;
            }
        }
    }
    report.logs = engine.take_logs();

    let restored = engine.take_host::<Document>().unwrap_or_default();
    *dom = restored;
    report
}

fn fetch_script(loader: &mut dyn Loader, target: &Resolved) -> Option<String> {
    match target {
        Resolved::Network(url) => match loader.fetch(url, None) {
            Ok(response) if response.status < 400 => {
                Some(String::from_utf8_lossy(&response.body).into_owned())
            }
            _ => None,
        },
        Resolved::File(path) => loader
            .load(path)
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
    }
}

/// Resolves `<script src>` against the page address (network or file).
fn resolve_source(page_url: &str, src: &str) -> Option<Resolved> {
    let lower = src.to_ascii_lowercase();
    if lower.starts_with("data:") {
        return None;
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(Resolved::Network(String::from(src)));
    }
    if src.starts_with("//") {
        let scheme = if page_url.starts_with("https:") {
            "https:"
        } else {
            "http:"
        };
        return Some(Resolved::Network(format!("{scheme}{src}")));
    }
    if let Some(base) = Url::parse(page_url)
        && let Some(joined) = base.join(src)
    {
        let url = joined.to_string();
        return Some(if let Some(path) = url.strip_prefix("file://") {
            Resolved::File(String::from(path))
        } else {
            Resolved::Network(url)
        });
    }
    let base = page_url.strip_prefix("file://").unwrap_or(page_url);
    let dir = base.rsplit_once('/').map_or("", |(dir, _)| dir);
    Some(Resolved::File(if dir.is_empty() {
        String::from(src)
    } else {
        format!("{dir}/{src}")
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noscript_content_is_dropped_when_scripts_run() {
        let html = "<p>visible</p><noscript><meta http-equiv=refresh content='0;url=/?gbv=1'><p>fallback</p></noscript>";
        let mut dom = iron_html::parse(html).expect("parse");
        run_inline(&mut dom, "https://www.google.com/");
        let noscript = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|id| dom.element(*id).is_some_and(|e| e.tag == "noscript"));
        assert!(noscript.is_none(), "noscript survived with scripting on");
    }

    fn element_with_id(dom: &Document, id: &str) -> NodeId {
        dom.descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some(id))
            .expect("element by id")
    }

    #[test]
    fn inline_script_changes_the_dom() {
        let source = "<body><p id='a'>hola</p>\
            <script>document.getElementById('a').textContent = 'adios';</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test");
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(dom.text_content(element_with_id(&dom, "a")), "adios");
    }

    #[test]
    fn create_element_then_append_child_builds_markup() {
        let source = "<body><div id='host'></div><script>\
            var box = document.createElement('span');\
            box.setAttribute('class', 'tag');\
            box.textContent = 'hola';\
            document.getElementById('host').appendChild(box);\
        </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test");
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let host = element_with_id(&dom, "host");
        let span = dom.children(host)[0];
        let element = dom.element(span).expect("span element");
        assert_eq!(element.tag, "span");
        assert_eq!(element.attr("class"), Some("tag"));
        assert_eq!(dom.text_content(span), "hola");
    }
}

// ------------------------------------------------------------------ globals

fn install_globals(engine: &mut Engine, dom: &Document, page_url: &str) {
    let document = engine.create_object();
    engine.set_host_handle(&document, Document::ROOT.0 as u64);
    engine.define_method(&document, "getElementById", get_element_by_id);
    engine.define_method(&document, "querySelector", query_selector);
    engine.define_method(&document, "querySelectorAll", query_selector_all);
    engine.define_method(&document, "getElementsByTagName", get_elements_by_tag_name);
    engine.define_method(&document, "createElement", create_element);
    engine.define_method(&document, "createTextNode", create_text_node);
    engine.define_method(&document, "addEventListener", add_event_listener);
    for (name, tag) in [
        ("documentElement", "html"),
        ("head", "head"),
        ("body", "body"),
    ] {
        if let Some(id) = first_element(dom, Document::ROOT, tag) {
            let element = element_object(engine, id);
            engine.set_property_value(&document, name, element);
        }
    }

    let (scheme, rest) = page_url
        .split_once("://")
        .map_or(("", page_url), |(scheme, rest)| (scheme, rest));
    let (host, path) = rest
        .split_once('/')
        .map_or((rest, ""), |(host, path)| (host, path));
    let (path, query) = path.split_once('?').map_or((path, ""), |(p, q)| (p, q));
    let (path, hash) = path.split_once('#').map_or((path, ""), |(p, h)| (p, h));
    let hostname = host.split(':').next().unwrap_or(host);
    let location = engine.object(&[
        ("href", Value::str(page_url)),
        ("protocol", Value::str(&format!("{scheme}:"))),
        ("host", Value::str(host)),
        ("hostname", Value::str(hostname)),
        ("pathname", Value::str(&format!("/{path}"))),
        ("search", Value::str(&format!("?{query}"))),
        ("hash", Value::str(&format!("#{hash}"))),
        ("origin", Value::str(&format!("{scheme}://{host}"))),
    ]);
    let navigator = engine.object(&[("userAgent", Value::str(iron_net::http::USER_AGENT))]);
    engine.define_method(&navigator, "sendBeacon", beacon);
    engine.set_property_value(&document, "location", location.clone());
    engine.set_property_value(&document, "readyState", Value::str("complete"));
    engine.set_property_value(&document, "cookie", Value::str(""));
    let window = engine.create_object();
    engine.set_property_value(&window, "document", document.clone());
    engine.set_property_value(&window, "location", location.clone());
    engine.set_property_value(&window, "navigator", navigator);
    engine.set_property_value(&document, "defaultView", window.clone());
    engine.set_property_value(&window, "innerWidth", Value::Number(1024.0));
    engine.set_property_value(&window, "innerHeight", Value::Number(768.0));
    engine.set_property_value(&window, "devicePixelRatio", Value::Number(1.0));
    let screen = engine.object(&[
        ("width", Value::Number(1024.0)),
        ("height", Value::Number(768.0)),
    ]);
    engine.set_property_value(&window, "screen", screen);
    let performance = engine.create_object();
    engine.define_method(&performance, "now", clock_now);
    engine.set_property_value(&window, "performance", performance);
    engine.define_method(&window, "addEventListener", add_event_listener);
    engine.define_method(&window, "alert", no_op);
    engine.define_method(&window, "sendBeacon", beacon);
    engine.define_method(&window, "scrollTo", no_op);
    engine.define_method(&window, "matchMedia", match_media);
    engine.define_method(&window, "requestAnimationFrame", request_animation_frame);
    engine.define_method(&window, "cancelAnimationFrame", no_op);
    engine.define_method(&window, "getComputedStyle", get_computed_style);

    let ready = engine.heap_mut().alloc_array(Vec::new());
    engine.set_global_value("$iron_ready", Value::Object(ready));
    engine.set_global_value("document", document);
    engine.set_global_value("location", location);
    engine.link_global_object(&window);
    engine.set_global_this(window);
}

fn no_op(_engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Undefined)
}

fn clock_now(_engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(0.0))
}

fn beacon(_engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Bool(true))
}

fn request_animation_frame(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(callback) = args.first().cloned() else {
        return Ok(Value::Number(0.0));
    };
    Ok(Value::Number(engine.add_timer(
        callback,
        Vec::new(),
        0,
        false,
    )))
}

fn match_media(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let query = text_arg(engine, args, 0);
    let object = engine.create_object();
    engine.set_property_value(&object, "media", Value::str(&query));
    engine.set_property_value(&object, "matches", Value::Bool(false));
    engine.define_method(&object, "addListener", no_op);
    engine.define_method(&object, "removeListener", no_op);
    engine.define_method(&object, "addEventListener", no_op);
    engine.define_method(&object, "removeEventListener", no_op);
    Ok(object)
}

fn get_computed_style(
    engine: &mut Engine,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let object = engine.create_object();
    engine.define_method(&object, "getPropertyValue", empty_string);
    Ok(object)
}

fn empty_string(_engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::str(""))
}

fn element_object(engine: &mut Engine, id: NodeId) -> Value {
    let object = engine.create_object();
    engine.set_host_handle(&object, id.0 as u64);
    engine.define_method(&object, "setAttribute", set_attribute);
    engine.define_method(&object, "getAttribute", get_attribute);
    engine.define_method(&object, "appendChild", append_child);
    engine.define_method(&object, "removeChild", remove_child);
    engine.define_method(&object, "addEventListener", add_event_listener);
    engine.define_method(&object, "querySelector", query_selector);
    engine.define_method(&object, "querySelectorAll", query_selector_all);
    engine.define_method(&object, "getElementsByTagName", get_elements_by_tag_name);
    engine.define_getter(&object, "textContent", get_text_content);
    engine.define_setter(&object, "textContent", set_text_content);
    engine.define_getter(&object, "className", get_class_name);
    engine.define_setter(&object, "className", set_class_name);
    engine.define_getter(&object, "id", get_id);
    engine.define_setter(&object, "id", set_id);
    engine.define_getter(&object, "tagName", get_tag_name);

    let class_list = engine.create_object();
    engine.set_host_handle(&class_list, id.0 as u64);
    engine.define_method(&class_list, "add", class_add);
    engine.define_method(&class_list, "remove", class_remove);
    engine.define_method(&class_list, "contains", class_contains);
    engine.define_method(&class_list, "toggle", class_toggle);
    engine.set_property_value(&object, "classList", class_list);
    object
}

// ------------------------------------------------------------------ helpers

fn node_of(engine: &Engine, value: &Value) -> Option<NodeId> {
    let id = NodeId(engine.host_handle(value)? as usize);
    // A handle must point into the live arena: page code cannot forge one,
    // but a stale object could outlive a load.
    let dom = engine.host::<Document>()?;
    if id.0 < dom.len() { Some(id) } else { None }
}

fn text_arg(engine: &Engine, args: &[Value], index: usize) -> String {
    args.get(index)
        .map(|value| value.to_js_string(engine.heap()))
        .unwrap_or_default()
}

fn first_element(dom: &Document, root: NodeId, tag: &str) -> Option<NodeId> {
    dom.descendants(root)
        .into_iter()
        .find(|&id| dom.element(id).is_some_and(|element| element.tag == tag))
}

fn detach(dom: &mut Document, id: NodeId) {
    if let Some(parent) = dom.parent(id) {
        dom.node_mut(parent).children.retain(|child| *child != id);
        dom.node_mut(id).parent = None;
    }
}

fn is_ancestor(dom: &Document, ancestor: NodeId, node: NodeId) -> bool {
    let mut current = Some(node);
    while let Some(id) = current {
        if id == ancestor {
            return true;
        }
        current = dom.parent(id);
    }
    false
}

/// Elements under `this` matching `#id`, `.class` or a tag name. Only those
/// three selector forms are understood.
fn find_matching(engine: &Engine, this: &Value, selector: &str) -> Vec<NodeId> {
    let selector = selector.trim();
    if selector.is_empty() {
        return Vec::new();
    }
    let root = node_of(engine, this).unwrap_or(Document::ROOT);
    let Some(dom) = engine.host::<Document>() else {
        return Vec::new();
    };
    let (kind, wanted) = if let Some(rest) = selector.strip_prefix('#') {
        (b'#', String::from(rest))
    } else if let Some(rest) = selector.strip_prefix('.') {
        (b'.', String::from(rest))
    } else {
        (b't', selector.to_ascii_lowercase())
    };
    let mut nodes = dom.descendants(root);
    if !nodes.is_empty() {
        nodes.remove(0);
    }
    nodes
        .into_iter()
        .filter(|&id| {
            let Some(element) = dom.element(id) else {
                return false;
            };
            match kind {
                b'#' => element.id() == Some(wanted.as_str()),
                b'.' => element.has_class(&wanted),
                _ => element.tag == wanted,
            }
        })
        .collect()
}

// ------------------------------------------------------------------ document

fn get_element_by_id(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let wanted = text_arg(engine, args, 0);
    let found = engine.host::<Document>().and_then(|dom| {
        dom.descendants(Document::ROOT)
            .into_iter()
            .find(|&id| dom.element(id).and_then(|element| element.id()) == Some(wanted.as_str()))
    });
    Ok(match found {
        Some(id) => element_object(engine, id),
        None => Value::Null,
    })
}

fn query_selector(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let selector = text_arg(engine, args, 0);
    Ok(match find_matching(engine, &this, &selector).first() {
        Some(id) => element_object(engine, *id),
        None => Value::Null,
    })
}

fn query_selector_all(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let selector = text_arg(engine, args, 0);
    let values: Vec<Value> = find_matching(engine, &this, &selector)
        .into_iter()
        .map(|id| element_object(engine, id))
        .collect();
    let array = engine.heap_mut().alloc_array(values);
    Ok(Value::Object(array))
}

fn get_elements_by_tag_name(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let tag = text_arg(engine, args, 0).to_ascii_lowercase();
    let root = node_of(engine, &this).unwrap_or(Document::ROOT);
    let found = engine
        .host::<Document>()
        .map(|dom| {
            let mut nodes = dom.descendants(root);
            if !nodes.is_empty() {
                nodes.remove(0);
            }
            nodes
                .into_iter()
                .filter(|&id| dom.element(id).is_some_and(|element| element.tag == tag))
                .collect::<Vec<NodeId>>()
        })
        .unwrap_or_default();
    let values: Vec<Value> = found
        .into_iter()
        .map(|id| element_object(engine, id))
        .collect();
    let array = engine.heap_mut().alloc_array(values);
    Ok(Value::Object(array))
}

fn create_element(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let tag = text_arg(engine, args, 0).trim().to_ascii_lowercase();
    let Some(id) = engine.host_mut::<Document>().map(|dom| {
        dom.create_detached(NodeKind::Element(iron_dom::ElementData {
            tag: String::from(&tag),
            attributes: Vec::new(),
        }))
    }) else {
        return Ok(Value::Null);
    };
    Ok(element_object(engine, id))
}

fn create_text_node(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = text_arg(engine, args, 0);
    let Some(id) = engine
        .host_mut::<Document>()
        .map(|dom| dom.create_detached(NodeKind::Text(text)))
    else {
        return Ok(Value::Null);
    };
    Ok(element_object(engine, id))
}

fn add_event_listener(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let event = text_arg(engine, args, 0);
    let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !matches!(callback, Value::Object(_)) {
        return Ok(Value::Undefined);
    }
    let pair = engine
        .heap_mut()
        .alloc_array(alloc::vec![Value::str(&event), callback]);
    if let Value::Object(list) = engine.global_value("$iron_ready") {
        let length = match engine.heap().get_property(list, "length") {
            Value::Number(length) if length > 0.0 => length as usize,
            _ => 0,
        };
        engine
            .heap_mut()
            .set_property(list, &length.to_string(), Value::Object(pair));
    }
    Ok(Value::Undefined)
}

/// Calls the listeners registered for `event_name`. Only registered callbacks
/// fire: nothing bubbles and there is no capture phase.
fn dispatch(engine: &mut Engine, event_name: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let Value::Object(list) = engine.global_value("$iron_ready") else {
        return errors;
    };
    let entries = engine.heap().array_elements(list).unwrap_or_default();
    for entry in entries {
        let Value::Object(pair) = entry else {
            continue;
        };
        let items = engine.heap().array_elements(pair).unwrap_or_default();
        let Some(Value::Str(name)) = items.first() else {
            continue;
        };
        if &**name != event_name {
            continue;
        }
        let Some(callback) = items.get(1).cloned() else {
            continue;
        };
        let event = engine.object(&[("type", Value::str(event_name))]);
        if let Err(error) = engine.call_function(callback, Value::Undefined, alloc::vec![event]) {
            errors.push(format!("{event_name}: {error}"));
        }
    }
    errors
}

// ------------------------------------------------------------------ element

fn element_id(engine: &Engine, this: &Value) -> Option<NodeId> {
    node_of(engine, this)
}

fn get_text_content(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let text = match element_id(engine, &this) {
        Some(id) => engine
            .host::<Document>()
            .map(|dom| dom.text_content(id))
            .unwrap_or_default(),
        None => String::new(),
    };
    Ok(Value::str(&text))
}

fn set_text_content(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = text_arg(engine, args, 0);
    if let Some(id) = element_id(engine, &this)
        && let Some(dom) = engine.host_mut::<Document>()
    {
        dom.node_mut(id).children.clear();
        dom.append_text(id, &text);
    }
    Ok(Value::Undefined)
}

fn get_class_name(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let name = match element_id(engine, &this) {
        Some(id) => engine
            .host::<Document>()
            .and_then(|dom| dom.element(id))
            .and_then(|element| element.attr("class"))
            .map(Value::str),
        None => None,
    };
    Ok(name.unwrap_or_else(|| Value::str("")))
}

fn set_class_name(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = text_arg(engine, args, 0);
    write_attribute(engine, &this, "class", &value);
    Ok(Value::Undefined)
}

fn get_id(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let id = match element_id(engine, &this) {
        Some(node) => engine
            .host::<Document>()
            .and_then(|dom| dom.element(node))
            .and_then(|element| element.attr("id"))
            .map(Value::str),
        None => None,
    };
    Ok(id.unwrap_or_else(|| Value::str("")))
}

fn set_id(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = text_arg(engine, args, 0);
    write_attribute(engine, &this, "id", &value);
    Ok(Value::Undefined)
}

fn get_tag_name(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let tag = match element_id(engine, &this) {
        Some(id) => engine
            .host::<Document>()
            .and_then(|dom| dom.element(id))
            .map(|element| element.tag.to_ascii_uppercase()),
        None => None,
    };
    Ok(tag.map_or_else(|| Value::str(""), |tag| Value::str(&tag)))
}

fn set_attribute(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let name = text_arg(engine, args, 0);
    let value = text_arg(engine, args, 1);
    write_attribute(engine, &this, &name, &value);
    Ok(Value::Undefined)
}

fn get_attribute(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let name = text_arg(engine, args, 0);
    let found = match element_id(engine, &this) {
        Some(id) => engine
            .host::<Document>()
            .and_then(|dom| dom.element(id))
            .and_then(|element| element.attr(&name))
            .map(Value::str),
        None => None,
    };
    Ok(found.unwrap_or(Value::Null))
}

fn write_attribute(engine: &mut Engine, this: &Value, name: &str, value: &str) {
    if let Some(id) = node_of(engine, this)
        && let Some(dom) = engine.host_mut::<Document>()
        && let NodeKind::Element(element) = &mut dom.node_mut(id).kind
    {
        match element
            .attributes
            .iter_mut()
            .find(|attribute| attribute.name == name)
        {
            Some(attribute) => attribute.value = String::from(value),
            None => element.attributes.push(Attribute {
                name: String::from(name),
                value: String::from(value),
            }),
        }
    }
}

fn append_child(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let Some(parent) = node_of(engine, &this) else {
        return Ok(Value::Undefined);
    };
    let child = args.first().cloned().unwrap_or(Value::Undefined);
    let Some(child_id) = node_of(engine, &child) else {
        return Ok(child);
    };
    if let Some(dom) = engine.host_mut::<Document>()
        && child_id != parent
        && !is_ancestor(dom, child_id, parent)
    {
        dom.insert(parent, child_id);
    }
    Ok(child)
}

fn remove_child(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let child = args.first().cloned().unwrap_or(Value::Undefined);
    if let (Some(parent), Some(child_id)) = (node_of(engine, &this), node_of(engine, &child))
        && let Some(dom) = engine.host_mut::<Document>()
    {
        if dom.parent(child_id) == Some(parent) {
            detach(dom, child_id);
        }
    }
    Ok(child)
}

// ------------------------------------------------------------------ classList

fn element_classes(dom: &Document, id: NodeId) -> Vec<String> {
    dom.element(id)
        .map(|element| element.classes().map(String::from).collect())
        .unwrap_or_default()
}

fn write_classes(dom: &mut Document, id: NodeId, classes: &[String]) {
    let joined = classes.join(" ");
    if let NodeKind::Element(element) = &mut dom.node_mut(id).kind {
        match element
            .attributes
            .iter_mut()
            .find(|attribute| attribute.name == "class")
        {
            Some(attribute) => attribute.value = joined,
            None => element.attributes.push(Attribute {
                name: String::from("class"),
                value: joined,
            }),
        }
    }
}

fn class_add(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let name = text_arg(engine, args, 0);
    if let Some(id) = element_id(engine, &this)
        && let Some(dom) = engine.host_mut::<Document>()
    {
        let mut classes = element_classes(dom, id);
        if !classes.iter().any(|class| *class == name) {
            classes.push(name);
            write_classes(dom, id, &classes);
        }
    }
    Ok(Value::Undefined)
}

fn class_remove(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let name = text_arg(engine, args, 0);
    if let Some(id) = element_id(engine, &this)
        && let Some(dom) = engine.host_mut::<Document>()
    {
        let mut classes = element_classes(dom, id);
        classes.retain(|class| *class != name);
        write_classes(dom, id, &classes);
    }
    Ok(Value::Undefined)
}

fn class_contains(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let name = text_arg(engine, args, 0);
    let found = match element_id(engine, &this) {
        Some(id) => engine
            .host::<Document>()
            .and_then(|dom| dom.element(id))
            .is_some_and(|element| element.has_class(&name)),
        None => false,
    };
    Ok(Value::Bool(found))
}

fn class_toggle(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let name = text_arg(engine, args, 0);
    let mut added = false;
    if let Some(id) = element_id(engine, &this)
        && let Some(dom) = engine.host_mut::<Document>()
    {
        let mut classes = element_classes(dom, id);
        if classes.iter().any(|class| *class == name) {
            classes.retain(|class| *class != name);
        } else {
            classes.push(name);
            added = true;
        }
        write_classes(dom, id, &classes);
    }
    Ok(Value::Bool(added))
}

#[cfg(test)]
mod external_tests {
    use super::*;

    struct Files;

    impl Loader for Files {
        fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
            if path == "/www/app.js" {
                Ok(Vec::from(
                    &b"document.getElementById('a').textContent = 'cargado';"[..],
                ))
            } else {
                Err(String::from("no such file"))
            }
        }
    }

    #[test]
    fn external_script_loads_relative_to_the_page() {
        let source = "<body><p id='a'>hola</p><script src='app.js'></script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_page(&mut dom, "file:///www/page.html", &mut Files);
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(report.external, 1);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "cargado");
    }
}
