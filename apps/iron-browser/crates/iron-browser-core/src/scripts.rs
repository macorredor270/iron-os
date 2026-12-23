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

use crate::websocket;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use iron_dom::{Attribute, Document, NodeId, NodeKind};
use iron_js::{Engine, JsError, Limits, Value};
use iron_net::url::Url;
use iron_net::websocket::Message;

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
    /// Where a script sent the page (`location.href =`, `replace`…).
    pub navigate: Option<String>,
    /// The last URL given to `history.pushState`/`replaceState`.
    pub pushed: Option<String>,
}

/// What the page did with a user event.
#[derive(Debug, Default)]
pub struct Fired {
    /// A listener called `preventDefault`.
    pub prevented: bool,
    pub navigate: Option<String>,
    pub pushed: Option<String>,
    pub errors: Vec<String>,
}

/// Fires `event` on `target` and lets it bubble to the document and window.
pub fn fire(
    engine: &mut Engine,
    dom: &mut Document,
    target: NodeId,
    event: &str,
    key: &str,
    page_url: &str,
    loader: &mut dyn Loader,
) -> Fired {
    let mut fired = Fired::default();
    engine.set_host(core::mem::take(dom));
    // Also restarts the step budget.
    let _ = engine.eval("$iron_navigate = undefined; $iron_pushed = undefined;");
    let element = element_object(engine, target);
    let object = engine.object(&[
        ("type", Value::str(event)),
        ("key", Value::str(key)),
        ("target", element),
        ("defaultPrevented", Value::Bool(false)),
    ]);
    engine.define_method(&object, "preventDefault", prevent_default);
    engine.define_method(&object, "stopPropagation", stop_propagation);
    engine.define_method(&object, "stopImmediatePropagation", stop_immediate);
    engine.set_global_value("$iron_event", object.clone());

    // The path to the root, then the window (-1).
    let mut path = Vec::new();
    let mut current = Some(target);
    while let Some(node) = current {
        current = engine.host::<Document>().and_then(|dom| dom.parent(node));
        path.push(node.0 as f64);
    }
    path.push(-1.0);
    // Capture from the window down, the target, then back up if it bubbles.
    let bubbles = !matches!(event, "focus" | "blur" | "load");
    let mut steps: Vec<(f64, bool)> = path.iter().rev().map(|&node| (node, true)).collect();
    let up = if bubbles { path.len() } else { 1 };
    steps.extend(path[..up].iter().map(|&node| (node, false)));
    for (node, capture) in steps {
        if flag(engine, &object, "cancelBubble") {
            break;
        }
        let mut callbacks = Vec::new();
        let this = if node >= 0.0 {
            element_object(engine, NodeId(node as usize))
        } else {
            Value::Undefined
        };
        // `el.onclick = …` replaces the attribute's handler.
        let property = match &this {
            Value::Object(id) => engine.heap().get_property(*id, &format!("on{event}")),
            _ => engine.global_value(&format!("on{event}")),
        };
        let property = (!capture && matches!(property, Value::Object(_))).then_some(property);
        let has_property = !capture
            && matches!(&this, Value::Object(id)
                if matches!(engine.heap().get_property(*id, &format!("on{event}")), Value::Object(_)));
        if !capture && node >= 0.0 && !has_property {
            let code = engine.host::<Document>().and_then(|dom| {
                let element = dom.element(NodeId(node as usize))?;
                element.attr(&format!("on{event}")).map(String::from)
            });
            if let Some(code) = code {
                let source = format!(
                    "(function (event) {{
{code}
}})"
                );
                match engine.eval(&source) {
                    Ok(callback) => callbacks.push(callback),
                    Err(error) => fired.errors.push(format!("on{event}: {error}")),
                }
            }
        }
        // The attribute's handler was compiled above, ahead of the listeners.
        let mut listeners = Vec::new();
        if let Value::Object(list) = engine.global_value("$iron_ready") {
            for entry in engine.heap().array_elements(list).unwrap_or_default() {
                let Value::Object(pair) = entry else { continue };
                let items = engine.heap().array_elements(pair).unwrap_or_default();
                if matches!(items.first(), Some(Value::Str(name)) if &**name == event)
                    && matches!(items.get(2), Some(Value::Number(at)) if *at == node)
                    && items.get(3).is_some_and(Value::truthy) == capture
                {
                    listeners.push((pair, items));
                }
            }
        }
        if let Some(handler) = property {
            let args = alloc::vec![object.clone()];
            match engine.call_function(handler, this.clone(), args) {
                Ok(Value::Bool(false)) => {
                    let _ = prevent_default(engine, object.clone(), &[]);
                }
                Ok(_) => {}
                Err(error) => fired.errors.push(format!("on{event}: {error}")),
            }
        }
        for callback in callbacks {
            let args = alloc::vec![object.clone()];
            if let Err(error) = engine.call_function(callback, this.clone(), args) {
                fired.errors.push(format!("{event}: {error}"));
            }
        }
        for (pair, items) in listeners {
            if flag(engine, &object, "$immediate") {
                break;
            }
            let Some(callback) = take_listener(engine, pair, &items) else {
                continue;
            };
            let passive = Value::Bool(items.get(4).is_some_and(Value::truthy));
            engine.set_property_value(&object, "$passive", passive);
            let args = alloc::vec![object.clone()];
            if let Err(error) = engine.call_function(callback, this.clone(), args) {
                fired.errors.push(format!("{event}: {error}"));
            }
            engine.set_property_value(&object, "$passive", Value::Bool(false));
        }
    }
    if let Ok(value) = engine.eval("$iron_event.defaultPrevented") {
        fired.prevented = matches!(value, Value::Bool(true));
    }
    // Let what the handlers scheduled run: microtasks (each `eval`), fetches
    // and timers.
    // shortcut: the budget is interpreter steps and a few rounds, not wall
    // clock, so a page cannot loop for ever but a slow server still blocks.
    let mut loader = Some(loader);
    pump_fetches(engine, page_url, &mut loader);
    for _ in 0..4 {
        match engine.run_timers() {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                fired.errors.push(format!("timer: {error}"));
                break;
            }
        }
        pump_fetches(engine, page_url, &mut loader);
    }
    let mut cookies = loader
        .as_mut()
        .map(|loader| loader.cookies(page_url))
        .unwrap_or_default();
    sync_cookies(engine, page_url, &mut loader, &mut cookies);
    pump_sockets(engine, page_url, &mut loader);
    if let Ok(Value::Str(url)) = engine.eval("$iron_navigate") {
        fired.navigate = Some(url.to_string());
    }
    if let Ok(Value::Str(url)) = engine.eval("$iron_pushed") {
        fired.pushed = Some(url.to_string());
    }
    *dom = engine.take_host::<Document>().unwrap_or_default();
    fired
}

fn flag(engine: &Engine, object: &Value, name: &str) -> bool {
    matches!(object, Value::Object(id) if engine.heap().get_property(*id, name).truthy())
}

fn stop_propagation(engine: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    engine.set_property_value(&this, "cancelBubble", Value::Bool(true));
    Ok(Value::Undefined)
}

fn stop_immediate(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    engine.set_property_value(&this, "$immediate", Value::Bool(true));
    stop_propagation(engine, this, args)
}

