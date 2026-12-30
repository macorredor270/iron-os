//! Page scripts: finds the document's `<script>` elements, runs them with the
//! engine in `iron-js` and carries out what they ask of the outside (fetches,
//! modules, sockets, cookies, more scripts).
//!
//! The web APIs are written in JavaScript: `web.js` has events, timers, fetch,
//! streams of data and the rest of what has no document; `dom.js` the document
//! and the window, over the natives of `page_dom.rs`. They talk to this file
//! through the globals named `$iron_…`, which pages do not see listed.
//!
//! Limits: at most [`MAX_SCRIPTS`] scripts and [`MAX_SOURCE`] bytes of source
//! per page. A script that fails does not stop the next one.

use crate::browser::{self, Fetched, Loader, Post, Prefetched, document_base};
use crate::page_dom::{self as dom, View};
use crate::scrollers::Offsets;
use crate::websocket;
use core::sync::atomic::{AtomicU32, Ordering};

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use iron_dom::{Document, NodeId};
use iron_js::{Engine, JsError, Limits, Value};
use iron_net::url::Url;
use iron_net::websocket::Message;

/// What scripts asked of the browser while they ran.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asked {
    /// Where a script sent the page (`location.href =`, `replace`…).
    pub navigate: Option<String>,
    /// The last URL given to `history.pushState`/`replaceState`.
    pub pushed: Option<String>,
    /// `form.submit()`: the form, or the button it is sent with.
    pub submit: Option<NodeId>,
    /// `scrollTo()`: the new top of the window.
    pub scroll: Option<i32>,
    /// `scrollTop =` on a box: where all of them are now.
    pub boxes: Option<Offsets>,
}

/// What running a page's scripts produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptReport {
    /// Scripts that ran to completion.
    pub ran: usize,
    /// `<script src>` elements of the document, fetched or not.
    pub external: usize,
    /// One message per script that failed.
    pub errors: Vec<String>,
    /// `console.log` output, in order.
    pub logs: Vec<String>,
    pub asked: Asked,
}

/// What the page did with a user event.
#[derive(Debug, Default)]
pub struct Fired {
    /// The browser must not do what it does by itself.
    pub prevented: bool,
    pub asked: Asked,
    pub errors: Vec<String>,
}

/// What reaches a page from outside its scripts.
#[derive(Debug, Clone, Copy)]
pub enum Input<'a> {
    /// An event of the user on a node, with the key pressed or text typed.
    Event(NodeId, &'a str, &'a str),
    /// The window scrolled (`false`) or changed its size (`true`).
    View(View, bool),
    /// The user scrolled the box of a node; where all of them are.
    Boxes(&'a Offsets, NodeId),
}

/// Hands `input` to the page and lets it do what follows from it.
pub fn fire(
    engine: &mut Engine,
    dom: &mut Document,
    input: Input<'_>,
    page_url: &str,
    loader: &mut dyn Loader,
) -> Fired {
    let mut fired = Fired::default();
    let now = loader.now_ms();
    let mut loader = Some(loader);
    dom::lend(engine, dom, None);
    // Another window may have been the last one to use the loader.
    if let Some(loader) = loader.as_mut() {
        loader.top_level(page_url);
    }
    begin(engine, page_url, &mut loader, &mut fired.errors);
    match input {
        Input::Event(target, event, key) => {
            let args = vec![
                dom::element_object(engine, target),
                Value::str(event),
                Value::str(key),
            ];
            let go = call(engine, "$iron_fire", args, &mut fired.errors);
            fired.prevented = matches!(go, Value::Bool(false));
        }
        Input::Boxes(offsets, target) => {
            dom::set_boxes(engine, offsets);
            let args = vec![
                dom::element_object(engine, target),
                Value::str("scroll"),
                Value::str(""),
            ];
            call(engine, "$iron_fire", args, &mut fired.errors);
        }
        Input::View(view, resized) => {
            dom::set_view(engine, view);
            let args = vec![Value::Bool(resized)];
            call(engine, "$iron_view", args, &mut fired.errors);
        }
    }
    settle(engine, page_url, &mut loader, now, &mut fired.errors);
    fired.asked = take_asked(engine);
    dom::give_back(engine, dom);
    fired
}

/// Calls the host function `name` of `web.js` or `dom.js` as a task.
fn call(engine: &mut Engine, name: &str, args: Vec<Value>, errors: &mut Vec<String>) -> Value {
    let function = engine.global_value(name);
    let result = engine.call_function(function, Value::Undefined, args);
    // A task ends with its microtasks, also one that failed.
    let after = engine.run_microtasks();
    ended(
        engine,
        result.and_then(|value| after.map(|()| value)),
        errors,
    )
}

/// What a task gave back, its failures noted.
fn ended(engine: &mut Engine, result: Result<Value, JsError>, errors: &mut Vec<String>) -> Value {
    report_rejections(engine, errors);
    match result {
        Ok(value) => value,
        Err(error) => {
            errors.push(describe(engine, &error));
            Value::Undefined
        }
    }
}

/// `error` with what helps to find its cause.
/// The rejections nobody handled: the page hears of them, and so does whoever
/// reads the errors.
fn report_rejections(engine: &mut Engine, errors: &mut Vec<String>) {
    for (promise, reason, handled) in engine.take_unhandled() {
        let function = engine.global_value("$iron_unhandled");
        let args = vec![promise, reason, Value::Bool(handled)];
        if let Ok(Value::Str(message)) = engine.call_function(function, Value::Undefined, args)
            && !message.is_empty()
        {
            errors.push(message.to_string());
        }
        let _ = engine.run_microtasks();
    }
}

fn describe(engine: &mut Engine, error: &JsError) -> String {
    let mut message = error.to_string();
    if let Some(Value::Object(thrown)) = error.thrown
        && let Value::Str(stack) = engine.heap().get_property(thrown, "stack")
    {
        for line in stack
            .lines()
            .filter(|line| line.starts_with("    at "))
            .take(5)
        {
            message.push_str(&line.replacen("   at", "<", 1));
        }
    }
    if let Some(caught) = engine.take_last_caught() {
        message.push_str(&format!(" (caught: {caught})"));
    }
    let missing = engine.take_missing();
    if !missing.is_empty() {
        message.push_str(&format!(" (missing: {})", missing.join(", ")));
    }
    message
}

/// The texts of a list the page's side returned.
fn texts(engine: &Engine, list: &Value) -> Vec<String> {
    let Value::Object(list) = list else {
        return Vec::new();
    };
    let items = engine.heap().array_elements(*list).unwrap_or_default();
    items
        .iter()
        .map(|item| item.to_js_string(engine.heap()))
        .collect()
}

/// Before anything of the page runs: nothing asked for yet, and the cookies
/// and names as they are now.
fn begin(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) {
    for name in ["$iron_navigate", "$iron_pushed", "$iron_submit"] {
        engine.set_global_value(name, Value::Undefined);
    }
    load_cookies(engine, page_url, loader, errors);
    call(engine, "$iron_names", Vec::new(), errors);
}

fn take_asked(engine: &mut Engine) -> Asked {
    let text = |name: &str| match engine.global_value(name) {
        Value::Str(text) => Some(text.to_string()),
        _ => None,
    };
    let (navigate, pushed) = (text("$iron_navigate"), text("$iron_pushed"));
    let submit = engine.global_value("$iron_submit");
    Asked {
        navigate,
        pushed,
        submit: dom::node_of(engine, &submit),
        scroll: dom::take_scroll(engine),
        boxes: dom::take_boxes(engine),
    }
}

/// An id for the loader that no other page's fetch or socket has; below the
/// range of `Prefetched`.
fn wire_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed) & 0x7fff_ffff
}

/// Cancels what the page has in the loader.
pub(crate) fn leave(engine: &mut Engine, loader: &mut dyn Loader) {
    let list = call(engine, "$iron_wires", Vec::new(), &mut Vec::new());
    for wire in texts(engine, &list) {
        if let Ok(wire) = wire.parse() {
            loader.cancel(wire);
        }
    }
}

/// Rounds of work a page may chain in one go.
const ROUNDS: usize = 16;
/// How long a load waits for what scripts fetch.
const LOAD_WAIT_MS: u64 = 30_000;
/// ... and how long with no answer at all.
const LOAD_QUIET_MS: u64 = 10_000;
/// How long a load spends running timers before it leaves animation frames for
/// later: an animation would otherwise play out before anybody sees it. Other
/// timers still run, as a slow machine needs the content they bring.
const LOAD_BUSY_MS: u64 = 10_000;

/// Brings what scripts wait for until none is left; whether any did.
fn pump(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) -> bool {
    let mut any = false;
    for _ in 0..ROUNDS {
        let mut ran = pump_imports(engine, page_url, loader, errors);
        ran |= pump_pictures(engine, page_url, loader, errors);
        ran |= pump_media(engine, page_url, loader, errors);
        ran |= pump_scripts(engine, page_url, loader, errors);
        store_cookies(engine, page_url, loader, errors);
        if pump_fetches(engine, page_url, loader, errors) {
            // The answers may have brought cookies.
            load_cookies(engine, page_url, loader, errors);
            ran = true;
        }
        if !ran {
            break;
        }
        any = true;
    }
    any
}

/// The page's event loop until it rests or leaves. Without a clock (`now`),
/// and while loading, time jumps to the next timer.
// shortcut: the limits are rounds and interpreter steps, not time, so a page
// cannot loop for ever but a slow server still blocks.
fn settle(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    now: Option<u64>,
    errors: &mut Vec<String>,
) -> Option<u64> {
    let mut next = None;
    let mut rounds = 0;
    let time = |loader: &mut Option<&mut dyn Loader>| loader.as_deref_mut()?.now_ms();
    let began = time(loader);
    // When an answer last came in, and when a timer last ran.
    let (mut heard, mut mark) = (began.unwrap_or(0), began.unwrap_or(0));
    let mut busy = 0;
    while rounds < ROUNDS {
        let pumped = pump(engine, page_url, loader, errors);
        let mut ran = pumped;
        if matches!(engine.global_value("$iron_navigate"), Value::Str(_)) {
            break;
        }
        ran |= call(engine, "$iron_settle", Vec::new(), errors).truthy();
        ran |= pump_sockets(engine, page_url, loader, errors);
        let clock = time(loader).unwrap_or(0);
        if pumped {
            heard = clock;
        }
        // A loading page waits for its answers, but not for ever, and not for
        // one that stays silent (a long poll, an event stream).
        let waiting = now.is_none()
            && clock.saturating_sub(began.unwrap_or(0)) < LOAD_WAIT_MS
            && clock.saturating_sub(heard) < LOAD_QUIET_MS
            && call(engine, "$iron_awaited", Vec::new(), errors).truthy();
        // Time only jumps to a later timer with nothing in the air: a
        // timeout must not beat the answer it guards.
        let limit = waiting.then(|| clock.saturating_sub(mark));
        let timers;
        let start = time(loader).unwrap_or(0);
        let mut spent = 0;
        (timers, next) = run_timers(engine, now, limit, errors, &mut || {
            spent = time(loader).unwrap_or(0).saturating_sub(start);
            now.is_none() && busy + spent >= LOAD_BUSY_MS
        });
        busy += spent;
        if timers {
            mark = clock;
        }
        // A timer or an observer may have asked for more: send it first.
        let unsent = call(engine, "$iron_unsent", Vec::new(), errors).truthy();
        if waiting {
            // Sleep even if timers ran: a chain of them must not spin.
            if !(pumped || unsent)
                && let Some(loader) = loader.as_deref_mut()
            {
                loader.wait_fetch();
            }
        } else if !(ran || timers || unsent) {
            break;
        }
        // Without a clock the rounds are the only bound.
        if !waiting || began.is_none() {
            rounds += 1;
        }
    }
    store_cookies(engine, page_url, loader, errors);
    let caught = call(engine, "$iron_errors", Vec::new(), errors);
    errors.extend(texts(engine, &caught));
    next
}

fn load_cookies(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) {
    if let Some(loader) = loader.as_mut() {
        let jar = Value::str(&loader.cookies(page_url));
        call(engine, "$iron_cookies", vec![jar], errors);
    }
}

