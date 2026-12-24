// Run on first use: see `lazily` in prelude.js.
(function (h) {
  var add = h.add, object = h.object, record = h.record, step = h.step, close = h.close, SetBase = h.SetBase, inSet = h.inSet, addTo = h.addTo, dropFrom = h.dropFrom, valuesOf = h.valuesOf, nextOf = h.nextOf, sizeOf = h.sizeOf;
  // Its own scope: `each`, `copy` and `count` are common names.
  (function () {
  function count(set) { return sizeOf && sizeOf.get ? sizeOf.get.call(set) : set.size }
  function other(set, like) {
    inSet.call(set);
    object(like);
    var size = +like.size;
    if (size !== size) throw new TypeError('size is not a number');
    size = Math.trunc(size);
    if (size < 0) throw new RangeError('size is negative');
    var has = like.has;
    if (typeof has !== 'function') throw new TypeError('has is not a function');
    var keys = like.keys;
    if (typeof keys !== 'function') throw new TypeError('keys is not a function');
    return { like, size, has, keys };
  }
  // Calls `visit` for each value of `set` until it answers false.
  function each(set, visit) {
    var it = valuesOf.call(set), item;
    while (!(item = nextOf.call(it)).done) if (visit(item.value) === false) return false;
    return true;
  }
  function eachKey(rec, visit) {
    var keys = record(rec.keys.call(rec.like)), item;
    while ((item = step(keys))) {
      if (visit(item.value) === false) {
        close(keys.it);
        return false;
      }
    }
    return true;
  }
  function copy(set) {
    var out = new SetBase();
    each(set, function (value) { addTo.call(out, value) });
    return out;
  }
  add(Set.prototype, {
    union(like) {
      var rec = other(this, like), keys = record(rec.keys.call(rec.like)), item;
      var out = copy(this);
      while ((item = step(keys))) addTo.call(out, item.value);
      return out;
    },
    intersection(like) {
      var rec = other(this, like), self = this, out = new SetBase();
      if (count(this) <= rec.size) {
        each(this, function (value) {
          if (rec.has.call(rec.like, value)) addTo.call(out, value);
        });
      } else {
        eachKey(rec, function (value) { if (inSet.call(self, value)) addTo.call(out, value) });
      }
      return out;
    },
    difference(like) {
      var rec = other(this, like), out = copy(this);
      if (count(this) <= rec.size) {
        each(this, function (value) {
          if (rec.has.call(rec.like, value)) dropFrom.call(out, value);
        });
      } else {
        eachKey(rec, function (value) { dropFrom.call(out, value) });
      }
      return out;
    },
    symmetricDifference(like) {
      var rec = other(this, like), self = this, keys = record(rec.keys.call(rec.like)), item;
      var out = copy(this);
      while ((item = step(keys))) {
        if (inSet.call(self, item.value)) dropFrom.call(out, item.value);
        else addTo.call(out, item.value);
      }
      return out;
    },
    isSubsetOf(like) {
      var rec = other(this, like);
      return count(this) <= rec.size &&
        each(this, function (value) { return !!rec.has.call(rec.like, value) });
    },
    isSupersetOf(like) {
      var rec = other(this, like), self = this;
      return count(this) >= rec.size &&
        eachKey(rec, function (value) { return inSet.call(self, value) });
    },
    isDisjointFrom(like) {
      var rec = other(this, like), self = this;
      if (count(this) <= rec.size) {
        return each(this, function (value) { return !rec.has.call(rec.like, value) });
      }
      return eachKey(rec, function (value) { return !inSet.call(self, value) });
    },
  });
  })();
})
