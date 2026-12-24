// XPath 1.0 over the DOM, for document.evaluate; read on first use.
// shortcut: no namespace prefixes, variables, id() or namespace axis.
(function (w) {
  'use strict';
  const fail = (what) => { throw new w.DOMException(what, 'SyntaxError'); };
  const TOKENS = /\s*(\/\/|\/|\.\.|::|!=|<=|>=|[()\[\]@,|+\-=<>*.]|'[^']*'|"[^"]*"|\d+(?:\.\d*)?|\.\d+|[^\s\/()\[\]@,|+=<>*'"!:]+(?::[^\s\/()\[\]@,|+=<>*'"!:]+)?)/y;
  const isNodes = Array.isArray;
  const text = (n) => (n.nodeType === 9 ? n.documentElement : n).textContent;
  const str = (v) => (isNodes(v) ? (v.length ? text(v[0]) : '') : String(v));
  const num = (v) => {
    if (typeof v === 'boolean') return +v;
    if (typeof v === 'number') return v;
    const s = str(v).trim();
    return /^-?(\d+(\.\d*)?|\.\d+)$/.test(s) ? +s : NaN;
  };
  const bool = (v) => (isNodes(v) || typeof v === 'string' ? v.length > 0 : !!v);
  const order = (nodes) => [...new Set(nodes)].sort((a, b) => {
    const x = a.ownerElement || a, y = b.ownerElement || b;
    if (x === y) return (a === x ? 0 : 1) - (b === y ? 0 : 1);
    return x.compareDocumentPosition(y) & 4 ? -1 : 1;
  });
  function compare(op, a, b) {
    const test = { '=': (x, y) => x === y, '!=': (x, y) => x !== y, '<': (x, y) => x < y, '<=': (x, y) => x <= y,
      '>': (x, y) => x > y, '>=': (x, y) => x >= y }[op];
    const equality = op === '=' || op === '!=';
    const pair = (x, y) => {
      if (!equality) return test(num(x), num(y));
      if (typeof x === 'boolean' || typeof y === 'boolean') return test(bool(x), bool(y));
      if (typeof x === 'number' || typeof y === 'number') return test(num(x), num(y));
      return test(str(x), str(y));
    };
    const each = (v, other) => (isNodes(v) && typeof other !== 'boolean' ? v.map(text) : [v]);
    return each(a, b).some((x) => each(b, a).some((y) => pair(x, y)));
  }
  const walk = (n, out) => { for (let c = n.firstChild; c; c = c.nextSibling) { out.push(c); walk(c, out); } return out; };
  const along = (n, next) => { const out = []; for (let c = next(n); c; c = next(c)) out.push(c); return out; };
  const up = (n) => n.ownerElement || n.parentNode;
  // Reverse axes list the nearest node first, as positions count them.
  const AXES = {
    child: (n) => [...n.childNodes],
    descendant: (n) => walk(n, []),
    'descendant-or-self': (n) => walk(n, [n]),
    self: (n) => [n],
    parent: (n) => (up(n) ? [up(n)] : []),
    ancestor: (n) => along(n, up),
    'ancestor-or-self': (n) => [n, ...along(n, up)],
    attribute: (n) => (n.attributes ? [...n.attributes] : []),
    'following-sibling': (n) => along(n, (c) => c.nextSibling),
    'preceding-sibling': (n) => along(n, (c) => c.previousSibling),
    following: (n) => [n, ...along(n, up)].flatMap((a) => along(a, (c) => c.nextSibling).flatMap((s) => walk(s, [s]))),
    preceding: (n) => [n, ...along(n, up)].flatMap((a) => along(a, (c) => c.previousSibling).flatMap((s) => walk(s, [s]).reverse()))
  };
  const name = (n) => (n.nodeType === 1 || n.nodeType === 2 ? n.nodeName.toLowerCase() : n.nodeType === 7 ? n.target : '');
  const FUNCTIONS = {
    last: (c) => c.size, position: (c) => c.at, count: (c, a) => a.length,
    name: (c, a) => name(a ? a[0] || {} : c.node), 'local-name': (c, a) => name(a ? a[0] || {} : c.node),
    'namespace-uri': (c, a) => (a ? a[0] || {} : c.node).namespaceURI || '',
    string: (c, a) => str(a === undefined ? [c.node] : a),
    concat: (c, ...all) => all.map(str).join(''),
    'starts-with': (c, a, b) => str(a).startsWith(str(b)),
    contains: (c, a, b) => str(a).includes(str(b)),
    'substring-before': (c, a, b) => { const s = str(a), i = s.indexOf(str(b)); return i < 0 ? '' : s.slice(0, i); },
    'substring-after': (c, a, b) => { const s = str(a), t = str(b), i = s.indexOf(t); return i < 0 ? '' : s.slice(i + t.length); },
    substring: (c, a, b, d) => {
      const from = Math.round(num(b)), to = d === undefined ? Infinity : from + Math.round(num(d));
      return [...str(a)].filter((_, i) => i + 1 >= from && i + 1 < to).join('');
    },
    'string-length': (c, a) => [...str(a === undefined ? [c.node] : a)].length,
    'normalize-space': (c, a) => str(a === undefined ? [c.node] : a).replace(/[ \t\r\n]+/g, ' ').replace(/^ | $/g, ''),
    translate: (c, a, b, d) => { const f = [...str(b)], t = [...str(d)]; return [...str(a)].map((x) => (f.includes(x) ? t[f.indexOf(x)] || '' : x)).join(''); },
    boolean: (c, a) => bool(a), not: (c, a) => !bool(a), true: () => true, false: () => false,
    lang: (c, a) => { const at = c.node.closest ? c.node.closest('[lang]') : null; return !!at && at.lang.toLowerCase().startsWith(str(a).toLowerCase()); },
    number: (c, a) => num(a === undefined ? [c.node] : a),
    sum: (c, a) => a.reduce((s, n) => s + num(text(n)), 0),
    floor: (c, a) => Math.floor(num(a)), ceiling: (c, a) => Math.ceil(num(a)), round: (c, a) => Math.round(num(a))
  };

  // The expression as a function of the context { node, at, size }.
  function parse(source) {
    if (source.length > 10000) fail('the expression is too long');
    const tokens = [];
    TOKENS.lastIndex = 0;
    for (let end = 0; end < source.trimEnd().length; end = TOKENS.lastIndex) {
      const found = TOKENS.exec(source);
      if (!found) fail('unexpected text in ' + source);
      tokens.push(found[1]);
    }
    let i = 0, depth = 0;
    const peek = (by) => tokens[i + (by || 0)];
    const eat = (t) => (tokens[i] === t ? (i++, true) : false);
    const need = (t) => { if (!eat(t)) fail('expected ' + t + ' in ' + source); };
    const LEVELS = [['or'], ['and'], ['=', '!='], ['<', '<=', '>', '>='], ['+', '-'], ['*', 'div', 'mod']];
    function expr() {
      if (++depth > 100) fail('the expression is too deep');
      const out = binary(0);
      depth--;
      return out;
    }
    function binary(level) {
      if (level === LEVELS.length) return unary();
      let left = binary(level + 1);
      while (LEVELS[level].includes(peek())) {
        const op = tokens[i++], a = left, b = binary(level + 1);
        left = op === 'or' ? (c) => bool(a(c)) || bool(b(c)) : op === 'and' ? (c) => bool(a(c)) && bool(b(c)) :
          level === 2 || level === 3 ? (c) => compare(op, a(c), b(c)) :
          op === '+' ? (c) => num(a(c)) + num(b(c)) : op === '-' ? (c) => num(a(c)) - num(b(c)) :
          op === '*' ? (c) => num(a(c)) * num(b(c)) : op === 'div' ? (c) => num(a(c)) / num(b(c)) : (c) => num(a(c)) % num(b(c));
      }
      return left;
    }
    function unary() {
      if (eat('-')) { const a = unary(); return (c) => -num(a(c)); }
      let left = path();
      while (eat('|')) { const a = left, b = path(); left = (c) => order([...a(c), ...b(c)]); }
      return left;
    }
    function filters() {
      const out = [];
      while (eat('[')) { out.push(expr()); need(']'); }
      return out;
    }
    const filtered = (nodes, predicates) => predicates.reduce((list, p) => list.filter((node, at) => {
      const v = p({ node, at: at + 1, size: list.length });
      return typeof v === 'number' ? v === at + 1 : bool(v);
    }), nodes);
    function primary() {
      const t = peek();
      if (t === '(') { i++; const e = expr(); need(')'); return e; }
      if (t[0] === '"' || t[0] === "'") { i++; const s = t.slice(1, -1); return () => s; }
      if (/^\.?\d/.test(t)) { i++; return () => +t; }
      if (peek(1) === '(' && !['text', 'node', 'comment', 'processing-instruction'].includes(t) && /^[a-z]/i.test(t)) {
        if (!Object.prototype.hasOwnProperty.call(FUNCTIONS, t)) fail('no function ' + t);
        i += 2;
        const args = [];
        if (!eat(')')) { do args.push(expr()); while (eat(',')); need(')'); }
        return (c) => FUNCTIONS[t](c, ...args.map((a) => a(c)));
      }
      return null;
    }
    function step() {
      if (eat('.')) return { axis: 'self', test: () => true, predicates: filters() };
      if (eat('..')) return { axis: 'parent', test: () => true, predicates: filters() };
      let axis = 'child';
      if (eat('@')) axis = 'attribute';
      else if (peek(1) === '::') { axis = tokens[i]; i += 2; if (!AXES[axis]) fail('no axis ' + axis); }
      const t = tokens[i++];
      if (t === undefined) fail('a step is missing in ' + source);
      let test;
      const kind = axis === 'attribute' ? 2 : 1;
      if (t === '*') test = (n) => n.nodeType === kind;
      else if (peek() === '(') {
        i++;
        if (peek() !== ')') i++;
        need(')');
        const type = { text: 3, comment: 8, 'processing-instruction': 7, node: 0 }[t];
        if (type === undefined) fail('no node test ' + t);
        test = (n) => !type || n.nodeType === type;
      } else {
        if (!/^[^\d.\-]/.test(t)) fail('unexpected ' + t);
        const wanted = t.toLowerCase();
        test = (n) => n.nodeType === kind && name(n) === wanted;
      }
      return { axis, test, predicates: filters() };
    }
    function path() {
      let start = null, steps = [];
      const deep = () => steps.push({ axis: 'descendant-or-self', test: () => true, predicates: [] });
      const first = peek() === undefined ? fail('the expression ends early') : primary();
      if (first) {
        const predicates = filters();
        start = predicates.length ? (c) => filtered(first(c), predicates) : first;
        if (peek() !== '/' && peek() !== '//') return start;
        if (tokens[i++] === '//') deep();
        steps.push(step());
      } else if (peek() === '/' || peek() === '//') {
        const all = tokens[i++] === '//';
        start = (c) => [c.node.nodeType === 9 ? c.node : c.node.ownerDocument];
        if (all) deep();
        if (all || (peek() !== undefined && /^([.@*]|[^\s()\[\],|+\-=<>!'"\d])/.test(peek()))) steps.push(step());
      } else steps.push(step());
      while (peek() === '/' || peek() === '//') {
        if (tokens[i++] === '//') deep();
        steps.push(step());
      }
      return (c) => steps.reduce((nodes, s) => {
        if (!isNodes(nodes)) fail('a path steps from what is not a set of nodes');
        const out = [];
        for (const n of nodes) for (const found of filtered(AXES[s.axis](n).filter(s.test), s.predicates)) out.push(found);
        return order(out);
      }, start ? start(c) : [c.node]);
    }
    const whole = expr();
    if (i < tokens.length) fail('unexpected ' + tokens[i] + ' in ' + source);
    return whole;
  }

  class Result {
    constructor(value, type) {
      if (!type) type = typeof value === 'number' ? 1 : typeof value === 'string' ? 2 : typeof value === 'boolean' ? 3 : 4;
      this.resultType = type;
      if (type >= 4 && !isNodes(value)) throw new TypeError('the result is not a set of nodes');
      this._value = type === 1 ? num(value) : type === 2 ? str(value) : type === 3 ? bool(value) : value;
      this._at = 0;
    }
    _get(low, high) {
      if (this.resultType < low || this.resultType > high) throw new TypeError('the result is of another type');
      return this._value;
    }
    get numberValue() { return this._get(1, 1); }
    get stringValue() { return this._get(2, 2); }
    get booleanValue() { return this._get(3, 3); }
    get singleNodeValue() { return this._get(8, 9)[0] || null; }
    get snapshotLength() { return this._get(6, 7).length; }
    get invalidIteratorState() { return false; }
    snapshotItem(i) { return this._get(6, 7)[i] || null; }
    iterateNext() { return this._get(4, 5)[this._at++] || null; }
  }
  Object.assign(Result, w.XPathResult);
  Object.assign(Result.prototype, w.XPathResult);
  w.XPathResult = Result;
  function compile(expression) {
    const run = parse(String(expression));
    return { evaluate: (context, type) => new Result(run({ node: context, at: 1, size: 1 }), type) };
  }
  return { compile, evaluate: (expression, context, type) => compile(expression).evaluate(context, type) };
})