/// Hands the assignments to `document.cookie` to the jar, one by one.
fn store_cookies(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) {
    let Some(host) = loader.as_mut() else {
        return;
    };
    let written = call(engine, "$iron_cookies", Vec::new(), errors);
    let written = texts(engine, &written);
    if written.is_empty() {
        return;
    }
    for cookie in &written {
        host.set_cookie(page_url, cookie);
    }
    load_cookies(engine, page_url, loader, errors);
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

const MAX_SCRIPTS: usize = 256;
const MAX_SOURCE: usize = 32 * 1024 * 1024;
/// Largest body a script can read through `fetch`, in bytes.
const MAX_FETCH_BODY: usize = 8 * 1024 * 1024;

/// The module registry, which `iron-js` links through, and Encrypted Media
/// Extensions.
///
/// Encrypted Media Extensions are implemented for **Clear Key**
/// (`org.w3.clearkey`), the open key system defined by the W3C: IRON negotiates
/// the configuration, creates sessions, turns `keyids` init data into a licence
/// request and keeps the keys a Clear Key licence delivers. There is no
/// Content Decryption Module and no media pipeline yet, so keys are held for
/// the future decoder instead of decrypting anything.
///
/// Widevine, PlayReady and FairPlay are proprietary CDMs that need a licence
/// and third-party binaries, so every request for them rejects with
/// `NotSupportedError` — the same answer a browser without those CDMs gives.
const PRELUDE_JS: &str = r##"
var $iron_modules = {}, $iron_module_errors = [], $iron_imports = [],
    $iron_import_id = 0, $iron_importing = {};
function $iron_has(key) { return Object.prototype.hasOwnProperty.call($iron_modules, key); }
function $iron_define(key, url, factory, deps, tla) {
  // `state`: 0 new, 1 on the stack of the linking walk, 2 in a finished cycle group.
  $iron_modules[key] = { url: url, factory: factory, deps: deps, tla: tla,
    async: false, state: 0, ns: null, done: null, root: null, stars: [] };
}
// Links the graph under `key` and schedules its evaluation, as the spec does
// (Tarjan's strongly connected components): a module waits for what it imports,
// except along the edge that closes a cycle, and an importer from outside a
// cycle waits for the whole of it. Synchronous modules run in import order.
function $iron_require(key) {
  var index = 0, stack = [], linked = [], previous = null;
  function visit(key) {
    if (!$iron_has(key)) throw new TypeError('no se pudo cargar ' + key);
    var m = $iron_modules[key];
    if (m.state) return m;
    m.state = 1; m.index = m.low = index++; m.ns = {}; m.done = null; m.stars = [];
    m.async = m.tla;
    stack.push(m);
    var waits = [];
    Object.keys(m.deps).forEach(function (spec) {
      var d = visit(m.deps[spec]);
      if (d.state === 1) {
        m.low = Math.min(m.low, d.low);
        if (d.done) waits.push(d.done);
      } else {
        waits.push(d.root.done);
      }
      if (d.async) m.async = true;
    });
    var open, fail, gate = new Promise(function (resolve, reject) { open = resolve; fail = reject; });
    m.done = m.factory(
      function (name, get) {
        Object.defineProperty(m.ns, name, { get: get, enumerable: true, configurable: true });
      },
      function (spec) { return spec === undefined ? gate : $iron_modules[m.deps[spec]].ns; },
      function (from) { m.stars.push(from); },
      { url: m.url },
      function (spec, options) { return $iron_import(m.url, spec, options); },
      []
    );
    linked.push(m);
    if (previous) waits.push(previous);
    if (!m.async) previous = m.done;
    Promise.all(waits).then(open, fail);
    if (m.low === m.index) {
      var member;
      do { member = stack.pop(); member.state = 2; member.root = m; } while (member !== m);
    }
    return m;
  }
  try {
    var top = visit(key);
  } catch (error) {
    stack.forEach(function (m) { m.state = 0; });
    return Promise.reject(error);
  }
  // `export * from`, once every name exists; repeated because stars chain.
  var more = true;
  while (more) {
    more = false;
    linked.forEach(function (m) {
      m.stars.forEach(function (from) {
        Object.keys(from).forEach(function (name) {
          if (name === 'default' || Object.prototype.hasOwnProperty.call(m.ns, name)) return;
          Object.defineProperty(m.ns, name,
            { get: function () { return from[name]; }, enumerable: true, configurable: true });
          more = true;
        });
      });
    });
  }
  return top.root.done.then(function () { return top.ns; });
}
function $iron_module_start(key) {
  $iron_require(key).catch(function (e) { $iron_module_errors.push(String(e)); });
}
function $iron_import(referrer, spec, options) {
  return new Promise(function (resolve, reject) {
    var attributes = (options && options.with) || {};
    spec = String(spec);
    Object.keys(attributes).forEach(function (name) {
      if (name !== 'type' || attributes[name] !== 'json') {
        throw new TypeError('unsupported import attribute');
      }
      spec += '\0json';
    });
    $iron_imports.push([++$iron_import_id, referrer, spec, resolve, reject]);
  });
}
function $iron_import_next() {
  var request = $iron_imports.shift();
  if (request) $iron_importing[request[0]] = request;
  return request;
}
function $iron_import_settle(id, key, error) {
  var request = $iron_importing[id];
  delete $iron_importing[id];
  if (error) request[4](new TypeError(error));
  else $iron_require(key).then(request[3], request[4]);
}
// `<script type="importmap">`: the address of a bare name, by the longest match.
var $iron_import_map = {};
function $iron_mapped(spec, from) {
  function look(names) {
    var best = '';
    Object.keys(names || {}).forEach(function (name) {
      var fits = name === spec || (name.slice(-1) === '/' && spec.slice(0, name.length) === name);
      if (fits && name.length > best.length) best = name;
    });
    return best && names[best] ? names[best] + spec.slice(best.length) : '';
  }
  var scopes = $iron_import_map.scopes || {}, found = '';
  Object.keys(scopes).sort(function (a, b) { return b.length - a.length; }).forEach(function (scope) {
    if (!found && from.indexOf(new URL(scope, document.baseURI).href) === 0) found = look(scopes[scope]);
  });
  found = found || look($iron_import_map.imports);
  if (!found && spec.slice(0, 5) === 'blob:') return $iron_held_module(spec);
  return found ? new URL(found, document.baseURI).href : spec;
}
// `import()` in a classic script resolves against the script.
function $iron_import_classic(spec, options) { return $iron_import($iron_origin(), spec, options); }
(function () {
  function failure(name, message) {
    var error = new Error(message || ("The key system '" + name + "' is not supported"));
    error.name = name;
    return error;
  }

  function later(callback, event) {
    if (typeof callback === "function") {
      setTimeout(function () { callback(event); }, 0);
    }
  }

  function bytes(text) {
    var out = [];
    for (var i = 0; i < text.length; i += 1) out.push(text.charCodeAt(i) & 255);
    return new Uint8Array(out);
  }

  function textOf(data) {
    if (typeof data === "string") return data;
    var view = data === null || data === undefined ? [] : data;
    return new TextDecoder().decode(new Uint8Array(view));
  }

  var alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
  function base64url(text) {
    var clean = String(text);
    while (clean.length > 0 && clean.charAt(clean.length - 1) === "=") {
      clean = clean.substring(0, clean.length - 1);
    }
    var bits = 0;
    var value = 0;
    var out = [];
    for (var i = 0; i < clean.length; i += 1) {
      var character = clean.charAt(i);
      if (character === "+") character = "-";
      else if (character === "/") character = "_";
      var digit = alphabet.indexOf(character);
      if (digit < 0) return [];
      value = (value << 6) | digit;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out.push((value >> bits) & 255);
      }
    }
    return out;
  }

  function newSession() {
    var closed = false;
    var ids = [];
    var material = {};
    var statuses = {};
    var statusMap = { size: 0 };
    statusMap.get = function (id) { return statuses[id]; };
    statusMap.has = function (id) { return statuses[id] !== undefined; };
    statusMap.forEach = function (callback) {
      for (var id in statuses) callback(statuses[id], id, statusMap);
    };
    var session = {
      sessionId: "",
      expiration: NaN,
      keyStatuses: statusMap,
      onmessage: null,
      onkeystatuseschange: null,
      generateRequest: function (initDataType, initData) {
        if (closed) return Promise.reject(failure("InvalidStateError", "The session is closed"));
        if (String(initDataType).toLowerCase() !== "keyids") {
          return Promise.reject(failure("NotSupportedError", "Only keyids init data is supported"));
        }
        var request;
        try {
          var parsed = JSON.parse(textOf(initData));
          ids = (parsed && parsed.kids) || [];
          request = JSON.stringify({ kids: ids, type: "keyids" });
        } catch (error) {
          return Promise.reject(failure("TypeError", "Invalid keyids init data"));
        }
        later(session.onmessage, {
          type: "message",
          messageType: "license-request",
          message: bytes(request)
        });
        return Promise.resolve();
      },
      update: function (response) {
        if (closed) return Promise.reject(failure("InvalidStateError", "The session is closed"));
        var license;
        try {
          license = JSON.parse(textOf(response));
        } catch (error) {
          return Promise.reject(failure("TypeError", "Invalid licence response"));
        }
        var keys = (license && license.keys) || [];
        for (var i = 0; i < keys.length; i += 1) {
          var kid = String(keys[i].kid || "");
          var value = String(keys[i].k || "");
          if (!kid || !value) continue;
          material[kid] = base64url(value);
          if (ids.length === 0 || ids.indexOf(kid) >= 0) statuses[kid] = "usable";
        }
        var size = 0;
        for (var id in statuses) size += 1;
        statusMap.size = size;
        later(session.onkeystatuseschange, { type: "keystatuseschange" });
        return Promise.resolve();
      },
      load: function () { return Promise.resolve(false); },
      remove: function () { return Promise.resolve(); },
      close: function () { closed = true; return Promise.resolve(); }
    };
    session.sessionId = "iron-clearkey-" + (sessionCounter += 1);
    return session;
  }

  var sessionCounter = 0;
  function newMediaKeys() {
    return {
      createSession: function () { return newSession(); },
      setServerCertificate: function () { return Promise.resolve(); },
      getStatusForPolicy: function () { return Promise.resolve("usable"); }
    };
  }

  if (typeof navigator !== "undefined") {
    navigator.requestMediaKeySystemAccess = function (keySystem, configurations) {
      var name = String(keySystem);
      if (name !== "org.w3.clearkey") {
        return Promise.reject(failure("NotSupportedError", "The key system '" + name + "' is not supported"));
      }
      if (!configurations || configurations.length === 0) {
        return Promise.reject(failure("TypeError", "A non-empty configuration list is required"));
      }
      var configuration = configurations[0] || {};
      return Promise.resolve({
        keySystem: name,
        getConfiguration: function () { return configuration; },
        createMediaKeys: function () { return Promise.resolve(newMediaKeys()); }
      });
    };
  }
  if (typeof window !== "undefined") {
    window.MediaKeys = function () { throw new TypeError("Illegal constructor"); };
    window.MediaKeySession = function () { throw new TypeError("Illegal constructor"); };
    window.MediaKeySystemAccess = function () { throw new TypeError("Illegal constructor"); };
  }
})();
"##;

const JAVASCRIPT_TYPES: &[&str] = &[
    "",
    "module",
    "text/javascript",
    "application/javascript",
    "application/x-javascript",
    "text/ecmascript",
    "application/ecmascript",
];

/// When a script of the document runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum When {
    Parsing,
    Parsed,
    Any,
}

/// A script to run: `code` is what is inside the element.
struct Script {
    node: NodeId,
    src: Option<String>,
    code: String,
    module: bool,
    when: When,
}

/// Where a `<script src>` points.
enum Resolved {
    Network(String),
    File(String),
    /// A `data:` address, whole.
    Data(String),
}

impl Resolved {
    fn url(&self) -> String {
        match self {
            Resolved::Network(url) | Resolved::Data(url) => url.clone(),
            Resolved::File(path) => format!("file://{path}"),
        }
    }
}

/// Scripts in document order, plus how many `<script src>` elements the page
/// has (whether or not they will be fetched).
fn collect(dom: &Document, include_external: bool) -> (Vec<Script>, usize) {
    let mut scripts = Vec::new();
    let mut external = 0usize;
    for id in dom.descendants(Document::ROOT) {
        let Some(element) = dom.element(id) else {
            continue;
        };
        // A module-capable browser never runs `<script nomodule>`.
        if element.tag != "script" || element.attr("nomodule").is_some() {
            continue;
        }
        let kind = element.attr("type").unwrap_or("").trim();
        let kind = kind.to_ascii_lowercase();
        if !JAVASCRIPT_TYPES.contains(&kind.as_str()) {
            continue;
        }
        let module = kind == "module";
        let src = element.attr("src").map(|src| String::from(src.trim()));
        let code = dom.text_content(id);
        match &src {
            Some(src) if src.is_empty() => continue,
            Some(_) => external += 1,
            None if code.trim().is_empty() => continue,
            None => {}
        }
        if (src.is_some() && !include_external) || scripts.len() == MAX_SCRIPTS {
            continue;
        }
        let waits = module || src.is_some();
        let when = if waits && element.attr("async").is_some() {
            When::Any
        } else if module || (src.is_some() && element.attr("defer").is_some()) {
            When::Parsed
        } else {
            When::Parsing
        };
        scripts.push(Script {
            node: id,
            src,
            code,
            module,
            when,
        });
    }
    (scripts, external)
}

/// Whether the page has code outside `<script>`: `onclick="…"` and the like.
fn has_handlers(dom: &Document) -> bool {
    dom.descendants(Document::ROOT)
        .into_iter()
        .filter_map(|id| dom.element(id))
        .flat_map(|element| &element.attributes)
        .any(|a| {
            a.name.starts_with("on")
                || (a.name == "href" && a.value.trim_start().starts_with("javascript:"))
        })
}

/// Runs the document's inline scripts, without a network.
pub fn run_inline(dom: &mut Document, page_url: &str, view: View) -> ScriptReport {
    run(dom, page_url, view, None).0
}

/// Runs inline and external scripts. `loader` supplies the network or file
/// system.
pub fn run_page(dom: &mut Document, page_url: &str, loader: &mut dyn Loader) -> ScriptReport {
    run_live(dom, page_url, View::default(), loader).0
}

/// Like [`run_page`], keeping the engine so that user events reach the page.
pub fn run_live(
    dom: &mut Document,
    page_url: &str,
    view: View,
    loader: &mut dyn Loader,
) -> (ScriptReport, Option<Engine>) {
    run(dom, page_url, view, Some(loader))
}

fn run(
    dom: &mut Document,
    page_url: &str,
    view: View,
    loader: Option<&mut dyn Loader>,
) -> (ScriptReport, Option<Engine>) {
    let (scripts, external) = collect(dom, loader.is_some());
    if scripts.is_empty() && !has_handlers(dom) {
        let report = ScriptReport {
            external,
            ..ScriptReport::default()
        };
        return (report, None);
    }
    let (mut report, engine) = execute(dom, page_url, view, scripts, loader);
    report.external = external;
    (report, Some(engine))
}

/// `scheme://host[:port]` of an http(s) URL; `None` for file/local pages.
fn origin_of(url: &str) -> Option<String> {
    let scheme_end = url.find("://")?;
    let scheme = url[..scheme_end].to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let rest = &url[scheme_end + 3..];
    let host_end = rest.find('/').unwrap_or(rest.len());
    Some(format!(
        "{scheme}://{}",
        rest[..host_end].to_ascii_lowercase()
    ))
}

fn cors_allows(page_url: &str, target: &str, headers: &[(String, String)]) -> bool {
    let (Some(page), Some(destination)) = (origin_of(page_url), origin_of(target)) else {
        return true;
    };
    if page == destination {
        return true;
    }
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("access-control-allow-origin"))
        .map(|(_, value)| {
            let value = value.trim();
            value == "*" || value == page
        })
        .unwrap_or(false)
}

