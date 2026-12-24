// Run on first use: see `lazily` in prelude.js.
(function (h) {
  var add = h.add, object = h.object, prototype = h.prototype, adapt = h.adapt, guard = h.guard, record = h.record, step = h.step, close = h.close, emit = h.emit;
  // `chunks`, `windows`, `includes` and `join`.
  function length(value) {
    if (typeof value !== 'number') throw new TypeError('the size must be a number');
    if (value !== Math.trunc(value) || Math.abs(value) === Infinity) {
      throw new TypeError('the size must be an integer');
    }
    if (value < 1 || value > 4294967295) {
      throw new RangeError(value + ' is not a size');
    }
    return value;
  }
  function* chunked(rec, size) {
    var chunk = [];
    for (var item; (item = step(rec));) {
      chunk.push(item.value);
      if (chunk.length === size) {
        yield* emit(chunk, rec.it);
        chunk = [];
      }
    }
    if (chunk.length) yield chunk;
  }
  function* windowed(rec, options) {
    var held = [], full = false;
    for (var item; (item = step(rec));) {
      held.push(item.value);
      if (held.length > options.size) held.shift();
      if (held.length === options.size) {
        full = true;
        yield* emit(held.slice(), rec.it);
      }
    }
    if (!full && options.partial && held.length) yield held;
  }
  // Strict, so that a `null` receiver is not the global object.
  (function () { 'use strict'; add(prototype, {
    chunks(size) { return adapt(this, chunked, length, size) },
    windows(size, undersized = undefined) {
      return adapt(this, windowed, function () {
        length(size);
        if (undersized !== undefined && undersized !== 'only-full' &&
            undersized !== 'allow-partial') {
          throw new TypeError('undersized must be "only-full" or "allow-partial"');
        }
        return { size, partial: undersized === 'allow-partial' };
      });
    },
    includes(wanted, skipped = undefined) {
      var it = object(this);
      var left = guard(it, function () {
        if (skipped === undefined) return 0;
        if (typeof skipped !== 'number' ||
            (skipped !== Math.trunc(skipped) && Math.abs(skipped) !== Infinity)) {
          throw new TypeError('skippedElements must be an integer');
        }
        if (skipped < 0 || (skipped > Number.MAX_SAFE_INTEGER && skipped !== Infinity)) {
          throw new RangeError('skippedElements is out of range');
        }
        return skipped;
      });
      var rec = record(it);
      for (var item; (item = step(rec));) {
        var value = item.value;
        if (left > 0) left--;
        else if (value === wanted || (value !== value && wanted !== wanted)) {
          close(it);
          return true;
        }
      }
      return false;
    },
    join(separator = undefined) {
      var it = object(this);
      var between = guard(it, () => separator === undefined ? ',' : `${separator}`);
      var rec = record(it), out = '';
      for (var index = 0, item; (item = step(rec)); index++) {
        if (index) out += between;
        var value = item.value;
        if (value !== undefined && value !== null) out += guard(it, () => `${value}`);
      }
      return out;
    },
  }); })();
})
