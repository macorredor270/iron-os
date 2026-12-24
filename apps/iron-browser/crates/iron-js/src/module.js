// The module linker: loads a graph, resolves every name as the specification
// does, links the factories `compile_module` makes and evaluates them.
(function (compile, load, define) {
  'use strict';
  const Promise_ = Promise, Proxy_ = Proxy, Map_ = Map, TypeError_ = TypeError;
  const SyntaxError_ = SyntaxError, parse = JSON.parse, is = Object.is;
  const create = Object.create, property = Object.defineProperty, keys = Object.keys;
  const describe = Reflect.getOwnPropertyDescriptor, reflect = Reflect.defineProperty;
  const prevent = Object.preventExtensions, toStringTag = Symbol.toStringTag;
  const records = new Map_();

  function record(key, source) {
    let m = records.get(key);
    if (m) return m;
    m = { key, deps: null, state: 0, done: null, root: null, ns: null,
      getters: create(null), env: [], factory: null, requests: [], imports: [],
      indirect: [], stars: [], local: [], tla: false, async: false };
    if (key.endsWith('\0json')) {
      const value = parse(source);
      m.local = ['default'];
      m.getters.default = () => value;
      m.state = 2;
      m.root = m;
      m.done = Promise_.resolve();
      m.deps = [];
    } else {
      const info = compile(source);
      m.factory = info[0];
      m.requests = info[1];
      m.tla = info[2];
      m.imports = info[3];
      m.indirect = info[4];
      m.stars = info[5];
      m.local = info[6];
    }
    records.set(key, m);
    return m;
  }

  // Every module `top` reaches, loaded.
  function graph(top) {
    const all = [top];
    for (let n = 0; n < all.length; n++) {
      const m = all[n];
      if (m.deps === null) {
        const deps = [];
        for (const specifier of m.requests) {
          const found = load(specifier, m.key);
          deps.push(record(found[0], found[1]));
        }
        m.deps = deps;
      }
      for (const d of m.deps) if (!all.includes(d)) all.push(d);
    }
    return all;
  }

  // ResolveExport: [module, local name or '*'], null or 'ambiguous'.
  function resolve(m, name, seen) {
    for (const [other, wanted] of seen) if (other === m && wanted === name) return null;
    seen.push([m, name]);
    if (m.local.includes(name)) return [m, name];
    for (const [exported, request, imported] of m.indirect) {
      if (exported !== name) continue;
      if (imported === null) return [m.deps[request], '*'];
      return resolve(m.deps[request], imported, seen);
    }
    if (name === 'default') return null;
    let star = null;
    for (const request of m.stars) {
      const found = resolve(m.deps[request], name, seen);
      if (found === 'ambiguous') return found;
      if (found === null) continue;
      if (star === null) star = found;
      else if (star[0] !== found[0] || star[1] !== found[1]) return 'ambiguous';
    }
    return star;
  }

  function names(m, seen, out) {
    if (seen.includes(m)) return out;
    seen.push(m);
    const add = (n) => { if (!out.includes(n)) out.push(n) };
    m.local.forEach(add);
    for (const [exported] of m.indirect) add(exported);
    for (const request of m.stars) {
      for (const n of names(m.deps[request], seen, [])) if (n !== 'default') add(n);
    }
    return out;
  }

  function getter([m, name]) {
    return name === '*' ? () => namespace(m) : () => m.getters[name]();
  }

  function namespace(m) {
    if (m.ns) return m.ns;
    const target = create(null), get = create(null);
    for (const name of names(m, [], []).sort()) {
      const found = resolve(m, name, []);
      if (found === null || found === 'ambiguous') continue;
      get[name] = getter(found);
      property(target, name, { value: undefined, writable: true, enumerable: true });
    }
    property(target, toStringTag, { value: 'Module' });
    prevent(target);
    const current = (t, k) => typeof k === 'symbol' || !(k in get) ? describe(t, k)
      : { value: get[k](), writable: true, enumerable: true, configurable: false };
    const handler = {
      __proto__: null,
      get(t, k) { return typeof k === 'symbol' ? t[k] : k in get ? get[k]() : undefined },
      getOwnPropertyDescriptor: current,
      set() { return false },
      defineProperty(t, k, d) {
        if (typeof k === 'symbol') return reflect(t, k, d);
        const now = current(t, k);
        if (!now || d.configurable === true || d.enumerable === false ||
            d.writable === false || 'get' in d || 'set' in d) return false;
        return !('value' in d) || is(d.value, now.value);
      },
      setPrototypeOf(t, p) { return p === null },
    };
    m.ns = new Proxy_(target, handler);
    return m.ns;
  }

  // Every imported name must exist before anything runs.
  function check(all) {
    const must = (m, request, name) => {
      const found = resolve(m.deps[request], name, []);
      if (found === null || found === 'ambiguous') {
        throw new SyntaxError_((found ? 'ambiguous' : 'missing') + ' export `' + name +
          '` in `' + m.requests[request] + '`');
      }
      return found;
    };
    for (const m of all) {
      if (m.state !== 0) continue;
      for (const [, request, imported] of m.indirect) {
        if (imported !== null) must(m, request, imported);
      }
      for (const [request, imported] of m.imports) {
        const found = must(m, request, imported);
        const env = m.env[request] || (m.env[request] = create(null));
        property(env, imported, { get: getter(found), configurable: true });
      }
    }
  }

  // Links the graph under `top` and schedules its evaluation, as the spec does
  // (Tarjan's strongly connected components): a module waits for what it
  // imports, except along the edge that closes a cycle, and an importer from
  // outside a cycle waits for the whole of it.
  function evaluate(top) {
    check(graph(top));
    let index = 0, previous = null;
    const stack = [];
    function visit(m) {
      if (m.state) return m;
      m.state = 1;
      m.index = m.low = index++;
      m.async = m.tla;
      stack.push(m);
      const waits = [];
      for (const dep of m.deps) {
        const d = visit(dep);
        if (d.state === 1) {
          if (d.low < m.low) m.low = d.low;
          if (d.done) waits.push(d.done);
        } else {
          waits.push(d.root.done);
        }
        if (d.async) m.async = true;
      }
      let open, fail;
      const gate = new Promise_((yes, no) => { open = yes; fail = no });
      const meta = create(null);
      const factory = m.factory;
      m.done = factory(
        (name, get) => { if (m.local.includes(name)) m.getters[name] = get },
        (specifier, whole) => {
          if (specifier === undefined) return gate;
          const request = m.requests.indexOf(specifier);
          if (whole) return namespace(m.deps[request]);
          return m.env[request] || (m.env[request] = create(null));
        },
        () => {},
        meta,
        (specifier, options, source) => dynamic(m.key, specifier, options, source),
        [],
      );
      if (previous) waits.push(previous);
      if (!m.async) previous = m.done;
      Promise_.all(waits).then(open, fail);
      if (m.low === m.index) {
        let member;
        do {
          member = stack.pop();
          member.state = 2;
          member.root = m;
        } while (member !== m);
      }
      return m;
    }
    let root;
    try {
      root = visit(top).root;
    } catch (error) {
      for (const m of stack) m.state = 0;
      throw error;
    }
    return root.done;
  }

  function attributes(specifier, options) {
    if (options === undefined) return specifier;
    const object = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
    if (!object(options)) throw new TypeError_('import options must be an object');
    const list = options.with;
    if (list === undefined) return specifier;
    if (!object(list)) throw new TypeError_('`with` must be an object');
    let json = false;
    const entries = keys(list).map((k) => [k, list[k]]);
    for (const [k, v] of entries) {
      if (typeof v !== 'string') throw new TypeError_('import attribute must be a string');
      if (k !== 'type' || v !== 'json') throw new TypeError_('unsupported import attribute');
      json = true;
    }
    return json ? specifier + '\0json' : specifier;
  }

  function dynamic(referrer, specifier, options, source) {
    return new Promise_((done, fail) => {
      const wanted = attributes(`${specifier}`, options);
      // A JavaScript module has no source phase.
      if (source) throw new SyntaxError_('no source phase for this module');
      Promise_.resolve().then(() => {
        const found = load(wanted, referrer);
        const m = record(found[0], found[1]);
        return evaluate(m).then(() => done(namespace(m)), fail);
      }).then(undefined, fail);
    });
  }

  define((specifier, options, source) => dynamic('', specifier, options, source));
  return (key, source) => evaluate(record(key, source));
})