/// The callback of a registered listener that is still live; a `once` one is
/// spent, and one whose `AbortSignal` fired is gone.
fn take_listener(
    engine: &mut Engine,
    pair: iron_js::value::ObjId,
    items: &[Value],
) -> Option<Value> {
    // Removed by an earlier listener of this same dispatch.
    if !engine.heap().get_property(pair, "0").truthy() {
        return None;
    }
    let aborted = items
        .get(6)
        .is_some_and(|signal| flag(engine, signal, "aborted"));
    if aborted || items.get(5).is_some_and(Value::truthy) {
        engine.heap_mut().set_property(pair, "0", Value::str(""));
    }
    if aborted {
        return None;
    }
    items.get(1).cloned()
}

fn prevent_default(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if flag(engine, &this, "$passive") {
        return Ok(Value::Undefined);
    }
    engine.set_property_value(&this, "defaultPrevented", Value::Bool(true));
    Ok(Value::Undefined)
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
const MAX_SOURCE: usize = 8 * 1024 * 1024;
/// Largest body a script can read through `fetch`, in bytes.
const MAX_FETCH_BODY: usize = 1024 * 1024;

/// Browser APIs the host provides before any page script runs.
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
// `import()` in a classic script resolves against the page.
function $iron_import_classic(spec, options) { return $iron_import('', spec, options); }
(function () {
  var sockets = {}, ops = [], next = 1;
  function WebSocket(url, protocols) {
    var id = next++, listeners = [];
    this.url = String(url); this.readyState = 0; this.protocol = ''; this.binaryType = 'blob';
    this.onopen = this.onmessage = this.onerror = this.onclose = null;
    this.addEventListener = function (type, f) { listeners.push([type, f]) };
    this.removeEventListener = function (type, f) {
      listeners = listeners.filter(function (l) { return l[0] !== type || l[1] !== f });
    };
    this.send = function (data) {
      if (this.readyState === 0) throw new Error('InvalidStateError');
      ops.push(['send', id, String(data)]);
    };
    this.close = function (code) {
      if (this.readyState < 2) { this.readyState = 2; ops.push(['close', id, code || 1000]) }
    };
    this.$emit = function (event) {
      event.target = this;
      var on = this['on' + event.type];
      if (on) on.call(this, event);
      var self = this;
      listeners.slice().forEach(function (l) { if (l[0] === event.type) l[1].call(self, event) });
    };
    sockets[id] = this;
    var list = protocols === undefined ? [] : [].concat(protocols);
    ops.push(['open', id, this.url, list.join(',')]);
  }
  WebSocket.CONNECTING = 0; WebSocket.OPEN = 1; WebSocket.CLOSING = 2; WebSocket.CLOSED = 3;
  window.WebSocket = WebSocket;
  $iron_ws_take = function () { return ops.splice(0) };
  $iron_ws_ids = function () { return Object.keys(sockets) };
  $iron_ws_event = function (id, type, data, code, state, protocol) {
    var socket = sockets[id];
    if (!socket) return;
    socket.readyState = state;
    socket.protocol = protocol;
    if (!type) return;
    if (data && typeof data !== 'string') data = new Uint8Array(data).buffer;
    if (type === 'close') { socket.readyState = 3; delete sockets[id] }
    socket.$emit({ type: type, data: data, code: code, reason: '', wasClean: code !== 1006 });
  };
})();
(function () {
  var observers = [];
  window.MutationObserver = function (callback) {
    var self = this, targets = [], records = [], queued = false;
    function deliver() {
      queued = false;
      var batch = records.splice(0);
      if (batch.length) callback.call(self, batch, self);
    }
    this.observe = function (target, options) {
      var o = options || {};
      var found = targets.filter(function (t) { return t.node === target })[0];
      if (found) found.options = o; else targets.push({ node: target, options: o });
      if (observers.indexOf(self) < 0) observers.push(self);
      $iron_mutate = notify;
    };
    this.disconnect = function () {
      targets = []; records = [];
      observers = observers.filter(function (x) { return x !== self });
    };
    this.takeRecords = function () { return records.splice(0) };
    this.$offer = function (type, node, added, removed, name, old) {
      var wanted = false, keepOld = false;
      targets.forEach(function (t) {
        var o = t.options, n = node;
        while (n && n !== t.node && o.subtree) n = n.parentNode;
        if (n !== t.node) return;
        var filter = o.attributeFilter;
        if (type === 'childList' && !o.childList) return;
        if (type === 'attributes') {
          if (!(o.attributes || o.attributeOldValue || filter)) return;
          if (filter && filter.indexOf(name) < 0) return;
          keepOld = keepOld || !!o.attributeOldValue;
        }
        if (type === 'characterData') {
          if (!(o.characterData || o.characterDataOldValue)) return;
          keepOld = keepOld || !!o.characterDataOldValue;
        }
        wanted = true;
      });
      if (!wanted) return;
      records.push({ type: type, target: node, addedNodes: added, removedNodes: removed,
        attributeName: name, oldValue: keepOld ? old : null });
      if (!queued) { queued = true; queueMicrotask(deliver) }
    };
  };
  function notify(type, node, added, removed, name, old) {
    observers.forEach(function (o) { o.$offer(type, node, added, removed, name, old) });
  }
})();
(function () {
  window.AbortController = function () {
    var listeners = [];
    var signal = {
      aborted: false, reason: undefined, onabort: null,
      addEventListener: function (type, f) { listeners.push(f) },
      removeEventListener: function (type, f) { listeners = listeners.filter(function (g) { return g !== f }) },
      throwIfAborted: function () { if (this.aborted) throw this.reason }
    };
    this.signal = signal;
    this.abort = function (reason) {
      if (signal.aborted) return;
      signal.aborted = true;
      signal.reason = reason === undefined ? new Error('AbortError') : reason;
      var event = { type: 'abort', target: signal };
      if (signal.onabort) signal.onabort(event);
      listeners.slice().forEach(function (f) { f(event) });
    };
  };
})();
(function () {
  function URLSearchParams(init) {
    var list = this.list = [];
    function decode(text) {
      var spaced = String(text).split("+").join(" ");
      try { return decodeURIComponent(spaced); } catch (e) { return spaced; }
    }
    if (typeof init === "string") {
      var parts = (init.charAt(0) === "?" ? init.slice(1) : init).split("&");
      for (var i = 0; i < parts.length; i++) {
        if (!parts[i]) continue;
        var at = parts[i].indexOf("=");
        list.push(at < 0 ? [decode(parts[i]), ""]
          : [decode(parts[i].slice(0, at)), decode(parts[i].slice(at + 1))]);
      }
    } else if (init) {
      for (var key in init) list.push([key, String(init[key])]);
    }
  }
  var p = URLSearchParams.prototype;
  p.append = function (k, v) { this.list.push([String(k), String(v)]); };
  p.getAll = function (k) {
    return this.list.filter(function (e) { return e[0] === k; }).map(function (e) { return e[1]; });
  };
  p.get = function (k) { var all = this.getAll(k); return all.length ? all[0] : null; };
  p.has = function (k) { return this.getAll(k).length > 0; };
  p["delete"] = function (k) { this.list = this.list.filter(function (e) { return e[0] !== k; }); };
  p.set = function (k, v) { this["delete"](k); this.append(k, v); };
  p.forEach = function (f, self) {
    for (var i = 0; i < this.list.length; i++) f.call(self, this.list[i][1], this.list[i][0], this);
  };
  p.toString = function () {
    return this.list.map(function (e) {
      return encodeURIComponent(e[0]) + "=" + encodeURIComponent(e[1]);
    }).join("&");
  };
  window.URLSearchParams = URLSearchParams;

  // Storage lives as long as the page.
  function storage() {
    var data = new Map();
    return {
      getItem: function (k) { return data.has(String(k)) ? data.get(String(k)) : null; },
      setItem: function (k, v) { data.set(String(k), String(v)); },
      removeItem: function (k) { data["delete"](String(k)); },
      clear: function () { data = new Map(); }
    };
  }
  window.localStorage = storage();
  window.sessionStorage = storage();

  // Interface objects that polyfills read `.prototype` from.
  var names = ["EventTarget", "Node", "Element", "HTMLElement", "HTMLFormElement",
    "HTMLInputElement", "HTMLAnchorElement", "HTMLImageElement", "HTMLScriptElement",
    "SVGElement", "Event", "Window", "Document", "DocumentFragment", "CharacterData",
    "Text", "Comment", "DocumentType", "HTMLDocument", "HTMLButtonElement", "HTMLSelectElement",
    "HTMLTextAreaElement", "HTMLDivElement", "HTMLMediaElement", "HTMLIFrameElement"];
  for (var n = 0; n < names.length; n++) {
    if (!window[names[n]]) window[names[n]] = function () {};
  }
  // The page keeps the document; only the address changes.
  window.history = {
    state: null, length: 1,
    pushState: function (state, title, url) {
      this.state = state;
      if (url !== undefined && url !== null) $iron_pushed = String(url);
    },
    back: function () {}, forward: function () {}, go: function () {}
  };
  window.history.replaceState = window.history.pushState;
  window.queueMicrotask = function (f) { Promise.resolve().then(f); };
})();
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
  // fetch: requests wait in a queue until the host answers them after the
  // script. Only GET is supported, and there is no CORS or cookie jar yet.
  var fetchQueue = [];
  var fetchSent = {};
  function IronHeaders(headers) {
    this._headers = headers || {};
  }
  IronHeaders.prototype.get = function (name) {
    var value = this._headers[String(name).toLowerCase()];
    return value === undefined ? null : String(value);
  };
  IronHeaders.prototype.has = function (name) {
    return this._headers[String(name).toLowerCase()] !== undefined;
  };
  function IronResponse(status, body, url, headers) {
    this.status = status;
    this.ok = status >= 200 && status < 300;
    this.url = url;
    this.headers = new IronHeaders(headers);
    this._body = body;
  }
  IronResponse.prototype.text = function () { return Promise.resolve(this._body); };
  IronResponse.prototype.json = function () {
    try { return Promise.resolve(JSON.parse(this._body)); }
    catch (error) { return Promise.reject(error); }
  };
  IronResponse.prototype.arrayBuffer = function () {
    var bytes = [];
    for (var i = 0; i < this._body.length; i += 1) {
      bytes.push(this._body.charCodeAt(i) & 255);
    }
    return Promise.resolve(new Uint8Array(bytes));
  };
  if (typeof window !== "undefined") {
    window.Response = IronResponse;
    window.XMLHttpRequest = IronXHR;
    window.fetch = function (input, init) {
      var url = typeof input === "string" ? input : String(input && input.url);
      var options = init || {};
      var headers = {};
      if (options.headers) {
        for (var name in options.headers) {
          headers[String(name).toLowerCase()] = String(options.headers[name]);
        }
      }
      return new Promise(function (resolve, reject) {
        fetchQueue.push({
          url: url,
          method: options.method ? String(options.method).toUpperCase() : "GET",
          body: options.body,
          headers: headers,
          resolve: resolve,
          reject: reject
        });
      });
    };
  }
  $iron_fetch_take = function () {
    var out = [];
    for (var i = 0; i < fetchQueue.length; i += 1) {
      if (fetchSent[i]) continue;
      fetchSent[i] = true;
      var request = fetchQueue[i];
      var pairs = [];
      for (var name in (request.headers || {})) {
        pairs.push([String(name), String(request.headers[name])]);
      }
      out.push([
        i,
        request.url,
        request.method || "GET",
        request.body === undefined || request.body === null ? "" : String(request.body),
        (request.headers && request.headers["content-type"]) || "",
        pairs
      ]);
    }
    return out;
  };
  $iron_fetch_resolve = function (index, status, body, url, contentType, responseHeaders) {
    var request = fetchQueue[index];
    if (!request) return;
    var headers = {};
    if (responseHeaders) {
      for (var i = 0; i < responseHeaders.length; i += 1) {
        headers[String(responseHeaders[i][0]).toLowerCase()] = String(responseHeaders[i][1]);
      }
    }
    if (contentType) headers["content-type"] = String(contentType);
    if (request.xhr) {
      var xhr = request.xhr;
      xhr.status = status;
      xhr.responseText = body;
      xhr.response = xhr.responseType === "json" ? parseJson(body) : body;
      xhr._responseHeaders = headers;
      xhr.readyState = 4;
      if (typeof xhr.onreadystatechange === "function") xhr.onreadystatechange();
      if (typeof xhr.onload === "function") xhr.onload();
      return;
    }
    // Call the stored resolver on its own: as a method of `request` it would
    // get the wrong `this` and never settle the promise.
    var resolve = request.resolve;
    resolve(new IronResponse(status, body, url, headers));
  };
  $iron_fetch_reject = function (index, message) {
    var request = fetchQueue[index];
    if (!request) return;
    if (request.xhr) {
      var xhr = request.xhr;
      xhr.status = 0;
      xhr.readyState = 4;
      if (typeof xhr.onreadystatechange === "function") xhr.onreadystatechange();
      if (typeof xhr.onerror === "function") xhr.onerror();
      return;
    }
    var reject = request.reject;
    reject(new TypeError(message));
  };

  function parseJson(text) {
    try { return JSON.parse(text); }
    catch (error) { return null; }
  }

  // XMLHttpRequest (GET) shares the fetch queue; `send()` answers after the
  // script, like a network request that is already in flight.
  function IronXHR() {
    this.readyState = 0;
    this.status = 0;
    this.responseText = "";
    this.response = "";
    this.responseType = "";
    this.onload = null;
    this.onerror = null;
    this.onreadystatechange = null;
    this._url = "";
    this._method = "GET";
    this._responseHeaders = {};
  }
  IronXHR.prototype.open = function (method, url) {
    this._method = String(method || "GET");
    this._url = String(url);
    this.readyState = 1;
    if (typeof this.onreadystatechange === "function") this.onreadystatechange();
  };
  IronXHR.prototype.setRequestHeader = function (name, value) {
    if (!this._headers) this._headers = {};
    this._headers[String(name).toLowerCase()] = String(value);
  };
  IronXHR.prototype.getAllResponseHeaders = function () {
    var out = "";
    for (var name in (this._responseHeaders || {})) {
      out += name + ": " + this._responseHeaders[name] + "\r\n";
    }
    return out;
  };
  IronXHR.prototype.getResponseHeader = function (name) {
    var value = this._responseHeaders[String(name).toLowerCase()];
    return value === undefined ? null : value;
  };
  IronXHR.prototype.send = function (body) {
    var xhr = this;
    var method = String(xhr._method).toUpperCase();
    if (["GET", "POST", "PUT", "PATCH", "DELETE"].indexOf(method) < 0) {
      setTimeout(function () {
        xhr.status = 0;
        xhr.readyState = 4;
        if (typeof xhr.onreadystatechange === "function") xhr.onreadystatechange();
        if (typeof xhr.onerror === "function") xhr.onerror();
      }, 0);
      return;
    }
    var headers = xhr._headers || {};
    if (body !== undefined && body !== null && !headers["content-type"]) {
      headers["content-type"] = "application/x-www-form-urlencoded";
    }
    fetchQueue.push({
      url: xhr._url,
      xhr: xhr,
      method: method,
      body: body,
      headers: headers
    });
  };
  IronXHR.prototype.abort = function () {
    this.readyState = 0;
  };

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
    "text/ecmascript",
    "application/ecmascript",
];

