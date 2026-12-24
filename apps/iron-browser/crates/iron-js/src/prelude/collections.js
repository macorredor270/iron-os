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
})
