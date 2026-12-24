// Run on first use: see `lazily` in prelude.js.
(function (h) {
  var add = h.add;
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
  add(Array, {
    async fromAsync(items, callback = undefined, self = undefined) {
      var C = this, out, n = 0;
      if (callback !== undefined && typeof callback !== 'function') {
        throw new TypeError('the mapping function is not callable');
      }
      var later = items[Symbol.asyncIterator], now;
      if (later === undefined || later === null) now = items[Symbol.iterator];
      var method = later ?? now;
      // Asks whether `C` builds things without running any of it.
      var builds = typeof C === 'function';
      if (builds) {
        try { new (new Proxy(C, { construct() { return {} } }))() } catch { builds = false }
      }
      function put(value) {
        Object.defineProperty(out, n, { value, writable: true, enumerable: true, configurable: true });
        n++;
      }
      if (method !== undefined && method !== null) {
        out = builds ? new C() : [];
        var source = {
          [later === undefined || later === null ? Symbol.iterator : Symbol.asyncIterator]:
            () => Reflect.apply(method, items, []),
        };
        for await (var item of source) {
          put(callback ? await Reflect.apply(callback, self, [item, n]) : item);
        }
      } else {
        var list = Object(items);
        var length = Math.min(Math.max(Math.trunc(+list.length) || 0, 0), Number.MAX_SAFE_INTEGER);
        out = builds ? new C(length) : new Array(length);
        while (n < length) {
          var value = await list[n];
          put(callback ? await Reflect.apply(callback, self, [value, n]) : value);
        }
      }
      if (!Reflect.set(out, 'length', n)) throw new TypeError('cannot set length');
      return out;
    },
  });
})
