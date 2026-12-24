// Built-ins that are simpler in the language itself.
// shortcut: WeakRef holds strongly and FinalizationRegistry never calls back;
// pages only see that memory lasts longer.
(function (global) {
  function add(target, members) {
    Object.getOwnPropertyNames(members).forEach(function (name) {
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
  function lazily(index, places, extra) {
    function load() {
      if (loaded[index]) return false;
      loaded[index] = true;
      // Helpers are looked up here: some are declared further down.
      compile(section(index))(Object.assign(
        { add, object, callable, record, step, close }, extra));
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
  function AggregateError(errors, message, options) {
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
  function SuppressedError(error, suppressed, message) {
    var made = Reflect.construct(Error, [message], new.target || SuppressedError);
    add(made, { error, suppressed });
    return made;
  }
  Object.setPrototypeOf(SuppressedError, Error);
  SuppressedError.prototype = Object.create(Error.prototype);
  add(SuppressedError.prototype,
    { constructor: SuppressedError, name: 'SuppressedError', message: '' });

  // Both stacks keep the calls that release what they hold, newest last.
  function stack(name, async) {
    var held = new WeakMap();
    function of(value) {
      var found = held.get(value);
      if (!found) throw new TypeError('not a ' + name);
      return found;
    }
    function open(value) {
      var self = of(value);
      if (self.done) throw new ReferenceError(name + ' already disposed');
      return self;
    }
    var Stack = { [name]: class {
      constructor() { held.set(this, { done: false, calls: [] }) }
      get disposed() { return of(this).done }
      use(value) {
        var self = open(this), release;
        if (value != null) {
          object(value);
          if (async) release = value[Symbol.asyncDispose];
          if (release == null) release = value[Symbol.dispose];
          callable(release);
          self.calls.push(() => release.call(value));
        }
        return value;
      }
      adopt(value, release) {
        var self = open(this);
        callable(release);
        self.calls.push(() => release(value));
        return value;
      }
      defer(release) {
        var self = open(this);
        callable(release);
        self.calls.push(() => release());
      }
      move() {
        var self = open(this), made = new Stack();
        held.get(made).calls = self.calls;
        self.calls = [];
        self.done = true;
        return made;
      }
    } }[name];
    function drain(self) {
      var calls = self.done ? [] : self.calls;
      self.done = true;
      self.calls = [];
      return calls;
    }
    function chain(failed, error, next) {
      return { error: failed ? new SuppressedError(next, error) : next };
    }
    var method = async ? 'disposeAsync' : 'dispose';
    var dispose = async ? async function disposeAsync() {
      var calls = drain(of(this)), failure;
      while (calls.length) {
        try { await calls.pop()() } catch (e) {
          failure = chain(failure, failure && failure.error, e);
        }
      }
      if (failure) throw failure.error;
    } : function dispose() {
      var calls = drain(of(this)), failure;
      while (calls.length) {
        try { calls.pop()() } catch (e) {
          failure = chain(failure, failure && failure.error, e);
        }
      }
      if (failure) throw failure.error;
    };
    add(Stack.prototype, { [method]: dispose });
    add(Stack.prototype, { [async ? Symbol.asyncDispose : Symbol.dispose]: dispose });
    tag(Stack.prototype, name);
    return Stack;
  }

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
  class WeakRef {
    #target;
    constructor(target) { this.#target = target }
    deref() { return this.#target }
  }
  class FinalizationRegistry {
    constructor(callback) { callable(callback) }
    register() {}
    unregister() { return false }
  }
  tag(WeakRef.prototype, 'WeakRef');
  tag(FinalizationRegistry.prototype, 'FinalizationRegistry');

  // ---------------------------------------------------------------- promises
  lazily(0, [[Promise, ['all', 'allSettled', 'any', 'race', 'allKeyed', 'allSettledKeyed',
    'resolve', 'reject', 'try', 'withResolvers']], [Promise.prototype, ['finally']]],
    { resolved: Promise.resolve, rejected: Promise.reject });

  // ------------------------------------------------------------- collections
  add(Map, {
    groupBy(items, callback) {
      var groups = new Map(), index = 0;
      for (var item of items) groups.getOrInsert(callback(item, index++), []).push(item);
      return groups;
    },
  });
  [Map, WeakMap].forEach(function (kind) {
    add(kind.prototype, {
      getOrInsert(key, value) {
        if (!this.has(key)) this.set(key, value);
        return this.get(key);
      },
      getOrInsertComputed(key, callback) {
        if (!this.has(key)) this.set(key, callback(key));
        return this.get(key);
      },
    });
  });
  add(Object, {
    groupBy(items, callback) {
      var groups = Object.create(null), index = 0;
      for (var item of items) {
        var key = callback(item, index++);
        (groups[key] || (groups[key] = [])).push(item);
      }
      return groups;
    },
  });
  // The set operations, over `GetSetRecord` and the real methods of `Set`.
  lazily(1, [[Set.prototype, ['union', 'intersection', 'difference', 'symmetricDifference',
    'isSubsetOf', 'isSupersetOf', 'isDisjointFrom']]], {
    SetBase: Set, inSet: Set.prototype.has, addTo: Set.prototype.add,
    dropFrom: Set.prototype.delete, valuesOf: Set.prototype.values,
    nextOf: Object.getPrototypeOf(new Set().values()).next,
    sizeOf: Object.getOwnPropertyDescriptor(Set.prototype, 'size'),
  });
  add(Array, {
    async fromAsync(items, callback, self) {
      var out = [], index = 0;
      if (items[Symbol.asyncIterator] || items[Symbol.iterator]) {
        for await (var item of items) {
          out.push(callback ? await callback.call(self, item, index++) : item);
        }
      } else {
        for (; index < items.length; index++) {
          var value = await items[index];
          out.push(callback ? await callback.call(self, value, index) : value);
        }
      }
      return out;
    },
  });

  // --------------------------------------------------------------- iterators
  function Iterator() {
    if (new.target === undefined || new.target === Iterator) {
      throw new TypeError('Abstract class Iterator not directly constructable');
    }
  }
  function amount(value) {
    value = Math.trunc(Number(value));
    if (!(value >= 0)) throw new RangeError(value + ' must be positive');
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
    for (; left > 0; left--) if (!step(rec)) return;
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
  Iterator.prototype = prototype;
  add(prototype, {
    constructor: Iterator,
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
  function bytes(length, read) {
    var out = new Uint8Array(length);
    for (var i = 0; i < length; i++) out[i] = read(i);
    return out;
  }
  add(Uint8Array, {
    fromBase64(text, options) {
      if (options && options.alphabet === 'base64url') {
        text = text.replace(/-/g, '+').replace(/_/g, '/');
      }
      try {
        text = atob(text);
      } catch (error) {
        throw new SyntaxError('invalid base64');
      }
      return bytes(text.length, function (i) { return text.charCodeAt(i) });
    },
    fromHex(text) {
      if (text.length % 2 || /[^0-9a-f]/i.test(text)) throw new SyntaxError('invalid hex');
      return bytes(text.length / 2, function (i) { return parseInt(text.substr(i * 2, 2), 16) });
    },
  });
  add(Uint8Array.prototype, {
    toBase64(options) {
      var parts = [];
      for (var byte of this) parts.push(String.fromCharCode(byte));
      var text = btoa(parts.join(''));
      if (options && options.alphabet === 'base64url') {
        text = text.replace(/\+/g, '-').replace(/\//g, '_');
      }
      return options && options.omitPadding ? text.replace(/=+$/, '') : text;
    },
    toHex() {
      var parts = [];
      for (var byte of this) parts.push(byte.toString(16).padStart(2, '0'));
      return parts.join('');
    },
  });
  function hex(c) {
    var code = c.charCodeAt(0);
    return code < 256 ? '\\x' + code.toString(16).padStart(2, '0')
      : '\\u' + code.toString(16).padStart(4, '0');
  }
  add(RegExp, {
    escape(text) {
      if (typeof text !== 'string') throw new TypeError('RegExp.escape needs a string');
      return text
        .replace(/[\^$\\.*+?()[\]{}|\/]/g, '\\$&')
        .replace(/[,\-=<>#&!%:;@~'"` ]/g, hex)
        .replace(/[\n\r\t\v\f]/g, function (c) {
          return { '\n': '\\n', '\r': '\\r', '\t': '\\t', '\v': '\\v', '\f': '\\f' }[c];
        })
        .replace(/[\s\ud800-\udfff]/g, function (c) { return c === ' ' ? c : hex(c) })
        .replace(/^[0-9A-Za-z]/, hex);
    },
  });


  // ----------------------------------------------------------------- regexps
  // The protocol methods as the specification writes them, so that pages can
  // watch and replace each step; an untouched RegExp takes the native path.
  (function () {
    'use strict';
    var proto = RegExp.prototype, apply = Reflect.apply;
    var exec = proto.exec, test = proto.test, plain = proto.$plain;
    var match = proto[Symbol.match], replace = proto[Symbol.replace];
    var search = proto[Symbol.search], split = proto[Symbol.split];
    delete proto.$plain;

    function object(value) {
      if (value === null || (typeof value !== 'object' && typeof value !== 'function')) {
        throw new TypeError(String(value) + ' is not an object');
      }
      return value;
    }
    function untouched(rx) { return plain(rx) && rx.exec === exec }
    function length(value) {
      var number = Math.trunc(+value);
      return number > 0 ? Math.min(number, Number.MAX_SAFE_INTEGER) : 0;
    }
    function past(text, index, unicode) {
      return unicode && text.codePointAt(index) > 0xffff ? index + 2 : index + 1;
    }
    function run(rx, text) {
      var own = rx.exec;
      if (own === exec || typeof own !== 'function') return apply(exec, rx, [text]);
      var result = apply(own, rx, [text]);
      if (result !== null) object(result);
      return result;
    }
    function unicodeIn(flags) { return flags.includes('u') || flags.includes('v') }
    function species(rx) {
      var made = rx.constructor;
      if (made === undefined) return RegExp;
      var kind = object(made)[Symbol.species];
      return kind === undefined || kind === null ? RegExp : kind;
    }
    function substitute(matched, text, position, captures, groups, template) {
      return template.replace(/\$([$&`']|\d\d?|<[^>]*>)/g, function (all, what) {
        if (what === '$') return '$';
        if (what === '&') return matched;
        if (what === '`') return text.slice(0, position);
        if (what === "'") return text.slice(position + matched.length);
        if (what[0] === '<') {
          if (groups === undefined) return all;
          var named = groups[what.slice(1, -1)];
          return named === undefined ? '' : `${named}`;
        }
        var number = +what, rest = '';
        if (number > captures.length && what.length === 2) {
          number = +what[0];
          rest = what[1];
        }
        if (number < 1 || number > captures.length) return all;
        var capture = captures[number - 1];
        return (capture === undefined ? '' : capture) + rest;
      });
    }

    var iterators = new WeakMap();
    var iterator = Object.create(Object.getPrototypeOf(
      Object.getPrototypeOf([][Symbol.iterator]())));
    add(iterator, {
      next() {
        var state = iterators.get(object(this));
        if (state === undefined) throw new TypeError('not a RegExp String Iterator');
        if (state.done) return { value: undefined, done: true };
        var found = run(state.rx, state.text);
        if (found === null) {
          state.done = true;
          return { value: undefined, done: true };
        }
        if (!state.global) state.done = true;
        else if (`${found[0]}` === '') {
          state.rx.lastIndex = past(state.text, length(state.rx.lastIndex), state.unicode);
        }
        return { value: found, done: false };
      },
    });
    tag(iterator, 'RegExp String Iterator');

    var methods = {
      get flags() {
        var rx = object(this);
        return (rx.hasIndices ? 'd' : '') + (rx.global ? 'g' : '') + (rx.ignoreCase ? 'i' : '') +
          (rx.multiline ? 'm' : '') + (rx.dotAll ? 's' : '') + (rx.unicode ? 'u' : '') +
          (rx.unicodeSets ? 'v' : '') + (rx.sticky ? 'y' : '');
      },
      test(string) {
        var rx = object(this), text = `${string}`;
        if (rx.exec === exec) return apply(test, rx, [text]);
        return run(rx, text) !== null;
      },
      [Symbol.match](string) {
        var rx = object(this), text = `${string}`;
        if (untouched(rx)) return apply(match, rx, [text]);
        var flags = `${rx.flags}`;
        if (!flags.includes('g')) return run(rx, text);
        var unicode = unicodeIn(flags), all = [];
        rx.lastIndex = 0;
        for (;;) {
          var found = run(rx, text);
          if (found === null) return all.length ? all : null;
          var matched = `${found[0]}`;
          all.push(matched);
          if (matched === '') rx.lastIndex = past(text, length(rx.lastIndex), unicode);
        }
      },
      [Symbol.matchAll](string) {
        var rx = object(this), text = `${string}`, Kind = species(rx);
        var flags = `${rx.flags}`;
        var matcher = new Kind(rx, flags);
        matcher.lastIndex = length(rx.lastIndex);
        var made = Object.create(iterator);
        iterators.set(made, {
          rx: matcher, text, global: flags.includes('g'), unicode: unicodeIn(flags), done: false,
        });
        return made;
      },
      [Symbol.replace](string, value) {
        var rx = object(this), text = `${string}`;
        if (untouched(rx)) return apply(replace, rx, [text, value]);
        var functional = typeof value === 'function';
        if (!functional) value = `${value}`;
        var flags = `${rx.flags}`, global = flags.includes('g'), unicode = unicodeIn(flags);
        if (global) rx.lastIndex = 0;
        var results = [];
        for (;;) {
          var found = run(rx, text);
          if (found === null) break;
          results.push(found);
          if (!global) break;
          if (`${found[0]}` === '') rx.lastIndex = past(text, length(rx.lastIndex), unicode);
        }
        var out = '', done = 0;
        for (var i = 0; i < results.length; i++) {
          var result = results[i];
          var count = Math.max(length(result.length) - 1, 0);
          var matched = `${result[0]}`;
          var position = Math.max(Math.min(Math.trunc(+result.index) || 0, text.length), 0);
          var captures = [];
          for (var n = 1; n <= count; n++) {
            var capture = result[n];
            captures.push(capture === undefined ? undefined : `${capture}`);
          }
          var groups = result.groups, replacement;
          if (functional) {
            var args = [matched, ...captures, position, text];
            if (groups !== undefined) args.push(groups);
            replacement = `${apply(value, undefined, args)}`;
          } else {
            if (groups === null) throw new TypeError('groups is null');
            if (groups !== undefined) groups = Object(groups);
            replacement = substitute(matched, text, position, captures, groups, value);
          }
          if (position >= done) {
            out += text.slice(done, position) + replacement;
            done = position + matched.length;
          }
        }
        return out + text.slice(done);
      },
      [Symbol.search](string) {
        var rx = object(this), text = `${string}`;
        if (untouched(rx)) return apply(search, rx, [text]);
        var before = rx.lastIndex;
        if (!Object.is(before, 0)) rx.lastIndex = 0;
        var found = run(rx, text);
        if (!Object.is(rx.lastIndex, before)) rx.lastIndex = before;
        return found === null ? -1 : found.index;
      },
      [Symbol.split](string, limit) {
        var rx = object(this), text = `${string}`;
        if (untouched(rx) && !rx.sticky && rx.constructor === RegExp) {
          return apply(split, rx, [text, limit]);
        }
        var Kind = species(rx), flags = `${rx.flags}`, unicode = unicodeIn(flags);
        var splitter = new Kind(rx, flags.includes('y') ? flags : flags + 'y');
        var parts = [];
        var most = limit === undefined ? 0xffffffff : limit >>> 0;
        if (most === 0) return parts;
        var size = text.length;
        if (size === 0) return run(splitter, text) !== null ? parts : [text];
        var done = 0, at = 0;
        while (at < size) {
          splitter.lastIndex = at;
          var found = run(splitter, text);
          var end = found === null ? done : Math.min(length(splitter.lastIndex), size);
          if (end === done) {
            at = past(text, at, unicode);
            continue;
          }
          parts.push(text.slice(done, at));
          if (parts.length === most) return parts;
          done = end;
          var count = Math.max(length(found.length) - 1, 0);
          for (var n = 1; n <= count; n++) {
            parts.push(found[n]);
            if (parts.length === most) return parts;
          }
          at = done;
        }
        parts.push(text.slice(done));
        return parts;
      },
    };
    Reflect.ownKeys(methods).forEach(function (name) {
      var described = Object.getOwnPropertyDescriptor(methods, name);
      described.enumerable = false;
      var made = described.value || described.get;
      Object.defineProperty(made, 'name', { value: made.name, writable: false });
      Object.defineProperty(proto, name, described);
    });
  })();

  // ------------------------------------------------------------------ legacy
  add(Date.prototype, {
    getYear() { return this.getFullYear() - 1900 },
    setYear(year) {
      year = Math.trunc(year);
      return this.setFullYear(year >= 0 && year <= 99 ? year + 1900 : year);
    },
  });
  // A method's `name` and `length` as the specification's own functions have them.
  function named(target, name, value) {
    Object.defineProperty(value, 'name', { value: name, writable: false, configurable: true });
    Object.defineProperty(target, name, { value, writable: true, configurable: true });
  }
  [['anchor', 'a', 'name'], ['big', 'big'], ['blink', 'blink'], ['bold', 'b'], ['fixed', 'tt'],
    ['fontcolor', 'font', 'color'], ['fontsize', 'font', 'size'], ['italics', 'i'],
    ['link', 'a', 'href'], ['small', 'small'], ['strike', 'strike'], ['sub', 'sub'],
    ['sup', 'sup']].forEach(function ([name, element, attribute]) {
    function make(self, value) {
      'use strict';
      if (self === null || self === undefined) {
        throw new TypeError('String.prototype.' + name + ' called on null or undefined');
      }
      var text = `${self}`;
      var extra = attribute ? ' ' + attribute + '="' + `${value}`.replace(/"/g, '&quot;') + '"' : '';
      return '<' + element + extra + '>' + text + '</' + element + '>';
    }
    named(String.prototype, name, attribute
      ? { m(value) { 'use strict'; return make(this, value) } }.m
      : { m() { 'use strict'; return make(this) } }.m);
  });
  add(String.prototype,
    { trimLeft: String.prototype.trimStart, trimRight: String.prototype.trimEnd });

  // The engine answers these for the objects themselves; the accessors are
  // for those who look at the prototypes.
  [[ArrayBuffer, 'byteLength'],
  [DataView, 'buffer', 'byteLength', 'byteOffset'],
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
    AsyncDisposableStack: stack('AsyncDisposableStack', true),
    DisposableStack: stack('DisposableStack', false),
    SuppressedError,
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
  // Direct `eval`: `table` has a getter and a setter for each name around it.
  Object.defineProperty(global, '$iron_eval', {
    value: function (table, source) {
      if (typeof source !== 'string') return source;
      var scope = Object.create(null);
      Object.keys(table).forEach(function (name) {
        Object.defineProperty(scope, name, { get: table[name][0], set: table[name][1] });
      });
      return $iron_eval_in(source, scope);
    },
  });
  // The rest of `console`; a page that calls a missing method stops there.
  var log = console.log, now = Date.now, counts = Object.create(null), timers = Object.create(null);
  var label = function (name) { return name === undefined ? 'default' : String(name); };
  var elapsed = function (name, rest) {
    name = label(name);
    if (name in timers) log.apply(console, [name + ': ' + (now() - timers[name]) + ' ms'].concat(rest));
  };
  var extra = {
    assert: function (ok) {
      if (!ok) log.apply(console, ['Assertion failed'].concat([].slice.call(arguments, 1)));
    },
    clear: function () {},
    count: function (name) {
      name = label(name);
      counts[name] = (counts[name] || 0) + 1;
      log(name + ': ' + counts[name]);
    },
    countReset: function (name) { delete counts[label(name)]; },
    dir: function (value) { log(value); },
    dirxml: log,
    group: log,
    groupCollapsed: log,
    groupEnd: function () {},
    table: function (value) { log(value); },
    time: function (name) { timers[label(name)] = now(); },
    timeEnd: function (name) { elapsed(name, []); delete timers[label(name)]; },
    timeLog: function (name) { elapsed(name, [].slice.call(arguments, 1)); },
  };
  Object.keys(extra).forEach(function (name) { console[name] = extra[name]; });
})(globalThis);
