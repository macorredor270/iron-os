// Built-ins that are simpler in the language itself.
// shortcut: WeakRef holds strongly and FinalizationRegistry never calls back;
// pages only see that memory lasts longer.
'use strict';
(function (global) {
  function add(target, members) {
    Object.getOwnPropertyNames(members)
      .concat(Object.getOwnPropertySymbols(members))
      .forEach(function (name) {
        Object.defineProperty(target, name,
          { value: members[name], writable: true, configurable: true });
      });
  }
  function tag(prototype, name) {
    Object.defineProperty(prototype, Symbol.toStringTag, { value: name, configurable: true });
  }
  function callable(value) {
    if (typeof value !== 'function') throw new TypeError(String(value) + ' is not a function');
    return value;
  }

  // ---------------------------------------------------------------- sections
  // Parts in `prelude/` that are compiled when one of their names is used.
  var section = global['@@section'], compile = eval, loaded = [];
  delete global['@@section'];
  // Only what is still there: a name the page deleted stays deleted.
  function fill(target, members) {
    Object.keys(members).forEach(function (name) {
      if (Object.hasOwn(target, name)) add(target, { [name]: members[name] });
    });
  }
  function lazily(index, places, extra) {
    function load() {
      if (loaded[index]) return false;
      loaded[index] = true;
      // Helpers are looked up here: some are declared further down.
      compile(section(index))(Object.assign(
        { add: fill, define: add, object, callable, record, step, close }, extra));
      return true;
    }
    places.forEach(function (place) {
      place[1].forEach(function (key) {
        var get = function () { if (load()) return this[key] };
        // Marked, so that describing the property loads it first.
        section(get);
        Object.defineProperty(place[0], key, {
          configurable: true,
          get,
          set(value) { load(); this[key] = value },
        });
      });
    });
  }

  // ------------------------------------------------------------------ errors
  function AggregateError(errors, message) {
    var options = arguments[2];
    var error = Reflect.construct(Error, [message, options], new.target || AggregateError);
    add(error, { errors: Array.from(errors) });
    return error;
  }
  Object.setPrototypeOf(AggregateError, Error);
  AggregateError.prototype = Object.create(Error.prototype);
  add(AggregateError.prototype,
    { constructor: AggregateError, name: 'AggregateError', message: '' });

  // --------------------------------------------------------------- resources
  for (var name of ['dispose', 'asyncDispose']) {
    if (!Symbol[name]) Object.defineProperty(Symbol, name, { value: Symbol('Symbol.' + name) });
  }
  // %AsyncIteratorPrototype% sits between AsyncGenerator.prototype and Object.prototype.
  (function () {
    var asyncGenProto = Object.getPrototypeOf((async function* () {}).prototype);
    var asyncIterProto = Object.create(Object.prototype);
    Object.defineProperty(asyncIterProto, Symbol.asyncIterator, {
      writable: true,
      enumerable: false,
      configurable: true,
      value: { [Symbol.asyncIterator]() { return this } }[Symbol.asyncIterator],
    });
    Object.defineProperty(asyncIterProto, Symbol.asyncDispose, {
      writable: true,
      enumerable: false,
      configurable: true,
      value: {
        async [Symbol.asyncDispose]() {
          var ret = this.return;
          if (ret !== undefined) {
            var res = await ret.call(this);
            if (typeof res !== 'object' || res === null) {
              throw new TypeError('Iterator result is not an object');
            }
          }
        },
      }[Symbol.asyncDispose],
    });
    Object.setPrototypeOf(asyncGenProto, asyncIterProto);
  })();
  // Array.prototype[@@unscopables] (ECMA-262 §23.1.3.39)
  (function () {
    var list = Object.create(null);
    for (var k of [
      'at', 'copyWithin', 'entries', 'fill', 'find', 'findIndex', 'findLast',
      'findLastIndex', 'flat', 'flatMap', 'includes', 'keys', 'toReversed',
      'toSorted', 'toSpliced', 'values',
    ]) list[k] = true;
    Object.defineProperty(Array.prototype, Symbol.unscopables, {
      value: list,
      writable: false,
      enumerable: false,
      configurable: true,
    });
  })();
  lazily(4, [[global, ['AsyncDisposableStack', 'DisposableStack', 'SuppressedError']]],
    { global, tag });

  Object.defineProperty(Object.getPrototypeOf(Uint8Array), Symbol.species,
    { configurable: true, get() { return this } });

  // What a `using` declaration is compiled to.
    Object.defineProperty(global, '@@using', {
    value: function (async) {
      var held = new (async ? global.AsyncDisposableStack : global.DisposableStack)(), failed = false, error;
      function after(thrown) {
        throw failed ? new SuppressedError(thrown, error) : thrown;
      }
      function rethrow() { if (failed) throw error }
      return {
        use(value) { return held.use(value) },
        fail(thrown) { failed = true; error = thrown },
        done() {
          if (async) return held.disposeAsync().then(rethrow, after);
          try { held.dispose() } catch (thrown) { after(thrown) }
          rethrow();
        },
      };
    },
  });

  // What `import()` answers without a host that loads modules.
  Object.defineProperty(global, '@@import', {
    writable: true,
    configurable: true,
    value: async function (specifier) {
      throw new TypeError('Cannot load module ' + `${specifier}`);
    },
  });

  // -------------------------------------------------------------------- weak
  function canBeHeldWeakly(value) {
    if (value !== null && (typeof value === 'object' || typeof value === 'function')) return true;
    if (typeof value === 'symbol' && Symbol.keyFor(value) === undefined) return true;
    return false;
  }
  class WeakRef {
    #target;
    constructor(target) {
      if (!canBeHeldWeakly(target)) throw new TypeError('WeakRef target cannot be held weakly');
      this.#target = target;
    }
    deref() { return this.#target }
  }
  class FinalizationRegistry {
    #cells;
    constructor(callback) {
      callable(callback);
      this.#cells = [];
    }
    register(target, heldValue, unregisterToken = undefined) {
      var cells = this.#cells;
      if (!canBeHeldWeakly(target)) {
        throw new TypeError('FinalizationRegistry target cannot be held weakly');
      }
      if (Object.is(heldValue, target)) {
        throw new TypeError('target and holdings must not be same');
      }
      if (unregisterToken !== undefined && !canBeHeldWeakly(unregisterToken)) {
        throw new TypeError('unregisterToken cannot be held weakly');
      }
      cells.push({ target, heldValue, token: unregisterToken });
    }
    unregister(unregisterToken) {
      var cells = this.#cells;
      if (!canBeHeldWeakly(unregisterToken)) {
        throw new TypeError('unregisterToken cannot be held weakly');
      }
      var removed = false;
      for (var i = cells.length - 1; i >= 0; i--) {
        if (Object.is(cells[i].token, unregisterToken)) {
          cells.splice(i, 1);
          removed = true;
        }
      }
      return removed;
    }
  }
  tag(WeakRef.prototype, 'WeakRef');
  tag(FinalizationRegistry.prototype, 'FinalizationRegistry');

  // ---------------------------------------------------------------- promises
  lazily(0, [[Promise, ['all', 'allSettled', 'any', 'race', 'allKeyed', 'allSettledKeyed',
    'resolve', 'reject', 'try', 'withResolvers']], [Promise.prototype, ['finally']]],
    { resolved: Promise.resolve, rejected: Promise.reject });

  // ------------------------------------------------------------- collections
  lazily(8, [[Map, ['groupBy']], [Map.prototype, ['getOrInsert', 'getOrInsertComputed']],
    [WeakMap.prototype, ['getOrInsert', 'getOrInsertComputed']], [Object, ['groupBy']],
    [Array, ['fromAsync']]], {});

  // The set operations, over `GetSetRecord` and the real methods of `Set`.
  lazily(1, [[Set.prototype, ['union', 'intersection', 'difference', 'symmetricDifference',
    'isSubsetOf', 'isSupersetOf', 'isDisjointFrom']]], {
    SetBase: Set, inSet: Set.prototype.has, addTo: Set.prototype.add,
    dropFrom: Set.prototype.delete, valuesOf: Set.prototype.values,
    nextOf: Object.getPrototypeOf(new Set().values()).next,
    sizeOf: Object.getOwnPropertyDescriptor(Set.prototype, 'size'),
  });
  // --------------------------------------------------------------- iterators
  function Iterator() {
    if (new.target === undefined || new.target === Iterator) {
      throw new TypeError('Abstract class Iterator not directly constructable');
    }
  }
  function amount(value) {
    value = Math.trunc(Number(value));
    if (!(value >= 0 && (value <= 9007199254740991 || value === Infinity))) {
      throw new RangeError(value + ' must be a positive safe integer');
    }
    return value;
  }
  function object(value) {
    if (value === null || (typeof value !== 'object' && typeof value !== 'function')) {
      throw new TypeError(String(value) + ' is not an object');
    }
    return value;
  }
  // An iterator and its `next`, read once.
  function record(it) { return { it, next: object(it).next } }
  function step(rec) {
    var result = object(rec.next.call(rec.it));
    return result.done ? null : { value: result.value };
  }
  function close(it) {
    var end = it.return;
    if (end != null) object(end.call(it));
  }
  // Runs `use`, closing the iterator if it throws.
  function guard(it, use) {
    try { return use() } catch (error) {
      try { close(it) } catch (ignored) {}
      throw error;
    }
  }
  // A `yield` that closes what is being read if the consumer stops here.
  function* emit(value, ...open) {
    var resumed = false;
    try {
      yield value;
      resumed = true;
    } finally {
      if (!resumed) open.forEach(function (it) { close(it) });
    }
  }
  var prototype = Object.getPrototypeOf(Object.getPrototypeOf([].values()));
  var helpers = new WeakMap();
  function state(value) {
    var found = helpers.get(value);
    if (!found) throw new TypeError('not an iterator helper');
    return found;
  }
  var helperPrototype = Object.create(prototype);
  tag(helperPrototype, 'Iterator Helper');
  add(helperPrototype, {
    next() {
      var self = state(this);
      self.started = true;
      return self.body.next();
    },
    return() {
      var self = state(this);
      var result = self.body.return();
      // A body that never ran has no `finally` to close its source.
      if (!self.started && self.source) {
        self.started = true;
        close(self.source);
      }
      return result;
    },
  });
  function helper(body, source) {
    var made = Object.create(helperPrototype);
    helpers.set(made, { body, source, started: false });
    return made;
  }
  function* mapped(rec, callback) {
    for (var index = 0, item; (item = step(rec)); index++) {
      yield* emit(guard(rec.it, () => callback(item.value, index)), rec.it);
    }
  }
  function* filtered(rec, callback) {
    for (var index = 0, item; (item = step(rec)); index++) {
      if (guard(rec.it, () => callback(item.value, index))) yield* emit(item.value, rec.it);
    }
  }
  // What `flatMap` and `Iterator.from` take: an iterable or an iterator.
  function flattenable(value, strings) {
    if (!(strings && typeof value === 'string')) object(value);
    var make = value[Symbol.iterator];
    return record(make == null ? value : make.call(value));
  }
  function* flattened(rec, callback) {
    for (var index = 0, item; (item = step(rec)); index++) {
      var inner = guard(rec.it, () => flattenable(callback(item.value, index), false));
      for (var part; (part = guard(rec.it, () => step(inner)));) {
        yield* emit(part.value, inner.it, rec.it);
      }
    }
  }
  function* taken(rec, left) {
    for (var item; left > 0; left--) {
      if (!(item = step(rec))) return;
      yield* emit(item.value, rec.it);
    }
    close(rec.it);
  }
  function* dropped(rec, left) {
    for (; left > 0; left--) {
      if (object(rec.next.call(rec.it)).done) return;
    }
    for (var item; (item = step(rec));) yield* emit(item.value, rec.it);
  }
  // Checks `this` and the argument before `next` is read.
  function adapt(source, body, check, argument) {
    var it = object(source);
    var checked = guard(it, () => check(argument));
    return helper(body(record(it), checked), it);
  }
  // Calls `visit` for each value until it answers `true`, then closes.
  function visit(it, callback, use) {
    object(it);
    guard(it, () => callable(callback));
    var rec = record(it);
    for (var index = 0, item; (item = step(rec)); index++) {
      if (guard(it, () => use(item.value, index))) {
        close(it);
        return true;
      }
    }
    return false;
  }
  lazily(2, [[prototype, ['chunks', 'windows', 'includes', 'join']]], { prototype, adapt, guard, emit });
  Object.defineProperty(Iterator, 'prototype', {
    value: prototype,
    writable: false,
    enumerable: false,
    configurable: false,
  });
  function setterIgnoringPrototype(thisValue, home, p, v) {
    if (thisValue === null || (typeof thisValue !== 'object' && typeof thisValue !== 'function')) {
      throw new TypeError('Cannot set property on non-object');
    }
    if (thisValue === home) {
      throw new TypeError('Cannot set property on Iterator.prototype');
    }
    var desc = Object.getOwnPropertyDescriptor(thisValue, p);
    if (desc === undefined) {
      Object.defineProperty(thisValue, p, { value: v, writable: true, enumerable: true, configurable: true });
    } else {
      thisValue[p] = v;
    }
  }
  Object.defineProperty(prototype, 'constructor', {
    configurable: true,
    enumerable: false,
    get() { return Iterator },
    set(v) { setterIgnoringPrototype(this, prototype, 'constructor', v) },
  });
  Object.defineProperty(prototype, Symbol.toStringTag, {
    configurable: true,
    enumerable: false,
    get() { return 'Iterator' },
    set(v) { setterIgnoringPrototype(this, prototype, Symbol.toStringTag, v) },
  });
  add(prototype, {
    map(callback) { return adapt(this, mapped, callable, callback) },
    filter(callback) { return adapt(this, filtered, callable, callback) },
    flatMap(callback) { return adapt(this, flattened, callable, callback) },
    take(limit) { return adapt(this, taken, amount, limit) },
    drop(limit) { return adapt(this, dropped, amount, limit) },
    toArray() {
      var rec = record(object(this)), out = [];
      for (var item; (item = step(rec));) out.push(item.value);
      return out;
    },
    forEach(callback) {
      visit(this, callback, (value, i) => { callback(value, i) });
    },
    some(callback) {
      return visit(this, callback, (value, i) => !!callback(value, i));
    },
    every(callback) {
      return !visit(this, callback, (value, i) => !callback(value, i));
    },
    find(callback) {
      var found;
      visit(this, callback, (value, i) => {
        if (!callback(value, i)) return false;
        found = value;
        return true;
      });
      return found;
    },
    reduce(callback, ...start) {
      var some = start.length > 0, total = start[0], seen = 0;
      visit(this, callback, (value, i) => {
        total = some ? callback(total, value, i) : value;
        some = true;
      });
      if (!some) throw new TypeError('Reduce of a done iterator with no initial value');
      return total;
    },
    [Symbol.dispose]() {
      var end = this.return;
      if (end != null) end.call(this);
    },
  });
  var wrapperPrototype = Object.create(prototype);
  add(wrapperPrototype, {
    next() {
      var rec = state(this).source;
      return rec.next.call(rec.it);
    },
    return() {
      var it = state(this).source.it, end = it.return;
      return end == null ? { value: undefined, done: true } : end.call(it);
    },
  });
  lazily(3, [[Iterator, ['zip', 'zipKeyed']]], { flattenable, helper });
  add(Iterator, {
    from(source) {
      var rec = flattenable(source, true);
      if (rec.it instanceof Iterator) return rec.it;
      var made = Object.create(wrapperPrototype);
      helpers.set(made, { source: rec });
      return made;
    },
    concat(...items) {
      var sources = items.map((item) => [item, callable(object(item)[Symbol.iterator])]);
      return helper((function* () {
        for (var [item, make] of sources) {
          var rec = record(make.call(item));
          for (var part; (part = step(rec));) yield* emit(part.value, rec.it);
        }
      })());
    },
  });

  // ------------------------------------------------------------ bytes, texts
  lazily(5, [[Uint8Array, ['fromBase64', 'fromHex']],
    [Uint8Array.prototype, ['toBase64', 'toHex', 'setFromBase64', 'setFromHex']],
    [RegExp, ['escape']]], {});

  // ----------------------------------------------------------------- regexps
  // The protocol methods are loaded on first use; the native ones they fall
  // back on are kept from now.
  (function () {
    var proto = RegExp.prototype, plain = proto.$plain, keep = proto.$keep;
    delete proto.$plain;
    delete proto.$keep;
    keep(proto.exec);
    var keys = [Symbol.match, Symbol.matchAll, Symbol.replace, Symbol.search, Symbol.split];
    var natives = { exec: proto.exec, plain: plain, keep: keep,
      match: proto[Symbol.match], replace: proto[Symbol.replace],
      search: proto[Symbol.search], split: proto[Symbol.split],
      // What the methods use of the page's globals, before it can patch them.
      apply: Reflect.apply, max: Math.max, min: Math.min, trunc: Math.trunc,
      slice: ''.slice, includes: ''.includes, codePointAt: ''.codePointAt,
      iterator: Object.create(Object.getPrototypeOf(
        Object.getPrototypeOf([][Symbol.iterator]()))) };
    lazily(9, [[proto, ['flags'].concat(keys)]], { natives, tag });
  })();

  // ------------------------------------------------------------------ legacy
  lazily(6, [[Date.prototype, ['getYear', 'setYear']], [String.prototype, ['anchor', 'big',
    'blink', 'bold', 'fixed', 'fontcolor', 'fontsize', 'italics', 'link', 'small', 'strike',
    'sub', 'sup']]], {});

  add(String.prototype,
    { trimLeft: String.prototype.trimStart, trimRight: String.prototype.trimEnd });

  // The engine answers these for the objects themselves; the accessors are
  // for those who look at the prototypes.
  [[DataView, 'buffer', 'byteLength', 'byteOffset'],
  [Object.getPrototypeOf(Uint8Array), 'buffer', 'byteLength', 'byteOffset', 'length'],
  ].forEach(function ([kind, ...names]) {
    names.forEach(function (name) {
      if (Object.hasOwn(kind.prototype, name)) return;
      Object.defineProperty(kind.prototype, name, {
        configurable: true,
        get() { return this === kind.prototype ? undefined : this[name] },
      });
    });
  });

  // Through `valueOf`, so that `Object(symbol)` has a description too.
  Object.defineProperty(Symbol.prototype, 'description', {
    configurable: true,
    get() { return this.valueOf().description },
  });

  add(global, {
    AggregateError,
    FinalizationRegistry,
    Iterator,
    WeakRef,
  });
  // What `for await` asks for an iterator. `$` names stay out of listings.
  Object.defineProperty(global, '$iron_async_iterator', {
    value: function (source) {
      var make = source[Symbol.asyncIterator] || source[Symbol.iterator];
      return make.call(source);
    },
  });
  // What async `yield*` drives: a synchronous iterator's values are awaited.
  Object.defineProperty(global, '$iron_async_delegate', {
    value: function (source) {
      var make = source[Symbol.asyncIterator];
      if (make != null) return object(make.call(source));
      var sync = object(source[Symbol.iterator]()), next = sync.next;
      function unwrap(result) {
        var done = !!object(result).done;
        return Promise.resolve(result.value).then(function (value) {
          return { value: value, done: done };
        });
      }
      return {
        next: async function (value) { return unwrap(next.call(sync, value)) },
        throw: async function (value) {
          var method = sync.throw;
          if (method != null) return unwrap(method.call(sync, value));
          var end = sync.return;
          if (end != null) object(end.call(sync));
          throw new TypeError('the iterator has no `throw`');
        },
        return: async function (value) {
          var method = sync.return;
          if (method == null) return { value: await value, done: true };
          return unwrap(method.call(sync, value));
        },
      };
      function object(value) {
        if (Object(value) !== value) throw new TypeError('not an iterator object');
        return value;
      }
    },
  });
  // And what it does with one it leaves before the end.
  Object.defineProperty(global, '$iron_async_close', {
    value: function (iterator) {
      var end = iterator.return;
      if (end != null) return end.call(iterator);
    },
  });
  // What a function's `eval`s declare lives in an object of each function.
  Object.defineProperty(global, '$iron_eval_vars', {
    value: function (scope, all, names) {
      names.forEach(function (name) {
        if (!(name in scope) && all.every(function (vars) { return !(name in vars); }))
          all[0][name] = undefined;
      });
      all.forEach(function (vars) {
        Object.keys(vars).forEach(function (name) {
          if (!(name in scope)) Object.defineProperty(scope, name, {
            get: function () { return vars[name]; },
            set: function (value) { vars[name] = value; },
          });
        });
      });
    },
  });
  // Direct `eval`: `table` has a getter and a setter for each name around it.
  var marker = {};
  Object.defineProperty(global, '$iron_eval', {
    value: function (table, source) {
      if (typeof source !== 'string') return source;
      var scope = Object.create(null);
      Object.keys(table).forEach(function (name) {
        var pair = table[name];
        // A marker is only looked for: it costs no objects of its own.
        Object.defineProperty(scope, name,
          typeof pair === 'string' ? { value: pair } : pair ? { get: pair[0], set: pair[1] } : marker);
      });
      return $iron_eval_in(source, scope);
    },
  });
  // The rest of `console`; a page that calls a missing method stops there.
  var rest = ['assert', 'clear', 'count', 'countReset', 'dir', 'dirxml', 'group',
    'groupCollapsed', 'groupEnd', 'table', 'time', 'timeEnd', 'timeLog'];
  // Placeholders: `lazily` and `fill` only replace what exists.
  lazily(7, [[console, rest]], {});
})(globalThis);
