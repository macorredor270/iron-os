// Smaller interfaces that pages test for or build on, over `web.js` and `dom.js`.
(function (w) {
  'use strict';
  const { dispatch, domError, publish } = w.$iron_web;
  delete w.$iron_web;
  const proto = (name) => (w[name] ? w[name].prototype : Object.prototype);
  const add = (target, all) => Object.keys(all).forEach((name) => {
    if (name in target) return;
    const own = Object.getOwnPropertyDescriptor(all, name);
    own.enumerable = true;
    Object.defineProperty(target, name, own);
  });
  const missing = (all) => Object.keys(all).forEach((name) => { if (!(name in w)) publish(name, all[name]); });
  const later = (f, wait) => w.setTimeout(f, wait || 0);

  // ---- names of objects the engine already hands out ----
  const illegal = (name) => {
    const type = { [name]: class { constructor() { throw new TypeError('Illegal constructor'); } } }[name];
    // Plain objects stand for these: what looks like one is one.
    return type;
  };
  const looks = (name, test) => {
    const type = illegal(name);
    Object.defineProperty(type, Symbol.hasInstance, { value: (v) => v !== null && typeof v === 'object' && !!test(v) });
    missing({ [name]: type });
  };
  looks('ValidityState', (v) => 'valid' in v && 'valueMissing' in v);
  looks('StyleSheetList', (v) => v === w.document.styleSheets);
  looks('TextMetrics', (v) => 'width' in v && 'actualBoundingBoxAscent' in v);
  looks('IdleDeadline', (v) => typeof v.timeRemaining === 'function');
  looks('IntersectionObserverEntry', (v) => 'intersectionRatio' in v);
  looks('ResizeObserverEntry', (v) => 'contentRect' in v && 'target' in v);
  looks('VisualViewport', (v) => v === w.visualViewport);
  looks('DOMImplementation', (v) => v === w.document.implementation || typeof v.createHTMLDocument === 'function');
  looks('ElementInternals', (v) => 'shadowRoot' in v && 'setFormValue' in v);
  looks('KeyframeEffect', (v) => typeof v.getKeyframes === 'function');
  looks('ViewTransition', (v) => 'updateCallbackDone' in v);
  looks('XMLHttpRequestUpload', (v) => 'onloadstart' in v && !('readyState' in v));
  looks('PerformanceMark', (v) => v.entryType === 'mark');
  looks('PerformanceMeasure', (v) => v.entryType === 'measure');
  looks('PerformanceResourceTiming', (v) => v.entryType === 'resource');
  looks('PerformanceNavigation', (v) => v === w.performance.navigation);
  looks('PerformanceTiming', (v) => v === w.performance.timing);
  looks('PerformanceNavigationTiming', (v) => v.entryType === 'navigation');
  // Feature tests look for this one on its prototype.
  ['intersectionRatio', 'isIntersecting', 'target', 'time', 'boundingClientRect', 'intersectionRect', 'rootBounds']
    .forEach((name) => {
      const at = proto('IntersectionObserverEntry');
      if (at !== Object.prototype) Object.defineProperty(at, name, { get() { return undefined; }, configurable: true });
    });

  class BarProp { get visible() { return true; } }
  ['locationbar', 'menubar', 'personalbar', 'scrollbars', 'statusbar', 'toolbar'].forEach((name) => {
    if (!(name in w)) Object.defineProperty(w, name, { value: new BarProp(), configurable: true, writable: true });
  });
  missing({ BarProp, moveBy() {}, resizeBy() {} });

  // ---- geometry ----
  const static_ = (type, name, value) => { if (type && !(name in type)) Object.defineProperty(type, name, { value, configurable: true, writable: true }); };
  static_(w.DOMPoint, 'fromPoint', (p) => new w.DOMPoint(p.x, p.y, p.z, p.w));
  static_(w.DOMRect, 'fromRect', (r) => new w.DOMRect(r.x, r.y, r.width, r.height));
  static_(w.DOMRectReadOnly, 'fromRect', (r) => new w.DOMRectReadOnly(r.x, r.y, r.width, r.height));
  class DOMQuad {
    constructor(p1, p2, p3, p4) {
      [p1, p2, p3, p4].forEach((p, i) => { this['p' + (i + 1)] = w.DOMPoint.fromPoint(p || {}); });
    }
    static fromRect(r) {
      const { x = 0, y = 0, width = 0, height = 0 } = r || {};
      return new DOMQuad({ x, y }, { x: x + width, y }, { x: x + width, y: y + height }, { x, y: y + height });
    }
    static fromQuad(q) { return new DOMQuad(q.p1, q.p2, q.p3, q.p4); }
    getBounds() {
      const all = [this.p1, this.p2, this.p3, this.p4];
      const xs = all.map((p) => p.x), ys = all.map((p) => p.y);
      const x = Math.min(...xs), y = Math.min(...ys);
      return new w.DOMRect(x, y, Math.max(...xs) - x, Math.max(...ys) - y);
    }
    toJSON() { return { p1: this.p1, p2: this.p2, p3: this.p3, p4: this.p4 }; }
  }
  class StaticRange {
    constructor(init) {
      const { startContainer, startOffset, endContainer, endOffset } = init;
      if (!(startContainer instanceof w.Node && endContainer instanceof w.Node)) throw new TypeError('expected nodes');
      Object.assign(this, { startContainer, startOffset, endContainer, endOffset });
    }
    get collapsed() { return this.startContainer === this.endContainer && this.startOffset === this.endOffset; }
  }
  class Touch {
    constructor(init) {
      Object.assign(this, { identifier: 0, target: null, clientX: 0, clientY: 0, screenX: 0, screenY: 0, pageX: 0,
        pageY: 0, radiusX: 0, radiusY: 0, rotationAngle: 0, force: 0 }, init);
    }
  }
  class TouchList extends Array { item(i) { return this[i] || null; } }
  class GamepadEvent extends w.Event {
    constructor(type, init) { super(type, init); this.gamepad = (init && init.gamepad) || null; }
  }
  class SecurityPolicyViolationEvent extends w.Event {
    constructor(type, init) {
      super(type, init);
      Object.assign(this, { blockedURI: '', documentURI: '', effectiveDirective: '', violatedDirective: '',
        originalPolicy: '', disposition: 'enforce', statusCode: 0 }, init);
    }
  }
  missing({ DOMQuad, StaticRange, Touch, TouchList, GamepadEvent, SecurityPolicyViolationEvent });

  // ---- scheduler ----
  const RANK = { 'user-blocking': 0, 'user-visible': 1, background: 2 };
  const tasks = [[], [], []];
  let waking = false;
  function wake() {
    if (waking) return;
    waking = true;
    later(() => {
      waking = false;
      const list = tasks.find((t) => t.length);
      if (!list) return;
      const task = list.shift();
      if (tasks.some((t) => t.length)) wake();
      task();
    });
  }
  class TaskController extends w.AbortController {
    constructor(init) { super(); this.signal.priority = (init && init.priority) || 'user-visible'; }
    setPriority(priority) {
      if (!(priority in RANK)) throw new TypeError('no such priority');
      const previousPriority = this.signal.priority;
      this.signal.priority = priority;
      const event = new w.Event('prioritychange');
      event.previousPriority = previousPriority;
      dispatch(this.signal, event, true);
    }
  }
  class Scheduler {
    postTask(f, options) {
      const { signal, priority, delay } = options || {};
      return new Promise((resolve, reject) => {
        const run = () => {
          if (signal && signal.aborted) return;
          try { resolve(f()); } catch (error) { reject(error); }
        };
        if (signal) {
          if (signal.aborted) { reject(signal.reason); return; }
          signal.addEventListener('abort', () => reject(signal.reason), { once: true });
        }
        const rank = RANK[priority || (signal && signal.priority) || 'user-visible'];
        if (rank === undefined) throw new TypeError('no such priority');
        const queue = () => { tasks[rank].push(run); wake(); };
        if (delay > 0) later(queue, delay); else queue();
      });
    }
    yield() { return new Promise((resolve) => { tasks[0].push(resolve); wake(); }); }
  }
  missing({ Scheduler, TaskController });
  if (!('scheduler' in w)) publish('scheduler', new Scheduler());

  // ---- cookieStore ----
  const pairs = () => w.document.cookie.split('; ').filter(Boolean).map((text) => {
    const at = text.indexOf('=');
    return { name: at < 0 ? '' : text.slice(0, at), value: text.slice(at + 1) };
  });
  const wanted = (query) => (typeof query === 'object' && query ? query.name : query);
  class CookieStore extends w.EventTarget {
    async get(query) { const name = wanted(query); return pairs().find((c) => c.name === name) || null; }
    async getAll(query) {
      const name = wanted(query);
      return pairs().filter((c) => name === undefined || c.name === name);
    }
    async set(name, value) {
      const c = typeof name === 'object' ? name : { name, value };
      let text = `${c.name}=${c.value}; path=${c.path || '/'}; samesite=${c.sameSite || 'strict'}`;
      if (c.expires) text += '; expires=' + new Date(+c.expires).toUTCString();
      if (c.domain) text += '; domain=' + c.domain;
      if (w.isSecureContext) text += '; secure';
      w.document.cookie = text;
    }
    async delete(query) {
      const c = typeof query === 'object' ? query : { name: query };
      w.document.cookie = `${c.name}=; path=${c.path || '/'}; expires=Thu, 01 Jan 1970 00:00:00 GMT` +
        (c.domain ? '; domain=' + c.domain : '');
    }
  }
  missing({ CookieStore });
  if (!('cookieStore' in w)) publish('cookieStore', new CookieStore());

  // ---- URLPattern ----
  const PARTS = ['protocol', 'username', 'password', 'hostname', 'port', 'pathname', 'search', 'hash'];
  function compile(pattern, part) {
    const stop = part === 'hostname' ? '[^.]' : part === 'pathname' ? '[^/]' : '.';
    const names = [];
    let source = '', i = 0, unnamed = 0;
    const quote = (text) => text.replace(/[\\^$.*+?()[\]{}|/]/g, '\\$&');
    function token(end) {
      let out = '';
      while (i < pattern.length && pattern[i] !== end) {
        const c = pattern[i];
        if (c === '\\') { out += quote(pattern[i + 1] || ''); i += 2; continue; }
        if (c === '{') {
          i += 1;
          const inner = token('}');
          i += 1;
          const mod = /[?*+]/.test(pattern[i] || '') ? pattern[i++] : '';
          out += `(?:${inner})${mod}`;
          continue;
        }
        let name = null, body = null;
        if (c === ':' && /[\p{ID_Start}$_]/u.test(pattern[i + 1] || '')) {
          name = /^[\p{ID_Continue}$]+/u.exec(pattern.slice(i + 1))[0];
          i += 1 + name.length;
          body = `${stop}+?`;
        } else if (c === '*') {
          i += 1;
          body = '.*';
        }
        if (pattern[i] === '(' && (name !== null || c === '(')) {
          let depth = 0;
          const start = i + 1;
          for (; i < pattern.length; i += 1) {
            if (pattern[i] === '\\') i += 1;
            else if (pattern[i] === '(') depth += 1;
            else if (pattern[i] === ')') { depth -= 1; if (!depth) break; }
          }
          body = pattern.slice(start, i);
          i += 1;
        }
        if (body === null) { out += quote(c); i += 1; continue; }
        names.push(name === null ? String(unnamed++) : name);
        const mod = /[?*+]/.test(pattern[i] || '') && c !== '*' ? pattern[i++] : '';
        // An optional segment takes its slash with it.
        const slash = mod && part === 'pathname' && out.endsWith('\\/');
        if (slash) out = out.slice(0, -2);
        const lead = slash ? '\\/' : '';
        out += mod === '?' ? `(?:${lead}(${body}))?`
          : mod ? `(?:${lead}((?:${body})(?:${lead}(?:${body}))*))${mod === '*' ? '?' : ''}` : `(${body})`;
      }
      return out;
    }
    source = token();
    return { names, regex: new RegExp(`^${source}$`, 'u') };
  }
  class URLPattern {
    constructor(input, base) {
      let init = input === undefined ? {} : input;
      if (typeof init === 'string') {
        const m = /^(?:([^:/?#{(*]*(?:\*|\{[^}]*\})?[^:/?#]*):(?=\/\/|[^/]))?(?:\/\/([^/?#]*))?([^?#]*)(?:\?([^#]*))?(?:#(.*))?$/.exec(init);
        const [, protocol, host, pathname, search, hash] = m;
        init = {};
        if (protocol !== undefined) init.protocol = protocol;
        if (host !== undefined) {
          const at = /^(.*?)(?::(\d+|\*))?$/.exec(host);
          init.hostname = at[1];
          init.port = at[2] || '';
        }
        if (pathname) init.pathname = pathname;
        if (search !== undefined) init.search = search;
        if (hash !== undefined) init.hash = hash;
        if (typeof base === 'string') init.baseURL = base;
        else if (protocol === undefined) throw new TypeError('a relative pattern needs a base URL');
      }
      if (init.baseURL !== undefined) {
        const u = new URL(init.baseURL), given = {};
        const plain = { protocol: u.protocol.slice(0, -1), hostname: u.hostname, port: u.port, pathname: u.pathname };
        for (const part of ['protocol', 'hostname', 'port', 'pathname']) {
          if (init[part] !== undefined) break;
          given[part] = plain[part].replace(/[:*?+(){}\\]/g, '\\$&');
        }
        init = Object.assign(given, init);
        if (init.pathname && !/^[/*:({]/.test(init.pathname)) {
          init.pathname = u.pathname.replace(/[^/]*$/, '') + init.pathname;
        }
      }
      this.$parts = {};
      for (const part of PARTS) {
        const text = init[part] === undefined ? '*' : String(init[part]).replace(part === 'search' ? /^\?/ : part === 'hash' ? /^#/ : /(?!)/, '');
        Object.defineProperty(this, part, { value: text, enumerable: true });
        this.$parts[part] = compile(text, part);
      }
    }
    get hasRegExpGroups() { return PARTS.some((p) => /(^|[^\\])\(/.test(this[p])); }
    exec(input, base) {
      let values;
      if (typeof input === 'object' && input) {
        const u = input.baseURL ? new URL(input.baseURL) : null;
        values = Object.fromEntries(PARTS.map((p) => [p, input[p] !== undefined ? String(input[p]) : u ? u[p] : '']));
      } else {
        if (!URL.canParse(input, base)) return null;
        const u = new URL(input, base);
        values = Object.fromEntries(PARTS.map((p) => [p, u[p]]));
      }
      values.protocol = values.protocol.replace(/:$/, '');
      values.search = values.search.replace(/^\?/, '');
      values.hash = values.hash.replace(/^#/, '');
      const result = { inputs: base === undefined ? [input] : [input, base] };
      for (const part of PARTS) {
        const { names, regex } = this.$parts[part], m = regex.exec(values[part]);
        if (!m) return null;
        result[part] = { input: values[part], groups: Object.fromEntries(names.map((n, i) => [n, m[i + 1]])) };
      }
      return result;
    }
    test(input, base) { return this.exec(input, base) !== null; }
  }
  missing({ URLPattern });

  // ---- navigator ----
  const nav = w.navigator;
  class NetworkInformation extends w.EventTarget {
    get effectiveType() { return '4g'; }
    get downlink() { return 10; }
    get rtt() { return 50; }
    get saveData() { return false; }
  }
  class UserActivation {
    get hasBeenActive() { return true; }
    get isActive() { return true; }
  }
  const connection = new NetworkInformation(), userActivation = new UserActivation();
  add(nav, {
    get connection() { return connection; },
    get userActivation() { return userActivation; },
    getGamepads() { return [null, null, null, null]; },
  });
  // `get()` answers null as when the person has no saved credential.
  class CredentialsContainer {
    async get() { return null; }
    async store(credential) { return credential; }
    async create() { throw domError('NotSupportedError', 'no authenticator'); }
    async preventSilentAccess() {}
  }
  add(nav, { credentials: new CredentialsContainer() });
  missing({ NetworkInformation, UserActivation, CredentialsContainer });

  // ---- document, elements and selection ----
  add(proto('Document'), {
    get applets() { return this.getElementsByName('\u0000none'); },
    get plugins() { return this.embeds; },
    get rootElement() { const root = this.documentElement; return root && root.localName === 'svg' ? root : null; },
    onvisibilitychange: null,
  });
  add(proto('Element'), {
    scrollIntoViewIfNeeded(center) {
      const r = this.getBoundingClientRect();
      if (r.top < 0 || r.left < 0 || r.bottom > w.innerHeight || r.right > w.innerWidth) {
        this.scrollIntoView({ block: center === false ? 'nearest' : 'center', inline: 'nearest' });
      }
    },
  });
  const segments = (text, how) => Array.from(new Intl.Segmenter(undefined, { granularity: how }).segment(text));
  add(proto('Selection'), {
    setPosition(node, offset) { this.collapse(node, offset); },
    // shortcut: moves inside one text node and by document edges; lines need the layout.
    modify(alter, direction, granularity) {
      const node = this.focusNode;
      if (!node) return;
      const forward = direction === 'forward' || direction === 'right';
      const text = node.nodeType === 3 ? node.data : '';
      let at = this.focusOffset;
      if (granularity === 'character' || granularity === 'word') {
        const all = segments(text, granularity === 'word' ? 'word' : 'grapheme');
        if (forward) {
          const next = all.find((s) => s.index + s.segment.length > at && (granularity !== 'word' || s.isWordLike));
          at = next ? next.index + next.segment.length : text.length;
        } else {
          const before = all.filter((s) => s.index < at && (granularity !== 'word' || s.isWordLike)).pop();
          at = before ? before.index : 0;
        }
      } else {
        at = forward ? (node.nodeType === 3 ? text.length : node.childNodes.length) : 0;
      }
      if (alter === 'extend') this.extend(node, at); else this.collapse(node, at);
    },
  });
  const units = 'number percent em rem ex ch vw vh vmin vmax cm mm in pt pc px Q deg grad rad turn s ms Hz kHz dpi dpcm dppx fr';
  class CSSUnitValue {
    constructor(value, unit) { this.value = Number(value); this.unit = String(unit); }
    toString() { return this.value + (this.unit === 'number' ? '' : this.unit === 'percent' ? '%' : this.unit); }
  }
  if (w.CSS) {
    units.split(' ').forEach((unit) => add(w.CSS, { [unit]: (value) => new CSSUnitValue(value, unit) }));
    missing({ CSSUnitValue });
  }

  // WebGL is built when something first asks for its names.
  ['WebGLRenderingContext'].forEach((name) => {
    if (name in w) return;
    Object.defineProperty(w, name, {
      configurable: true,
      get() {
        const context = w.document.createElement('canvas').getContext('webgl');
        const type = context ? context.constructor : undefined;
        Object.defineProperty(w, name, { value: type, writable: true, configurable: true });
        return type;
      },
      set(value) { Object.defineProperty(w, name, { value, writable: true, configurable: true }); },
    });
  });
})(window);
