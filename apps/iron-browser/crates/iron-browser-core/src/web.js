// Web platform APIs of IRON Browser, over the few hooks the host offers:
// $iron_fetch_take/resolve/reject for the network and $iron_seed for entropy.
(function (w) {
  'use strict';
  var iterator = Symbol.iterator;

  var classes = {};
  var codes = { IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4,
    InvalidCharacterError: 5, NoModificationAllowedError: 7, NotFoundError: 8, NotSupportedError: 9,
    InUseAttributeError: 10, InvalidStateError: 11, SyntaxError: 12, InvalidModificationError: 13,
    NamespaceError: 14, InvalidAccessError: 15, TypeMismatchError: 17, SecurityError: 18,
    NetworkError: 19, AbortError: 20, URLMismatchError: 21, QuotaExceededError: 22,
    TimeoutError: 23, InvalidNodeTypeError: 24, DataCloneError: 25 };
  class DOMException extends Error {
    constructor(message, name) {
      super(message === undefined ? '' : String(message));
      if (name && typeof name === 'object') name = name.name;
      Object.defineProperty(this, 'name', { value: name === undefined ? 'Error' : String(name), configurable: true });
    }
    get code() { return codes[this.name] || 0; }
  }
  Object.keys(codes).forEach(function (name) {
    var constant = name.replace(/Error$/, '').replace(/([a-z])([A-Z])/g, '$1_$2').toUpperCase() + '_ERR';
    DOMException[constant] = DOMException.prototype[constant] = codes[name];
  });
  function domError(name, message) { return new DOMException(message || name, name); }
  function has(object, key) { return Object.prototype.hasOwnProperty.call(object, key); }
  function iterate(list) {
    var at = 0;
    var out = { next: function () {
      return at < list.length ? { value: list[at++], done: false } : { value: undefined, done: true };
    } };
    out[iterator] = function () { return this; };
    return out;
  }

  // ---- UTF-8 ----
  function encodeUtf8(text) {
    text = String(text);
    var out = [];
    for (var i = 0; i < text.length; i += 1) {
      var c = text.codePointAt(i);
      if (c > 0xffff) i += 1;
      else if (c >= 0xd800 && c <= 0xdfff) c = 0xfffd;
      if (c < 0x80) out.push(c);
      else if (c < 0x800) out.push(0xc0 | c >> 6, 0x80 | c & 63);
      else if (c < 0x10000) out.push(0xe0 | c >> 12, 0x80 | c >> 6 & 63, 0x80 | c & 63);
      else out.push(0xf0 | c >> 18, 0x80 | c >> 12 & 63, 0x80 | c >> 6 & 63, 0x80 | c & 63);
    }
    return new Uint8Array(out);
  }
  function view(data) {
    if (data instanceof ArrayBuffer) return new Uint8Array(data);
    return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  }
  function decodeUtf8(bytes) {
    var out = '', chunk = [], i = 0;
    while (i < bytes.length) {
      var b = bytes[i++], need = 0, c = b, min = 0;
      if (b >= 0xc2 && b < 0xe0) { need = 1; c = b & 31; min = 0x80; }
      else if (b >= 0xe0 && b < 0xf0) { need = 2; c = b & 15; min = 0x800; }
      else if (b >= 0xf0 && b < 0xf5) { need = 3; c = b & 7; min = 0x10000; }
      else if (b >= 0x80) c = 0xfffd;
      for (; need > 0; need -= 1) {
        if ((bytes[i] & 0xc0) !== 0x80) { c = 0xfffd; min = 0; break; }
        c = c << 6 | bytes[i++] & 63;
      }
      if (c < min || (c >= 0xd800 && c <= 0xdfff) || c > 0x10ffff) c = 0xfffd;
      chunk.push(c);
      if (chunk.length === 4096) { out += String.fromCodePoint.apply(String, chunk); chunk = []; }
    }
    return out + String.fromCodePoint.apply(String, chunk);
  }
  class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(text) { return encodeUtf8(text === undefined ? '' : text); }
    encodeInto(text, target) {
      var read = 0, written = 0;
      text = String(text);
      while (read < text.length) {
        var size = text.codePointAt(read) > 0xffff ? 2 : 1;
        var bytes = encodeUtf8(text.slice(read, read + size));
        if (written + bytes.length > target.length) break;
        target.set(bytes, written);
        written += bytes.length;
        read += size;
      }
      return { read: read, written: written };
    }
  }
  // Windows-1252, which every `latin1` label means, differs from it here.
  var WINDOWS = '\u20ac\x81\u201a\u0192\u201e\u2026\u2020\u2021\u02c6\u2030\u0160\u2039\u0152\x8d\u017d\x8f' +
    '\x90\u2018\u2019\u201c\u201d\u2022\u2013\u2014\u02dc\u2122\u0161\u203a\u0153\x9d\u017e\u0178';
  var labels = { 'utf-8': 'utf-8', utf8: 'utf-8', 'unicode-1-1-utf-8': 'utf-8', 'utf-16': 'utf-16le',
    'utf-16le': 'utf-16le', 'utf-16be': 'utf-16be', 'windows-1252': 'windows-1252', latin1: 'windows-1252',
    'iso-8859-1': 'windows-1252', ascii: 'windows-1252', 'us-ascii': 'windows-1252', cp1252: 'windows-1252' };
  // How many bytes at the end start a character that is not whole.
  function unfinished(bytes) {
    for (var back = 1; back <= 3 && back <= bytes.length; back += 1) {
      var b = bytes[bytes.length - back];
      if ((b & 0xc0) === 0x80) continue;
      return b >= 0xc2 && b < 0xf5 && back < (b < 0xe0 ? 2 : b < 0xf0 ? 3 : 4) ? back : 0;
    }
    return 0;
  }
  class TextDecoder {
    constructor(label, options) {
      var name = String(label === undefined ? 'utf-8' : label).trim().toLowerCase();
      if (!has(labels, name)) throw new RangeError('unsupported encoding ' + name);
      this.encoding = labels[name];
      this.fatal = !!(options && options.fatal);
      this.ignoreBOM = !!(options && options.ignoreBOM);
      this._left = [];
      this._begun = false;
    }
    decode(data, options) {
      var stream = !!(options && options.stream), text = '', i;
      var bytes = data === undefined ? new Uint8Array(0) : view(data);
      if (this._left.length) {
        var joined = new Uint8Array(this._left.length + bytes.length);
        joined.set(this._left);
        joined.set(bytes, this._left.length);
        bytes = joined;
      }
      this._left = [];
      if (this.encoding === 'windows-1252') {
        text = toLatin1(bytes).replace(/[\x80-\x9f]/g, function (c) { return WINDOWS[c.charCodeAt(0) - 128]; });
      } else if (this.encoding === 'utf-8') {
        var tail = stream ? unfinished(bytes) : 0;
        if (tail) {
          this._left = Array.from(bytes.slice(-tail));
          bytes = bytes.subarray(0, bytes.length - tail);
        }
        text = decodeUtf8(bytes);
        if (this.fatal && text.indexOf('\ufffd') >= 0 && toLatin1(bytes) !== toLatin1(encodeUtf8(text))) {
          this._begun = false;
          throw new TypeError('the data is not valid utf-8');
        }
      } else {
        var big = this.encoding === 'utf-16be' ? 0 : 1, units = [];
        for (i = 0; i + 1 < bytes.length; i += 2) units.push(bytes[i + big] << 8 | bytes[i + 1 - big]);
        if (i < bytes.length && stream) this._left = [bytes[i]];
        else if (i < bytes.length) units.push(0xfffd);
        for (i = 0; i < units.length; i += 4096) text += String.fromCharCode.apply(null, units.slice(i, i + 4096));
      }
      if (!this._begun && !this.ignoreBOM && text.charCodeAt(0) === 0xfeff) text = text.slice(1);
      this._begun = stream && (this._begun || text !== '');
      return text;
    }
  }

  // ---- events ----
  class Event {
    constructor(type, init) {
      if (!arguments.length) throw new TypeError('1 argument required');
      init = init || {};
      this.type = String(type);
      this.bubbles = !!init.bubbles;
      this.cancelable = !!init.cancelable;
      this.composed = !!init.composed;
      this.defaultPrevented = false;
      this.target = null;
      this.currentTarget = null;
      this.eventPhase = 0;
      this.timeStamp = performance.now();
      this.isTrusted = false;
      this.$stop = 0;
      this.$path = null;
      this.$passive = false;
    }
    get srcElement() { return this.target; }
    get returnValue() { return !this.defaultPrevented; }
    set returnValue(value) { if (!value) this.preventDefault(); }
    get cancelBubble() { return this.$stop > 0; }
    set cancelBubble(value) { if (value) this.stopPropagation(); }
    preventDefault() { if (this.cancelable && !this.$passive) this.defaultPrevented = true; }
    stopPropagation() { this.$stop = Math.max(this.$stop, 1); }
    stopImmediatePropagation() { this.$stop = 2; }
    composedPath() { return (this.$path || []).map(function (step) { return step[0]; }); }
    initEvent(type, bubbles, cancelable) {
      if (this.$path) return;
      this.type = String(type);
      this.bubbles = !!bubbles;
      this.cancelable = !!cancelable;
      this.defaultPrevented = false;
      this.$stop = 0;
    }
  }
  ['NONE', 'CAPTURING_PHASE', 'AT_TARGET', 'BUBBLING_PHASE'].forEach(function (name, i) {
    Event[name] = Event.prototype[name] = i;
  });
  // Every other event is one of those with some fields its `init` may give.
  function eventClass(name, Base, fields) {
    var keys = Object.keys(fields);
    var Class = class extends Base {
      constructor(type, init) {
        super(type, init);
        for (var i = 0; i < keys.length; i += 1) {
          var given = init ? init[keys[i]] : undefined;
          this[keys[i]] = given === undefined ? fields[keys[i]] : given;
        }
      }
    };
    Object.defineProperty(Class, 'name', { value: name, configurable: true });
    return classes[name] = Class;
  }
  var CustomEvent = eventClass('CustomEvent', Event, { detail: null });
  CustomEvent.prototype.initCustomEvent = function (type, bubbles, cancelable, detail) {
    this.initEvent(type, bubbles, cancelable);
    this.detail = detail;
  };
  var modifiers = { ctrlKey: false, shiftKey: false, altKey: false, metaKey: false };
  function modifierState(key) { return !!this[{ Control: 'ctrlKey', Shift: 'shiftKey', Alt: 'altKey', Meta: 'metaKey' }[key]]; }
  var UIEvent = eventClass('UIEvent', Event, { view: null, detail: 0, which: 0 });
  var MouseEvent = eventClass('MouseEvent', UIEvent, Object.assign({ screenX: 0, screenY: 0, clientX: 0,
    clientY: 0, movementX: 0, movementY: 0, button: 0, buttons: 0, relatedTarget: null }, modifiers));
  MouseEvent.prototype.getModifierState = modifierState;
  MouseEvent.prototype.initMouseEvent = function (type, bubbles, cancelable, view, detail, sx, sy, cx, cy) {
    this.initEvent(type, bubbles, cancelable);
    this.view = view; this.detail = detail;
    this.screenX = sx; this.screenY = sy; this.clientX = cx; this.clientY = cy;
  };
  function fromClient(name, axis, offset) {
    Object.defineProperty(MouseEvent.prototype, name, { configurable: true, enumerable: true,
      get: function () { return this[axis] + offset(this); } });
  }
  function zero() { return 0; }
  function edge(side) {
    return function (event) {
      var target = event.target;
      return target && target.getBoundingClientRect ? -target.getBoundingClientRect()[side] : 0;
    };
  }
  fromClient('x', 'clientX', zero);
  fromClient('y', 'clientY', zero);
  fromClient('pageX', 'clientX', function () { return w.scrollX || 0; });
  fromClient('pageY', 'clientY', function () { return w.scrollY || 0; });
  fromClient('offsetX', 'clientX', edge('left'));
  fromClient('offsetY', 'clientY', edge('top'));
  var pointer = eventClass('PointerEvent', MouseEvent, { pointerId: 0, width: 1, height: 1, pressure: 0,
    tangentialPressure: 0, tiltX: 0, tiltY: 0, twist: 0, pointerType: '', isPrimary: false });
  pointer.prototype.getCoalescedEvents = function () { return []; };
  eventClass('WheelEvent', MouseEvent, { deltaX: 0, deltaY: 0, deltaZ: 0, deltaMode: 0 });
  eventClass('DragEvent', MouseEvent, { dataTransfer: null });
  var keyboard = eventClass('KeyboardEvent', UIEvent, Object.assign({ key: '', code: '', location: 0,
    repeat: false, isComposing: false, keyCode: 0, charCode: 0 }, modifiers));
  keyboard.prototype.getModifierState = modifierState;
  eventClass('InputEvent', UIEvent, { data: null, inputType: '', isComposing: false, dataTransfer: null });
  eventClass('FocusEvent', UIEvent, { relatedTarget: null });
  eventClass('CompositionEvent', UIEvent, { data: '' });
  eventClass('TouchEvent', UIEvent, Object.assign({ touches: [], targetTouches: [], changedTouches: [] }, modifiers));
  eventClass('ClipboardEvent', Event, { clipboardData: null });
  var ErrorEvent = eventClass('ErrorEvent', Event, { message: '', filename: '', lineno: 0, colno: 0, error: null });
  eventClass('PromiseRejectionEvent', Event, { promise: null, reason: undefined });
  var ProgressEvent = eventClass('ProgressEvent', Event, { lengthComputable: false, loaded: 0, total: 0 });
  eventClass('PopStateEvent', Event, { state: null, hasUAVisualTransition: false });
  eventClass('HashChangeEvent', Event, { oldURL: '', newURL: '' });
  var MessageEvent = eventClass('MessageEvent', Event, { data: null, origin: '', lastEventId: '', source: null, ports: [] });
  var CloseEvent = eventClass('CloseEvent', Event, { wasClean: false, code: 0, reason: '' });
  eventClass('StorageEvent', Event, { key: null, oldValue: null, newValue: null, url: '', storageArea: null });
  eventClass('SubmitEvent', Event, { submitter: null });
  eventClass('FormDataEvent', Event, { formData: null });
  eventClass('ToggleEvent', Event, { oldState: '', newState: '' });
  eventClass('TransitionEvent', Event, { propertyName: '', elapsedTime: 0, pseudoElement: '' });
  eventClass('AnimationEvent', Event, { animationName: '', elapsedTime: 0, pseudoElement: '' });
  eventClass('PageTransitionEvent', Event, { persisted: false });
  eventClass('BeforeUnloadEvent', Event, {});
  eventClass('MediaQueryListEvent', Event, { media: '', matches: false });

  // What the page failed to catch, for the host to show.
  var errors = [], reporting = false;
  w.$iron_errors = function () { return errors.splice(0); };
  // The innermost calls of an error's `stack`, on one line.
  function calls(error) {
    var stack = error instanceof Error && error.stack;
    return typeof stack !== 'string' ? '' : stack.split('\n').filter(function (line) { return /^ +at /.test(line); })
      .slice(0, 5).map(function (line) { return ' <' + line.replace(/^ +at|\((<anonymous>|[^ ]*):1:|\)$/g, ''); }).join('');
  }
  // As a browser does: the window hears of it, and may say it is dealt with.
  function report(error, where) {
    if (!reporting) {
      reporting = true;
      var event = new ErrorEvent('error', { message: 'Uncaught ' + error, error: error, cancelable: true });
      try { if (!dispatch(w, event)) return; } finally { reporting = false; }
    }
    errors.push((where ? where + ': ' : '') + error + calls(error));
  }
  function isCapture(options) { return typeof options === 'object' && options ? !!options.capture : !!options; }
  // `$ears`: what listens on a target, by event type.
  class EventTarget {
    addEventListener(type, listener, options) {
      if (listener === null || listener === undefined) return;
      if (typeof listener !== 'function' && typeof listener !== 'object') {
        throw new TypeError('the listener is not an object');
      }
      var self = this || w, capture = isCapture(options), signal = options && options.signal;
      type = String(type);
      if (signal && signal.aborted) return;
      var ears = self.$ears || (self.$ears = Object.create(null));
      var list = ears[type] || (ears[type] = []);
      for (var i = 0; i < list.length; i += 1) {
        if (list[i].listener === listener && list[i].capture === capture) return;
      }
      list.push({ listener: listener, capture: capture, once: !!(options && options.once),
        passive: !!(options && options.passive), dead: false });
      if (signal) {
        signal.addEventListener('abort', function () { self.removeEventListener(type, listener, capture); });
      }
    }
    removeEventListener(type, listener, options) {
      var ears = (this || w).$ears, list = ears && ears[type], capture = isCapture(options);
      if (!list) return;
      for (var i = 0; i < list.length; i += 1) {
        if (list[i].listener === listener && list[i].capture === capture) {
          list[i].dead = true;
          list.splice(i, 1);
          return;
        }
      }
    }
    dispatchEvent(event) {
      if (!(event instanceof Event)) throw new TypeError('parameter 1 is not an Event');
      if (event.$path) throw domError('InvalidStateError', 'the event is already being dispatched');
      event.isTrusted = false;
      return dispatch(this || w, event);
    }
  }
  // `$up` is where an event goes from a target; `hosted` when the host fires
  // it, and then microtasks run between listeners.
  function dispatch(target, event, hosted) {
    var path = [], node = target, seen = target, i, before = w.event;
    while (node) {
      path.push([node, seen]);
      if (!node.$up) break;
      var up = node.$up(event);
      // Outside a shadow tree its host is what the event happened to.
      if (up && node.$opaque) seen = up;
      node = up;
    }
    event.$path = path;
    w.event = event;
    for (i = path.length - 1; i >= 0 && !event.$stop; i -= 1) listen(path[i], event, true, hosted);
    for (i = 0; i < path.length && !event.$stop; i += 1) {
      if (event.bubbles || path[i][0] === path[i][1]) listen(path[i], event, false, hosted);
    }
    w.event = before;
    event.target = seen;
    event.currentTarget = null;
    event.eventPhase = event.$stop = 0;
    event.$path = null;
    return !event.defaultPrevented;
  }
  function listen(step, event, capture, hosted) {
    var node = step[0], type = event.type, list = node.$ears && node.$ears[type];
    var entries = list ? list.slice() : [];
    // An `on…` that is not in the list was there before every listener.
    if (!capture && typeof node['on' + type] === 'function' &&
        !entries.some(function (entry) { return entry.handler; })) {
      entries.unshift({ handler: true, capture: false });
    }
    if (!entries.length) return;
    event.target = step[1];
    event.currentTarget = node;
    event.eventPhase = node === step[1] ? 2 : capture ? 1 : 3;
    for (var i = 0; i < entries.length && event.$stop < 2; i += 1) {
      var entry = entries[i];
      if (entry.capture !== capture || entry.dead) continue;
      if (entry.once) node.removeEventListener(type, entry.listener, capture);
      event.$passive = !!entry.passive;
      try {
        if (entry.handler) handle(node, node['on' + type], event);
        else if (typeof entry.listener === 'function') entry.listener.call(node, event);
        else entry.listener.handleEvent(event);
      } catch (error) { report(error, type); }
      event.$passive = false;
      if (hosted) flush();
    }
  }
  function handle(node, handler, event) {
    if (typeof handler !== 'function') return;
    if (node === w && event instanceof ErrorEvent) {
      if (handler.call(w, event.message, event.filename, event.lineno, event.colno, event.error) === true) {
        event.preventDefault();
      }
    } else if (handler.call(node, event) === false) event.preventDefault();
  }
  var flush = w.$iron_dom.flush, setClock = w.$iron_dom.clock;

  class AbortSignal extends EventTarget {
    constructor() {
      super();
      this.aborted = false;
      this.reason = undefined;
      this.onabort = null;
    }
    throwIfAborted() { if (this.aborted) throw this.reason; }
    static abort(reason) {
      var controller = new AbortController();
      controller.abort(reason);
      return controller.signal;
    }
    static timeout(ms) {
      var controller = new AbortController();
      setTimeout(function () { controller.abort(domError('TimeoutError', 'signal timed out')); }, ms);
      return controller.signal;
    }
    static any(signals) {
      var controller = new AbortController();
      Array.from(signals).forEach(function (signal) {
        if (signal.aborted) controller.abort(signal.reason);
        else signal.addEventListener('abort', function () { controller.abort(signal.reason); });
      });
      return controller.signal;
    }
  }
  class AbortController {
    constructor() { this.signal = new AbortSignal(); }
    abort(reason) {
      var signal = this.signal;
      if (signal.aborted) return;
      signal.aborted = true;
      signal.reason = reason === undefined ? domError('AbortError', 'signal is aborted') : reason;
      signal.dispatchEvent(new Event('abort'));
    }
  }

  // ---- URL ----
  function formEncode(text) {
    return encodeURIComponent(text).replace(/[!'()~]/g, function (c) {
      return '%' + c.charCodeAt(0).toString(16).toUpperCase();
    }).replace(/%20/g, '+');
  }
  function formDecode(text) {
    var spaced = text.split('+').join(' ');
    return spaced.replace(/(%[0-9a-fA-F]{2})+/g, function (run) {
      try { return decodeURIComponent(run); } catch (e) { return run; }
    });
  }
  class URLSearchParams {
    constructor(init) {
      var list = this._list = [];
      this._url = null;
      if (init === undefined || init === null) return;
      if (typeof init !== 'object') {
        this._parse(String(init));
      } else if (init[iterator]) {
        Array.from(init).forEach(function (pair) {
          pair = Array.from(pair);
          if (pair.length !== 2) throw new TypeError('expected name/value pairs');
          list.push([String(pair[0]), String(pair[1])]);
        });
      } else {
        Object.keys(init).forEach(function (k) { list.push([k, String(init[k])]); });
      }
    }
    _parse(text) {
      var list = this._list;
      list.length = 0;
      (text.charAt(0) === '?' ? text.slice(1) : text).split('&').forEach(function (part) {
        if (!part) return;
        var at = part.indexOf('=');
        list.push(at < 0 ? [formDecode(part), '']
          : [formDecode(part.slice(0, at)), formDecode(part.slice(at + 1))]);
      });
    }
    _changed() {
      if (!this._url) return;
      var text = this.toString();
      this._url._query = text ? '?' + text : '';
    }
    get size() { return this._list.length; }
    append(k, v) { this._list.push([String(k), String(v)]); this._changed(); }
    delete(k, v) {
      k = String(k);
      this._list = this._list.filter(function (e) {
        return e[0] !== k || (v !== undefined && e[1] !== String(v));
      });
      this._changed();
    }
    getAll(k) {
      k = String(k);
      return this._list.filter(function (e) { return e[0] === k; }).map(function (e) { return e[1]; });
    }
    get(k) { var all = this.getAll(k); return all.length ? all[0] : null; }
    has(k, v) {
      var all = this.getAll(k);
      return v === undefined ? all.length > 0 : all.indexOf(String(v)) >= 0;
    }
    set(k, v) {
      k = String(k);
      var done = false;
      this._list = this._list.filter(function (e) {
        if (e[0] !== k) return true;
        if (done) return false;
        e[1] = String(v);
        done = true;
        return true;
      });
      if (!done) this._list.push([k, String(v)]);
      this._changed();
    }
    sort() {
      this._list.sort(function (a, b) { return a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0; });
      this._changed();
    }
    forEach(f, self) {
      // Live: what the callback deletes is not visited.
      for (var i = 0; i < this._list.length; i += 1) f.call(self, this._list[i][1], this._list[i][0], this);
    }
    entries() { return iterate(this._list.map(function (e) { return [e[0], e[1]]; })); }
    keys() { return iterate(this._list.map(function (e) { return e[0]; })); }
    values() { return iterate(this._list.map(function (e) { return e[1]; })); }
    toString() {
      return this._list.map(function (e) { return formEncode(e[0]) + '=' + formEncode(e[1]); }).join('&');
    }
  }
  URLSearchParams.prototype[iterator] = URLSearchParams.prototype.entries;

  // An internationalized label as `xn--` (RFC 3492).
  // shortcut: no IDNA mapping or normalization beyond lower case.
  function punycode(label) {
    if (!/[^\x00-\x7f]/.test(label)) return label;
    var points = Array.from(label).map(function (c) { return c.codePointAt(0); });
    // A DNS label cannot be longer; this also bounds the work.
    if (points.length > 63) return '%';
    var out = points.filter(function (c) { return c < 128; }).map(function (c) { return String.fromCharCode(c); }).join('');
    var basic = out.length, done = basic, n = 128, delta = 0, bias = 72;
    if (basic) out += '-';
    function digit(d) { return String.fromCharCode(d < 26 ? 97 + d : 22 + d); }
    while (done < points.length) {
      var m = Math.min.apply(null, points.filter(function (c) { return c >= n; }));
      delta += (m - n) * (done + 1);
      n = m;
      for (var i = 0; i < points.length; i += 1) {
        if (points[i] < n) delta += 1;
        if (points[i] !== n) continue;
        var q = delta, k = 36;
        for (;; k += 36) {
          var t = k <= bias ? 1 : k >= bias + 26 ? 26 : k - bias;
          if (q < t) break;
          out += digit(t + (q - t) % (36 - t));
          q = Math.floor((q - t) / (36 - t));
        }
        out += digit(q);
        delta = Math.floor(delta / (done === basic ? 700 : 2));
        delta += Math.floor(delta / (done + 1));
        for (k = 0; delta > 455; k += 36) delta = Math.floor(delta / 35);
        bias = k + Math.floor(36 * delta / (delta + 38));
        delta = 0;
        done += 1;
      }
      delta += 1;
      n += 1;
    }
    return 'xn--' + out;
  }
  var special = { 'http:': '80', 'https:': '443', 'ws:': '80', 'wss:': '443', 'ftp:': '21', 'file:': '' };
  function escapeUrl(text, set) {
    return text.replace(set, function (c) { return encodeURIComponent(c); });
  }
  var PATH_SET = /[^!$-;=@-\[\]_a-z|~%\\^]+/g;
  var QUERY_SET = /[^!$-;=?-~]+/g;
  var HASH_SET = /[^!#-;=?-_a-~]+/g;
  function normalizePath(path) {
    var out = [], parts = path.split('/');
    for (var i = 1; i < parts.length; i += 1) {
      var part = parts[i], dots = part.toLowerCase().split('%2e').join('.'), last = i === parts.length - 1;
      if (dots === '..') { out.pop(); if (last) out.push(''); }
      else if (dots === '.') { if (last) out.push(''); }
      else out.push(part);
    }
    return '/' + out.join('/');
  }
  function parseUrl(text, base) {
    text = String(text).replace(/^[\x00-\x20]+|[\x00-\x20]+$/g, '').replace(/[\t\n\r]/g, '');
    var scheme = /^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(text);
    var protocol = scheme ? scheme[1].toLowerCase() + ':' : base && base._protocol;
    if (!protocol) return null;
    var rest = scheme ? text.slice(scheme[0].length) : text;
    var isSpecial = has(special, protocol);
    var hash = '', query = '', at = rest.indexOf('#');
    if (at >= 0) { hash = rest.slice(at); rest = rest.slice(0, at); }
    at = rest.indexOf('?');
    if (at >= 0) { query = rest.slice(at); rest = rest.slice(0, at); }
    if (isSpecial) rest = rest.split('\\').join('/');
    var url = { protocol: protocol, username: '', password: '', hostname: '', port: '',
      path: '', query: query, hash: hash, opaque: false };
    var relative = base && base._protocol === protocol && (!scheme || (isSpecial && rest.slice(0, 2) !== '//'));
    if (rest.slice(0, 2) === '//' || (isSpecial && !relative && protocol !== 'file:')) {
      var from = 2;
      if (isSpecial && protocol !== 'file:') { from = 0; while (rest.charAt(from) === '/') from += 1; }
      var end = rest.indexOf('/', from);
      var authority = rest.slice(from, end < 0 ? rest.length : end);
      url.path = end < 0 ? '' : rest.slice(end);
      var split = authority.lastIndexOf('@');
      if (split >= 0) {
        var user = authority.slice(0, split), colon = user.indexOf(':');
        url.username = escapeUrl(colon < 0 ? user : user.slice(0, colon), PATH_SET);
        url.password = colon < 0 ? '' : escapeUrl(user.slice(colon + 1), PATH_SET);
        authority = authority.slice(split + 1);
      }
      var port = /:([^:\]]*)$/.exec(authority);
      if (port) {
        authority = authority.slice(0, port.index);
        if (!/^[0-9]*$/.test(port[1]) || Number(port[1]) > 65535) return null;
        url.port = port[1] === '' || String(Number(port[1])) === special[protocol] ? '' : String(Number(port[1]));
      }
      url.hostname = authority.toLowerCase();
      if (isSpecial && /[^\x00-\x7f]/.test(url.hostname)) {
        url.hostname = url.hostname.split(/[.\u3002\uff0e\uff61]/).map(punycode).join('.');
      }
      if (isSpecial && protocol !== 'file:' && !url.hostname) return null;
      if (/[\x00-\x20#%\/<>?@\\^|]/.test(url.hostname)) return null;
    } else if (relative) {
      url.username = base._username;
      url.password = base._password;
      url.hostname = base._hostname;
      url.port = base._port;
      if (rest === '') {
        url.path = base._path;
        if (!query && text.indexOf('?') < 0) url.query = text.charAt(0) === '#' || text === '' ? base._query : '';
      } else if (rest.charAt(0) === '/') url.path = rest;
      else url.path = base._path.slice(0, base._path.lastIndexOf('/') + 1) + rest;
    } else if (protocol === 'file:') {
      url.path = rest;
    } else if (rest.charAt(0) === '/') {
      url.path = rest;
    } else {
      if (!scheme && !(text.charAt(0) === '#')) return null;
      url.opaque = true;
      url.path = scheme ? rest : base._path;
    }
    if (!url.opaque) {
      if (isSpecial && url.path.charAt(0) !== '/') url.path = '/' + url.path;
      if (url.path) url.path = escapeUrl(normalizePath(url.path), PATH_SET);
    }
    url.query = url.query === '?' ? '' : escapeUrl(url.query, QUERY_SET);
    if (isSpecial) url.query = url.query.split("'").join('%27');
    url.hash = url.hash === '#' ? '' : escapeUrl(url.hash, HASH_SET);
    return url;
  }
  class URL {
    constructor(text, base) {
      var parsedBase = null;
      if (base !== undefined) {
        parsedBase = new URL(base);
      }
      var parsed = parseUrl(text, parsedBase);
      if (!parsed) throw new TypeError('Invalid URL: ' + text);
      this._set(parsed);
      this._params = new URLSearchParams(this._query);
      this._params._url = this;
    }
    _set(p) {
      this._protocol = p.protocol; this._username = p.username; this._password = p.password;
      this._hostname = p.hostname; this._port = p.port; this._path = p.path;
      this._query = p.query; this._hash = p.hash; this._opaque = p.opaque;
    }
    static parse(text, base) {
      try { return new URL(text, base); } catch (e) { return null; }
    }
    static canParse(text, base) {
      try { new URL(text, base); return true; } catch (e) { return false; }
    }
    static createObjectURL(blob) {
      if (!(blob instanceof Blob)) throw new TypeError('expected a Blob');
      var url = 'blob:' + new URL(pageUrl()).origin + '/' + crypto.randomUUID();
      held[url] = blob;
      return url;
    }
    static revokeObjectURL(url) { delete held[url]; }
    get protocol() { return this._protocol; }
    get username() { return this._username; }
    get password() { return this._password; }
    get hostname() { return this._hostname; }
    get port() { return this._port; }
    get pathname() { return this._path; }
    get search() { return this._query; }
    get hash() { return this._hash; }
    get host() { return this._hostname + (this._port ? ':' + this._port : ''); }
    get searchParams() { return this._params; }
    get origin() {
      if (this._protocol === 'blob:') {
        try { return new URL(this._path).origin; } catch (e) { return 'null'; }
      }
      if (!has(special, this._protocol) || this._protocol === 'file:') return 'null';
      return this._protocol + '//' + this.host;
    }
    get href() {
      var out = this._protocol;
      if (!this._opaque && (this._hostname || has(special, this._protocol))) {
        out += '//';
        if (this._username || this._password) {
          out += this._username + (this._password ? ':' + this._password : '') + '@';
        }
        out += this.host;
      }
      return out + this._path + this._query + this._hash;
    }
    set href(value) {
      var parsed = parseUrl(value, null);
      if (!parsed) throw new TypeError('Invalid URL: ' + value);
      this._set(parsed);
      this._params._parse(this._query);
    }
    // A scheme cannot change between the ones the web knows and the rest.
    set protocol(value) {
      var name = /^([a-z][a-z0-9+.-]*):?/.exec(String(value).toLowerCase());
      if (!name || has(special, name[1] + ':') !== has(special, this._protocol)) return;
      this._protocol = name[1] + ':';
      if (this._port === special[this._protocol]) this._port = '';
    }
    _bare() { return this._opaque || !this._hostname || this._protocol === 'file:'; }
    set username(value) { if (!this._bare()) this._username = escapeUrl(String(value), PATH_SET); }
    set password(value) { if (!this._bare()) this._password = escapeUrl(String(value), PATH_SET); }
    set port(value) {
      var digits = /^[0-9]*/.exec(String(value))[0];
      if (this._bare() || (value !== '' && !digits) || Number(digits) > 65535) return;
      this._port = digits === '' || String(Number(digits)) === special[this._protocol] ? '' : String(Number(digits));
    }
    set hostname(value) { this._host(String(value).split(':')[0]); }
    set host(value) { this._host(String(value)); }
    _host(text) {
      if (this._opaque) return;
      var parsed = parseUrl((has(special, this._protocol) ? this._protocol : 'http:') + '//' + text.split(/[\/?#]/)[0], null);
      if (!parsed || parsed.username) return;
      this._hostname = parsed.hostname;
      if (/:[0-9]+$/.test(text)) this.port = text.slice(text.lastIndexOf(':') + 1);
    }
    set search(value) {
      var text = String(value);
      if (text.charAt(0) === '?') text = text.slice(1);
      this._query = text ? '?' + escapeUrl(text, QUERY_SET) : '';
      this._params._parse(this._query);
    }
    set hash(value) {
      var text = String(value);
      if (text.charAt(0) === '#') text = text.slice(1);
      this._hash = text ? '#' + escapeUrl(text, HASH_SET) : '';
    }
    set pathname(value) {
      if (this._opaque) return;
      var text = String(value);
      this._path = escapeUrl(normalizePath(text.charAt(0) === '/' ? text : '/' + text), PATH_SET)
        .split('?').join('%3F').split('#').join('%23');
    }
    toString() { return this.href; }
    toJSON() { return this.href; }
  }

  // ---- Blob, File, FormData ----
  // Blobs by their `blob:` address, and what a `data:` address holds.
  var held = {};
  // The code behind a `blob:` address, for `import()`.
  w.$iron_held_module = inline;
  function local(url) {
    if (has(held, url)) return held[url];
    var parts = /^data:([^,]*?)(;\s*base64)?,([^]*)$/i.exec(url.split('#')[0]);
    if (!parts) return null;
    var bytes = Uint8Array.from(unescape(parts[3]), function (c) { return c.charCodeAt(0); });
    if (parts[2]) bytes = Uint8Array.from(w.atob(toLatin1(bytes)), function (c) { return c.charCodeAt(0); });
    return new Blob([bytes], { type: parts[1].charAt(0) === ';' ? 'text/plain' + parts[1] : parts[1] || 'text/plain;charset=US-ASCII' });
  }
  // shortcut: the host knows no `blob:` address, so an element gets the data.
  function inline(url) {
    var blob = has(held, url) && held[url];
    return blob ? 'data:' + (blob.type || 'application/octet-stream') + ';base64,' + w.btoa(toLatin1(blob._bytes)) : url;
  }
  class Blob {
    constructor(parts, options) {
      var chunks = [], size = 0;
      Array.from(parts || []).forEach(function (part) {
        var bytes;
        if (part instanceof Blob) bytes = part._bytes;
        else if (part instanceof ArrayBuffer || ArrayBuffer.isView(part)) bytes = view(part);
        else bytes = encodeUtf8(part);
        chunks.push(bytes);
        size += bytes.length;
      });
      var all = new Uint8Array(size), at = 0;
      chunks.forEach(function (c) { all.set(c, at); at += c.length; });
      this._bytes = all;
      var type = String((options && options.type) || '');
      this.type = /^[ -~]*$/.test(type) ? type.toLowerCase() : '';
    }
    get size() { return this._bytes.length; }
    slice(start, end, type) {
      return new Blob([this._bytes.slice(start || 0, end === undefined ? this.size : end)], { type: type });
    }
    text() { return Promise.resolve(decodeUtf8(this._bytes)); }
    bytes() { return Promise.resolve(this._bytes.slice()); }
    arrayBuffer() { return Promise.resolve(this._bytes.slice().buffer); }
  }
  class File extends Blob {
    constructor(parts, name, options) {
      super(parts, options);
      this.name = String(name);
      this.lastModified = options && options.lastModified !== undefined ? options.lastModified : Date.now();
    }
  }
  class FormData {
    constructor(form) {
      var list = this._list = [];
      if (!form || !form.querySelectorAll) return;
      Array.from(form.querySelectorAll('input,select,textarea')).forEach(function (field) {
        var type = String(field.type || '').toLowerCase();
        if (!field.name || field.disabled) return;
        if (type === 'submit' || type === 'button' || type === 'reset' || type === 'file') return;
        if ((type === 'checkbox' || type === 'radio') && !field.checked) return;
        list.push([String(field.name), String(field.value)]);
      });
    }
    _entry(k, v, filename) {
      if (v instanceof Blob) {
        var name = filename !== undefined ? filename : v instanceof File ? v.name : 'blob';
        if (!(v instanceof File) || filename !== undefined) v = new File([v], name, { type: v.type });
        return [String(k), v];
      }
      return [String(k), String(v)];
    }
    append(k, v, filename) { this._list.push(this._entry(k, v, filename)); }
    delete(k) { this._list = this._list.filter(function (e) { return e[0] !== String(k); }); }
    getAll(k) {
      return this._list.filter(function (e) { return e[0] === String(k); }).map(function (e) { return e[1]; });
    }
    get(k) { var all = this.getAll(k); return all.length ? all[0] : null; }
    has(k) { return this.getAll(k).length > 0; }
    set(k, v, filename) {
      var entry = this._entry(k, v, filename), done = false;
      this._list = this._list.filter(function (e) {
        if (e[0] !== entry[0]) return true;
        if (done) return false;
        e[1] = entry[1];
        done = true;
        return true;
      });
      if (!done) this._list.push(entry);
    }
    forEach(f, self) {
      var form = this;
      this._list.forEach(function (e) { f.call(self, e[1], e[0], form); });
    }
    entries() { return iterate(this._list.map(function (e) { return [e[0], e[1]]; })); }
    keys() { return iterate(this._list.map(function (e) { return e[0]; })); }
    values() { return iterate(this._list.map(function (e) { return e[1]; })); }
  }
  FormData.prototype[iterator] = FormData.prototype.entries;

  // ---- Headers, bodies, Request, Response ----
  class Headers {
    constructor(init) {
      this._map = {};
      var self = this;
      if (!init) return;
      if (init instanceof Headers) init.forEach(function (v, k) { self.append(k, v); });
      else if (Array.isArray(init)) init.forEach(function (p) { self.append(p[0], p[1]); });
      else Object.keys(init).forEach(function (k) { self.append(k, init[k]); });
    }
    _name(name) {
      name = String(name).toLowerCase();
      if (!/^[!#$%&'*+.^_`|~0-9a-z-]+$/.test(name)) throw new TypeError('invalid header name');
      return name;
    }
    _value(value) {
      value = String(value).replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, '');
      if (/[\x00\r\n]/.test(value)) throw new TypeError('invalid header value');
      return value;
    }
    append(name, value) {
      name = this._name(name);
      value = this._value(value);
      this._map[name] = has(this._map, name) ? this._map[name] + ', ' + value : value;
    }
    set(name, value) { this._map[this._name(name)] = this._value(value); }
    get(name) { name = this._name(name); return has(this._map, name) ? this._map[name] : null; }
    has(name) { return has(this._map, this._name(name)); }
    delete(name) { delete this._map[this._name(name)]; }
    _pairs() {
      var map = this._map;
      return Object.keys(map).sort().map(function (k) { return [k, map[k]]; });
    }
    forEach(f, self) {
      var headers = this;
      this._pairs().forEach(function (p) { f.call(self, p[1], p[0], headers); });
    }
    entries() { return iterate(this._pairs()); }
    keys() { return iterate(this._pairs().map(function (p) { return p[0]; })); }
    values() { return iterate(this._pairs().map(function (p) { return p[1]; })); }
  }
  Headers.prototype[iterator] = Headers.prototype.entries;

  // What goes on the wire, and the Content-Type it implies.
  // Bytes cross to and from the host as strings of one character per byte.
  function toLatin1(bytes) {
    var out = '';
    for (var i = 0; i < bytes.length; i += 4096) {
      out += String.fromCharCode.apply(null, Array.from(bytes.slice(i, i + 4096)));
    }
    return out;
  }
  w.$iron_binary = function (data) {
    if (data instanceof Blob) return toLatin1(data._bytes);
    if (data instanceof ArrayBuffer || ArrayBuffer.isView(data)) return toLatin1(view(data));
    return null;
  };
  function extract(body) {
    if (body === null || body === undefined) return { text: null, type: null };
    if (body instanceof w.ReadableStream) {
      if (body.locked || body._disturbed) throw new TypeError('the stream is in use');
      return { text: null, type: null, stream: body };
    }
    if (body instanceof URLSearchParams) {
      return { text: body.toString(), type: 'application/x-www-form-urlencoded;charset=UTF-8' };
    }
    if (body instanceof Blob) return { text: body._bytes.slice(), type: body.type || null };
    if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) return { text: new Uint8Array(view(body)), type: null };
    if (body instanceof FormData) {
      var boundary = '----iron' + Date.now().toString(36) + (++boundaries);
      var quote = function (s) { return s.replace(/\r|\n|"/g, function (c) { return encodeURIComponent(c); }); };
      var parts = [];
      body._list.forEach(function (e) {
        var head = '--' + boundary + '\r\nContent-Disposition: form-data; name="' + quote(e[0]) + '"';
        if (e[1] instanceof Blob) {
          head += '; filename="' + quote(e[1].name) + '"\r\nContent-Type: ' +
            (e[1].type || 'application/octet-stream');
          parts.push(head + '\r\n\r\n', e[1], '\r\n');
        } else parts.push(head + '\r\n\r\n' + e[1] + '\r\n');
      });
      parts.push('--' + boundary + '--\r\n');
      var text = new Blob(parts)._bytes;
      return { text: text, type: 'multipart/form-data; boundary=' + boundary };
    }
    return { text: String(body), type: 'text/plain;charset=UTF-8' };
  }
  var boundaries = 0;
  function multipart(bytes, boundary) {
    // One code unit a byte, to search; names and values are decoded after.
    var text = '';
    for (var i = 0; i < bytes.length; i += 8192) text += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192));
    var mark = '--' + boundary, form = new FormData(), at = text.indexOf(mark);
    function utf8(s) { return new TextDecoder().decode(Uint8Array.from(s, function (c) { return c.charCodeAt(0); })); }
    while (at >= 0 && text.substr(at + mark.length, 2) !== '--') {
      var head = at + mark.length + 2, body = text.indexOf('\r\n\r\n', head);
      var end = body < 0 ? -1 : text.indexOf('\r\n' + mark, body + 4);
      if (end < 0) throw new TypeError('malformed multipart body');
      var headers = utf8(text.slice(head, body));
      var name = /\bname="([^"]*)"/i.exec(headers), file = /\bfilename="([^"]*)"/i.exec(headers);
      var kind = /^content-type:\s*(.*)$/im.exec(headers);
      if (!name) throw new TypeError('malformed multipart body');
      if (file) {
        form.append(name[1], new File([bytes.slice(body + 4, end)], file[1], { type: kind ? kind[1].trim() : 'text/plain' }));
      } else form.append(name[1], utf8(text.slice(body + 4, end)));
      at = end + 2;
    }
    if (at < 0) throw new TypeError('malformed multipart body');
    return form;
  }

  class Body {
    _init(text, stream) { this._body = text; this._stream = stream || null; this._used = false; }
    get bodyUsed() { return this._used || !!(this._stream && this._stream._disturbed); }
    _take() {
      if (this.bodyUsed || (this._stream && this._stream.locked)) return Promise.reject(new TypeError('body already used'));
      if (this._body === null && this._stream) return shared.drain(this._stream);
      if (this._body !== null) this._used = true;
      return Promise.resolve(this._body === null ? '' : this._body);
    }
    // `_body` is text, or a Uint8Array when the bytes are not text.
    text() {
      return this._take().then(function (t) { return typeof t === 'string' ? t : decodeUtf8(t); });
    }
    json() { return this.text().then(function (t) { return JSON.parse(t); }); }
    bytes() {
      return this._take().then(function (t) { return typeof t === 'string' ? encodeUtf8(t) : t.slice(); });
    }
    arrayBuffer() { return this.bytes().then(function (b) { return b.buffer; }); }
    blob() {
      var type = this.headers.get('content-type') || '';
      return this._take().then(function (t) { return new Blob([t], { type: type }); });
    }
    formData() {
      var type = this.headers.get('content-type') || '';
      var boundary = /^multipart\/form-data\s*;.*boundary="?([^";]+)/i.exec(type);
      if (boundary) return this.bytes().then(function (b) { return multipart(b, boundary[1]); });
      return this.text().then(function (t) {
        if (type.indexOf('application/x-www-form-urlencoded') < 0) throw new TypeError('not a form body');
        var form = new FormData();
        new URLSearchParams(t).forEach(function (v, k) { form.append(k, v); });
        return form;
      });
    }
  }
  function pageUrl() { return w.document && w.document.baseURI; }
  function absolute(url) {
    // A page the URL class cannot read leaves resolution to the host.
    try { return new URL(url, pageUrl()).href; } catch (e) { return String(url); }
  }
  // What both take from a body for their clone.
  function share(from, to) {
    if (from.bodyUsed || (from._stream && from._stream.locked)) throw new TypeError('body already used');
    to._body = from._body;
    if (from._body !== null || !from._stream) return to;
    var pair = from._stream.tee();
    from._stream = pair[0];
    to._stream = pair[1];
    return to;
  }
  class Request extends Body {
    constructor(input, init) {
      super();
      init = init || {};
      var from = input instanceof Request ? input : null;
      this.url = from ? from.url : absolute(input);
      var method = String(init.method || (from ? from.method : 'GET'));
      this.method = /^(get|head|post|put|delete|options)$/i.test(method) ? method.toUpperCase() : method;
      this.headers = new Headers(init.headers || (from ? from.headers : undefined));
      this.signal = init.signal || (from ? from.signal : new AbortSignal());
      this.credentials = init.credentials || (from ? from.credentials : 'same-origin');
      this.mode = init.mode || (from ? from.mode : 'cors');
      this.redirect = init.redirect || 'follow';
      this.duplex = 'half';
      var body = from ? from._body : null, stream = from && from._stream;
      if (init.body !== undefined && init.body !== null) {
        var extracted = extract(init.body);
        body = extracted.text;
        stream = extracted.stream;
        if (extracted.type && !this.headers.has('content-type')) this.headers.set('content-type', extracted.type);
      }
      if ((body !== null || stream) && (this.method === 'GET' || this.method === 'HEAD')) {
        throw new TypeError('GET and HEAD requests cannot have a body');
      }
      this._init(body, body === null ? stream : null);
    }
    clone() { return share(this, new Request(this)); }
  }
  class Response extends Body {
    constructor(body, init) {
      super();
      init = init || {};
      this.status = init.status === undefined ? 200 : init.status;
      if (this.status < 200 || this.status > 599) throw new RangeError('invalid status');
      this.statusText = String(init.statusText || '');
      this.headers = new Headers(init.headers);
      this.url = '';
      this.type = 'default';
      this.redirected = false;
      var extracted = extract(body === undefined ? null : body);
      if (extracted.type && !this.headers.has('content-type')) this.headers.set('content-type', extracted.type);
      this._init(extracted.text, extracted.stream);
    }
    get ok() { return this.status >= 200 && this.status < 300; }
    clone() {
      var copy = share(this, new Response(null, { status: this.status, statusText: this.statusText, headers: this.headers }));
      copy.url = this.url;
      copy.type = this.type;
      copy.redirected = this.redirected;
      return copy;
    }
    static error() {
      var response = new Response(null);
      response.status = 0;
      response.type = 'error';
      return response;
    }
    static json(data, init) {
      var response = new Response(JSON.stringify(data), init);
      response.headers.set('content-type', 'application/json');
      return response;
    }
    static redirect(url, status) {
      return new Response(null, { status: status || 302, headers: { location: absolute(url) } });
    }
  }

  // ---- fetch and XMLHttpRequest ----
  // Requests wait here until the host takes them, then until it answers.
  var queue = [], waiting = {}, ids = 0;
  w.$iron_fetch_take = function () {
    return queue.splice(0).filter(function (r) { return !r.dead; }).map(function (r) {
      waiting[r.id] = r;
      var headers = r.request.headers;
      var body = r.request._body, binary = body !== null && typeof body !== 'string';
      return [r.id, r.request.url, r.request.method, binary ? toLatin1(body) : body,
        headers.get('content-type') || '', headers._pairs(), binary];
    });
  };
  var flying = [];
  w.$iron_flight = function (id, url, method, wire) { flying.push([id, url, method, wire]); };
  w.$iron_unsent = function () { return queue.some(function (r) { return !r.dead; }); };
  w.$iron_flights = function () { return flying.slice(); };
  w.$iron_awaited = function () {
    return flying.some(function (f) { return waiting[f[0]] && !waiting[f[0]].dead; });
  };
  w.$iron_landed = function (id) { flying = flying.filter(function (f) { return f[0] !== id; }); };
  w.$iron_fetch_resolve = function (id, status, body, url, contentType, headers, binary) {
    var entry = waiting[id];
    delete waiting[id];
    if (!entry || entry.dead) return;
    var response = new Response(null);
    response.status = status;
    response._body = binary ? Uint8Array.from(body, function (c) { return c.charCodeAt(0); }) : body;
    response.url = url;
    response.type = 'basic';
    response.redirected = url !== entry.request.url.split('#')[0];
    (headers || []).forEach(function (h) { response.headers.append(h[0], h[1]); });
    if (contentType && !response.headers.has('content-type')) response.headers.set('content-type', contentType);
    entry.resolve(response);
  };
  w.$iron_fetch_reject = function (id, message) {
    var entry = waiting[id];
    delete waiting[id];
    if (entry && !entry.dead) entry.reject(new TypeError(message));
  };
  function fetch(input, init) {
    return new Promise(function (resolve, reject) {
      var request = new Request(input, init);
      var signal = request.signal;
      if (signal.aborted) return reject(signal.reason);
      var entry = { id: ids++, request: request, resolve: resolve, reject: reject, dead: false };
      signal.addEventListener('abort', function () {
        entry.dead = true;
        reject(signal.reason);
      });
      if (/^(blob|data):/i.test(request.url)) {
        var blob = local(request.url);
        if (!blob || request.method !== 'GET') return reject(new TypeError('the address holds nothing'));
        var response = new Response(blob, { headers: { 'content-length': String(blob.size) } });
        response.url = request.url;
        return resolve(response);
      }
      if (request._body !== null || !request._stream) return queue.push(entry);
      shared.drain(request._stream).then(function (bytes) {
        request._body = bytes;
        if (!entry.dead) queue.push(entry);
      }, reject);
    });
  }

  // shortcut: synchronous requests are answered like asynchronous ones.
  class XMLHttpRequest extends EventTarget {
    constructor() {
      super();
      this.readyState = 0; this.status = 0; this.statusText = '';
      this.responseType = ''; this.responseURL = ''; this.timeout = 0; this.withCredentials = false;
      this.upload = new EventTarget();
      this._text = ''; this._response = null; this._headers = null; this._controller = null;
      this.onreadystatechange = this.onload = this.onerror = this.onabort = null;
      this.onloadstart = this.onloadend = this.onprogress = this.ontimeout = null;
    }
    open(method, url) {
      if (this._controller) this._controller.abort();
      this._controller = null;
      this._method = String(method);
      this._url = String(url);
      this._request = new Headers();
      this._text = ''; this._response = null; this._headers = null; this.status = 0;
      this._state(1);
    }
    setRequestHeader(name, value) {
      if (this.readyState !== 1) throw domError('InvalidStateError');
      this._request.append(name, value);
    }
    overrideMimeType() {}
    getResponseHeader(name) { return this._headers ? this._headers.get(name) : null; }
    getAllResponseHeaders() {
      if (!this._headers) return '';
      return this._headers._pairs().map(function (p) { return p[0] + ': ' + p[1] + '\r\n'; }).join('');
    }
    get responseText() {
      if (this.responseType !== '' && this.responseType !== 'text') throw domError('InvalidStateError');
      return this._text;
    }
    get response() {
      if (this.responseType === '' || this.responseType === 'text') return this._text;
      return this.readyState === 4 ? this._response : null;
    }
    _state(state) {
      this.readyState = state;
      this.dispatchEvent(new Event('readystatechange'));
    }
    _finish(event) {
      this._controller = null;
      this._state(4);
      this.dispatchEvent(new ProgressEvent(event));
      this.dispatchEvent(new Event('loadend'));
    }
    send(body) {
      if (this.readyState !== 1 || this._controller) throw domError('InvalidStateError');
      var self = this, controller = this._controller = new AbortController();
      var bodyless = /^(get|head)$/i.test(this._method);
      var timer = this.timeout > 0 ? setTimeout(function () {
        if (self._controller !== controller) return;
        controller.abort();
        self._finish('timeout');
      }, this.timeout) : null;
      this.dispatchEvent(new Event('loadstart'));
      fetch(this._url, {
        method: this._method, headers: this._request, signal: controller.signal,
        body: bodyless ? null : body
      }).then(function (response) {
        if (self._controller !== controller) return;
        clearTimeout(timer);
        self.status = response.status;
        self.statusText = response.statusText;
        self.responseURL = response.url;
        self._headers = response.headers;
        self._state(2);
        var raw = response._body || '';
        var type = self.responseType;
        var text = typeof raw === 'string' ? raw : decodeUtf8(raw);
        if (type === '' || type === 'text') self._text = text;
        else if (type === 'json') {
          try { self._response = JSON.parse(text); } catch (e) { self._response = null; }
        } else if (type === 'arraybuffer') self._response = (typeof raw === 'string' ? encodeUtf8(raw) : raw.slice()).buffer;
        else if (type === 'blob') self._response = new Blob([raw], { type: response.headers.get('content-type') || '' });
        self._state(3);
        self.dispatchEvent(new ProgressEvent('progress', { loaded: raw.length }));
        self._finish('load');
      }, function () {
        if (self._controller !== controller) return;
        clearTimeout(timer);
        self._finish('error');
      });
    }
    abort() {
      var controller = this._controller;
      if (controller) {
        this._controller = null;
        controller.abort();
        this._finish('abort');
      }
      this.readyState = 0;
    }
  }
  ['UNSENT', 'OPENED', 'HEADERS_RECEIVED', 'LOADING', 'DONE'].forEach(function (name, i) {
    XMLHttpRequest[name] = i;
    XMLHttpRequest.prototype[name] = i;
  });

  // ---- structuredClone, MessageChannel ----
  function structuredClone(value) {
    var seen = new Map();
    function copy(v) {
      if (typeof v === 'function' || typeof v === 'symbol') throw domError('DataCloneError');
      if (v === null || typeof v !== 'object') return v;
      if (seen.has(v)) return seen.get(v);
      var out;
      if (v instanceof Date) out = new Date(v.getTime());
      else if (v instanceof RegExp) out = new RegExp(v.source, v.flags);
      else if (v instanceof ArrayBuffer) out = v.slice(0);
      else if (ArrayBuffer.isView(v)) {
        out = new v.constructor(copy(v.buffer), v.byteOffset, v.length);
      } else if (v instanceof File) out = new File([v], v.name, v);
      else if (v instanceof Blob) out = v.slice(0, v.size, v.type);
      else if (v instanceof Map) {
        out = new Map();
        seen.set(v, out);
        v.forEach(function (x, k) { out.set(copy(k), copy(x)); });
      } else if (v instanceof Set) {
        out = new Set();
        seen.set(v, out);
        v.forEach(function (x) { out.add(copy(x)); });
      } else if (v instanceof Error) {
        out = new Error(v.message);
        out.name = v.name;
      } else if (v instanceof Promise || v instanceof WeakMap || v instanceof WeakSet ||
          v instanceof EventTarget) {
        throw domError('DataCloneError');
      } else {
        out = Array.isArray(v) ? new Array(v.length) : {};
        seen.set(v, out);
        Object.keys(v).forEach(function (k) { out[k] = copy(v[k]); });
      }
      seen.set(v, out);
      return out;
    }
    return copy(value);
  }
  class MessagePort extends EventTarget {
    constructor() {
      super();
      this._other = null; this._queue = []; this._started = false; this._handler = null;
    }
    get onmessage() { return this._handler; }
    set onmessage(handler) { this._handler = handler; this.start(); }
    addEventListener(type, listener, options) { super.addEventListener(type, listener, options); }
    postMessage(data) {
      var other = this._other;
      if (!other) return;
      other._queue.push(structuredClone(data));
      if (other._started) other._deliver();
    }
    start() {
      if (this._started) return;
      this._started = true;
      this._queue.forEach(this._deliver, this);
    }
    _deliver() {
      var port = this;
      setTimeout(function () {
        if (!port._queue.length) return;
        port.dispatchEvent(new MessageEvent('message', { data: port._queue.shift() }));
      }, 0);
    }
    close() {
      if (this._other) this._other._other = null;
      this._other = null;
    }
  }
  class MessageChannel {
    constructor() {
      this.port1 = new MessagePort();
      this.port2 = new MessagePort();
      this.port1._other = this.port2;
      this.port2._other = this.port1;
    }
  }

  // ---- crypto: ChaCha20 keyed once with entropy from the host ----
  var seed = null, block = null, used = 64, counter = 0;
  function chacha(key, count, nonce) {
    var s = [0x61707865, 0x3320646e, 0x79622d32, 0x6b206574];
    var i, word = function (b, at) { return b[at] | b[at + 1] << 8 | b[at + 2] << 16 | b[at + 3] << 24; };
    for (i = 0; i < 32; i += 4) s.push(word(key, i));
    s.push(count | 0);
    for (i = 0; i < 12; i += 4) s.push(word(nonce, i));
    var x = s.slice();
    function quarter(a, b, c, d) {
      x[a] = x[a] + x[b] | 0; x[d] ^= x[a]; x[d] = x[d] << 16 | x[d] >>> 16;
      x[c] = x[c] + x[d] | 0; x[b] ^= x[c]; x[b] = x[b] << 12 | x[b] >>> 20;
      x[a] = x[a] + x[b] | 0; x[d] ^= x[a]; x[d] = x[d] << 8 | x[d] >>> 24;
      x[c] = x[c] + x[d] | 0; x[b] ^= x[c]; x[b] = x[b] << 7 | x[b] >>> 25;
    }
    for (i = 0; i < 10; i += 1) {
      quarter(0, 4, 8, 12); quarter(1, 5, 9, 13); quarter(2, 6, 10, 14); quarter(3, 7, 11, 15);
      quarter(0, 5, 10, 15); quarter(1, 6, 11, 12); quarter(2, 7, 8, 13); quarter(3, 4, 9, 14);
    }
    var out = new Uint8Array(64);
    for (i = 0; i < 16; i += 1) {
      var v = x[i] + s[i] | 0;
      out[i * 4] = v & 255; out[i * 4 + 1] = v >>> 8 & 255;
      out[i * 4 + 2] = v >>> 16 & 255; out[i * 4 + 3] = v >>> 24;
    }
    return out;
  }
  // The host calls this once, before any page script; later calls are ignored.
  w.$iron_seed = function (bytes) {
    if (!seed && bytes.length >= 32) seed = bytes.slice(0, 32);
  };
  function random(target) {
    if (!seed) throw domError('NotSupportedError', 'this device offers no entropy');
    for (var i = 0; i < target.length; i += 1) {
      if (used === 64) { block = chacha(seed, counter++, [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); used = 0; }
      target[i] = block[used++];
    }
  }
  var crypto = {
    getRandomValues: function (array) {
      var integers = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array,
        Int32Array, Uint32Array, w.BigInt64Array, w.BigUint64Array];
      if (!integers.some(function (type) { return type && array instanceof type; })) {
        throw domError('TypeMismatchError', 'expected an integer array');
      }
      if (array.byteLength > 65536) throw domError('QuotaExceededError');
      random(view(array));
      return array;
    },
    randomUUID: function () {
      var b = new Uint8Array(16);
      random(b);
      b[6] = b[6] & 15 | 64;
      b[8] = b[8] & 63 | 128;
      var hex = Array.from(b, function (x) { return (x + 256).toString(16).slice(1); }).join('');
      return hex.slice(0, 8) + '-' + hex.slice(8, 12) + '-' + hex.slice(12, 16) + '-' +
        hex.slice(16, 20) + '-' + hex.slice(20);
    }
  };

  // ---- timers ----
  // The load runs on a virtual clock that jumps from timer to timer; a page
  // at rest follows the host's milliseconds.
  var timers = [], timerIds = 0, clock = 0, live = false, skew = 0;
  var HORIZON = 5000;
  function addTimer(callback, delay, every, args) {
    delay = Math.max(Number(delay) || 0, 0);
    if (live) delay = Math.max(delay, 4);
    var id = ++timerIds;
    timers.push({ id: id, at: clock + delay, every: every ? Math.max(delay, 4) : 0,
      callback: callback, args: args });
    return id;
  }
  function clear(id) {
    for (var i = 0; i < timers.length; i += 1) {
      if (timers[i].id === Number(id)) { timers.splice(i, 1); return; }
    }
  }
  var scheduling = {
    setTimeout: function (f, delay) { return addTimer(f, delay, false, Array.from(arguments).slice(2)); },
    setInterval: function (f, delay) { return addTimer(f, delay, true, Array.from(arguments).slice(2)); },
    // On a fixed 60 Hz grid: 16 ms after the last frame *ended* would add the
    // time each frame takes, and a page that needs 13 ms would run at 34.
    // Whole milliseconds may fire a little before the line: that one is done.
    requestAnimationFrame: function (f) {
      var period = 1000 / 60, line = Math.floor((clock + 2) / period) + 1;
      return addTimer(f, Math.round(line * period) - clock, false, null);
    },
    requestIdleCallback: function (f) {
      return addTimer(function () { f({ didTimeout: false, timeRemaining: function () { return 50; } }); }, 1, false, []);
    },
    clearTimeout: clear, clearInterval: clear, cancelAnimationFrame: clear, cancelIdleCallback: clear,
    queueMicrotask: function (f) {
      if (typeof f !== 'function') throw new TypeError('the callback is not a function');
      Promise.resolve().then(function () { try { f(); } catch (error) { report(error); } });
    }
  };
  // Runs the earliest timer that is due; returns whether one ran and the wait
  // until the next. The host calls again until none does, `first` starting a
  // round. A load stops as soon as the page asks the host for something.
  var until = 0, budget = 0;
  w.$iron_timers = function (now, limit, first, late) {
    if (now !== null && !live) {
      live = true;
      skew = now - clock;
      setClock();
      timers.forEach(function (t) { t.at += skew; });
    }
    if (first) {
      until = now !== null ? now : limit === null || limit === undefined ? HORIZON : clock + limit;
      budget = timers.length + 16;
    }
    var ran = 0, due = null;
    if (budget > 0 && (first || now !== null || !(queue.length || w.$iron_wants()))) {
      timers.forEach(function (t) {
        // Only an animation frame has no arguments.
        if ((t.args || !late) && t.at <= until && (!due || t.at < due.at || (t.at === due.at && t.id < due.id))) due = t;
      });
    }
    if (due) {
      if (now === null && due.at > clock) setClock(due.at - clock);
      clock = now === null ? Math.max(clock, due.at) : now;
      if (due.every) due.at = clock + due.every;
      else clear(due.id);
      budget -= 1;
      ran = 1;
      try {
        if (typeof due.callback === 'function') due.callback.apply(w, due.args || [clock - skew]);
        else (0, eval)(String(due.callback));
      } catch (error) { report(error, 'timer'); }
      flush();
    } else if (now !== null) clock = now;
    var next = -1;
    timers.forEach(function (t) {
      var wait = Math.max(t.at - clock, 0);
      if (next < 0 || wait < next) next = wait;
    });
    return [ran, next];
  };
  // Whether scripts wait for the host; `dom.js` adds its own.
  w.$iron_wants = function () { return false; };

  // ---- performance ----
  var origin = Date.now(), latest = 0, marks = [];
  class PerformanceEntry {
    constructor(name, type, start, duration, detail) {
      this.name = name; this.entryType = type; this.startTime = start; this.duration = duration;
      if (detail !== undefined) this.detail = detail;
    }
    toJSON() { return Object.assign({}, this); }
  }
  class Performance extends EventTarget {
    get timeOrigin() { return origin; }
    now() { return latest = Math.max(latest, Date.now() - origin, clock - skew); }
    mark(name, options) {
      var at = options && options.startTime !== undefined ? options.startTime : this.now();
      var mark = new PerformanceEntry(String(name), 'mark', at, 0, (options && options.detail) || null);
      marks.push(mark);
      notify(mark);
      return mark;
    }
    measure(name, from, to) {
      var options = from && typeof from === 'object' ? from : { start: from, end: to };
      var at = function (point, other) {
        if (point === undefined) return other;
        if (typeof point === 'number') return point;
        var found = marks.filter(function (m) { return m.name === point; }).pop();
        if (!found && !has(performance.timing, point)) throw domError('SyntaxError', "the mark '" + point + "' does not exist");
        return found ? found.startTime : 0;
      };
      var end = at(options.end, this.now()), start = at(options.start, 0);
      if (options.duration !== undefined) end = start + options.duration;
      var measure = new PerformanceEntry(String(name), 'measure', start, end - start, options.detail || null);
      marks.push(measure);
      notify(measure);
      return measure;
    }
    getEntries() { return marks.slice(); }
    getEntriesByType(type) { return marks.filter(function (m) { return m.entryType === type; }); }
    getEntriesByName(name, type) {
      return marks.filter(function (m) { return m.name === name && (type === undefined || m.entryType === type); });
    }
    clearMarks(name) { drop('mark', name); }
    clearMeasures(name) { drop('measure', name); }
    clearResourceTimings() {}
    setResourceTimingBufferSize() {}
    toJSON() { return { timeOrigin: origin, timing: this.timing }; }
  }
  function drop(type, name) {
    marks = marks.filter(function (m) { return m.entryType !== type || (name !== undefined && m.name !== name); });
  }
  var performance = new Performance();
  performance.timing = {};
  ['navigationStart', 'fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd',
    'requestStart', 'responseStart', 'responseEnd', 'domLoading', 'domInteractive', 'domContentLoadedEventStart',
    'domContentLoadedEventEnd', 'domComplete', 'loadEventStart', 'loadEventEnd'].forEach(function (name) {
    performance.timing[name] = origin;
  });
  performance.navigation = { type: 0, redirectCount: 0 };
  // Only marks and measures are recorded, so only they are observed.
  var observers = new Set();
  function notify(entry) {
    observers.forEach(function (o) { if (o.$types.indexOf(entry.entryType) >= 0) o.$queue(entry); });
  }
  class PerformanceObserver {
    constructor(callback) {
      if (typeof callback !== 'function') throw new TypeError('the callback is not a function');
      this.$callback = callback; this.$types = []; this.$records = [];
    }
    observe(options) {
      var types = (options && (options.entryTypes || [options.type])) || [];
      var self = this;
      this.$types = Array.from(types).filter(function (t) { return t === 'mark' || t === 'measure'; });
      if (!this.$types.length) return;
      observers.add(this);
      if (options.buffered) marks.forEach(function (m) { if (self.$types.indexOf(m.entryType) >= 0) self.$queue(m); });
    }
    $queue(entry) {
      var self = this;
      if (this.$records.push(entry) > 1) return;
      w.setTimeout(function () {
        var entries = self.takeRecords();
        if (!entries.length) return;
        var list = { getEntries: function () { return entries.slice(); },
          getEntriesByType: function (t) { return entries.filter(function (e) { return e.entryType === t; }); },
          getEntriesByName: function (n) { return entries.filter(function (e) { return e.name === n; }); } };
        self.$callback.call(self, list, self);
      }, 0);
    }
    disconnect() { observers.delete(this); this.$records = []; }
    takeRecords() { return this.$records.splice(0); }
    static get supportedEntryTypes() { return ['mark', 'measure']; }
  }

  // ---- WebSocket ----
  // The host carries out `ops` and hands over what arrives.
  var sockets = {}, ops = [], socketIds = 0;
  class WebSocket extends EventTarget {
    constructor(url, protocols) {
      super();
      this.url = absolute(url).replace(/^http/, 'ws');
      this.readyState = 0; this.protocol = ''; this.extensions = ''; this.bufferedAmount = 0;
      this.binaryType = 'blob';
      this.onopen = this.onmessage = this.onerror = this.onclose = null;
      this.$id = ++socketIds;
      sockets[this.$id] = this;
      ops.push(['open', this.$id, this.url, (protocols === undefined ? [] : [].concat(protocols)).join(',')]);
    }
    send(data) {
      if (this.readyState === 0) throw domError('InvalidStateError', 'the socket is still connecting');
      var raw = w.$iron_binary(data);
      ops.push(raw === null ? ['send', this.$id, String(data)] : ['sendb', this.$id, raw]);
    }
    close(code) {
      if (this.readyState < 2) { this.readyState = 2; ops.push(['close', this.$id, code || 1000]); }
    }
  }
  ['CONNECTING', 'OPEN', 'CLOSING', 'CLOSED'].forEach(function (name, i) {
    WebSocket[name] = WebSocket.prototype[name] = i;
  });
  var wires = {};
  w.$iron_ws_wire = function (id, wire) { wires[id] = wire; };
  w.$iron_ws_wired = function (id) { return wires[id]; };
  w.$iron_wires = function () {
    return flying.map(function (f) { return f[3]; })
      .concat(Object.keys(sockets).map(function (id) { return wires[id]; }));
  };
  w.$iron_ws_take = function () { return ops.splice(0); };
  w.$iron_ws_ids = function () { return Object.keys(sockets); };
  w.$iron_ws_event = function (id, type, data, code, state, protocol) {
    var socket = sockets[id];
    if (!socket) return;
    socket.readyState = state;
    socket.protocol = protocol;
    if (!type) return;
    if (data && typeof data !== 'string') {
      data = new Uint8Array(data);
      data = socket.binaryType === 'arraybuffer' ? data.buffer : new Blob([data]);
    }
    if (type === 'close') { socket.readyState = 3; delete sockets[id]; }
    dispatch(socket, type === 'message' ? new MessageEvent(type, { data: data, origin: new URL(socket.url).origin })
      : type === 'close' ? new CloseEvent(type, { code: code, wasClean: code !== 1006 }) : new Event(type), true);
  };

  Object.assign(classes, {
    TextEncoder: TextEncoder, TextDecoder: TextDecoder, Event: Event, DOMException: DOMException,
    WebSocket: WebSocket, Performance: Performance, PerformanceEntry: PerformanceEntry,
    PerformanceObserver: PerformanceObserver, performance: performance,
    EventTarget: EventTarget, AbortController: AbortController, AbortSignal: AbortSignal,
    URL: URL, URLSearchParams: URLSearchParams, Blob: Blob, File: File, FormData: FormData,
    Headers: Headers, Request: Request, Response: Response, XMLHttpRequest: XMLHttpRequest,
    MessageChannel: MessageChannel, MessagePort: MessagePort, fetch: fetch,
    structuredClone: structuredClone, crypto: crypto
  }, scheduling);
  // Names a class to `Object.prototype.toString`, and puts it on the window.
  function publish(name, value) {
    if (typeof value === 'function' && value.prototype && /^[A-Z]/.test(name) &&
        !has(value.prototype, Symbol.toStringTag)) {
      Object.defineProperty(value.prototype, Symbol.toStringTag, { value: name, configurable: true });
    }
    Object.defineProperty(w, name, { value: value, writable: true, configurable: true });
  }
  Object.keys(classes).forEach(function (name) { publish(name, classes[name]); });
  // What dom.js builds on.
  var shared = w.$iron_web = { dispatch: dispatch, report: report, domError: domError, has: has, publish: publish,
    pageUrl: absolute, Body: Body, local: local, inline: inline };
})(window);