/// Carries out what the page asked of its sockets and hands it what arrived.
/// `true` if a handler ran.
fn pump_sockets(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) -> bool {
    let Some(loader) = loader.as_deref_mut() else {
        return false;
    };
    let (mut ran, mut refused) = (false, Vec::new());
    let Value::Object(ops) = call(engine, "$iron_ws_take", Vec::new(), errors) else {
        return false;
    };
    for op in engine.heap().array_elements(ops).unwrap_or_default() {
        let Value::Object(op) = op else { continue };
        let items = engine.heap().array_elements(op).unwrap_or_default();
        let (Some(Value::Str(kind)), Some(Value::Number(id))) = (items.first(), items.get(1))
        else {
            continue;
        };
        let id = *id as u32;
        let wire = if &**kind == "open" {
            let wire = wire_id();
            let args = vec![Value::Number(f64::from(id)), Value::Number(f64::from(wire))];
            call(engine, "$iron_ws_wire", args, errors);
            wire
        } else {
            wired(engine, id, errors)
        };
        match (&**kind, items.get(2)) {
            ("open", Some(Value::Str(url))) => {
                let protocols = match items.get(3) {
                    Some(Value::Str(list)) => list.to_string(),
                    _ => String::new(),
                };
                let protocols: Vec<&str> = protocols.split(',').filter(|p| !p.is_empty()).collect();
                if loader.websocket(wire, page_url, url, &protocols).is_err() {
                    refused.push(id);
                }
            }
            ("send", Some(Value::Str(text))) => loader.websocket_send(wire, text),
            ("sendb", Some(Value::Str(raw))) => {
                loader.websocket_send_binary(wire, &latin1_bytes(raw))
            }
            ("close", Some(Value::Number(code))) => loader.websocket_close(wire, *code as u16),
            _ => {}
        }
    }
    for id in refused {
        socket_event(engine, id, "error", Value::Null, 0, 3, "", errors);
        socket_event(engine, id, "close", Value::Null, 1006, 3, "", errors);
        ran = true;
    }
    let Value::Object(ids) = call(engine, "$iron_ws_ids", Vec::new(), errors) else {
        return ran;
    };
    for id in engine.heap().array_elements(ids).unwrap_or_default() {
        let Ok(id) = id.to_js_string(engine.heap()).parse::<u32>() else {
            continue;
        };
        let (state, protocol, events) = loader.websocket_poll(wired(engine, id, errors));
        for event in events {
            let (kind, data, code) = match event {
                websocket::Event::Open => ("open", Value::Null, 0),
                websocket::Event::Message(Message::Text(text)) => ("message", Value::str(&text), 0),
                websocket::Event::Message(Message::Binary(bytes)) => {
                    let bytes = bytes.iter().map(|&b| Value::Number(f64::from(b))).collect();
                    let list = engine.heap_mut().alloc_array(bytes);
                    ("message", Value::Object(list), 0)
                }
                // `Event::Close` is what the page hears.
                websocket::Event::Message(Message::Close { .. }) => continue,
                websocket::Event::Error(_) => ("error", Value::Null, 0),
                websocket::Event::Close(code) => ("close", Value::Null, code),
            };
            socket_event(engine, id, kind, data, code, state, &protocol, errors);
            ran = true;
        }
    }
    ran
}

/// The loader's id of the page's socket `id`.
fn wired(engine: &mut Engine, id: u32, errors: &mut Vec<String>) -> u32 {
    let args = vec![Value::Number(f64::from(id))];
    match call(engine, "$iron_ws_wired", args, errors) {
        Value::Number(wire) => wire as u32,
        _ => u32::MAX,
    }
}

#[allow(clippy::too_many_arguments)]
fn socket_event(
    engine: &mut Engine,
    id: u32,
    kind: &str,
    data: Value,
    code: u16,
    state: u8,
    protocol: &str,
    errors: &mut Vec<String>,
) {
    let args = alloc::vec![
        Value::Number(f64::from(id)),
        Value::str(kind),
        data,
        Value::Number(f64::from(code)),
        Value::Number(f64::from(state)),
        Value::str(protocol),
    ];
    call(engine, "$iron_ws_event", args, errors);
}

/// Runs the timers that are due: whether any was, and the milliseconds until
/// the next. Animation frames wait once it is `late`.
fn run_timers(
    engine: &mut Engine,
    now: Option<u64>,
    limit: Option<u64>,
    errors: &mut Vec<String>,
    late: &mut dyn FnMut() -> bool,
) -> (bool, Option<u64>) {
    let value = |ms: Option<u64>| ms.map_or(Value::Null, |ms| Value::Number(ms as f64));
    let mut ran = false;
    // One timer a task, so that its microtasks run before the next one and
    // what it dropped can be collected.
    for first in core::iter::once(true).chain(core::iter::repeat(false)) {
        engine.collect_if_due();
        let args = vec![
            value(now),
            value(limit),
            Value::Bool(first),
            Value::Bool(late()),
        ];
        // The page's timers allocate the most: this task collects as it goes.
        let timers = engine.global_value("$iron_timers");
        let called = engine.call_task(timers, args);
        let Value::Object(result) = ended(engine, called, errors) else {
            // Look again soon: the wait is unknown after a failure.
            return (ran, Some(4));
        };
        let number = |at| match engine.heap().get_property(result, at) {
            Value::Number(number) => number,
            _ => -1.0,
        };
        let next = number("1");
        let next = (next >= 0.0).then_some(next as u64);
        if number("0") <= 0.0 {
            return (ran, next);
        }
        ran = true;
    }
    unreachable!("the chain never ends")
}

/// What a turn of a resting page's event loop did.
#[derive(Default)]
pub struct Turn {
    /// Something ran that may have changed the page.
    pub ran: bool,
    /// Milliseconds until the next timer is due.
    pub next: Option<u64>,
    pub asked: Asked,
    pub errors: Vec<String>,
}

/// Sockets and, given the host's clock, due timers of a page at rest.
pub fn poll_page(
    engine: &mut Engine,
    dom: &mut Document,
    page_url: &str,
    loader: &mut dyn Loader,
    now: Option<u64>,
) -> Turn {
    let mut turn = Turn::default();
    dom::lend(engine, dom, None);
    loader.top_level(page_url);
    let mut loader = Some(loader);
    turn.ran = pump_sockets(engine, page_url, &mut loader, &mut turn.errors);
    turn.ran |= pump_media(engine, page_url, &mut loader, &mut turn.errors);
    if pump_fetches(engine, page_url, &mut loader, &mut turn.errors) {
        store_cookies(engine, page_url, &mut loader, &mut turn.errors);
        load_cookies(engine, page_url, &mut loader, &mut turn.errors);
        turn.ran = true;
    }
    if now.is_some() {
        let timers;
        (timers, turn.next) = run_timers(engine, now, None, &mut turn.errors, &mut || false);
        turn.ran |= timers;
    }
    if turn.ran || !turn.errors.is_empty() {
        turn.ran = true;
        if now.is_some() {
            turn.next = settle(engine, page_url, &mut loader, now, &mut turn.errors);
        } else {
            pump(engine, page_url, &mut loader, &mut turn.errors);
        }
        turn.asked = take_asked(engine);
        begin(engine, page_url, &mut loader, &mut turn.errors);
    }
    dom::give_back(engine, dom);
    turn
}

/// Runs `source` in a page at rest and returns its value as text.
pub fn evaluate(engine: &mut Engine, dom: &mut Document, source: &str) -> String {
    dom::lend(engine, dom, None);
    let out = match engine.eval(source) {
        Ok(value) => value.to_js_string(engine.heap()),
        Err(error) => error.message,
    };
    dom::give_back(engine, dom);
    out
}

/// Bytes passed from a script as one character each.
pub(crate) fn latin1_bytes(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u8).collect()
}

/// A body for a script: text, or one character per byte (`true`) when it is
/// not UTF-8.
fn js_body(bytes: &[u8]) -> (Value, bool) {
    let bytes = &bytes[..bytes.len().min(MAX_FETCH_BODY)];
    match core::str::from_utf8(bytes) {
        Ok(text) => (Value::str(text), false),
        Err(_) => {
            let raw: String = bytes.iter().map(|&b| char::from(b)).collect();
            (Value::str(&raw), true)
        }
    }
}

/// A request of `fetch` or `XMLHttpRequest`, out of the engine.
struct Request {
    id: f64,
    url: String,
    method: String,
    body: Vec<u8>,
    content_type: String,
    headers: Vec<(String, String)>,
}

fn take_requests(engine: &mut Engine, errors: &mut Vec<String>) -> Vec<Request> {
    let Value::Object(list) = call(engine, "$iron_fetch_take", Vec::new(), errors) else {
        return Vec::new();
    };
    let heap = engine.heap();
    let items = |value: &Value| match value {
        Value::Object(id) => heap.array_elements(*id).unwrap_or_default(),
        _ => Vec::new(),
    };
    let text = |value: Option<&Value>| match value {
        Some(Value::Str(text)) => text.to_string(),
        _ => String::new(),
    };
    items(&Value::Object(list))
        .iter()
        .filter_map(|request| {
            let parts = items(request);
            let Some(Value::Number(id)) = parts.first() else {
                return None;
            };
            let body = text(parts.get(3));
            let headers = parts.get(5).map(&items).unwrap_or_default();
            Some(Request {
                id: *id,
                url: text(parts.get(1)),
                method: text(parts.get(2)).to_ascii_uppercase(),
                body: match parts.get(6) {
                    Some(Value::Bool(true)) => latin1_bytes(&body),
                    _ => body.into_bytes(),
                },
                content_type: text(parts.get(4)),
                headers: headers
                    .iter()
                    .map(|pair| {
                        let pair = items(pair);
                        (text(pair.first()), text(pair.get(1)))
                    })
                    .filter(|(name, _)| name != "content-type")
                    .collect(),
            })
        })
        .collect()
}

/// Answers the requests scripts made; whether there was any.
/// Brings the pictures that `<img>` elements wait for, and only then fires
/// their `load` (or `error`).
fn pump_pictures(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) -> bool {
    let mut wanted = Vec::new();
    while wanted.len() < browser::MAX_IMAGES {
        let element = call(engine, "$iron_next_picture", Vec::new(), errors);
        let Some(id) = dom::node_of(engine, &element) else {
            break;
        };
        let view = dom::view_of(engine);
        let Some(document) = dom::document(engine) else {
            break;
        };
        let base = browser::document_base(document, page_url);
        let src = browser::image_source(document, id, view);
        wanted.push((element, id, base, src));
    }
    if wanted.is_empty() {
        return false;
    }
    let address = |base: &str, src: &str| match browser::resolve_href(base, src) {
        browser::Target::Network(u) => Some(u),
        browser::Target::File(p) => Some(format!("file://{p}")),
        _ => None,
    };
    let ahead = wanted
        .iter()
        .filter_map(|(_, _, base, src)| {
            let src = src.as_deref().filter(|s| !s.starts_with("data:"))?;
            address(base, src)
                .filter(|u| !u.starts_with("file://") && dom::picture(engine, u).is_none())
        })
        .collect();
    let mut ahead = match loader.as_mut() {
        Some(loader) => Prefetched::new(&mut **loader, ahead),
        None => Prefetched::default(),
    };
    for (element, id, base, src) in wanted {
        let mut downloaded = None;
        let shown = src.as_deref().and_then(|src| {
            if let Some(data) = src.strip_prefix("data:") {
                let bytes = browser::decode_data_url(data)?;
                return Some((Rc::new(iron_image::decode(&bytes).ok()?), false));
            }
            let url = address(&base, src)?;
            let (image, moved) = dom::picture(engine, &url).unwrap_or_else(|| {
                let found = load_picture(page_url, &url, loader, &mut ahead);
                downloaded = Some((url.clone(), found.clone()));
                found
            });
            let origin = browser::origin(&url);
            let foreign =
                url.starts_with("file://") || moved || origin != browser::origin(page_url);
            Some((image?, foreign))
        });
        let shown = shown.filter(|(image, _)| dom::picture_fits(engine, image));
        let ok = Value::Bool(shown.is_some());
        dom::set_picture(engine, id, downloaded, shown);
        call(engine, "$iron_picture_done", vec![element, ok], errors);
    }
    true
}

/// Brings what `media.js` asked for.
fn pump_media(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) -> bool {
    let Some(loader) = loader.as_mut() else {
        return false;
    };
    let done = crate::media::pump(engine, page_url, &mut **loader, wire_id);
    let any = !done.is_empty();
    for (node, buffer, ok) in done {
        let element = dom::element_object(engine, node);
        let outcome = crate::media::outcome(engine, buffer, ok);
        let args = vec![element, Value::Number(f64::from(buffer)), outcome];
        call(engine, "$iron_media_done", args, errors);
    }
    any
}

fn load_picture(
    page_url: &str,
    url: &str,
    loader: &mut Option<&mut dyn Loader>,
    ahead: &mut Prefetched,
) -> dom::Picture {
    let Some(loader) = loader.as_mut() else {
        return (None, false);
    };
    let mut moved = false;
    let data = match url.strip_prefix("file://") {
        // Only a local page may read local files.
        Some(path) if page_url.starts_with("file://") || page_url.starts_with('/') => {
            loader.load(path).ok()
        }
        Some(_) => None,
        None => match ahead.fetch(&mut **loader, url) {
            Ok(f) if f.status < 400 && f.body.len() <= browser::MAX_IMAGE_BYTES => {
                moved = browser::origin(&f.url) != browser::origin(page_url);
                Some(f.body)
            }
            _ => None,
        },
    };
    (
        data.and_then(|d| iron_image::decode(&d).ok().map(Rc::new)),
        moved,
    )
}

/// Sends what scripts asked for and hands them the answers that are in, one
/// task each, in the order they were asked; whether there was any. It never
/// waits: what is in flight stays in the page (`$iron_flights`).
fn pump_fetches(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) -> bool {
    let mut ran = false;
    for request in take_requests(engine, errors) {
        let id = Value::Number(request.id);
        let wire = wire_id();
        match send(page_url, &request, wire, loader) {
            Ok((target, Some(result))) => {
                let method = &request.method;
                deliver(engine, page_url, id, &target, method, result, errors);
                ran = true;
            }
            Ok((target, None)) => {
                let wire = Value::Number(f64::from(wire));
                let args = vec![id, Value::str(&target), Value::str(&request.method), wire];
                call(engine, "$iron_flight", args, errors);
            }
            Err(message) => {
                call(
                    engine,
                    "$iron_fetch_reject",
                    vec![id, Value::str(&message)],
                    errors,
                );
                ran = true;
            }
        }
    }
    let Some(loader) = loader.as_deref_mut() else {
        return ran;
    };
    // Twice: polling one request moves the others on, also those already seen.
    for _ in 0..2 {
        let mut landed = false;
        for (id, target, method, wire) in flights(engine, errors) {
            if let Some(result) = loader.poll_fetch(wire) {
                let id = Value::Number(id);
                call(engine, "$iron_landed", vec![id.clone()], errors);
                deliver(engine, page_url, id, &target, &method, result, errors);
                landed = true;
            }
        }
        if landed {
            return true;
        }
    }
    ran
}

/// (page id, URL, method, loader id) of the requests in flight, oldest first.
fn flights(engine: &mut Engine, errors: &mut Vec<String>) -> Vec<(f64, String, String, u32)> {
    let list = call(engine, "$iron_flights", Vec::new(), errors);
    let heap = engine.heap();
    let items = |value: &Value| match value {
        Value::Object(id) => heap.array_elements(*id).unwrap_or_default(),
        _ => Vec::new(),
    };
    items(&list)
        .iter()
        .filter_map(|flight| match items(flight).as_slice() {
            [
                Value::Number(id),
                Value::Str(url),
                Value::Str(method),
                Value::Number(wire),
            ] => Some((*id, url.to_string(), method.to_string(), *wire as u32)),
            _ => None,
        })
        .collect()
}