/// A script to run, in document order.
enum Source {
    Inline(String),
    External(String),
    /// `type="module"`: dependencies are loaded before it runs.
    Module(String),
    ModuleExternal(String),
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
        // A module-capable browser never runs `<script nomodule>`.
        if element.attr("nomodule").is_some() {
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
        let module = kind == "module";
        if let Some(src) = element.attr("src") {
            let src = src.trim();
            if src.is_empty() {
                continue;
            }
            external += 1;
            if include_external {
                sources.push(if module {
                    Source::ModuleExternal(String::from(src))
                } else {
                    Source::External(String::from(src))
                });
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
        sources.push(if module {
            Source::Module(source)
        } else {
            Source::Inline(source)
        });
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
    execute(dom, page_url, sources, external, None).0
}

/// Runs inline and external scripts in document order. `loader` supplies the
/// network or file system; without it external scripts are only counted.
pub fn run_page(dom: &mut Document, page_url: &str, loader: &mut dyn Loader) -> ScriptReport {
    run_live(dom, page_url, loader).0
}

/// Like [`run_page`], keeping the engine so that user events reach the page.
pub fn run_live(
    dom: &mut Document,
    page_url: &str,
    loader: &mut dyn Loader,
) -> (ScriptReport, Option<Engine>) {
    strip_noscript(dom);
    let (sources, external) = collect(dom, true);
    if sources.is_empty() {
        return (
            ScriptReport {
                external,
                ..ScriptReport::default()
            },
            None,
        );
    }
    let (report, engine) = execute(dom, page_url, sources, external, Some(loader));
    (report, Some(engine))
}

/// Answers the fetch requests scripts queued, round after round (a `.then`
/// callback may fetch again). Runs before the page's timers, like a browser
/// event loop, so promise chains settle in order.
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

fn sync_cookies(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut Option<&mut dyn Loader>,
    last: &mut String,
) {
    let Ok(Value::Str(value)) = engine.eval("document.cookie") else {
        return;
    };
    let value = value.to_string();
    if value == *last {
        return;
    }
    if let Some(loader) = loader.as_mut() {
        loader.set_cookie(page_url, &value);
    }
    *last = value;
}

/// Carries out what the page asked of its sockets and hands it what arrived.
/// `true` if a handler ran.
fn pump_sockets(engine: &mut Engine, page_url: &str, loader: &mut Option<&mut dyn Loader>) -> bool {
    let Some(loader) = loader.as_deref_mut() else {
        return false;
    };
    let mut ran = false;
    let Ok(Value::Object(ops)) = engine.eval("$iron_ws_take()") else {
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
        match (&**kind, items.get(2)) {
            ("open", Some(Value::Str(url))) => {
                let protocols = match items.get(3) {
                    Some(Value::Str(list)) => list.to_string(),
                    _ => String::new(),
                };
                let protocols: Vec<&str> = protocols.split(',').filter(|p| !p.is_empty()).collect();
                if loader.websocket(id, page_url, url, &protocols).is_err() {
                    socket_event(engine, id, "error", Value::Null, 0, 3, "");
                    socket_event(engine, id, "close", Value::Null, 1006, 3, "");
                    ran = true;
                }
            }
            ("send", Some(Value::Str(text))) => loader.websocket_send(id, text),
            ("close", Some(Value::Number(code))) => loader.websocket_close(id, *code as u16),
            _ => {}
        }
    }
    let Ok(Value::Object(ids)) = engine.eval("$iron_ws_ids()") else {
        return ran;
    };
    for id in engine.heap().array_elements(ids).unwrap_or_default() {
        let Ok(id) = id.to_js_string(engine.heap()).parse::<u32>() else {
            continue;
        };
        let (state, protocol, events) = loader.websocket_poll(id);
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
            socket_event(engine, id, kind, data, code, state, &protocol);
            ran = true;
        }
    }
    ran
}

fn socket_event(
    engine: &mut Engine,
    id: u32,
    kind: &str,
    data: Value,
    code: u16,
    state: u8,
    protocol: &str,
) {
    let emit = engine.global_value("$iron_ws_event");
    let args = alloc::vec![
        Value::Number(f64::from(id)),
        Value::str(kind),
        data,
        Value::Number(f64::from(code)),
        Value::Number(f64::from(state)),
        Value::str(protocol),
    ];
    // A throwing handler must not stop the others.
    let _ = engine.call_function(emit, Value::Undefined, args);
}

/// `pump_sockets` for a page at rest.
pub fn poll_sockets(
    engine: &mut Engine,
    dom: &mut Document,
    page_url: &str,
    loader: &mut dyn Loader,
) -> bool {
    engine.set_host(core::mem::take(dom));
    let ran = pump_sockets(engine, page_url, &mut Some(loader));
    // Also runs the microtasks the handlers queued.
    let _ = engine.eval("");
    *dom = engine.take_host::<Document>().unwrap_or_default();
    ran
}

fn pump_fetches(engine: &mut Engine, page_url: &str, loader: &mut Option<&mut dyn Loader>) {
    for _ in 0..4 {
        pump_imports(engine, page_url, loader);
        let Ok(Value::Object(list)) = engine.eval("$iron_fetch_take()") else {
            return;
        };
        let requests = engine.heap().array_elements(list).unwrap_or_default();
        if requests.is_empty() {
            return;
        }
        for request in requests {
            let Value::Object(pair) = request else {
                continue;
            };
            let index = match engine.heap().get_property(pair, "0") {
                Value::Number(index) => index as i64,
                _ => continue,
            };
            let Value::Str(url) = engine.heap().get_property(pair, "1") else {
                continue;
            };
            let url = url.to_string();
            let method = match engine.heap().get_property(pair, "2") {
                Value::Str(method) => method.to_ascii_uppercase(),
                _ => String::from("GET"),
            };
            let body = match engine.heap().get_property(pair, "3") {
                Value::Str(body) => Some(body.to_string()),
                _ => None,
            };
            let content_type = match engine.heap().get_property(pair, "4") {
                Value::Str(value) => value.to_string(),
                _ => String::new(),
            };
            let mut headers = Vec::new();
            if let Value::Object(pairs) = engine.heap().get_property(pair, "5") {
                for entry in engine.heap().array_elements(pairs).unwrap_or_default() {
                    let Value::Object(entry) = entry else {
                        continue;
                    };
                    let name = engine.heap().get_property(entry, "0");
                    let value = engine.heap().get_property(entry, "1");
                    if let (Value::Str(name), Value::Str(value)) = (name, value) {
                        let name = name.to_string();
                        if name != "content-type" {
                            headers.push((name, value.to_string()));
                        }
                    }
                }
            }
            let script = match resolve_source(page_url, &url) {
                Some(Resolved::Network(target)) => {
                    let supported =
                        matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE");
                    let post = (supported && method != "GET").then(|| crate::browser::Post {
                        method: method.clone(),
                        content_type: if content_type.is_empty() {
                            String::from("application/x-www-form-urlencoded")
                        } else {
                            content_type.clone()
                        },
                        body: body.clone().unwrap_or_default().into_bytes(),
                        headers: headers.clone(),
                    });
                    let fetched = if supported {
                        loader
                            .as_mut()
                            .and_then(|loader| loader.fetch(&target, post.as_ref()).ok())
                    } else {
                        None
                    };
                    match fetched {
                        Some(fetched) if !cors_allows(page_url, &target, &fetched.headers) => {
                            format!("$iron_fetch_reject({index}, \"bloqueado por CORS\")")
                        }
                        Some(fetched) => {
                            let body = String::from_utf8_lossy(
                                &fetched.body[..fetched.body.len().min(MAX_FETCH_BODY)],
                            )
                            .into_owned();
                            format!(
                                "$iron_fetch_resolve({index}, {}, {}, {}, {}, {})",
                                fetched.status,
                                js_string(&body),
                                js_string(&fetched.url),
                                js_string(&fetched.content_type),
                                js_headers(&fetched.headers)
                            )
                        }
                        None if !supported => format!(
                            "$iron_fetch_reject({index}, {})",
                            js_string("método no soportado")
                        ),
                        None => format!(
                            "$iron_fetch_reject({index}, {})",
                            js_string(&format!("la petición {method} {target} falló"))
                        ),
                    }
                }
                Some(Resolved::File(_)) if method != "GET" => {
                    format!("$iron_fetch_reject({index}, \"solo GET para archivos locales\")")
                }
                Some(Resolved::File(path)) => {
                    match loader.as_mut().and_then(|loader| loader.load(&path).ok()) {
                        Some(bytes) => {
                            let body =
                                String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_FETCH_BODY)])
                                    .into_owned();
                            format!(
                                "$iron_fetch_resolve({index}, 200, {}, {}, \"\", [])",
                                js_string(&body),
                                js_string(&format!("file://{path}"))
                            )
                        }
                        None => format!(
                            "$iron_fetch_reject({index}, {})",
                            js_string(&format!("no se pudo leer {path}"))
                        ),
                    }
                }
                None => format!("$iron_fetch_reject({index}, \"URL no soportada\")"),
            };
            let _ = engine.eval(&script);
        }
    }
}

