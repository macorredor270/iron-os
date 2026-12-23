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
  // Settles every item, then calls `done` if none ended the promise.
  function each(list, good, bad, done) {
    return new Promise(function (resolve, reject) {
      var out = [], left = 1;
      function finish() { if (--left === 0) done(out, resolve, reject) }
      Array.from(list).forEach(function (item, i) {
        left++;
        var store = function (value) { out[i] = value; finish() };
        Promise.resolve(item).then(good(store, resolve), bad(store, reject));
      });
      finish();
    });
  }
  function keep(store) { return store }
  function end(store, settle) { return settle }
  function fulfil(out, resolve) { resolve(out) }
  add(Promise, {
    all(list) { return each(list, keep, end, fulfil) },
    race(list) { return each(list, end, end, function () {}) },
    any(list) {
      return each(list, end, keep, function (out, resolve, reject) {
        reject(new AggregateError(out, 'All promises were rejected'));
      });
    },
    allSettled(list) {
      return each(list, function (store) {
        return function (value) { store({ status: 'fulfilled', value: value }) };
      }, function (store) {
        return function (reason) { store({ status: 'rejected', reason: reason }) };
      }, fulfil);
    },
    try(callback, ...args) {
      return new Promise(function (resolve) { resolve(callback(...args)) });
    },
    withResolvers() {
      var made = {};
      made.promise = new Promise(function (resolve, reject) {
        made.resolve = resolve;
        made.reject = reject;
      });
      return made;
    },
  });
  add(Promise.prototype, {
    finally(done) {
      if (typeof done !== 'function') return this.then(done, done);
      return this.then(
        function (value) { return Promise.resolve(done()).then(function () { return value }) },
        function (reason) { return Promise.resolve(done()).then(function () { throw reason }) });
    },
  });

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
  add(Set.prototype, {
    union(other) {
      var out = new Set(this);
      for (var value of other.keys()) out.add(value);
      return out;
    },
    intersection(other) {
      var out = new Set();
      for (var value of this) if (other.has(value)) out.add(value);
      return out;
    },
    difference(other) {
      var out = new Set();
      for (var value of this) if (!other.has(value)) out.add(value);
      return out;
    },
    symmetricDifference(other) {
      var out = new Set(this);
      for (var value of other.keys()) {
        if (this.has(value)) out.delete(value);
        else out.add(value);
      }
      return out;
    },
    isSubsetOf(other) {
      for (var value of this) if (!other.has(value)) return false;
      return true;
    },
    isSupersetOf(other) {
      for (var value of other.keys()) if (!this.has(value)) return false;
      return true;
    },
    isDisjointFrom(other) {
      for (var value of this) if (other.has(value)) return false;
      return true;
    },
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
  function* mapped(items, callback) {
    var index = 0;
    for (var item of items) yield callback(item, index++);
  }
  function* filtered(items, callback) {
    var index = 0;
    for (var item of items) if (callback(item, index++)) yield item;
  }
  function* flat(items, callback) {
    var index = 0;
    for (var item of items) yield* callback(item, index++);
  }
  function* taken(items, left) {
    if (left === 0) return;
    for (var item of items) {
      yield item;
      if (--left === 0) return;
    }
  }
  function* dropped(items, left) {
    for (var item of items) {
      if (left > 0) left--;
      else yield item;
    }
  }
  function* wrapped(iterator) {
    yield* { [Symbol.iterator]() { return iterator } };
  }
  var prototype = Object.getPrototypeOf(Object.getPrototypeOf([].values()));
  Iterator.prototype = prototype;
  add(prototype, {
    constructor: Iterator,
    map(callback) { return mapped(this, callable(callback)) },
    filter(callback) { return filtered(this, callable(callback)) },
    flatMap(callback) { return flat(this, callable(callback)) },
    take(limit) { return taken(this, amount(limit)) },
    drop(limit) { return dropped(this, amount(limit)) },
    toArray() { return [...this] },
    forEach(callback) {
      var index = 0;
      callable(callback);
      for (var item of this) callback(item, index++);
    },
    some(callback) {
      var index = 0;
      callable(callback);
      for (var item of this) if (callback(item, index++)) return true;
      return false;
    },
    every(callback) {
      var index = 0;
      callable(callback);
      for (var item of this) if (!callback(item, index++)) return false;
      return true;
    },
    find(callback) {
      var index = 0;
      callable(callback);
      for (var item of this) if (callback(item, index++)) return item;
    },
    reduce(callback, ...start) {
      var index = 0, some = start.length > 0, total = start[0];
      callable(callback);
      for (var item of this) {
        total = some ? callback(total, item, index) : item;
        some = true;
        index++;
      }
      if (!some) throw new TypeError('Reduce of a done iterator with no initial value');
      return total;
    },
  });
  add(Iterator, {
    from(source) {
      var make = source[Symbol.iterator];
      var iterator = make ? make.call(source) : source;
      return iterator instanceof Iterator ? iterator : wrapped(iterator);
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
  function hex(c) { return '\\x' + c.charCodeAt(0).toString(16).padStart(2, '0') }
  add(RegExp, {
    escape(text) {
      if (typeof text !== 'string') throw new TypeError('RegExp.escape needs a string');
      return text
        .replace(/[\^$\\.*+?()[\]{}|\/]/g, '\\$&')
        .replace(/[,\-=<>#&!%:;@~'"` ]/g, hex)
        .replace(/[\n\r\t\v\f]/g, function (c) {
          return { '\n': '\\n', '\r': '\\r', '\t': '\\t', '\v': '\\v', '\f': '\\f' }[c];
        })
        .replace(/^[0-9A-Za-z]/, hex);
    },
  });


  // ------------------------------------------------------------------ legacy
  add(Date.prototype, {
    getYear() { return this.getFullYear() - 1900 },
    setYear(year) {
      year = Math.trunc(year);
      return this.setFullYear(year >= 0 && year <= 99 ? year + 1900 : year);
    },
  });
  [['anchor', 'a', 'name'], ['big', 'big'], ['blink', 'blink'], ['bold', 'b'], ['fixed', 'tt'],
    ['fontcolor', 'font', 'color'], ['fontsize', 'font', 'size'], ['italics', 'i'],
    ['link', 'a', 'href'], ['small', 'small'], ['strike', 'strike'], ['sub', 'sub'],
    ['sup', 'sup']].forEach(function ([name, element, attribute]) {
    add(String.prototype, {
      [name](value) {
        var extra = attribute
          ? ' ' + attribute + '="' + String(value).replace(/"/g, '&quot;') + '"' : '';
        return '<' + element + extra + '>' + this + '</' + element + '>';
      },
    });
  });

  // The engine answers these for the objects themselves; the accessors are
  // for those who look at the prototypes.
  [[RegExp, 'source', 'flags', 'global', 'ignoreCase', 'multiline', 'sticky', 'unicode',
    'dotAll', 'hasIndices', 'unicodeSets'],
  [Symbol, 'description'],
  [ArrayBuffer, 'byteLength'],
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
})(globalThis);