/// Settles the promise of request `id` with what came back.
fn deliver(
    engine: &mut Engine,
    page_url: &str,
    id: Value,
    target: &str,
    method: &str,
    result: Result<Fetched, String>,
    errors: &mut Vec<String>,
) {
    let result = result
        .map_err(|_| format!("la petición {method} {target} falló"))
        .and_then(
            |response| match cors_allows(page_url, target, &response.headers) {
                true => Ok(response),
                false => Err(String::from("bloqueado por CORS")),
            },
        );
    match result {
        Ok(response) => {
            let (body, binary) = js_body(&response.body);
            let mut pairs = Vec::new();
            for (name, value) in &response.headers {
                let pair = vec![Value::str(&name.to_ascii_lowercase()), Value::str(value)];
                pairs.push(pair);
            }
            let args = vec![
                id,
                Value::Number(f64::from(response.status)),
                body,
                Value::str(&response.url),
                Value::str(&response.content_type),
                list_of_pairs(engine, pairs),
                Value::Bool(binary),
            ];
            call(engine, "$iron_fetch_resolve", args, errors);
        }
        Err(message) => {
            let args = vec![id, Value::str(&message)];
            call(engine, "$iron_fetch_reject", args, errors);
        }
    }
}

fn list_of_pairs(engine: &mut Engine, pairs: Vec<Vec<Value>>) -> Value {
    let heap = engine.heap_mut();
    let pairs = pairs
        .into_iter()
        .map(|pair| Value::Object(heap.alloc_array(pair)))
        .collect();
    Value::Object(heap.alloc_array(pairs))
}

/// Carries out one request.
// shortcut: a cross-origin request is sent and then judged by its answer,
// without a preflight; ask with OPTIONS first when servers depend on it.
fn send(
    page_url: &str,
    request: &Request,
    wire: u32,
    loader: &mut Option<&mut dyn Loader>,
) -> Result<(String, Option<Result<Fetched, String>>), String> {
    let method = request.method.as_str();
    let loader = loader.as_deref_mut().ok_or("sin red")?;
    match resolve_source(page_url, &request.url).ok_or("URL no soportada")? {
        Resolved::Network(target) => {
            let mut headers = request.headers.clone();
            // A page may not claim to be another one.
            headers.retain(|(name, _)| !name.eq_ignore_ascii_case("origin"));
            let reads = matches!(method, "GET" | "HEAD");
            let own = origin_of(page_url);
            if let Some(own) = own.filter(|own| !reads || origin_of(&target).as_ref() != Some(own))
            {
                headers.push((String::from("Origin"), own));
            }
            let started = if method == "GET" && headers.is_empty() {
                loader.start_fetch(wire, &target)
            } else {
                let post = Post {
                    method: String::from(method),
                    content_type: match request.content_type.as_str() {
                        "" if method != "GET" && method != "HEAD" => {
                            String::from("application/x-www-form-urlencoded")
                        }
                        own => String::from(own),
                    },
                    body: request.body.clone(),
                    headers,
                };
                loader.start_post(wire, &target, &post)
            };
            Ok((target, started))
        }
        Resolved::Data(_) => Err(String::from("URL no soportada")),
        Resolved::File(_) if method != "GET" => Err(String::from("solo GET para archivos locales")),
        Resolved::File(_) if origin_of(page_url).is_some() => {
            Err(String::from("una página remota no puede leer archivos"))
        }
        Resolved::File(path) => {
            let url = format!("file://{path}");
            let file = Fetched {
                url: url.clone(),
                status: 200,
                content_type: String::new(),
                body: loader
                    .load(&path)
                    .map_err(|_| format!("no se pudo leer {path}"))?,
                security: String::new(),
                headers: Vec::new(),
            };
            Ok((url, Some(Ok(file))))
        }
    }
}

/// Runs the scripts the page added that had to be brought.
fn pump_scripts(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) -> bool {
    let Value::Object(list) = call(engine, "$iron_scripts", Vec::new(), errors) else {
        return false;
    };
    let mut scripts = Vec::new();
    for entry in engine.heap().array_elements(list).unwrap_or_default() {
        let Value::Object(entry) = entry else {
            continue;
        };
        let parts = engine.heap().array_elements(entry).unwrap_or_default();
        let (Some(node), Some(Value::Str(src)), Some(Value::Str(code))) = (
            parts.first().and_then(|node| dom::node_of(engine, node)),
            parts.get(1),
            parts.get(3),
        ) else {
            continue;
        };
        scripts.push(Script {
            node,
            src: (!src.is_empty()).then(|| src.to_string()),
            code: code.to_string(),
            module: parts.get(2).is_some_and(Value::truthy),
            when: When::Any,
        });
    }
    if scripts.is_empty() {
        return false;
    }
    let mut ahead = prefetch(page_url, scripts.iter(), loader);
    for script in scripts {
        let name = script.src.clone().unwrap_or_else(|| String::from("módulo"));
        let ran = run_script(
            engine, page_url, page_url, script, &mut ahead, loader, errors,
        );
        if let Err(error) = ran {
            errors.push(format!("{name}: {error}"));
        }
    }
    true
}

/// Downloads the external scripts among `scripts` side by side.
fn prefetch<'a>(
    base: &str,
    scripts: impl Iterator<Item = &'a Script>,
    loader: &mut Option<&mut dyn Loader>,
) -> Prefetched {
    let urls = scripts
        .filter_map(|script| match resolve_source(base, script.src.as_ref()?) {
            Some(Resolved::Network(url)) => Some(url),
            _ => None,
        })
        .collect();
    match loader.as_mut() {
        Some(loader) => Prefetched::new(&mut **loader, urls),
        None => Prefetched::default(),
    }
}

/// Runs one script of the page, bringing its code first if it is external.
/// `Ok(false)`: the page removed it before its turn.
fn run_script(
    engine: &mut Engine,
    page_url: &str,
    base: &str,
    script: Script,
    ahead: &mut Prefetched,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) -> Result<bool, String> {
    let node = dom::element_object(engine, script.node);
    let args = vec![node.clone(), Value::Bool(script.module)];
    if !call(engine, "$iron_script", args, errors).truthy() {
        return Ok(false);
    }
    let external = script.src.is_some();
    let (code, from) = match &script.src {
        None => (script.code, String::from(base)),
        Some(src) => match load_script(base, src, loader, ahead) {
            Ok(loaded) => loaded,
            Err(error) => {
                let args = vec![node, Value::str("error")];
                call(engine, "$iron_script_done", args, errors);
                return Err(error);
            }
        },
    };
    let result = if script.module {
        // An external module is one with the same one imported elsewhere.
        let key = match external {
            true => from.clone(),
            false => format!("{from}#{}", script.node.0),
        };
        run_module(engine, page_url, &code, &from, &key, loader, errors)
    } else {
        let run = if external {
            engine.eval_from(&code, &from)
        } else {
            engine.eval(&code)
        };
        run.map(|_| ()).or_else(|error| {
            let message = describe(engine, &error);
            let thrown = error.thrown.unwrap_or_else(|| Value::str(&error.message));
            match call(engine, "$iron_failed", vec![thrown], errors) {
                Value::Bool(false) => Ok(()),
                _ => Err(message),
            }
        })
    };
    let event = if external { "load" } else { "" };
    let args = vec![node, Value::str(event)];
    call(engine, "$iron_script_done", args, errors);
    result.map(|()| true)
}