/// A JavaScript string literal (UTF-8 text, control characters escaped).
/// Response headers as a JavaScript literal: `[["name", "value"], …]`.
fn js_headers(headers: &[(String, String)]) -> String {
    let mut out = String::from("[");
    for (i, (name, value)) in headers.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('[');
        out.push_str(&js_string(&name.to_ascii_lowercase()));
        out.push(',');
        out.push_str(&js_string(value));
        out.push(']');
    }
    out.push(']');
    out
}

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
) -> Result<(String, String), String> {
    let target =
        resolve_source(page_url, src).ok_or_else(|| format!("no se puede resolver {src}"))?;
    let base = match &target {
        Resolved::Network(url) => url.clone(),
        Resolved::File(path) => format!("file://{path}"),
    };
    let code = loader
        .as_mut()
        .and_then(|loader| fetch_script(&mut **loader, &target))
        .ok_or_else(|| format!("no se pudo cargar {src}"))?;
    Ok((code, base))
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
        .compile_module(code)
        .map_err(|error| format!("{base}: {}", error.message))?;
    // Nothing else holds the factory until the registry does.
    engine.pin(factory.clone());
    let mut targets = Vec::new();
    for spec in &requests {
        targets.push(module_target(base, spec)?);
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
    for (dep_key, target) in targets {
        ensure_module(engine, page_url, loader, &dep_key, &target)?;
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
) -> Result<(), String> {
    let has = engine.global_value("$iron_has");
    let known = engine.call_function(has, Value::Undefined, vec![Value::str(key)]);
    if matches!(known, Ok(Value::Bool(true))) {
        return Ok(());
    }
    let json = key.ends_with(JSON_TYPE);
    let name = key.strip_suffix(JSON_TYPE).unwrap_or(key);
    let mut code = loader
        .as_mut()
        .and_then(|loader| fetch_module(&mut **loader, page_url, target, json))
        .ok_or_else(|| format!("no se pudo cargar {name}"))?;
    if json {
        code = format!("export default JSON.parse({})", js_string(&code));
    }
    let base = match target {
        Resolved::Network(url) => url.clone(),
        Resolved::File(path) => format!("file://{path}"),
    };
    load_module(engine, page_url, loader, key, &code, &base)
}

/// Like [`fetch_script`], but a module from another origin needs CORS, and JSON
/// must be served as JSON.
fn fetch_module(
    loader: &mut dyn Loader,
    page_url: &str,
    target: &Resolved,
    json: bool,
) -> Option<String> {
    let Resolved::Network(url) = target else {
        return fetch_script(loader, target);
    };
    let response = loader.fetch(url, None).ok()?;
    let typed = !json || response.content_type.to_ascii_lowercase().contains("json");
    (response.status < 400 && typed && cors_allows(page_url, url, &response.headers))
        .then(|| String::from_utf8_lossy(&response.body).into_owned())
}

/// The cache key and location of `spec` as imported from `base`.
fn module_target(base: &str, spec: &str) -> Result<(String, Resolved), String> {
    let (spec, kind) = match spec.strip_suffix(JSON_TYPE) {
        Some(spec) => (spec, JSON_TYPE),
        None => (spec, ""),
    };
    let target =
        resolve_source(base, spec).ok_or_else(|| format!("no se puede resolver {spec}"))?;
    let key = match &target {
        Resolved::Network(url) => url.clone(),
        Resolved::File(path) => {
            if base.starts_with("http:") || base.starts_with("https:") {
                return Err(format!("una página remota no puede importar {spec}"));
            }
            path.clone()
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
) -> Result<(), String> {
    load_module(engine, page_url, loader, key, code, base)?;
    let start = engine.global_value("$iron_module_start");
    engine
        .call_function(start, Value::Undefined, vec![Value::str(key)])
        .and_then(|_| engine.run_microtasks())
        .map_err(|error| error.message)?;
    match engine.eval("$iron_module_errors.splice(0).join('; ')") {
        Ok(Value::Str(errors)) if !errors.is_empty() => Err(errors.to_string()),
        _ => Ok(()),
    }
}

/// Loads what `import()` asked for and settles its promise.
fn pump_imports(engine: &mut Engine, page_url: &str, loader: &mut Option<&mut dyn Loader>) {
    for _ in 0..256 {
        // One at a time: the callbacks stay in the page until settled.
        let Ok(Value::Object(request)) = engine.eval("$iron_import_next()") else {
            return;
        };
        let Value::Number(id) = engine.heap().get_property(request, "0") else {
            return;
        };
        let Value::Str(referrer) = engine.heap().get_property(request, "1") else {
            return;
        };
        let Value::Str(spec) = engine.heap().get_property(request, "2") else {
            return;
        };
        let (referrer, spec) = (referrer.to_string(), spec.to_string());
        let referrer = if referrer.is_empty() {
            String::from(page_url)
        } else {
            referrer
        };
        let loaded = module_target(&referrer, &spec).and_then(|(key, target)| {
            ensure_module(engine, page_url, loader, &key, &target).map(|()| key)
        });
        let (key, error) = match loaded {
            Ok(key) => (key, String::new()),
            Err(error) => (String::new(), error),
        };
        let settle = engine.global_value("$iron_import_settle");
        let args = vec![Value::Number(id), Value::str(&key), Value::str(&error)];
        if engine
            .call_function(settle, Value::Undefined, args)
            .and_then(|_| engine.run_microtasks())
            .is_err()
        {
            return;
        }
    }
}

fn execute(
    dom: &mut Document,
    page_url: &str,
    sources: Vec<Source>,
    external: usize,
    mut loader: Option<&mut dyn Loader>,
) -> (ScriptReport, Engine) {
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
    // Host APIs (EME feature detection…) before the page gets a chance to run.
    let _ = engine.eval(PRELUDE_JS);
    let import = engine.global_value("$iron_import_classic");
    engine.set_global_value("@@import", import);
    let initial_cookies = loader
        .as_mut()
        .map(|loader| loader.cookies(page_url))
        .unwrap_or_default();
    if !initial_cookies.is_empty() {
        let _ = engine.eval(&format!(
            "document.cookie = {};",
            js_string(&initial_cookies)
        ));
    }
    let mut last_cookies = initial_cookies;

    let mut total = 0usize;
    for (index, source) in sources.into_iter().enumerate() {
        let loaded = match source {
            Source::Inline(code) => Ok((code, false, String::from(page_url))),
            Source::Module(code) => Ok((code, true, String::from(page_url))),
            Source::External(src) => {
                load_script(page_url, &src, &mut loader).map(|(code, base)| (code, false, base))
            }
            Source::ModuleExternal(src) => {
                load_script(page_url, &src, &mut loader).map(|(code, base)| (code, true, base))
            }
        };
        let (code, module, base) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                report.errors.push(format!("{}: {error}", index + 1));
                continue;
            }
        };
        total += code.len();
        if total > MAX_SOURCE {
            report
                .errors
                .push(format!("{}: script demasiado grande", index + 1));
            break;
        }
        if module {
            match run_module(
                &mut engine,
                page_url,
                &code,
                &base,
                &format!("{base}#{index}"),
                &mut loader,
            ) {
                Ok(()) => report.ran += 1,
                Err(error) => report.errors.push(format!("{}: {error}", index + 1)),
            }
            sync_cookies(&mut engine, page_url, &mut loader, &mut last_cookies);
            pump_fetches(&mut engine, page_url, &mut loader);
            continue;
        }
        set_current_script(&mut engine, &code, &base, page_url);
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
        sync_cookies(&mut engine, page_url, &mut loader, &mut last_cookies);
        pump_fetches(&mut engine, page_url, &mut loader);
    }
    report
        .errors
        .extend(dispatch(&mut engine, "DOMContentLoaded"));
    report.errors.extend(dispatch(&mut engine, "load"));
    sync_cookies(&mut engine, page_url, &mut loader, &mut last_cookies);
    pump_fetches(&mut engine, page_url, &mut loader);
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
        pump_fetches(&mut engine, page_url, &mut loader);
    }
    pump_sockets(&mut engine, page_url, &mut loader);
    // A timer may have set a cookie just before navigating.
    sync_cookies(&mut engine, page_url, &mut loader, &mut last_cookies);
    if let Ok(Value::Str(target)) = engine.eval("$iron_navigate") {
        report.navigate = Some(target.to_string());
    }
    if let Ok(Value::Str(url)) = engine.eval("$iron_pushed") {
        report.pushed = Some(url.to_string());
    }
    report.logs = engine.take_logs();

    let restored = engine.take_host::<Document>().unwrap_or_default();
    *dom = restored;
    (report, engine)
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
    fn eme_reports_no_content_decryption_module() {
        let source = "<body><p id='state'>pending</p><script>\
            navigator.requestMediaKeySystemAccess('com.widevine.alpha').then(function () {\
                document.getElementById('state').textContent = 'granted';\
            }).catch(function (error) {\
                document.getElementById('state').textContent = error.name;\
            });\n        </script></body>";
        let mut dom = iron_html::parse(source).unwrap();
        let report = run_inline(&mut dom, "iron://eme");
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
        let report = run_inline(&mut dom, "iron://clearkey");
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
        let report = run_inline(&mut dom, "iron://m");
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
        let report = run_inline(&mut dom, "iron://tla");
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
        let report = run_inline(&mut dom, "iron://module");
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
    engine.define_method(&document, "removeEventListener", remove_event_listener);
    engine.define_method(&document, "createDocumentFragment", create_fragment);
    engine.define_method(&document, "write", document_write);
    engine.define_method(&document, "writeln", document_write);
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
        ("$href", Value::str(page_url)),
        ("protocol", Value::str(&format!("{scheme}:"))),
        ("host", Value::str(host)),
        ("hostname", Value::str(hostname)),
        ("pathname", Value::str(&format!("/{path}"))),
        ("search", Value::str(&format!("?{query}"))),
        ("hash", Value::str(&format!("#{hash}"))),
        ("origin", Value::str(&format!("{scheme}://{host}"))),
    ]);
    engine.define_getter(&location, "href", get_href);
    engine.define_setter(&location, "href", navigate_to);
    engine.define_method(&location, "assign", navigate_to);
    engine.define_method(&location, "replace", navigate_to);
    engine.define_method(&location, "reload", reload);
    engine.set_global_value("$iron_navigate", Value::Undefined);
    engine.set_global_value("$iron_pushed", Value::Undefined);
    let navigator = engine.object(&[("userAgent", Value::str(iron_net::http::USER_AGENT))]);
    engine.define_method(&navigator, "sendBeacon", beacon);
    engine.set_property_value(&document, "location", location.clone());
    engine.set_property_value(&document, "readyState", Value::str("complete"));
    engine.set_property_value(&document, "cookie", Value::str(""));
    let style = engine.create_object();
    engine.set_property_value(&document, "style", style);
    let window = engine.create_object();
    engine.set_property_value(&window, "document", document.clone());
    engine.set_property_value(&window, "location", location.clone());
    engine.set_property_value(&window, "navigator", navigator);
    engine.set_property_value(&document, "defaultView", window.clone());
    engine.set_property_value(&window, "innerWidth", Value::Number(1024.0));
    engine.set_property_value(&window, "innerHeight", Value::Number(768.0));
    let global = engine.create_object();
    engine.set_property_value(&window, "global", global.clone());
    engine.set_global_value("global", global);
    engine.set_property_value(&window, "devicePixelRatio", Value::Number(1.0));
    let google = engine.object(&[]); // Google namespace
    engine.set_property_value(&window, "google", google);
    let screen = engine.object(&[
        ("width", Value::Number(1024.0)),
        ("height", Value::Number(768.0)),
    ]);
    engine.set_property_value(&window, "screen", screen);
    let performance = engine.create_object();
    engine.define_method(&performance, "now", clock_now);
    engine.set_property_value(&window, "performance", performance);
    engine.define_method(&window, "addEventListener", add_event_listener);
    engine.define_method(&window, "removeEventListener", remove_event_listener);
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

fn get_href(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let Value::Object(id) = this else {
        return Ok(Value::Undefined);
    };
    Ok(engine.heap().get_property(id, "$href"))
}

fn navigate_to(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let target = text_arg(engine, args, 0);
    engine.set_global_value("$iron_navigate", Value::str(&target));
    Ok(Value::Undefined)
}

fn reload(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let url = get_href(engine, this, &[])?;
    engine.set_global_value("$iron_navigate", url);
    Ok(Value::Undefined)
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

/// The one JS object of a node: `el === el`, and what a page sets on it stays.
/// Arena ids are never reused, so `$iron_nodes` is bounded by the document and
/// dies with the page's engine.
/// shortcut: detached nodes keep their entry until then.
fn element_object(engine: &mut Engine, id: NodeId) -> Value {
    let cache = match engine.global_value("$iron_nodes") {
        Value::Object(list) => list,
        _ => {
            let list = engine.create_object();
            engine.set_global_value("$iron_nodes", list.clone());
            let Value::Object(list) = list else {
                return Value::Null;
            };
            list
        }
    };
    let slot = id.0.to_string();
    if let found @ Value::Object(_) = engine.heap().get_property(cache, &slot) {
        return found;
    }
    let object = engine.create_object();
    engine.heap_mut().set_property(cache, &slot, object.clone());
    engine.set_host_handle(&object, id.0 as u64);
    engine.define_method(&object, "setAttribute", set_attribute);
    engine.define_method(&object, "getAttribute", get_attribute);
    engine.define_method(&object, "removeAttribute", remove_attribute);
    engine.define_method(&object, "appendChild", append_child);
    engine.define_method(&object, "removeChild", remove_child);
    engine.define_method(&object, "addEventListener", add_event_listener);
    engine.define_method(&object, "removeEventListener", remove_event_listener);
    engine.define_method(&object, "remove", remove_self);
    engine.define_method(&object, "hasAttribute", has_attribute);
    engine.define_getter(&object, "parentNode", get_parent);
    engine.define_getter(&object, "parentElement", get_parent);
    engine.define_getter(&object, "src", get_src);
    engine.define_getter(&object, "value", get_value);
    engine.define_setter(&object, "value", set_value);
    engine.define_setter(&object, "src", set_src);
    engine.define_getter(&object, "innerHTML", get_inner_html);
    engine.define_setter(&object, "innerHTML", set_inner_html);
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

    // shortcut: inline style written by scripts is not reflected in the DOM.
    let style = engine.create_object();
    engine.define_method(&style, "setProperty", no_op);
    engine.define_method(&style, "removeProperty", empty_string);
    engine.define_method(&style, "getPropertyValue", empty_string);
    engine.set_property_value(&object, "style", style);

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

const FRAGMENT: &str = "#fragment";

fn create_fragment(engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let tag = [Value::str(FRAGMENT)];
    create_element(engine, Value::Undefined, &tag)
}

fn remove_event_listener(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event = text_arg(engine, args, 0);
    let capture = match args.get(2) {
        Some(Value::Object(id)) => engine.heap().get_property(*id, "capture").truthy(),
        other => matches!(other, Some(Value::Bool(true))),
    };
    let Value::Object(list) = engine.global_value("$iron_ready") else {
        return Ok(Value::Undefined);
    };
    for entry in engine.heap().array_elements(list).unwrap_or_default() {
        let Value::Object(pair) = entry else { continue };
        let items = engine.heap().array_elements(pair).unwrap_or_default();
        if matches!(items.first(), Some(Value::Str(name)) if **name == *event)
            && matches!((items.get(1), args.get(1)),
                (Some(Value::Object(a)), Some(Value::Object(b))) if a == b)
            && items.get(3).is_some_and(Value::truthy) == capture
        {
            engine.heap_mut().set_property(pair, "0", Value::str(""));
        }
    }
    Ok(Value::Undefined)
}

fn get_parent(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let parent = node_of(engine, &this).and_then(|id| {
        let dom = engine.host::<Document>()?;
        dom.parent(id).filter(|p| dom.element(*p).is_some())
    });
    Ok(parent.map_or(Value::Null, |id| element_object(engine, id)))
}

fn remove_self(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if let Some(id) = node_of(engine, &this)
        && let Some(dom) = engine.host_mut::<Document>()
        && let Some(parent) = dom.parent(id)
    {
        detach(dom, id);
        mutated(engine, "childList", parent, &[], &[id], None, None);
    }
    Ok(Value::Undefined)
}

fn get_src(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(match get_attribute(engine, this, &[Value::str("src")])? {
        Value::Null | Value::Undefined => Value::str(""),
        value => value,
    })
}

fn has_attribute(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = get_attribute(engine, this, args)?;
    Ok(Value::Bool(!matches!(
        value,
        Value::Null | Value::Undefined
    )))
}

fn get_value(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(match get_attribute(engine, this, &[Value::str("value")])? {
        Value::Null | Value::Undefined => Value::str(""),
        value => value,
    })
}

fn set_value(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    set_attribute(engine, this, &[Value::str("value"), value])
}

fn set_src(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    set_attribute(engine, this, &[Value::str("src"), value])
}

/// Copies the parsed `html` under `parent`.
fn append_html(dom: &mut Document, parent: NodeId, html: &str) {
    fn import(dom: &mut Document, source: &Document, node: NodeId) -> NodeId {
        let copy = dom.create_detached(source.node(node).kind.clone());
        for child in source.children(node) {
            let child = import(dom, source, *child);
            dom.insert(copy, child);
        }
        copy
    }
    let Ok(source) = iron_html::parse(html) else {
        return;
    };
    for tag in ["head", "body"] {
        if let Some(root) = first_element(&source, Document::ROOT, tag) {
            for child in source.children(root) {
                let child = import(dom, &source, *child);
                dom.insert(parent, child);
            }
        }
    }
}

fn set_inner_html(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let html = text_arg(engine, args, 0);
    if let Some(id) = node_of(engine, &this)
        && let Some(dom) = engine.host_mut::<Document>()
    {
        let removed = dom.children(id).to_vec();
        for &child in &removed {
            detach(dom, child);
        }
        append_html(dom, id, &html);
        let added = children_of(engine, id);
        mutated(engine, "childList", id, &added, &removed, None, None);
    }
    Ok(Value::Undefined)
}

fn get_inner_html(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    fn escape(out: &mut String, text: &str) {
        for c in text.chars() {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                _ => out.push(c),
            }
        }
    }
    fn write(out: &mut String, dom: &Document, id: NodeId) {
        for child in dom.children(id) {
            if let NodeKind::Element(element) = &dom.node(*child).kind {
                out.push('<');
                out.push_str(&element.tag);
                for attribute in &element.attributes {
                    out.push(' ');
                    out.push_str(&attribute.name);
                    out.push_str("=\"");
                    escape(out, &attribute.value);
                    out.push('"');
                }
                out.push('>');
                write(out, dom, *child);
                if !matches!(
                    &*element.tag,
                    "br" | "img" | "input" | "meta" | "link" | "hr"
                ) {
                    out.push_str(&format!("</{}>", element.tag));
                }
            } else if let NodeKind::Text(text) = &dom.node(*child).kind {
                escape(out, text);
            }
        }
    }
    let mut out = String::new();
    if let Some(id) = node_of(engine, &this)
        && let Some(dom) = engine.host::<Document>()
    {
        write(&mut out, dom, id);
    }
    Ok(Value::str(&out))
}

// shortcut: writes at the end of the body, not after the running script.
fn document_write(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let html: String = (0..args.len()).map(|i| text_arg(engine, args, i)).collect();
    if let Some(dom) = engine.host_mut::<Document>()
        && let Some(body) = first_element(dom, Document::ROOT, "body")
    {
        append_html(dom, body, &html);
    }
    Ok(Value::Undefined)
}

/// Points `document.currentScript` at the element whose code is about to run.
fn set_current_script(engine: &mut Engine, code: &str, base: &str, page_url: &str) {
    let found = engine.host::<Document>().and_then(|dom| {
        dom.descendants(Document::ROOT).into_iter().find(|id| {
            dom.element(*id).is_some_and(|element| {
                element.tag == "script"
                    && match element.attr("src") {
                        Some(src) => base != page_url && base.ends_with(src),
                        None => dom.text_content(*id) == code,
                    }
            })
        })
    });
    let script = found.map_or(Value::Null, |id| element_object(engine, id));
    let document = engine.global_value("document");
    engine.set_property_value(&document, "currentScript", script);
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

fn add_event_listener(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    // The node listened on; -1 is the window.
    let at = node_of(engine, &this).map_or(-1.0, |id| id.0 as f64);
    let event = text_arg(engine, args, 0);
    let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !matches!(callback, Value::Object(_)) {
        return Ok(Value::Undefined);
    }
    // The third argument: `true` is capture, or an options object.
    let options = args.get(2).cloned().unwrap_or(Value::Undefined);
    let option = |name: &str| match &options {
        Value::Object(id) => engine.heap().get_property(*id, name),
        _ => Value::Undefined,
    };
    let capture = matches!(options, Value::Bool(true)) || option("capture").truthy();
    let (passive, once, signal) = (option("passive"), option("once"), option("signal"));
    let pair = engine.heap_mut().alloc_array(alloc::vec![
        Value::str(&event),
        callback,
        Value::Number(at),
        Value::Bool(capture),
        passive,
        once,
        signal,
    ]);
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
    if event_name == "load"
        && let handler @ Value::Object(_) = engine.global_value("onload")
    {
        let event = engine.object(&[("type", Value::str(event_name))]);
        if let Err(error) = engine.call_function(handler, Value::Undefined, alloc::vec![event]) {
            errors.push(format!("onload: {error}"));
        }
    }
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
        let Some(callback) = take_listener(engine, pair, &items) else {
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
        if let NodeKind::Text(existing) = &mut dom.node_mut(id).kind {
            let old = core::mem::replace(existing, text);
            mutated(engine, "characterData", id, &[], &[], None, Some(old));
        } else {
            let removed = dom.children(id).to_vec();
            for &child in &removed {
                detach(dom, child);
            }
            dom.append_text(id, &text);
            let added = children_of(engine, id);
            mutated(engine, "childList", id, &added, &removed, None, None);
        }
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

fn remove_attribute(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let name = text_arg(engine, args, 0);
    let target = element_id(engine, &this);
    let old = target.and_then(|id| attribute_of(engine, id, &name));
    let removed = if let Some(id) = target {
        if let Some(dom) = engine.host_mut::<Document>() {
            if let NodeKind::Element(element) = &mut dom.node_mut(id).kind {
                if let Some(pos) = element.attributes.iter().position(|a| a.name == name) {
                    element.attributes.remove(pos);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };
    if removed && let Some(id) = target {
        mutated(engine, "attributes", id, &[], &[], Some(&name), old);
    }
    Ok(Value::Bool(removed))
}

/// Tells the page's `MutationObserver`s, once it has any, about a change.
fn mutated(
    engine: &mut Engine,
    kind: &str,
    target: NodeId,
    added: &[NodeId],
    removed: &[NodeId],
    name: Option<&str>,
    old: Option<String>,
) {
    let notify = engine.global_value("$iron_mutate");
    if !matches!(notify, Value::Object(_)) {
        return;
    }
    let list = |engine: &mut Engine, ids: &[NodeId]| {
        let nodes = ids.iter().map(|&id| element_object(engine, id)).collect();
        Value::Object(engine.heap_mut().alloc_array(nodes))
    };
    let added = list(engine, added);
    let removed = list(engine, removed);
    let args = alloc::vec![
        Value::str(kind),
        element_object(engine, target),
        added,
        removed,
        name.map_or(Value::Null, Value::str),
        old.as_deref().map_or(Value::Null, Value::str),
    ];
    // The page's callback runs later; only the bookkeeping runs here.
    let _ = engine.call_function(notify, Value::Undefined, args);
}

fn attribute_of(engine: &Engine, id: NodeId, name: &str) -> Option<String> {
    let dom = engine.host::<Document>()?;
    dom.element(id)?.attr(name).map(String::from)
}

fn children_of(engine: &Engine, id: NodeId) -> Vec<NodeId> {
    engine
        .host::<Document>()
        .map_or_else(Vec::new, |dom| dom.children(id).to_vec())
}

fn write_attribute(engine: &mut Engine, this: &Value, name: &str, value: &str) {
    let target = node_of(engine, this);
    let old = target.and_then(|id| attribute_of(engine, id, name));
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
        mutated(engine, "attributes", id, &[], &[], Some(name), old);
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
    let from = engine
        .host::<Document>()
        .and_then(|dom| dom.parent(child_id));
    let mut moved = Vec::new();
    if let Some(dom) = engine.host_mut::<Document>()
        && child_id != parent
        && !is_ancestor(dom, child_id, parent)
    {
        // A fragment hands over its children and stays behind.
        if dom.element(child_id).is_some_and(|e| e.tag == FRAGMENT) {
            for node in dom.children(child_id).to_vec() {
                detach(dom, node);
                dom.insert(parent, node);
                moved.push(node);
            }
        } else {
            detach(dom, child_id);
            dom.insert(parent, child_id);
            moved.push(child_id);
        }
    }
    if !moved.is_empty() {
        if let Some(from) = from {
            mutated(engine, "childList", from, &[], &moved, None, None);
        }
        mutated(engine, "childList", parent, &moved, &[], None, None);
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
            mutated(engine, "childList", parent, &[], &[child_id], None, None);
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
        assert_eq!(dom.text_content(a), "POST:text/plain:x=1:x-test=yes");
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
            "PUT:application/x-www-form-urlencoded:y=2:"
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
        let report = run_inline(&mut dom, "https://example.test/");
        assert_eq!(report.errors, Vec::<String>::new());
        let a = dom
            .descendants(Document::ROOT)
            .into_iter()
            .find(|id| dom.element(*id).is_some_and(|e| e.tag == "p"))
            .unwrap();
        assert_eq!(dom.text_content(a), "a b&c|q=a%20b%26c&x=1");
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
            let report = run_inline(&mut dom, "https://example.test/p");
            assert_eq!(report.navigate.unwrap_or_default(), target, "{script}");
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
        let report = run_inline(&mut dom, "https://example.test/");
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
        let (report, engine) = run_live(&mut dom, "https://example.test/", &mut Nothing);
        assert_eq!(report.errors, Vec::<String>::new());
        let mut engine = engine.unwrap();
        let input = first_element(&dom, Document::ROOT, "input").unwrap();
        let fired = fire(
            &mut engine,
            &mut dom,
            input,
            "submit",
            "",
            "https://example.test/",
            &mut Nothing,
        );
        assert!(fired.prevented, "{:?}", fired.errors);
        assert_eq!(fired.pushed.as_deref(), Some("/r"));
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
        let (report, engine) = run_live(&mut dom, "https://example.test/", &mut Nothing);
        assert_eq!(report.errors, Vec::<String>::new());
        let mut engine = engine.unwrap();
        let out = first_element(&dom, Document::ROOT, "p").unwrap();
        assert_eq!(dom.text_content(out), "true 1");
        let link = first_element(&dom, Document::ROOT, "a").unwrap();
        let fired = fire(
            &mut engine,
            &mut dom,
            link,
            "click",
            "",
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
        let (report, engine) = run_live(&mut dom, "https://example.test/", &mut Nothing);
        assert_eq!(report.errors, Vec::<String>::new());
        let mut engine = engine.unwrap();
        let link = first_element(&dom, Document::ROOT, "a").unwrap();
        let out = first_element(&dom, Document::ROOT, "p").unwrap();
        for expected in ["ctob", "ctobctb"] {
            let url = "https://example.test/";
            fire(&mut engine, &mut dom, link, "click", "", url, &mut Nothing);
            assert_eq!(dom.text_content(out), expected);
        }
        let url = "https://example.test/";
        let fired = fire(&mut engine, &mut dom, link, "keyup", "a", url, &mut Nothing);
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
        let report = run_inline(&mut dom, "https://example.test/");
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
        let (_, engine) = run_live(&mut dom, url, &mut echo);
        let mut engine = engine.unwrap();
        assert!(poll_sockets(&mut engine, &mut dom, url, &mut echo));
        let out = first_element(&dom, Document::ROOT, "p").unwrap();
        assert_eq!(dom.text_content(out), "hola");
    }
}
