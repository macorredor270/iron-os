// The module linker: loads a graph, resolves every name as the specification
// does, links the factories `compile_module` makes and evaluates them (including
// `import defer` synchronous evaluation and top-level await).
(function (compile, load, define) {
  'use strict';
  const Promise_ = Promise, Proxy_ = Proxy, Map_ = Map, TypeError_ = TypeError;
  const SyntaxError_ = SyntaxError, parse = JSON.parse, is = Object.is;
  const create = Object.create, property = Object.defineProperty, keys = Object.keys;
  const describe = Reflect.getOwnPropertyDescriptor, reflect = Reflect.defineProperty;
  const ownKeysOf = Reflect.ownKeys;
  const prevent = Object.preventExtensions, toStringTag = Symbol.toStringTag;
  const pThen = Promise_.prototype.then;
  const pResolve = (v) => new Promise_((yes) => yes(v));
  const pReject = (e) => new Promise_((_, no) => no(e));
  const DEFER_NS = '\0defer';
  const records = new Map_();

  function safeAll(list) {
    if (list.length === 0) return pResolve([]);
    return new Promise_((yes, no) => {
      let left = list.length;
      const out = [];
      for (let i = 0; i < list.length; i++) {
        pThen.call(
          list[i],
          (v) => {
            out[i] = v;
            if (--left === 0) yes(out);
          },
          no,
        );
      }
    });
  }

  function record(key, source) {
    let m = records.get(key);
    if (m) return m;
    m = {
      key, deps: null, linked: false, checked: false,
      evalStatus: 0, hasError: false, error: undefined,
      visitState: 0, done: null, root: null, ns: null, deferredNs: null,
      getters: create(null), env: [], factory: null, gen: null,
      gate: null, open: null, fail: null, tlaPromise: null,
      requests: [], eager: [], imports: [], indirect: [], stars: [], local: [],
      tla: false, async: false,
    };
    if (key.endsWith('\0json')) {
      const value = parse(source);
      m.local = ['default'];
      m.getters.default = () => value;
      m.linked = true;
      m.checked = true;
      m.evalStatus = 2;
      m.visitState = 2;
      m.root = m;
      m.done = pResolve();
      m.deps = [];
    } else {
      const info = compile(source, key);
      m.factory = info[0];
      m.requests = info[1];
      m.tla = info[2];
      m.imports = info[3];
      m.indirect = info[4];
      m.stars = info[5];
      m.local = info[6];
      m.eager = info[7];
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

  // ResolveExport: [module, local name or '*' or '*defer'], null or 'ambiguous'.
  function resolve(m, name, seen) {
    for (const [other, wanted] of seen) if (other === m && wanted === name) return null;
    seen.push([m, name]);
    if (m.local.includes(name)) return [m, name];
    for (const [exported, request, imported] of m.indirect) {
      if (exported !== name) continue;
      if (imported === null) return [m.deps[request], '*'];
      if (imported === DEFER_NS) return [m.deps[request], '*defer'];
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
    if (name === '*') return () => namespace(m);
    if (name === '*defer') return () => deferredNamespace(m);
    return () => m.getters[name]();
  }

  function readyForSyncExecution(m, seen) {
    if (seen.includes(m)) return true;
    seen.push(m);
    if (m.evalStatus === 2) return true;
    if (m.evalStatus === 1) return false;
    if (m.tla) return false;
    for (let i = 0; i < m.deps.length; i++) {
      const dep = m.deps[i];
      if (m.eager[i]) {
        if (!readyForSyncExecution(dep, seen)) return false;
      } else {
        const asyncDeps = gatherAsyncDeps(dep, [], []);
        for (const a of asyncDeps) {
          if (a.evalStatus !== 2) return false;
        }
      }
    }
    return true;
  }

  function evaluateModuleSync(m) {
    if (m.evalStatus === 2) {
      if (m.hasError) throw m.error;
      return;
    }
    if (!readyForSyncExecution(m, [])) {
      throw new TypeError_('Cannot synchronously evaluate module');
    }
    const active = [];
    function run(cur) {
      if (cur.evalStatus === 2) {
        if (cur.hasError) throw cur.error;
        return;
      }
      if (cur.evalStatus === 1) return;
      cur.evalStatus = 1;
      cur.visitState = 1;
      active.push(cur);
      for (let i = 0; i < cur.deps.length; i++) {
        if (cur.eager[i]) run(cur.deps[i]);
      }
      cur.gen.next();
      cur.evalStatus = 2;
      cur.visitState = 2;
      cur.root = cur;
      cur.done = pResolve();
    }
    try {
      run(m);
    } catch (err) {
      for (const cur of active) {
        cur.evalStatus = 2;
        cur.visitState = 2;
        cur.hasError = true;
        cur.error = err;
        cur.root = cur;
        cur.done = pReject(err);
      }
      throw err;
    }
  }

  function buildNamespace(m, deferred) {
    const target = create(null), get = create(null);
    for (const name of names(m, [], []).sort()) {
      const found = resolve(m, name, []);
      if (found === null || found === 'ambiguous') continue;
      get[name] = getter(found);
      property(target, name, { value: undefined, writable: true, enumerable: true });
    }
    property(target, toStringTag, { value: deferred ? 'Deferred Module' : 'Module' });
    prevent(target);
    const isSymbolLike = (k) => typeof k === 'symbol' || (deferred && k === 'then');
    const ensure = () => {
      if (deferred) evaluateModuleSync(m);
    };
    const current = (t, k) => {
      if (isSymbolLike(k)) return describe(t, k);
      ensure();
      return !(k in get) ? describe(t, k)
        : { value: get[k](), writable: true, enumerable: true, configurable: false };
    };
    const handler = {
      __proto__: null,
      get(t, k) {
        if (isSymbolLike(k)) return t[k];
        ensure();
        return k in get ? get[k]() : undefined;
      },
      has(t, k) {
        if (isSymbolLike(k)) return k in t;
        ensure();
        return k in get;
      },
      ownKeys(t) {
        ensure();
        return ownKeysOf(t);
      },
      getOwnPropertyDescriptor: current,
      set() { return false },
      defineProperty(t, k, d) {
        if (isSymbolLike(k)) return reflect(t, k, d);
        ensure();
        const now = current(t, k);
        if (!now || d.configurable === true || d.enumerable === false ||
            d.writable === false || 'get' in d || 'set' in d) return false;
        return !('value' in d) || is(d.value, now.value);
      },
      setPrototypeOf(t, p) { return p === null },
    };
    return new Proxy_(target, handler);
  }

  function namespace(m) {
    if (!m.ns) m.ns = buildNamespace(m, false);
    return m.ns;
  }

  function deferredNamespace(m) {
    if (!m.deferredNs) m.deferredNs = buildNamespace(m, true);
    return m.deferredNs;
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
      if (m.checked) continue;
      for (const [, request, imported] of m.indirect) {
        if (imported !== null && imported !== DEFER_NS) must(m, request, imported);
      }
      for (const [request, imported] of m.imports) {
        const found = must(m, request, imported);
        const env = m.env[request] || (m.env[request] = create(null));
        property(env, imported, { get: getter(found), configurable: true });
      }
      m.checked = true;
    }
  }

  function link(m) {
    if (m.linked) return;
    m.linked = true;
    const meta = create(null);
    const exp = (name, get) => { if (m.local.includes(name)) m.getters[name] = get };
    const req = (specifier, whole) => {
      if (specifier === undefined) return m.gate;
      const request = m.requests.indexOf(specifier);
      if (whole === 2) return deferredNamespace(m.deps[request]);
      if (whole) return namespace(m.deps[request]);
      return m.env[request] || (m.env[request] = create(null));
    };
    const dyn = (specifier, options, phase) => dynamic(m.key, specifier, options, phase);
    const factory = m.factory;
    if (!m.tla) {
      const gen = factory(exp, req, () => {}, meta, dyn, []);
      gen.next();
      m.gen = gen;
    } else {
      m.gate = new Promise_((yes, no) => { m.open = yes; m.fail = no });
      m.tlaPromise = factory(exp, req, () => {}, meta, dyn, []);
    }
  }

  function gatherAsyncDeps(m, seen, out) {
    if (seen.includes(m)) return out;
    seen.push(m);
    if (m.evalStatus === 2) return out;
    if (m.tla) {
      if (!out.includes(m)) out.push(m);
      return out;
    }
    for (let i = 0; i < m.deps.length; i++) {
      gatherAsyncDeps(m.deps[i], seen, out);
    }
    return out;
  }

  // Links the graph under `top` and schedules its evaluation (Tarjan's SCCs).
  // Deferred edges do not evaluate their sync targets; only transitive TLA
  // modules are evaluated ahead of time.
  function evaluate(top, deferTop) {
    const all = graph(top);
    check(all);
    for (const m of all) link(m);

    const roots = deferTop ? gatherAsyncDeps(top, [], []) : [top];
    if (roots.length === 0) return pResolve();

    if (!deferTop && readyForSyncExecution(top, [])) {
      try {
        evaluateModuleSync(top);
        return pResolve();
      } catch (err) {
        return pReject(err);
      }
    }

    let index = 0, previous = null;
    const stack = [];
    function visit(m) {
      if (m.visitState) return m;
      if (m.evalStatus === 2) {
        m.visitState = 2;
        if (!m.root) m.root = m;
        if (!m.done) m.done = m.hasError ? pReject(m.error) : pResolve();
        return m;
      }
      m.visitState = 1;
      m.evalStatus = 1;
      m.index = m.low = index++;
      m.async = m.tla;
      stack.push(m);
      const waits = [];
      const addDep = (dep) => {
        const d = visit(dep);
        if (d.visitState === 1) {
          if (d.low < m.low) m.low = d.low;
          if (d.done) waits.push(d.done);
        } else if (d.root && d.root.done) {
          waits.push(d.root.done);
        }
        if (d.async) m.async = true;
      };
      for (let i = 0; i < m.deps.length; i++) {
        if (m.eager[i]) {
          addDep(m.deps[i]);
        } else {
          const asyncDeps = gatherAsyncDeps(m.deps[i], [], []);
          for (const a of asyncDeps) addDep(a);
        }
      }
      if (previous) waits.push(previous);
      if (m.tla) {
        if (waits.length === 0) {
          m.open();
        } else {
          pThen.call(safeAll(waits), m.open, m.fail);
        }
        m.done = pThen.call(
          m.tlaPromise,
          () => { m.evalStatus = 2 },
          (err) => { m.evalStatus = 2; m.hasError = true; m.error = err; throw err },
        );
      } else if (waits.length === 0) {
        try {
          m.gen.next();
          m.evalStatus = 2;
          m.done = pResolve();
        } catch (err) {
          m.evalStatus = 2;
          m.hasError = true;
          m.error = err;
          m.done = pReject(err);
        }
      } else {
        m.done = pThen.call(
          safeAll(waits),
          () => {
            try {
              m.gen.next();
              m.evalStatus = 2;
            } catch (err) {
              m.evalStatus = 2;
              m.hasError = true;
              m.error = err;
              throw err;
            }
          },
          (err) => {
            m.evalStatus = 2;
            m.hasError = true;
            m.error = err;
            throw err;
          },
        );
      }
      if (!m.async) previous = m.done;
      if (m.low === m.index) {
        let member;
        do {
          member = stack.pop();
          member.visitState = 2;
          member.root = m;
        } while (member !== m);
      }
      return m;
    }

    const doneList = [];
    try {
      for (const r of roots) {
        const root = visit(r).root;
        if (root && root.done) doneList.push(root.done);
      }
    } catch (error) {
      for (const m of stack) {
        m.visitState = 0;
        m.evalStatus = 0;
      }
      throw error;
    }
    return doneList.length === 1 ? doneList[0] : safeAll(doneList);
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

  function dynamic(referrer, specifier, options, phase) {
    return new Promise_((done, fail) => {
      const wanted = attributes(`${specifier}`, options);
      // A JavaScript module has no source phase.
      if (phase === 'source' || phase === true) {
        throw new SyntaxError_('no source phase for this module');
      }
      const isDefer = phase === 'defer';
      const linked = pThen.call(
        pResolve(),
        () => {
          const found = load(wanted, referrer);
          const m = record(found[0], found[1]);
          return pThen.call(
            evaluate(m, isDefer),
            () => done(isDefer ? deferredNamespace(m) : namespace(m)),
            fail,
          );
        },
      );
      // Loading or linking may throw inside the job above.
      pThen.call(linked, undefined, fail);
    });
  }

  define((specifier, options, phase) => dynamic('', specifier, options, phase));
  return (key, source) => evaluate(record(key, source), false);
})