/// A JavaScript string literal.
fn js_string(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn load_script(
    page_url: &str,
    src: &str,
    loader: &mut Option<&mut dyn Loader>,
    ahead: &mut Prefetched,
) -> Result<(String, String), String> {
    let target =
        resolve_source(page_url, src).ok_or_else(|| format!("no se puede resolver {src}"))?;
    let base = target.url();
    let code = loader
        .as_mut()
        .and_then(|loader| match &target {
            Resolved::Network(url) => ahead
                .fetch(&mut **loader, url)
                .ok()
                .filter(|response| response.status < 400)
                .map(|response| String::from_utf8_lossy(&response.body).into_owned()),
            _ => fetch_script(&mut **loader, &target),
        })
        .ok_or_else(|| format!("no se pudo cargar {src}"))?;
    Ok((code, base))
}

fn has_module(engine: &mut Engine, key: &str) -> bool {
    let has = engine.global_value("$iron_has");
    let known = engine.call_function(has, Value::Undefined, vec![Value::str(key)]);
    matches!(known, Ok(Value::Bool(true)))
}

/// Compiles `code` as a module, registers it under `key` and does the same for
/// everything it imports. The registry is the page's module cache.
fn load_module(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    key: &str,
    code: &str,
    base: &str,
) -> Result<(), String> {
    let (factory, requests, is_async) = engine
        .compile_module_from(code, base)
        .map_err(|error| format!("{base}: {}", error))?;
    // Nothing else holds the factory until the registry does.
    engine.pin(factory.clone());
    let mut targets = Vec::new();
    for spec in &requests {
        targets.push(module_target(engine, base, spec)?);
    }
    let deps = engine.create_object();
    engine.pin(deps.clone());
    for (spec, (dep_key, _)) in requests.iter().zip(&targets) {
        engine.set_property_value(&deps, spec, Value::str(dep_key));
    }
    let define = engine.global_value("$iron_define");
    let args = vec![
        Value::str(key),
        Value::str(base),
        factory,
        deps,
        Value::Bool(is_async),
    ];
    engine
        .call_function(define, Value::Undefined, args)
        .map_err(|error| error.message)?;
    // What a module imports downloads side by side.
    let mut wanted = Vec::new();
    for (dep_key, target) in &targets {
        if let Resolved::Network(url) = target
            && !has_module(engine, dep_key)
        {
            wanted.push(url.clone());
        }
    }
    let mut ahead = match loader.as_mut() {
        Some(loader) => Prefetched::new(&mut **loader, wanted),
        None => Prefetched::default(),
    };
    for (dep_key, target) in targets {
        ensure_module(engine, page_url, loader, &dep_key, &target, &mut ahead)?;
    }
    Ok(())
}

/// The suffix the parser puts on a `type: "json"` request.
const JSON_TYPE: &str = "\0json";

fn ensure_module(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    key: &str,
    target: &Resolved,
    ahead: &mut Prefetched,
) -> Result<(), String> {
    if has_module(engine, key) {
        return Ok(());
    }
    let json = key.ends_with(JSON_TYPE);
    let name = key.strip_suffix(JSON_TYPE).unwrap_or(key);
    let mut code = loader
        .as_mut()
        .and_then(|loader| fetch_module(&mut **loader, page_url, target, json, ahead))
        .ok_or_else(|| format!("no se pudo cargar {name}"))?;
    if json {
        code = format!("export default JSON.parse({})", js_string(&code));
    }
    load_module(engine, page_url, loader, key, &code, &target.url())
}

/// Like [`fetch_script`], but a module from another origin needs CORS, and JSON
/// must be served as JSON.
fn fetch_module(
    loader: &mut dyn Loader,
    page_url: &str,
    target: &Resolved,
    json: bool,
    ahead: &mut Prefetched,
) -> Option<String> {
    let Resolved::Network(url) = target else {
        return fetch_script(loader, target);
    };
    let response = ahead.fetch(loader, url).ok()?;
    let typed = !json || response.content_type.to_ascii_lowercase().contains("json");
    (response.status < 400 && typed && cors_allows(page_url, url, &response.headers))
        .then(|| String::from_utf8_lossy(&response.body).into_owned())
}

/// The cache key and location of `spec` as imported from `base`.
fn module_target(
    engine: &mut Engine,
    base: &str,
    spec: &str,
) -> Result<(String, Resolved), String> {
    let (spec, kind) = match spec.strip_suffix(JSON_TYPE) {
        Some(spec) => (spec, JSON_TYPE),
        None => (spec, ""),
    };
    let mapped = engine.global_value("$iron_mapped");
    let args = vec![Value::str(spec), Value::str(base)];
    let mapped = match engine.call_function(mapped, Value::Undefined, args) {
        Ok(Value::Str(mapped)) => mapped.to_string(),
        _ => String::from(spec),
    };
    let spec = mapped.as_str();
    // Only an import map gives other names a meaning.
    let bare = !spec.starts_with(['/', '.']) && !spec.contains(':');
    if bare {
        return Err(format!("TypeError: el nombre {spec} no tiene dirección"));
    }
    let target =
        resolve_source(base, spec).ok_or_else(|| format!("no se puede resolver {spec}"))?;
    let key = match &target {
        Resolved::Network(url) | Resolved::Data(url) => url.clone(),
        Resolved::File(path) => {
            if ["http:", "https:", "data:"]
                .iter()
                .any(|s| base.starts_with(s))
            {
                return Err(format!("una página remota no puede importar {spec}"));
            }
            format!("file://{path}")
        }
    };
    Ok((key + kind, target))
}

/// Runs an entry module and reports what failed by the time the microtask queue
/// drained. A top-level await still pending then finishes later.
fn run_module(
    engine: &mut Engine,
    page_url: &str,
    code: &str,
    base: &str,
    key: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) -> Result<(), String> {
    if !has_module(engine, key) {
        load_module(engine, page_url, loader, key, code, base)?;
    }
    call(engine, "$iron_module_start", vec![Value::str(key)], errors);
    match engine.eval("$iron_module_errors.splice(0).join('; ')") {
        Ok(Value::Str(errors)) if !errors.is_empty() => Err(errors.to_string()),
        _ => Ok(()),
    }
}

/// Loads what `import()` asked for and settles its promise.
fn pump_imports(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) -> bool {
    let mut any = false;
    for _ in 0..256 {
        // One at a time: the callbacks stay in the page until settled.
        let Value::Object(request) = call(engine, "$iron_import_next", Vec::new(), errors) else {
            break;
        };
        let parts = engine.heap().array_elements(request).unwrap_or_default();
        let (Some(Value::Number(id)), Some(Value::Str(referrer)), Some(Value::Str(spec))) =
            (parts.first(), parts.get(1), parts.get(2))
        else {
            break;
        };
        let (id, referrer, spec) = (*id, referrer.to_string(), spec.to_string());
        let referrer = if referrer.is_empty() {
            String::from(page_url)
        } else {
            referrer
        };
        let loaded = module_target(engine, &referrer, &spec).and_then(|(key, target)| {
            let mut ahead = Prefetched::default();
            ensure_module(engine, page_url, loader, &key, &target, &mut ahead).map(|()| key)
        });
        let (key, error) = match loaded {
            Ok(key) => (key, String::new()),
            Err(error) => {
                errors.push(format!("import(\"{spec}\") from {referrer}: {error}"));
                (String::new(), error)
            }
        };
        let args = vec![Value::Number(id), Value::str(&key), Value::str(&error)];
        call(engine, "$iron_import_settle", args, errors);
        any = true;
    }
    any
}

/// A page's window, with every web API and nothing of the page run yet.
fn new_page(
    dom: &mut Document,
    page_url: &str,
    view: View,
    loader: &mut Option<&mut dyn Loader>,
    errors: &mut Vec<String>,
) -> Engine {
    // shortcut: fixed budgets; a page past them stops with an error instead of
    // hanging or taking the machine's memory.
    let mut engine = Engine::new(Limits {
        max_steps: 1_000_000_000,
        max_memory: if cfg!(target_pointer_width = "64") {
            6_000_000
        } else {
            3_000_000
        },
        stack_bytes: loader
            .as_ref()
            .and_then(|loader| loader.stack_bytes())
            .unwrap_or(Limits::default().stack_bytes),
    });
    if let Some(clock) = loader.as_ref().and_then(|loader| loader.wall_clock()) {
        engine.set_clock(clock);
        engine.hold_clock();
    }
    let window = engine.create_object();
    engine.link_global_object(&window);
    engine.set_global_this(window);
    engine.set_global_value("$iron_url", Value::str(page_url));
    engine.set_global_value("$iron_agent", Value::str(iron_net::http::USER_AGENT));
    dom::lend(&mut engine, dom, Some(view));
    dom::install(&mut engine);
    for (name, code) in [
        ("web.js", include_str!("web.js")),
        ("web_more.js", include_str!("web_more.js")),
        ("intl.js", include_str!("intl.js")),
        ("media.js", include_str!("media.js")),
        ("dom.js", include_str!("dom.js")),
        ("web_extra.js", include_str!("web_extra.js")),
        ("prelude", PRELUDE_JS),
    ] {
        if let Err(error) = engine.eval(code) {
            errors.push(format!("{name}: {}", describe(&mut engine, &error)));
        }
    }
    let mut seed = [0u8; 32];
    if loader
        .as_mut()
        .is_some_and(|loader| loader.random(&mut seed))
    {
        let _ = engine.eval(&format!("$iron_seed({seed:?});"));
    }
    let import = engine.global_value("$iron_import_classic");
    engine.set_global_value("@@import", import);
    let maps = dom::document(&engine).map_or_else(Vec::new, import_maps);
    if let Some(map) = maps.first() {
        let source = format!("$iron_import_map = JSON.parse({}) || {{}}", js_string(map));
        if let Err(error) = engine.eval(&source) {
            errors.push(format!("importmap: {error}"));
        }
    }
    // What the library probed for is not the page's doing.
    engine.take_missing();
    engine.take_last_caught();
    engine
}

fn import_maps(dom: &Document) -> Vec<String> {
    dom.descendants(Document::ROOT)
        .into_iter()
        .filter(|&id| {
            dom.element(id)
                .is_some_and(|e| e.tag == "script" && e.attr("type") == Some("importmap"))
        })
        .map(|id| dom.text_content(id))
        .collect()
}

/// Loads a page: its scripts in their order, the events of the load between
/// them, and what they leave pending.
fn execute(
    dom: &mut Document,
    page_url: &str,
    view: View,
    scripts: Vec<Script>,
    mut loader: Option<&mut dyn Loader>,
) -> (ScriptReport, Engine) {
    let mut report = ScriptReport::default();
    let base = document_base(dom, page_url);
    let mut errors = Vec::new();
    let mut engine = new_page(dom, page_url, view, &mut loader, &mut errors);
    begin(&mut engine, page_url, &mut loader, &mut errors);
    let mut ahead = prefetch(&base, scripts.iter(), &mut loader);

    let mut total = 0usize;
    let mut phases = [Vec::new(), Vec::new(), Vec::new()];
    for (index, script) in scripts.into_iter().enumerate() {
        phases[script.when as usize].push((index + 1, script));
    }
    for (step, phase) in phases.into_iter().enumerate() {
        for (index, script) in phase {
            total += script.code.len();
            if total > MAX_SOURCE {
                errors.push(format!("{index}: script demasiado grande"));
                break;
            }
            match run_script(
                &mut engine,
                page_url,
                &base,
                script,
                &mut ahead,
                &mut loader,
                &mut errors,
            ) {
                Ok(ran) => report.ran += usize::from(ran),
                Err(error) => errors.push(format!("{index}: {error}")),
            }
            pump(&mut engine, page_url, &mut loader, &mut errors);
            call(&mut engine, "$iron_names", Vec::new(), &mut errors);
        }
        let args = vec![Value::Number(step as f64)];
        call(&mut engine, "$iron_ready", args, &mut errors);
        pump(&mut engine, page_url, &mut loader, &mut errors);
    }
    settle(&mut engine, page_url, &mut loader, None, &mut errors);
    report.asked = take_asked(&mut engine);
    report.logs = engine.take_logs();
    report.errors = errors;
    dom::give_back(&mut engine, dom);
    (report, engine)
}

fn fetch_script(loader: &mut dyn Loader, target: &Resolved) -> Option<String> {
    match target {
        Resolved::Network(url) => match crate::browser::fetch_now(loader, url, None) {
            Ok(response) if response.status < 400 => {
                Some(String::from_utf8_lossy(&response.body).into_owned())
            }
            _ => None,
        },
        Resolved::File(path) => loader
            .load(path)
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
        Resolved::Data(url) => browser::decode_data_url(url.get(5..)?)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
    }
}

/// Resolves `<script src>` against the page address (network or file).
fn resolve_source(page_url: &str, src: &str) -> Option<Resolved> {
    let lower = src.to_ascii_lowercase();
    if lower.starts_with("data:") {
        return Some(Resolved::Data(String::from(src)));
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(Resolved::Network(String::from(src)));
    }
    // `new URL` in a local page makes these absolute. A remote page never
    // names a local file.
    if lower.starts_with("file:") && origin_of(page_url).is_some() {
        return None;
    }
    if let Some(path) = src.strip_prefix("file://") {
        return Some(Resolved::File(String::from(path)));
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
        run_inline(&mut dom, "https://www.google.com/", View::default());
        let noscript = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|id| dom.element(*id).is_some_and(|e| e.tag == "noscript"));
        // With scripting on, what is inside `<noscript>` is only text.
        let inside = noscript.map_or(&[][..], |n| dom.children(n));
        assert!(inside.iter().all(|&n| dom.element(n).is_none()));
        let meta = dom
            .descendants(Document::ROOT)
            .into_iter()
            .any(|id| dom.element(id).is_some_and(|e| e.tag == "meta"));
        assert!(!meta);
    }

    #[test]
    fn computed_style_follows_a_change_however_it_is_asked() {
        let source = "<style>.on{color:rgb(1, 2, 3)}</style><body><p id='a'>x</p><p>y</p>\
            <script>var a=document.getElementById('a');getComputedStyle(a).color;\
            a.className='on';var first=getComputedStyle(a).color;\
            for(const e of document.querySelectorAll('*'))getComputedStyle(e).color;\
            a.textContent=first+'|'+getComputedStyle(a).color;</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            "rgb(1, 2, 3)|rgb(1, 2, 3)"
        );
    }

    #[test]
    fn an_svg_feature_test_succeeds() {
        let source = "<body><p id='a'></p><script>var s=document.createElementNS('http://www.w3.org/2000/svg','svg');\
            document.getElementById('a').textContent=typeof s.createSVGRect;</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(dom.text_content(element_with_id(&dom, "a")), "function");
    }

    #[test]
    fn the_canvas_composites_shadows_patterns_and_tells_what_is_inside() {
        let source = "<body><p id='a'></p><script>\
            var el=document.createElement('canvas');el.width=40;el.height=40;var c=el.getContext('2d');\
            var px=function(x,y){return Array.from(c.getImageData(x,y,1,1).data).join(' ')};var r=[];\
            c.fillStyle='#f00';c.fillRect(0,0,10,10);c.globalCompositeOperation='destination-out';c.fillRect(0,0,5,10);\
            r.push(px(2,2),px(7,2));\
            c.globalCompositeOperation='source-in';c.fillStyle='#00f';c.fillRect(5,0,20,10);r.push(px(7,2),px(20,2));\
            c.globalCompositeOperation='source-over';c.shadowColor='#0f0';c.shadowOffsetX=20;c.fillStyle='#f00';\
            c.fillRect(0,20,10,10);r.push(px(25,25),px(5,25));c.shadowColor='transparent';\
            c.filter='invert(1)';c.fillRect(30,30,5,5);r.push(px(32,32));c.filter='none';\
            var t=document.createElement('canvas');t.width=2;t.height=1;t.getContext('2d').fillRect(0,0,1,1);\
            c.clearRect(0,0,40,40);c.fillStyle=c.createPattern(t,'repeat');c.fillRect(0,0,8,1);r.push(px(6,0),px(7,0));\
            var g=c.createConicGradient(0,20,20);g.addColorStop(0,'#000');g.addColorStop(1,'#fff');\
            c.fillStyle=g;c.fillRect(0,0,40,40);r.push(c.getImageData(10,20,1,1).data[0]>>4);\
            c.beginPath();c.rect(0,0,10,10);r.push(c.isPointInPath(5,5),c.isPointInPath(15,5));\
            a.textContent=r.join();</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            "0 0 0 0,255 0 0 255,0 0 255 255,0 0 0 0,0 255 0 255,255 0 0 255,0 255 255 255,\
             0 0 0 255,0 0 0 0,7,true,false"
        );
    }

    #[test]
    fn a_dialog_asked_to_close_can_refuse() {
        let source = "<body><dialog id='d'></dialog><p id='a'></p><script>\
            var d=document.getElementById('d'),keep=true;d.addEventListener('cancel',function(e){if(keep)e.preventDefault()});\
            d.showModal();d.requestClose('no');var one=d.open;keep=false;d.requestClose('yes');\
            document.getElementById('a').textContent=[one,d.open,d.returnValue].join()</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        run_inline(&mut dom, "iron://test", View::default());
        let a = element_with_id(&dom, "a");
        assert_eq!(dom.text_content(a), "true,false,yes");
    }

    #[test]
    fn a_popover_opens_above_the_page_and_closes_by_itself() {
        let source = "<body><button id='b' popovertarget='p'>x</button><div id='p' popover>m</div>\
            <div id='q' popover>n</div><dialog id='d'>d</dialog><p id='a'></p><script>\
            var g=function(i){return document.getElementById(i)},p=g('p'),q=g('q'),d=g('d'),seen=[];\
            var is=function(){seen.push([p,q].map(function(e){return +e.matches(':popover-open')}).join(''))};\
            p.addEventListener('toggle',function(e){g('a').textContent+=' '+e.newState});\
            try{is();g('b').click();is();var r=p.getBoundingClientRect();seen.push(r.height>0&&r.width<200);\
            q.showPopover();is();q.togglePopover();is();p.showPopover();\
            window.$iron_fire(document.body,'keydown','Escape');is();\
            d.showModal();seen.push(d.matches(':modal'));\
            window.$iron_fire(document.body,'keydown','Escape');seen.push(d.open);\
            g('a').textContent=seen.join(' ')+g('a').textContent}catch(e){g('a').textContent=seen.join(' ')+' '+e+e.stack};</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            "00 10 true 01 00 00 true false open closed open closed"
        );
    }

    #[test]
    fn each_svg_tag_has_its_interface() {
        let source = "<body><p id='a'></p><svg><a id='l'></a><clipPath id='c'></clipPath><tspan id='t'></tspan></svg><script>\
            var g=function(i){return document.getElementById(i)};\
            g('a').textContent=[g('l') instanceof SVGAElement,g('l') instanceof SVGGraphicsElement,\
              g('c') instanceof SVGClipPathElement,g('t') instanceof SVGTSpanElement,SVGAElement.name].join(' ');</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            "true true true true SVGAElement"
        );
    }

    #[test]
    fn a_rejection_nobody_handles_is_an_error_and_an_event() {
        let source = "<body><p id='a'></p><script>var seen=[];\
            addEventListener('unhandledrejection',function(e){seen.push('u:'+e.reason.message);\
              if(e.reason.message==='quiet')e.preventDefault()});\
            addEventListener('rejectionhandled',function(e){seen.push('h');\
              document.getElementById('a').textContent=seen.join(' ')});\
            var late=Promise.reject(new Error('late'));\
            Promise.reject(new Error('quiet'));\
            (async function(){throw new Error('lost')})();\
            Promise.reject(1).catch(function(){});\
            (async function(){try{await Promise.reject(2)}catch(e){}})();\
            setTimeout(function(){late.catch(function(){})},1);</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
        assert!(report.errors[0].contains("late"), "{:?}", report.errors);
        assert!(report.errors[1].contains("lost"), "{:?}", report.errors);
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            "u:late u:quiet u:lost h"
        );
    }

    #[test]
    fn each_timer_is_a_task_with_its_microtasks_and_its_garbage_goes() {
        // 4 million objects dropped by the timers, more than may live at once.
        let source = "<body><p id='a'></p><script>var seen=[],i=0;\
            setTimeout(function(){seen.push('a');Promise.resolve().then(function(){seen.push('micro')})},1);\
            setTimeout(function(){seen.push('b')},1);\
            function frame(){for(var j=0;j<400000;j++)[j];\
              if(++i<10)requestAnimationFrame(frame);\
              else document.getElementById('a').textContent=seen.join(' ')+' '+i}\
            requestAnimationFrame(frame);</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.errors, Vec::<String>::new());
        assert_eq!(dom.text_content(element_with_id(&dom, "a")), "a micro b 10");
    }

    #[test]
    fn a_load_does_not_wait_for_an_animation_to_end() {
        /// Each look at the clock is three seconds after the one before, and
        /// a script takes a minute to arrive.
        struct Slow(u64);
        impl Loader for Slow {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                self.0 += 60_000;
                Ok(b"".to_vec())
            }
            fn now_ms(&mut self) -> Option<u64> {
                self.0 += 3000;
                Some(self.0)
            }
        }
        let mut dom = iron_html::parse(
            "<p id='a'>0</p><script src='/slow.js'></script><script>var n=0;(function frame(){\
             document.getElementById('a').textContent=++n;requestAnimationFrame(frame)})();\
             setTimeout(function(){document.title='late'},200);</script>",
        )
        .unwrap();
        run_live(
            &mut dom,
            "https://example.test/",
            View::default(),
            &mut Slow(0),
        );
        let frames: u32 = dom
            .text_content(element_with_id(&dom, "a"))
            .parse()
            .unwrap();
        assert!((3..8).contains(&frames), "{frames}");
        // The timer behind twelve frames was not lost with them.
        assert!(dom.text_content(Document::ROOT).contains("late"));
    }

    #[test]
    fn defined_holds_for_a_custom_element_only_once_upgraded() {
        let source = "<head><style>p,x-a,x-b{display:block;height:10px}:not(:defined){height:0}\
            :not(:defined) + p{height:3px}</style></head><body><p></p><x-a id='a'></x-a><p id='n'></p>\
            <x-b id='b'></x-b><p id='o'></p><script>\
            var h=function(i){return document.getElementById(i).offsetHeight},r=[h('a'),h('n'),h('b')];\
            customElements.define('x-a',class extends HTMLElement{});\
            r.push(h('a'),h('n'),h('b'),h('o'),document.querySelectorAll(':not(:defined)').length,\
              document.createElement('x-a').matches(':defined'),document.createElement('x-c').matches(':defined'));\
            document.title=r.join(' ');</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        run_inline(&mut dom, "iron://test", View::default());
        let title = dom.descendants(Document::ROOT).into_iter();
        let mut title = title.filter(|&n| dom.element(n).is_some_and(|e| e.tag == "title"));
        assert_eq!(
            dom.text_content(title.next().unwrap()),
            "0 3 0 10 10 0 3 1 true false"
        );
    }

    #[test]
    fn a_moved_subtree_reaches_custom_elements_scripts_and_shadow_trees() {
        let source = "<body><script>var r=[];\
            customElements.define('x-a',class extends HTMLElement{connectedCallback(){r.push('+a')}\
              disconnectedCallback(){r.push('-a')}});\
            var d=document.createElement('div');d.innerHTML='<p><span><x-a></x-a></span></p>';\
            document.body.appendChild(d);d.remove();\
            var h=document.createElement('div');h.attachShadow({mode:'open'}).innerHTML='<i><x-a></x-a></i>';\
            document.body.appendChild(h);h.remove();\
            var w=document.createElement('div'),s=document.createElement('script');s.textContent='r.push(\"s\")';\
            w.appendChild(document.createElement('p')).appendChild(s);document.body.appendChild(w);\
            document.title=r.join(' ');</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        run_inline(&mut dom, "iron://test", View::default());
        let title = dom.descendants(Document::ROOT).into_iter();
        let mut title = title.filter(|&n| dom.element(n).is_some_and(|e| e.tag == "title"));
        assert_eq!(dom.text_content(title.next().unwrap()), "+a -a s");
    }

    #[test]
    fn a_frame_of_the_same_origin_has_the_natives_and_another_has_nothing() {
        let source = "<body><p id='a'></p><iframe id='own'></iframe>\
            <iframe id='far' src='https://other.test/'></iframe>\
            <iframe id='boxed' sandbox='allow-scripts'></iframe><script>\
            var w=function(id){return document.getElementById(id).contentWindow};\
            var o=w('own'),r=[o.Array===Array,o.JSON.stringify([1]),typeof o.fetch,typeof o.setTimeout,o.self===o];\
            ['far','boxed'].forEach(function(id){var f=w(id);r.push(typeof f.Array,typeof f.document,typeof f.fetch,\
              typeof f.postMessage,document.getElementById(id).contentDocument)});\
            document.getElementById('a').textContent=r.join(' ');\
            </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        run_inline(&mut dom, "https://page.test/", View::default());
        let far = " undefined undefined undefined function ";
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            format!("true [1] function function true{far}{far}")
        );
    }

    #[test]
    fn pictures_compression_xpath_and_the_small_apis_work() {
        let source = "<body><ul id='u'><li class='x'>one</li><li>two</li><li class='x'>three</li></ul><p id='a'></p><script>\
            var r=[],a=document.getElementById('a');\
            var q=function(e){return document.evaluate(e,document,null,XPathResult.STRING_TYPE,null).stringValue};\
            r.push(q('count(//li[@class=\"x\"])'),q('//ul/li[last()]'),q('string(//li[contains(.,\"w\")]/@class)'));\
            var all=document.evaluate('.//*[@*[starts-with(name(),\"cla\")]]',document.body,null,7);\
            r.push(all.snapshotLength,q('1+2*3 > 6'),q('name(//li[1]/..)'));\
            var p=trustedTypes.createPolicy('p',{createHTML:function(s){return s+'!'}});r.push(''+p.createHTML('h'));\
            navigator.mediaSession.metadata=new MediaMetadata({title:'t'});r.push(navigator.mediaSession.metadata.title);\
            navigation.addEventListener('navigate',function(e){e.intercept({handler:function(){r.push('took')}})});\
            navigation.navigate('#here');r.push(navigation.entries().length,location.hash);\
            var o=new OffscreenCanvas(4,4);o.getContext('2d').fillRect(0,0,4,4);\
            var z=new Blob(['abc'.repeat(100)]).stream().pipeThrough(new CompressionStream('gzip'));\
            new Response(z).arrayBuffer().then(function(b){r.push(b.byteLength<40);\
              return new Response(new Blob([b]).stream().pipeThrough(new DecompressionStream('gzip'))).text()})\
            .then(function(t){r.push(t.length);return createImageBitmap(o,0,0,2,3)})\
            .then(function(m){r.push(m.width,m.height);a.textContent=r.join()}).catch(function(e){a.textContent=r.join()+e});</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            "2,three,,2,true,ul,h!,t,took,2,#here,true,300,2,3"
        );
    }

    #[test]
    fn geometry_follows_every_change_that_can_move_it() {
        // Each step must give what a page that was never measured before gives.
        let steps = [
            "var d=document.createElement('div');d.textContent='x';window.d=d",
            "d.style.height='50px';d.appendChild(document.createElement('p'))",
            "a.before(d)",
            "d.style.height='70px'",
            "a.parentNode.insertBefore(document.createComment('c'),a)",
            "d.firstChild.textContent='words'",
            "d.remove()",
            "d.style.height='9px';document.createRange().selectNodeContents(d)",
            "s.textContent='#a{margin-top:30px}'",
            "a.classList.add('tall')",
        ];
        let page = |upto: usize, measure: bool| {
            let mut source = String::from(
                "<body><style id=s></style><style>.tall{height:40px}</style><p id=a>a</p><p id=out></p><script>\
                 var a=document.getElementById('a'),s=document.getElementById('s'),out=document.getElementById('out'),r=[];",
            );
            for step in &steps[..upto] {
                source.push_str(step);
                source.push(';');
                if measure {
                    source.push_str("a.getBoundingClientRect();");
                }
            }
            source.push_str(
                "var b=a.getBoundingClientRect();out.textContent=b.top+' '+b.height</script></body>",
            );
            let mut dom = iron_html::parse(&source).unwrap();
            let report = run_inline(&mut dom, "iron://test", View::default());
            assert_eq!(report.ran, 1, "{:?}", report.errors);
            dom.text_content(element_with_id(&dom, "out"))
        };
        for upto in 1..=steps.len() {
            assert_eq!(page(upto, true), page(upto, false), "step {upto}");
        }
    }

    #[test]
    fn what_sites_probe_for_in_urls_attributes_and_storage() {
        let source = "<body><p id='a' data-z='1'></p><script>\
            var a=document.getElementById('a'),r='',p=new URL('http://a/?a=1&b=2&c=3').searchParams;\
            p.forEach(function(v,k){p.delete('b');r+=k+v});\
            var q;try{localStorage.setItem('k','x'.repeat(6e6))}catch(e){q=e.name}\
            a.animate([{opacity:0},{opacity:0.5}],{duration:60000,fill:'forwards'});\
            a.textContent=[r,a.attributes['data-z'].value,new URL('http://b\\u00fccher.de').host,\
            URL.parse('x'),q,getComputedStyle(a).opacity,Object(Symbol()) instanceof Symbol].join();</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            "a1c3,1,xn--bcher-kva.de,,QuotaExceededError,0,true"
        );
    }

    #[test]
    fn animations_take_time_and_multipart_bodies_are_read() {
        let source = "<body><p id='a'></p><p id='b' style='opacity:1'></p><script>\
            var a=document.getElementById('a'),b=document.getElementById('b');\
            var f=new FormData();f.append('n','\u{e9}');f.append('f',new Blob(['z'],{type:'a/b'}),'x.txt');\
            var long=b.animate({opacity:[0,0.5]},{duration:60000});\
            new Response(f).formData().then(function(g){\
              var x=g.get('f');\
              return a.animate([{width:'0px'},{width:'10px'}],{duration:40,fill:'forwards'}).finished.then(function(){\
                a.textContent=[g.get('n'),x.name,x.type,x.size,a.style.width,long.playState,b.getAnimations().length].join();\
                long.cancel();a.textContent+=','+b.style.opacity;});});</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            "\u{e9},x.txt,a/b,1,10px,running,1,1"
        );
    }

    #[test]
    fn only_a_local_page_resolves_a_file_address() {
        let file = |page| resolve_source(page, "file:///tmp/a");
        assert!(matches!(file("file:///tmp/p.html"), Some(Resolved::File(p)) if p == "/tmp/a"));
        assert!(file("https://example.com/").is_none());
    }

    #[test]
    fn thousands_of_custom_properties_fit_the_step_budget() {
        let source = "<body><p id='a' style='content:\"a;b\";x:url(c;d); color:red;color:blue'></p><script>\
            var a=document.getElementById('a'),s=a.style,r=[s.length,s.color,s.content,s.getPropertyValue('x')];\
            for(var i=0;i<3000;i++)s.setProperty('--c'+i,'#aabbcc');\
            s.setProperty('--c0','1');s.removeProperty('--c1');\
            a.textContent=r.concat(s.length,s.getPropertyValue('--c0'),s.getPropertyValue('--c2999')).join('|');</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            "3|blue|\"a;b\"|url(c;d)|3002|1|#aabbcc"
        );
    }

    #[test]
    fn math_elements_have_their_own_class() {
        let source = "<body><p id='a'></p><math id='m'></math><script>\
            document.getElementById('a').textContent=\
            document.getElementById('m') instanceof MathMLElement;</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(dom.text_content(element_with_id(&dom, "a")), "true");
    }

    #[test]
    fn a_range_has_a_rect_per_line() {
        let source = "<body><p id='a'>uno<br>dos</p>\
            <script>var a=document.getElementById('a'),r=document.createRange();\
            r.selectNodeContents(a);a.textContent=r.getClientRects().length;</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(dom.text_content(element_with_id(&dom, "a")), "2");
    }

    /// A lit, textured cube turning under `requestAnimationFrame`, and what a
    /// canvas with WebGL gives the rest of the page.
    #[test]
    fn webgl_draws_a_lit_textured_spinning_cube() {
        let source = r#"<body><canvas id='c' width='64' height='64'></canvas><p id='a'></p><script>
var canvas = document.getElementById('c'), gl = canvas.getContext('webgl');
var out = [canvas.getContext('2d'), canvas.getContext('webgl2'), canvas.getContext('experimental-webgl') === gl];
function shader(type, source) {
  var s = gl.createShader(type); gl.shaderSource(s, source); gl.compileShader(s);
  if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s));
  return s;
}
var program = gl.createProgram();
gl.attachShader(program, shader(gl.VERTEX_SHADER, 'attribute vec3 p; attribute vec3 n; uniform float angle;' +
  'varying vec3 normal; varying vec2 uv;' +
  'void main() { float c = cos(angle), s = sin(angle); mat3 turn = mat3(c, 0., -s, 0., 1., 0., s, 0., c);' +
  'normal = turn * n; uv = p.xy + p.zz; vec3 at = turn * p * 0.5; gl_Position = vec4(at.xy, -at.z, 1.); }'));
