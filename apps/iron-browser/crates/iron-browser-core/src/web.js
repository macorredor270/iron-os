// Web platform APIs of IRON Browser, over the few hooks the host offers:
// $iron_fetch_take/resolve/reject for the network and $iron_seed for entropy.
(function (w) {
  'use strict';
  var iterator = Symbol.iterator;

  function domError(name, message) {
    var error = new Error(message || name);
    error.name = name;
    return error;
  }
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
  class TextDecoder {
    constructor(label) {
      var name = String(label === undefined ? 'utf-8' : label).toLowerCase();
      if (name !== 'utf-8' && name !== 'utf8') throw new RangeError('unsupported encoding ' + name);
    }
    get encoding() { return 'utf-8'; }
    decode(data) {
      if (data === undefined) return '';
      var text = decodeUtf8(view(data));
      return text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
    }
  }

  // ---- events ----
  class Event {
    constructor(type, init) {
      init = init || {};
      this.type = String(type);
      this.bubbles = !!init.bubbles;
      this.cancelable = !!init.cancelable;
      this.composed = !!init.composed;
      this.defaultPrevented = false;
      this.target = null;
      this.currentTarget = null;
      this.timeStamp = Date.now();
      this.stopped = false;
    }
    preventDefault() { if (this.cancelable) this.defaultPrevented = true; }
    stopPropagation() {}
    stopImmediatePropagation() { this.stopped = true; }
  }
  class CustomEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this.detail = init && init.detail !== undefined ? init.detail : null;
    }
  }
  class EventTarget {
    constructor() { this._listeners = []; }
    addEventListener(type, listener, options) {
      if (!listener) return;
      if (!this._listeners) this._listeners = [];
      var capture = typeof options === 'boolean' ? options : !!(options && options.capture);
      if (this._listeners.some(function (l) {
        return l.type === type && l.listener === listener && l.capture === capture;
      })) return;
      var entry = { type: type, listener: listener, capture: capture, once: !!(options && options.once) };
      var signal = options && options.signal, self = this;
      if (signal) {
        if (signal.aborted) return;
        signal.addEventListener('abort', function () { self.removeEventListener(type, listener, capture); });
      }
      this._listeners.push(entry);
    }
    removeEventListener(type, listener, options) {
      var capture = typeof options === 'boolean' ? options : !!(options && options.capture);
      this._listeners = (this._listeners || []).filter(function (l) {
        return !(l.type === type && l.listener === listener && l.capture === capture);
      });
    }
    dispatchEvent(event) {
      var self = this;
      event.target = event.currentTarget = self;
      var run = function (listener) {
        try {
          if (typeof listener === 'function') listener.call(self, event);
          else listener.handleEvent(event);
        } catch (error) { console.error(error); }
      };
      var handler = self['on' + event.type];
      if (typeof handler === 'function') run(handler);
      (self._listeners || []).slice().forEach(function (l) {
        if (l.type !== event.type || event.stopped) return;
        if (l.once) self.removeEventListener(l.type, l.listener, l.capture);
        run(l.listener);
      });
      event.currentTarget = null;
      return !event.defaultPrevented;
    }
  }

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
      var params = this;
      this._list.forEach(function (e) { f.call(self, e[1], e[0], params); });
    }
    entries() { return iterate(this._list.map(function (e) { return [e[0], e[1]]; })); }
    keys() { return iterate(this._list.map(function (e) { return e[0]; })); }
    values() { return iterate(this._list.map(function (e) { return e[1]; })); }
    toString() {
      return this._list.map(function (e) { return formEncode(e[0]) + '=' + formEncode(e[1]); }).join('&');
    }
  }
  URLSearchParams.prototype[iterator] = URLSearchParams.prototype.entries;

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
    static canParse(text, base) {
      try { new URL(text, base); return true; } catch (e) { return false; }
    }
    static createObjectURL() { throw domError('NotSupportedError', 'object URLs are not supported'); }
    static revokeObjectURL() {}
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

  class Body {
    _init(text) { this._body = text; this.bodyUsed = false; }
    _take() {
      if (this.bodyUsed) return Promise.reject(new TypeError('body already used'));
      if (this._body !== null) this.bodyUsed = true;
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
      return this.text().then(function (t) {
        if (type.indexOf('application/x-www-form-urlencoded') < 0) throw new TypeError('not a form body');
        var form = new FormData();
        new URLSearchParams(t).forEach(function (v, k) { form.append(k, v); });
        return form;
      });
    }
  }
  function pageUrl() { return w.location && w.location.href; }
  function absolute(url) {
    // A page the URL class cannot read leaves resolution to the host.
    try { return new URL(url, pageUrl()).href; } catch (e) { return String(url); }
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
      var body = from ? from._body : null;
      if (init.body !== undefined && init.body !== null) {
        var extracted = extract(init.body);
        body = extracted.text;
        if (extracted.type && !this.headers.has('content-type')) this.headers.set('content-type', extracted.type);
      }
      if (body !== null && (this.method === 'GET' || this.method === 'HEAD')) {
        throw new TypeError('GET and HEAD requests cannot have a body');
      }
      this._init(body);
    }
    clone() {
      if (this.bodyUsed) throw new TypeError('body already used');
      return new Request(this);
    }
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
      this._init(extracted.text);
    }
    get ok() { return this.status >= 200 && this.status < 300; }
    clone() {
      if (this.bodyUsed) throw new TypeError('body already used');
      var copy = new Response(null, { status: this.status, statusText: this.statusText, headers: this.headers });
      copy._body = this._body;
      copy.url = this.url;
      copy.type = this.type;
      copy.redirected = this.redirected;
      return copy;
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
      queue.push(entry);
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
      this.dispatchEvent(new Event(event));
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
        self.dispatchEvent(new Event('progress'));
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
          v instanceof EventTarget || v.nodeType !== undefined) {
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
        var event = new Event('message');
        event.data = port._queue.shift();
        event.ports = [];
        event.origin = '';
        port.dispatchEvent(event);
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

  // ---- Intl, for English and Spanish only ----
  function language(locales) {
    var tag = String([].concat(locales || [])[0] || (w.navigator && w.navigator.language) || 'en-US');
    return /^es\b/i.test(tag) ? 'es' : 'en';
  }
  var symbols = { USD: ['$', 'US$'], EUR: ['€', '€'], GBP: ['£', 'GBP'] };
  class NumberFormat {
    constructor(locales, options) {
      var o = options || {};
      this._lang = language(locales);
      this._style = o.style || 'decimal';
      this._currency = o.currency ? String(o.currency).toUpperCase() : null;
      if (this._style === 'currency' && !this._currency) throw new TypeError('currency is required');
      var money = this._style === 'currency';
      var min = o.minimumFractionDigits, max = o.maximumFractionDigits;
      if (min === undefined) min = money ? Math.min(2, max === undefined ? 2 : max) : 0;
      if (max === undefined) max = Math.max(min, money ? 2 : this._style === 'percent' ? 0 : 3);
      this._min = min; this._max = max;
      this._grouping = o.useGrouping !== false;
    }
    format(value) {
      var n = Number(value), es = this._lang === 'es';
      if (this._style === 'percent') n *= 100;
      var negative = n < 0 || Object.is(n, -0);
      var text;
      if (n !== n) text = 'NaN';
      else if (!isFinite(n)) text = '∞';
      else {
        var parts = Math.abs(n).toFixed(this._max).split('.');
        var whole = parts[0], fraction = parts[1] || '';
        while (fraction.length > this._min && fraction.charAt(fraction.length - 1) === '0') {
          fraction = fraction.slice(0, -1);
        }
        // Spanish leaves four-digit numbers ungrouped.
        if (this._grouping && whole.length > (es ? 4 : 3)) {
          whole = whole.replace(/\B(?=(\d{3})+(?!\d))/g, es ? '.' : ',');
        }
        text = whole + (fraction ? (es ? ',' : '.') + fraction : '');
      }
      if (this._style === 'percent') text += es ? '\u00a0%' : '%';
      if (this._style === 'currency') {
        var known = symbols[this._currency];
        var symbol = known ? known[es && this._currency === 'USD' ? 1 : 0] : this._currency;
        if (es) text += '\u00a0' + symbol;
        else text = symbol + (known && symbol.length === 1 ? '' : '\u00a0') + text;
      }
      return (negative ? '-' : '') + text;
    }
    resolvedOptions() {
      return { locale: this._lang, style: this._style, currency: this._currency,
        minimumFractionDigits: this._min, maximumFractionDigits: this._max };
    }
  }
  var months = {
    en: ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September',
      'October', 'November', 'December'],
    es: ['enero', 'febrero', 'marzo', 'abril', 'mayo', 'junio', 'julio', 'agosto', 'septiembre',
      'octubre', 'noviembre', 'diciembre']
  };
  var days = {
    en: ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'],
    es: ['domingo', 'lunes', 'martes', 'miércoles', 'jueves', 'viernes', 'sábado']
  };
  function two(n) { return (n < 10 ? '0' : '') + n; }
  // shortcut: only the local time zone and UTC; no `dateStyle`/`timeStyle`.
  class DateTimeFormat {
    constructor(locales, options) {
      this._lang = language(locales);
      var o = this._options = Object.assign({}, options);
      if (!o.weekday && !o.year && !o.month && !o.day && !o.hour && !o.minute) {
        o.year = o.month = o.day = 'numeric';
      }
    }
    format(value) {
      var date = value === undefined ? new Date() : new Date(value);
      if (isNaN(date.getTime())) throw new RangeError('Invalid time value');
      var o = this._options, es = this._lang === 'es', utc = o.timeZone === 'UTC';
      var get = function (name) { return date[(utc ? 'getUTC' : 'get') + name](); };
      var year = o.year && (o.year === '2-digit' ? two(get('FullYear') % 100) : String(get('FullYear')));
      var day = o.day && (o.day === '2-digit' ? two(get('Date')) : String(get('Date')));
      var month = get('Month'), out = '';
      if (o.month === 'long' || o.month === 'short') {
        var name = months[this._lang][month];
        if (o.month === 'short') name = name.slice(0, 3);
        if (es) {
          var join = o.month === 'long' ? ' de ' : ' ';
          out = [day, name, year].filter(Boolean).join(join);
        } else {
          out = [name, day].filter(Boolean).join(' ');
          if (year) out += (day ? ', ' : ' ') + year;
        }
      } else {
        var number = o.month && (o.month === '2-digit' ? two(month + 1) : String(month + 1));
        out = (es ? [day, number, year] : [number, day, year]).filter(Boolean).join('/');
      }
      if (o.weekday) {
        var weekday = days[this._lang][get('Day')];
        if (o.weekday === 'short') weekday = weekday.slice(0, 3);
        out = out ? weekday + ', ' + out : weekday;
      }
      if (o.hour || o.minute) {
        var hour = get('Hours'), twelve = o.hour12 === undefined ? !es : o.hour12;
        var time = (twelve ? String(hour % 12 || 12) : two(hour)) + ':' + two(get('Minutes'));
        if (o.second) time += ':' + two(get('Seconds'));
        if (twelve) time += es ? (hour < 12 ? '\u00a0a.\u00a0m.' : '\u00a0p.\u00a0m.') : (hour < 12 ? ' AM' : ' PM');
        out = out ? out + ', ' + time : time;
      }
      return out;
    }
    resolvedOptions() {
      return Object.assign({ locale: this._lang, timeZone: 'UTC', calendar: 'gregory' }, this._options);
    }
  }
  var accents = { 'á': 'a', 'é': 'e', 'í': 'i', 'ó': 'o', 'ú': 'u', 'ü': 'u', 'à': 'a', 'è': 'e',
    'ì': 'i', 'ò': 'o', 'ù': 'u', 'â': 'a', 'ê': 'e', 'ô': 'o', 'ç': 'c', 'ñ': 'n\uffff' };
  class Collator {
    constructor(locales, options) {
      var o = options || {};
      this._numeric = !!o.numeric;
      this._base = o.sensitivity === 'base' || o.sensitivity === 'accent';
      var self = this;
      this.compare = function (a, b) { return self._compare(String(a), String(b)); };
    }
    _compare(a, b) {
      var plain = function (s) {
        return s.toLowerCase().replace(/[^\x00-\x7f]/g, function (c) { return accents[c] || c; });
      };
      var order = function (x, y) { return x < y ? -1 : x > y ? 1 : 0; };
      var x = plain(a), y = plain(b), result = 0;
      if (this._numeric) {
        var left = x.match(/\d+|\D+/g) || [], right = y.match(/\d+|\D+/g) || [];
        for (var i = 0; !result && i < Math.min(left.length, right.length); i += 1) {
          result = /^\d/.test(left[i]) && /^\d/.test(right[i])
            ? order(Number(left[i]), Number(right[i])) : order(left[i], right[i]);
        }
        if (!result) result = order(left.length, right.length);
      } else result = order(x, y);
      if (result || this._base) return result;
      // Lower case before upper, unaccented before accented.
      return order(a.toLowerCase(), b.toLowerCase()) || order(b, a);
    }
  }
  class PluralRules {
    constructor(locales, options) {
      this._lang = language(locales);
      this._ordinal = !!options && options.type === 'ordinal';
    }
    select(value) {
      var n = Number(value);
      if (!this._ordinal) return n === 1 ? 'one' : 'other';
      if (this._lang === 'es') return 'other';
      var ten = n % 10, hundred = n % 100;
      if (ten === 1 && hundred !== 11) return 'one';
      if (ten === 2 && hundred !== 12) return 'two';
      if (ten === 3 && hundred !== 13) return 'few';
      return 'other';
    }
    resolvedOptions() { return { locale: this._lang, type: this._ordinal ? 'ordinal' : 'cardinal' }; }
  }

  // ---- timers ----
  // The load runs on a virtual clock (`$iron_timers(null)`: one round of
  // everything pending); a live page passes the host's milliseconds.
  var timers = [], timerIds = 0, clock = 0, live = false;
  function addTimer(callback, delay, every, args) {
    delay = Math.max(Number(delay) || 0, 0);
    if (live) delay = Math.max(delay, 4);
    var id = ++timerIds;
    timers.push({ id: id, at: clock + delay, every: every ? Math.max(delay, 4) : 0,
      callback: callback, args: args });
    return id;
  }
  function clear(id) { timers = timers.filter(function (t) { return t.id !== id; }); }
  var scheduling = {
    setTimeout: function (f, delay) { return addTimer(f, delay, false, Array.from(arguments).slice(2)); },
    setInterval: function (f, delay) { return addTimer(f, delay, true, Array.from(arguments).slice(2)); },
    requestAnimationFrame: function (f) { return addTimer(f, 16, false, null); },
    clearTimeout: clear, clearInterval: clear, cancelAnimationFrame: clear
  };
  Object.keys(scheduling).forEach(function (name) { w['$iron_' + name] = scheduling[name]; });
  // Runs what is due; returns how many ran and, live, the wait until the next.
  w.$iron_timers = function (now) {
    if (now !== null) {
      if (!live) timers.forEach(function (t) { t.at = now + Math.max(t.at - clock, 0); });
      live = true;
      clock = now;
    }
    var due = timers.filter(function (t) { return now === null || t.at <= now; });
    due.sort(function (a, b) { return a.at - b.at || a.id - b.id; });
    var ran = 0, failed = null;
    due.forEach(function (t) {
      // An earlier callback may have cleared it.
      if (timers.indexOf(t) < 0) return;
      if (t.every) t.at = clock + t.every;
      else clear(t.id);
      ran += 1;
      try {
        if (typeof t.callback === 'function') t.callback.apply(w, t.args || [clock]);
      } catch (error) { if (!failed) failed = { error: error }; }
    });
    if (failed) throw failed.error;
    var next = -1;
    timers.forEach(function (t) {
      var wait = Math.max(t.at - clock, 0);
      if (next < 0 || wait < next) next = wait;
    });
    return [ran, next];
  };

  var classes = {
    TextEncoder: TextEncoder, TextDecoder: TextDecoder, Event: Event, CustomEvent: CustomEvent,
    EventTarget: EventTarget, AbortController: AbortController, AbortSignal: AbortSignal,
    URL: URL, URLSearchParams: URLSearchParams, Blob: Blob, File: File, FormData: FormData,
    Headers: Headers, Request: Request, Response: Response, XMLHttpRequest: XMLHttpRequest,
    MessageChannel: MessageChannel, MessagePort: MessagePort, fetch: fetch,
    structuredClone: structuredClone, crypto: crypto,
    Intl: { NumberFormat: NumberFormat, DateTimeFormat: DateTimeFormat, Collator: Collator,
      PluralRules: PluralRules }
  };
  Object.keys(classes).forEach(function (name) { w[name] = classes[name]; });
})(window);