gl.attachShader(program, shader(gl.FRAGMENT_SHADER, 'precision mediump float; varying vec3 normal; varying vec2 uv;' +
  'uniform sampler2D map; void main() { float light = max(normal.z, 0.0);' +
  'gl_FragColor = vec4(texture2D(map, uv).rgb * light, 1.0); }'));
gl.linkProgram(program);
out.push(gl.getProgramParameter(program, gl.LINK_STATUS));
gl.useProgram(program);
var positions = [], normals = [], indices = [];
for (var face = 0; face < 6; face++) {
  var axis = face >> 1, side = face & 1 ? -1 : 1;
  [[-1, -1], [1, -1], [1, 1], [-1, 1]].forEach(function (q) {
    var v = [0, 0, 0], n = [0, 0, 0];
    v[axis] = n[axis] = side; v[(axis + 1) % 3] = q[0] * side; v[(axis + 2) % 3] = q[1];
    positions.push.apply(positions, v); normals.push.apply(normals, n);
  });
  [0, 1, 2, 0, 2, 3].forEach(function (i) { indices.push(face * 4 + i); });
}
[['p', positions], ['n', normals]].forEach(function (pair) {
  var at = gl.getAttribLocation(program, pair[0]);
  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(pair[1]), gl.STATIC_DRAW);
  gl.vertexAttribPointer(at, 3, gl.FLOAT, false, 0, 0);
  gl.enableVertexAttribArray(at);
});
gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, gl.createBuffer());
gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint16Array(indices), gl.STATIC_DRAW);
var picture = document.createElement('canvas'); picture.width = picture.height = 2;
var paint = picture.getContext('2d'); paint.fillStyle = 'rgb(200, 100, 0)'; paint.fillRect(0, 0, 2, 2);
gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, picture);
gl.generateMipmap(gl.TEXTURE_2D);
gl.enable(gl.DEPTH_TEST);
var frames = 0, pixel = new Uint8Array(4);
function draw() {
  gl.clearColor(0, 0, 1, 1);
  gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
  gl.uniform1f(gl.getUniformLocation(program, 'angle'), frames * 0.5);
  gl.drawElements(gl.TRIANGLES, indices.length, gl.UNSIGNED_SHORT, 0);
  gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
  out.push(pixel.join(','));
  if (++frames < 3) return requestAnimationFrame(draw);
  var copy = document.createElement('canvas').getContext('2d');
  copy.drawImage(canvas, 0, 0);
  out.push(copy.getImageData(32, 32, 1, 1).data.join(','), canvas.toDataURL().slice(0, 14),
    gl.getError(), gl.getParameter(gl.VIEWPORT).join(','), gl.getSupportedExtensions().length);
  document.getElementById('a').textContent = out.join(' ');
}
draw();
</script></body>"#;
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        // Straight on; turned half a radian; then the side face, lit by sin(1), is in the middle.
        assert_eq!(
            dom.text_content(element_with_id(&dom, "a")),
            "  true true 200,100,0,255 176,88,0,255 168,84,0,255 168,84,0,255 data:image/png 0 0,0,64,64 6"
        );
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
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(dom.text_content(element_with_id(&dom, "a")), "adios");
    }

    #[test]
    fn eme_reports_no_content_decryption_module() {
        let source = "<body><p id='state'>pending</p><script>\
            navigator.requestMediaKeySystemAccess('com.widevine.alpha').then(function () {\
                document.getElementById('state').textContent = 'granted';\
            }).catch(function (error) {\
                document.getElementById('state').textContent = error.name;\
            });\n        </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://eme", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(
            dom.text_content(element_with_id(&dom, "state")),
            "NotSupportedError"
        );
    }

    #[test]
    fn clearkey_negotiates_a_session_and_installs_keys() {
        let source = "<body><p id='state'>pending</p><p id='message'>pending</p><script>\
            function show(id, value) { document.getElementById(id).textContent = value; }\
            navigator.requestMediaKeySystemAccess('org.w3.clearkey', [{ initDataTypes: ['keyids'] }])\
            .then(function (access) {\
                show('state', access.keySystem);\
                return access.createMediaKeys();\
            })\
            .then(function (keys) {\
                var session = keys.createSession();\
                session.onmessage = function (event) { show('message', event.messageType); };\
                return session.generateRequest('keyids', '{\"kids\":[\"AAAA\"]}').then(function () {\
                    return session;\
                });\
            })\
            .then(function (session) {\
                return session.update('{\"keys\":[{\"kty\":\"oct\",\"kid\":\"AAAA\",\"k\":\"AQIDBA\"}]}')\
                    .then(function () { show('state', session.keyStatuses.get('AAAA')); });\
            })\
            .catch(function (error) { show('state', 'error:' + error.name + ':' + error.message); });\
        </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://clearkey", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        assert_eq!(dom.text_content(element_with_id(&dom, "state")), "usable");
        // The licence request is delivered as a message event after the script.
        assert_eq!(
            dom.text_content(element_with_id(&dom, "message")),
            "license-request"
        );
    }

    #[test]
    fn cross_origin_fetch_without_cors_is_rejected() {
        struct Cors;
        impl Loader for Cors {
            fn load(&mut self, _path: &str) -> Result<Vec<u8>, String> {
                Err(String::from("no files"))
            }
            fn fetch(
                &mut self,
                url: &str,
                _post: Option<&crate::browser::Post>,
            ) -> Result<crate::browser::Fetched, String> {
                // A cross-origin request has to name where it comes from.
                assert!(_post.is_some_and(|p| p.headers.iter().any(|(n, _)| n == "Origin")));
                Ok(crate::browser::Fetched {
                    url: String::from(url),
                    status: 200,
                    content_type: String::from("text/plain"),
                    body: Vec::from(&b"datos"[..]),
                    security: String::from("sin cifrar"),
                    headers: Vec::new(),
                })
            }
        }
        let source = "<body><p id='a'>hola</p><script>\
            fetch('http://other.test/data').then(function (r) { return r.text(); })\
            .then(function (t) { document.getElementById('a').textContent = t; })\
            .catch(function (error) { document.getElementById('a').textContent = 'error:' + (error && error.message); });\
        </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_page(&mut dom, "http://iron.test/page.html", &mut Cors);
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "error:bloqueado por CORS");
    }

    #[test]
    fn minified_modules_link_live_bindings_and_import() {
        let source = "<body><p id='a'></p><script type='module'>\
            export let n=1;export function bump(){n++}\
            const x=await 2;let m='';try{await import('./no'+x+'.js')}catch(e){m='x'}\
            bump();document.getElementById('a').textContent=n+m+(import.meta.url.length>0);\
            </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://m", View::default());
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "2xtrue", "{:?}", report.errors);
    }

    /// Same-origin modules by file name; `j` is JSON.
    struct ModuleLoader(&'static [(&'static str, &'static str)]);

    impl Loader for ModuleLoader {
        fn load(&mut self, _path: &str) -> Result<Vec<u8>, String> {
            Err(String::from("no files"))
        }
        fn fetch(
            &mut self,
            url: &str,
            _post: Option<&crate::browser::Post>,
        ) -> Result<crate::browser::Fetched, String> {
            let name = url.rsplit('/').next().unwrap_or_default();
            let (name, body) = self.0.iter().find(|m| m.0 == name).ok_or("404")?;
            Ok(crate::browser::Fetched {
                url: String::from(url),
                status: 200,
                content_type: String::from(if *name == "j" {
                    "application/json"
                } else {
                    "text/javascript"
                }),
                body: Vec::from(body.as_bytes()),
                security: String::new(),
                headers: Vec::new(),
            })
        }
    }

    #[test]
    fn cyclic_module_branches_do_not_hang() {
        let source = "<body><p id='a'></p><script type='module'>\
            import {a} from './a.js';import {b} from './b.js';import j from './j' with{type:'json'};\
            document.getElementById('a').textContent=a()+b()+j.n;</script></body>";
        let mut loader = ModuleLoader(&[
            (
                "a.js",
                "import{b}from'./b.js';await 0;export function a(){return'a'}",
            ),
            (
                "b.js",
                "import{a}from'./a.js';export function b(){return'b'}",
            ),
            ("j", "{\"n\":1}"),
        ]);
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_page(&mut dom, "https://m.test/", &mut loader);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "ab1", "{:?}", report.errors);
    }

    #[test]
    fn module_entry_supports_top_level_await() {
        let source = "<body><p id='a'>hola</p><script type='module'>\
            await Promise.resolve(); document.getElementById('a').textContent = 'tla';</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://tla", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "tla");
    }

    #[test]
    fn module_scripts_run_and_nomodule_scripts_do_not() {
        let source = "<body><p id='a'>hola</p>\
            <script type='module'>document.getElementById('a').textContent = 'modulo';</script>\
            <script nomodule>document.getElementById('a').textContent = 'nomodule';</script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://module", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "modulo");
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
        let report = run_inline(&mut dom, "iron://test", View::default());
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let host = element_with_id(&dom, "host");
        let span = dom.children(host)[0];
        let element = dom.element(span).expect("span element");
        assert_eq!(element.tag, "span");
        assert_eq!(element.attr("class"), Some("tag"));
        assert_eq!(dom.text_content(span), "hola");
    }
}

#[cfg(test)]
mod external_tests {
    use super::*;

    fn first_element(dom: &Document, root: NodeId, tag: &str) -> Option<NodeId> {
        dom.descendants(root)
            .into_iter()
            .find(|&id| dom.element(id).is_some_and(|e| e.tag == tag))
    }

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

    struct Net;

    impl Loader for Net {
        fn load(&mut self, _path: &str) -> Result<Vec<u8>, String> {
            Err(String::from("no such file"))
        }

        fn fetch(
            &mut self,
            url: &str,
            post: Option<&crate::browser::Post>,
        ) -> Result<crate::browser::Fetched, String> {
            if url == "http://iron.test/data.json" {
                let body = match post {
                    Some(post) => format!(
                        "{}:{}:{}:{}",
                        post.method,
                        post.content_type,
                        String::from_utf8_lossy(&post.body),
                        post.headers
                            .iter()
                            .map(|(name, value)| format!("{name}={value}"))
                            .collect::<Vec<_>>()
                            .join(",")
                    ),
                    None => String::from("{\"name\":\"iron\"}"),
                };
                Ok(crate::browser::Fetched {
                    url: String::from(url),
                    status: 200,
                    content_type: String::from("application/json"),
                    body: body.into_bytes(),
                    security: String::from("sin cifrar"),
                    headers: Vec::from([
                        (String::from("x-test"), String::from("yes")),
                        (
                            String::from("content-type"),
                            String::from("application/json"),
                        ),
                    ]),
                })
            } else {
                Err(String::from("404"))
            }
        }
    }

    #[test]
    fn fetch_resolves_json_relative_to_the_page() {
        let source = "<body><p id='a'>hola</p><script>\
            var saved;\
            fetch('data.json').then(function (response) { saved = response; return response.json(); })\
            .then(function (data) { document.getElementById('a').textContent = data.name + ':' + saved.headers.get('X-Test'); })\
            .catch(function (error) { document.getElementById('a').textContent = 'error:' + (error && error.message); });\
        </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_page(&mut dom, "http://iron.test/page.html", &mut Net);
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "iron:yes");
    }

    #[test]
    fn fetch_posts_a_body_with_its_content_type() {
        let source = "<body><p id='a'>hola</p><script>\
            fetch('data.json', { method: 'POST', body: 'x=1',\
                headers: { 'Content-Type': 'text/plain', 'X-Test': 'yes' } })\
            .then(function (response) { return response.text(); })\
            .then(function (text) { document.getElementById('a').textContent = text; })\
            .catch(function (error) { document.getElementById('a').textContent = 'error:' + error; });\
        </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_page(&mut dom, "http://iron.test/page.html", &mut Net);
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        // Fetch adds `Origin` to every request that is not GET or HEAD.
        let sent = "POST:text/plain:x=1:x-test=yes,Origin=http://iron.test";
        assert_eq!(dom.text_content(a), sent);
    }

    #[test]
    fn fetch_sends_put_and_patch_methods() {
        let source = "<body><p id='a'>hola</p><script>\
            fetch('data.json', { method: 'PUT', body: 'y=2' })\
            .then(function (response) { return response.text(); })\
            .then(function (text) { document.getElementById('a').textContent = text; })\
            .catch(function (error) { document.getElementById('a').textContent = 'error:' + error; });\
        </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_page(&mut dom, "http://iron.test/page.html", &mut Net);
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(
            dom.text_content(a),
            // A string body is text, and `Origin` goes with any PUT.
            "PUT:text/plain;charset=UTF-8:y=2:Origin=http://iron.test"
        );
    }

    #[test]
    fn xhr_get_calls_onload_with_the_body() {
        let source = "<body><p id='a'>hola</p><script>\
            var xhr = new XMLHttpRequest();\
            xhr.open('GET', 'data.json');\
            xhr.onload = function () {\
                document.getElementById('a').textContent = xhr.status + ':' + xhr.responseText;\
            };\
            xhr.send();\
        </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_page(&mut dom, "http://iron.test/page.html", &mut Net);
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "200:{\"name\":\"iron\"}");
    }

    #[test]
    fn document_cookie_reads_the_jar_and_stores_writes() {
        struct Cookies {
            stored: Vec<String>,
        }
        impl Loader for Cookies {
            fn load(&mut self, _path: &str) -> Result<Vec<u8>, String> {
                Err(String::from("no files"))
            }
            fn cookies(&mut self, _url: &str) -> String {
                String::from("a=1")
            }
            fn set_cookie(&mut self, _url: &str, cookie: &str) {
                self.stored.push(String::from(cookie));
            }
        }
        let source = "<body><p id='a'>hola</p><script>\
            document.getElementById('a').textContent = document.cookie;\
            document.cookie = 'b=2';\
        </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let mut loader = Cookies { stored: Vec::new() };
        let report = run_page(&mut dom, "http://iron.test/page.html", &mut loader);
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "a=1");
        assert_eq!(loader.stored.len(), 1);
        assert_eq!(loader.stored[0], "b=2");
    }

    #[test]
    fn module_side_effect_imports_run_first() {
        struct Modules;
        impl Loader for Modules {
            fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
                if path.ends_with("main.js") {
                    Ok(Vec::from(
                        &b"import './dep.js';\ndocument.getElementById('a').textContent = window.dep;"[..],
                    ))
                } else if path.ends_with("dep.js") {
                    Ok(Vec::from(&b"window.dep = 'dep';"[..]))
                } else {
                    Err(String::from("no such file"))
                }
            }
        }
        let source = "<body><p id='a'>hola</p><script type='module' src='main.js'></script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_page(&mut dom, "file:///www/page.html", &mut Modules);
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "dep");
    }

    #[test]
    fn module_named_imports_are_linked() {
        struct Modules;
        impl Loader for Modules {
            fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
                if path.ends_with("main.js") {
                    Ok(Vec::from(
                        &b"import d, {\n  value as v,\n  Box,\n  config,\n  name,\n  n,\n  twice,\n  star\n} from './dep.js';\ndocument.getElementById('a').textContent = v + new Box().answer() + config.name + name + n + twice(3) + d + star;\nimport('./extra.js').then(function (m) { document.getElementById('b').textContent = m.doubled(5); });"[..],
                    ))
                } else if path.ends_with("star.js") {
                    Ok(Vec::from(&b"export const star = 'S';"[..]))
                } else if path.ends_with("extra.js") {
                    Ok(Vec::from(
                        &b"export function doubled(x) { return x * 2; }"[..],
                    ))
                } else if path.ends_with("dep.js") {
                    Ok(Vec::from(
                        &b"export const value = 'linked';\nexport default 'D';\nexport class Box { answer() { return 42; } }\nexport const config = {\n  name: 'iron'\n};\nexport const { name, size: n } = { name: 'iron', size: 3 };\nexport { doubled as twice } from './extra.js';\nexport * from './star.js';"[..],
                    ))
                } else {
                    Err(String::from("no such file"))
                }
            }
        }
        let source = "<body><p id='a'>hola</p><p id='b'>x</p><script type='module' src='main.js'></script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_page(&mut dom, "file:///www/page.html", &mut Modules);
        assert_eq!(report.ran, 1, "{:?}", report.errors);
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("a"))
            .expect("element by id");
        assert_eq!(dom.text_content(a), "linked42ironiron36DS");
        let b = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&node| dom.element(node).and_then(|element| element.id()) == Some("b"))
            .expect("element by id");
        assert_eq!(dom.text_content(b), "10");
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

    #[test]
    fn web_apis_that_real_sites_use() {
        let mut dom = iron_html::parse(
            "<p id='a'></p><script>var q = new URLSearchParams('?q=a+b%26c&x=1');\
             localStorage.setItem('k', q.get('q'));\
             document.documentElement.style.removeProperty('color');\
             Element.prototype.marker = 1;\
             document.getElementById('a').textContent = localStorage.getItem('k') + '|' + q.toString();\
             </script>",
        )
        .unwrap();
        let report = run_inline(&mut dom, "https://example.test/", View::default());
        assert_eq!(report.errors, Vec::<String>::new());
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|id| dom.element(*id).is_some_and(|e| e.tag == "p"))
            .unwrap();
        assert_eq!(dom.text_content(a), "a b&c|q=a+b%26c&x=1");
    }

    #[test]
    fn scripts_can_navigate() {
        for (script, target) in [
            ("location.replace('/a')", "/a"),
            ("window.location.assign('/b')", "/b"),
            (
                "setTimeout(function () { location.href = '/c' }, 100)",
                "/c",
            ),
            ("location.reload()", "https://example.test/p"),
            (
                "if (location.href !== 'https://example.test/p') location.href = '/bad'",
                "",
            ),
        ] {
            let mut dom = iron_html::parse(&format!("<script>{script}</script>")).unwrap();
            let report = run_inline(&mut dom, "https://example.test/p", View::default());
            assert_eq!(
                report.asked.navigate.unwrap_or_default(),
                target,
                "{script}"
            );
        }
    }

    #[test]
    fn dom_apis_that_real_sites_use() {
        let mut dom = iron_html::parse(
            "<body><p id='a'></p><script>var a = document.getElementById('a');\
             var f = document.createDocumentFragment(); var s = document.createElement('span');\
             f.appendChild(s); a.appendChild(f); s.innerHTML = '<b>x</b>';\
             var ok = s.parentElement.id === 'a' && s.innerHTML === '<b>x</b>' && document.currentScript !== null;\
             function g() { ok = false } document.addEventListener('load', g);\
             document.removeEventListener('load', g);\
             addEventListener('DOMContentLoaded', function () { if (ok) document.write('<i>done</i>') })</script>",
        )
        .unwrap();
        let report = run_inline(&mut dom, "https://example.test/", View::default());
        assert_eq!(report.errors, Vec::<String>::new());
        assert!(dom.text_content(Document::ROOT).contains("done"));
    }

    #[test]
    fn user_events_bubble_to_page_listeners() {
        struct Nothing;
        impl Loader for Nothing {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Err(String::new())
            }
        }
        let mut dom = iron_html::parse(
            "<form><input id='q' value='hi'></form><p id='out'></p><script>\
             var out = document.getElementById('out');\
             document.querySelector('form').addEventListener('submit', function (e) {\
             e.preventDefault(); out.textContent = document.getElementById('q').value;\
             history.pushState(null, '', '/r') })</script>",
        )
        .unwrap();
        let (report, engine) = run_live(
            &mut dom,
            "https://example.test/",
            View::default(),
            &mut Nothing,
        );
        assert_eq!(report.errors, Vec::<String>::new());
        let mut engine = engine.unwrap();
        let input = first_element(&dom, Document::ROOT, "input").unwrap();
        let fired = fire(
            &mut engine,
            &mut dom,
            Input::Event(input, "submit", ""),
            "https://example.test/",
            &mut Nothing,
        );
        assert!(fired.prevented, "{:?}", fired.errors);
        assert_eq!(fired.asked.pushed.as_deref(), Some("/r"));
        let out = first_element(&dom, Document::ROOT, "p").unwrap();
        assert_eq!(dom.text_content(out), "hi");
    }

    #[test]
    fn nodes_keep_one_object_and_its_handlers() {
        struct Nothing;
        impl Loader for Nothing {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Err(String::new())
            }
        }
        let mut dom = iron_html::parse(
            "<a id='a' href='/x'>x</a><p id='out'></p><script>\
             var a = document.getElementById('a'); a.mine = 1;\
             var out = document.getElementById('out');\
             out.textContent = (a === document.querySelector('a')) + ' ' + a.mine;\
             a.onclick = function () {\
             Promise.resolve().then(function () { setTimeout(function () {\
             out.textContent = 'later ' + this_is_a; }, 5) }); return false };\
             var this_is_a = 'ran';</script>",
        )
        .unwrap();
        let (report, engine) = run_live(
            &mut dom,
            "https://example.test/",
            View::default(),
            &mut Nothing,
        );
        assert_eq!(report.errors, Vec::<String>::new());
        let mut engine = engine.unwrap();
        let out = first_element(&dom, Document::ROOT, "p").unwrap();
        assert_eq!(dom.text_content(out), "true 1");
        let link = first_element(&dom, Document::ROOT, "a").unwrap();
        let fired = fire(
            &mut engine,
            &mut dom,
            Input::Event(link, "click", ""),
            "https://example.test/",
            &mut Nothing,
        );
        assert!(fired.prevented, "{:?}", fired.errors);
        assert_eq!(dom.text_content(out), "later ran");
    }

    #[test]
    fn event_phases_once_passive_and_abort() {
        struct Nothing;
        impl Loader for Nothing {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Err(String::new())
            }
        }
        let mut dom = iron_html::parse(
            "<div><a href='/x'>x</a></div><p></p><script>\
             var log = '', a = document.querySelector('a'), d = document.querySelector('div');\
             var c = new AbortController();\
             function add(t, n, o) { t.addEventListener('click', function (e) {\
             log += n; e.preventDefault();\
             document.querySelector('p').textContent = log }, o) }\
             add(a, 't'); add(d, 'b'); add(d, 'c', true); add(a, 'o', { once: true });\
             add(a, 'x', { signal: c.signal }); c.abort();\
             d.addEventListener('keyup', function (e) { e.preventDefault() }, { passive: true });\
             </script>",
        )
        .unwrap();
        let (report, engine) = run_live(
            &mut dom,
            "https://example.test/",
            View::default(),
            &mut Nothing,
        );
        assert_eq!(report.errors, Vec::<String>::new());
        let mut engine = engine.unwrap();
        let link = first_element(&dom, Document::ROOT, "a").unwrap();
        let out = first_element(&dom, Document::ROOT, "p").unwrap();
        for expected in ["ctob", "ctobctb"] {
            let url = "https://example.test/";
            fire(
                &mut engine,
                &mut dom,
                Input::Event(link, "click", ""),
                url,
                &mut Nothing,
            );
            assert_eq!(dom.text_content(out), expected);
        }
        let url = "https://example.test/";
        let fired = fire(
            &mut engine,
            &mut dom,
            Input::Event(link, "keyup", "a"),
            url,
            &mut Nothing,
        );
        assert!(!fired.prevented);
    }

    #[test]
    fn mutation_observer_reports_changes() {
        let mut dom = iron_html::parse(
            "<div id='d'></div><p></p><script>\
             var d = document.getElementById('d');\
             new MutationObserver(function (records) {\
             document.querySelector('p').textContent = records.map(function (r) {\
             return r.type + ':' + r.oldValue + ':' + r.addedNodes.length }).join() })\
             .observe(d, { childList: true, attributeOldValue: true, subtree: true });\
             d.setAttribute('a', '1'); d.setAttribute('a', '2');\
             d.appendChild(document.createElement('i'));</script>",
        )
        .unwrap();
        let report = run_inline(&mut dom, "https://example.test/", View::default());
        assert_eq!(report.errors, Vec::<String>::new());
        let out = first_element(&dom, Document::ROOT, "p").unwrap();
        assert_eq!(
            dom.text_content(out),
            "attributes:null:0,attributes:1:0,childList:null:1"
        );
    }

    #[test]
    fn websockets_reach_the_page() {
        #[derive(Default)]
        struct Echo(Vec<String>);
        impl Loader for Echo {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Err(String::new())
            }
            fn websocket(&mut self, _: u32, _: &str, _: &str, _: &[&str]) -> Result<(), String> {
                Ok(())
            }
            fn websocket_send(&mut self, _: u32, text: &str) {
                self.0.push(String::from(text));
            }
            fn websocket_poll(&mut self, _: u32) -> (u8, String, Vec<websocket::Event>) {
                let mut events = Vec::new();
                for text in self.0.drain(..) {
                    events.push(websocket::Event::Message(Message::Text(text)));
                }
                if events.is_empty() {
                    events.push(websocket::Event::Open);
                }
                (websocket::OPEN, String::new(), events)
            }
        }
        let mut dom = iron_html::parse(
            "<p></p><script>var s = new WebSocket('wss://example.test/');\
             s.onopen = function () { s.send('hola') };\
             s.onmessage = function (e) { document.querySelector('p').textContent = e.data };\
             </script>",
        )
        .unwrap();
        let mut echo = Echo::default();
        let url = "https://example.test/";
        let (_, engine) = run_live(&mut dom, url, View::default(), &mut echo);
        let mut engine = engine.unwrap();
        assert!(poll_page(&mut engine, &mut dom, url, &mut echo, None).ran);
        let out = first_element(&dom, Document::ROOT, "p").unwrap();
        assert_eq!(dom.text_content(out), "hola");
    }

    #[test]
    fn a_measure_after_a_change_uses_the_kept_rules() {
        let mut dom = iron_html::parse(
            "<style>.a{width:10px}.b{width:30px}</style><div id=d class=a></div><script>\
             var d = document.getElementById('d'), first = d.offsetWidth; d.className = 'b';\
             d.textContent = first + ' ' + d.offsetWidth</script>",
        )
        .unwrap();
        let report = run_page(&mut dom, "http://iron.test/", &mut Silent);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(dom.dump().contains("10 30"), "{}", dom.dump());
    }

    /// Test builds check every kept layout against a fresh one.
    #[test]
    fn boxes_are_kept_only_while_nothing_moves_them() {
        let mut dom = iron_html::parse(
            "<style>.a{width:10px;color:red}.b{width:10px;color:blue}.c{width:30px}\
             .h{visibility:hidden}</style><div id=d class=a>x</div><p></p><script>\
             var d = document.getElementById('d'), seen = [d.offsetWidth];\
             for (const c of ['b', 'b', 'c', 'c h', 'a']) { d.className = c; seen.push(d.offsetWidth) }\
             d.setAttribute('data-k', '1'); seen.push(d.offsetWidth);\
             d.style.opacity = '0.5'; seen.push(d.offsetWidth);\
             d.style.paddingLeft = '5px'; seen.push(d.offsetWidth);\
             document.querySelector('p').textContent = seen.join()</script>",
        )
        .unwrap();
        let report = run_page(&mut dom, "http://iron.test/", &mut Silent);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(
            dom.dump().contains("10,10,10,30,30,10,10,10,15"),
            "{}",
            dom.dump()
        );
    }

    struct Silent;

    impl Loader for Silent {
        fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
            Err(String::from("no files"))
        }
    }

    /// Answers only when asked to wait, the last request first.
    #[derive(Default)]
    struct Backwards {
        asked: Vec<(u32, String)>,
        ready: Vec<(u32, String)>,
        mute: bool,
    }

    impl Loader for Backwards {
        fn fetch(&mut self, _: &str, _: Option<&Post>) -> Result<Fetched, String> {
            Err(String::from("no"))
        }
        fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
            Err(String::from("no"))
        }
        fn start_fetch(&mut self, id: u32, url: &str) -> Option<Result<Fetched, String>> {
            self.asked.push((id, String::from(url)));
            None
        }
        fn poll_fetch(&mut self, id: u32) -> Option<Result<Fetched, String>> {
            let at = self.ready.iter().position(|r| r.0 == id)?;
            let url = self.ready.remove(at).1;
            Some(Ok(Fetched {
                body: url.clone().into_bytes(),
                url,
                status: 200,
                content_type: String::new(),
                security: String::new(),
                headers: Vec::new(),
            }))
        }
        fn cancel(&mut self, id: u32) {
            self.asked.retain(|a| a.0 != id);
        }
        fn wait_fetch(&mut self) {
            if !self.mute {
                self.ready.extend(self.asked.pop());
            }
        }
    }

    #[test]
    fn answers_land_as_they_arrive_and_before_later_timers() {
        let url = "http://iron.test/";
        let dom = iron_html::parse(
            "<body><script>var seen = '';\
             ['a', 'b'].forEach(function (n) {\
               fetch(n).then(function () { seen += n; document.title = seen; });\
             });\
             setTimeout(function () { seen += 't'; document.title = seen; }, 5000);\
             </script></body>",
        );
        let mut dom = dom.unwrap();
        let mut net = Backwards::default();
        let (report, engine) = run_live(&mut dom, url, View::default(), &mut net);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let engine = engine.unwrap();
        assert!(matches!(engine.global_value("seen"), Value::Str(s) if &*s == "bat"));
    }

    #[test]
    fn scripts_and_modules_load_from_data_urls() {
        let mut dom = iron_html::parse(
            "<script>var seen = 1</script><script src='data:text/javascript;base64,c2VlbiArPSAx'></script>\
             <script type=module src='data:text/javascript,import n from \"data:text/javascript,export default 40\"; seen %2B= n'></script>",
        )
        .unwrap();
        let mut net = Backwards::default();
        let (report, engine) = run_live(&mut dom, "http://iron.test/", View::default(), &mut net);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let engine = engine.unwrap();
        assert!(matches!(engine.global_value("seen"), Value::Number(n) if n == 42.0));
    }

    #[test]
    fn a_data_url_is_no_way_to_local_files() {
        let mut dom = iron_html::parse(
            "<script type=module src='data:text/javascript,import \"file:///etc/passwd\"'></script>",
        )
        .unwrap();
        let mut net = Backwards::default();
        let (report, _) = run_live(&mut dom, "http://iron.test/", View::default(), &mut net);
        assert!(report.errors[0].contains("remota"), "{:?}", report.errors);
    }

    #[test]
    fn document_all_passes_for_undefined() {
        let mut dom = iron_html::parse(
            "<body><p id=x></p><script>var all = document.all, seen = [\
               typeof all, !all, all == null, undefined == all, all === undefined, all == 0,\
               all === document.all, all.x === document.getElementById('x'),\
               all.length === document.getElementsByTagName('*').length,\
               all?.x, all ?? 1, 'all' in document, String(all)].join();</script></body>",
        )
        .unwrap();
        let (report, engine) = run_live(
            &mut dom,
            "http://iron.test/",
            View::default(),
            &mut Backwards::default(),
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let seen = engine.unwrap().global_value("seen").clone();
        let Value::Str(seen) = seen else { panic!() };
        assert_eq!(
            &*seen,
            "undefined,true,true,true,false,false,true,true,true,\
             [object HTMLParagraphElement],[object HTMLAllCollection],true,[object HTMLAllCollection]"
        );
    }

    #[test]
    fn a_silent_request_does_not_hold_a_load_without_a_clock() {
        let dom = iron_html::parse("<script>fetch('a'); setInterval(function () {}, 0);</script>");
        let mut dom = dom.unwrap();
        let mut net = Backwards {
            mute: true,
            ..Backwards::default()
        };
        run_live(&mut dom, "http://iron.test/", View::default(), &mut net);
        assert_eq!(net.asked.len(), 1);
    }

    #[test]
    fn two_pages_on_one_loader_keep_their_own_fetches() {
        let page = |path: &str, net: &mut Backwards| {
            let html = format!(
                "<script>var seen; fetch('{path}').then(function (r) {{ return r.text(); }})\
                 .then(function (t) {{ seen = t; }});</script>"
            );
            let mut dom = iron_html::parse(&html).unwrap();
            let (_, engine) = run_live(&mut dom, "http://iron.test/", View::default(), net);
            (dom, engine.unwrap())
        };
        let mut net = Backwards {
            mute: true,
            ..Backwards::default()
        };
        let (mut first, mut a) = page("a", &mut net);
        let (mut second, mut b) = page("b", &mut net);
        let (_, mut gone) = page("c", &mut net);
        leave(&mut gone, &mut net);
        assert_eq!(net.asked.len(), 2);
        net.mute = false;
        net.wait_fetch();
        net.wait_fetch();
        poll_page(&mut b, &mut second, "http://iron.test/", &mut net, None);
        poll_page(&mut a, &mut first, "http://iron.test/", &mut net, None);
        for (engine, own) in [(&a, "a"), (&b, "b")] {
            assert!(matches!(engine.global_value("seen"), Value::Str(s) if s.ends_with(own)));
        }
    }
}
