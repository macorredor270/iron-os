// Run on first use: see `lazily` in prelude.js.
(function (h) {
  var add = h.add, object = h.object, callable = h.callable, record = h.record, step = h.step, close = h.close, flattenable = h.flattenable, helper = h.helper;
  // `zip` and `zipKeyed`. Strict, as above.
  (function () {
    'use strict';
    // Closes in reverse order; the first error wins.
    function closeAll(open) {
      var failed = false, error;
      for (var i = open.length - 1; i >= 0; i--) {
        if (!open[i]) continue;
        try { close(open[i]) } catch (thrown) {
          if (!failed) error = thrown;
          failed = true;
        }
      }
      if (failed) throw error;
    }
    function quietly(open) { try { closeAll(open) } catch (ignored) {} }
    function choose(options) {
      if (options !== undefined) object(options);
      var mode = options === undefined ? undefined : options.mode;
      if (mode === undefined) mode = 'shortest';
      if (mode !== 'shortest' && mode !== 'longest' && mode !== 'strict') {
        throw new TypeError('mode must be "shortest", "longest" or "strict"');
      }
      var padding;
      if (mode === 'longest' && options !== undefined) {
        padding = options.padding;
        if (padding !== undefined) object(padding);
      }
      return { mode, padding };
    }
    function zipped(recs, mode, padding, shape) {
      var count = recs.length, open = recs.map((rec) => rec.it), left = count;
      function fail(error) { quietly(open); throw error }
      function body() {
        return (function* () {
          while (count) {
            var results = [];
            for (var i = 0; i < count; i++) {
              if (!open[i]) { results.push(padding[i]); continue }
              var item;
              try { item = step(recs[i]) } catch (error) { open[i] = null; fail(error) }
              if (item) { results.push(item.value); continue }
              open[i] = null;
              left--;
              if (mode === 'shortest') return closeAll(open);
              if (mode === 'strict') {
                if (i !== 0) fail(new TypeError('the iterators differ in length'));
                for (var k = 1; k < count; k++) {
                  var other;
                  try { other = step(recs[k]) } catch (error) { open[k] = null; fail(error) }
                  if (other) fail(new TypeError('the iterators differ in length'));
                  open[k] = null;
                }
                return;
              }
              if (!left) return;
              results.push(padding[i]);
            }
            var resumed = false;
            try {
              yield shape(results);
              resumed = true;
            } finally {
              if (!resumed) closeAll(open);
            }
          }
        })();
      }
      return helper(body(), { return() { closeAll(open); return {} } });
    }
    add(Iterator, {
      zip(iterables, options = undefined) {
        object(iterables);
        var chosen = choose(options), recs = [], its = [];
        var input = record(callable(iterables[Symbol.iterator]).call(iterables));
        for (;;) {
          var item;
          try { item = step(input) } catch (error) { quietly(its); throw error }
          if (!item) break;
          try {
            var rec = flattenable(item.value, false);
          } catch (error) { quietly([input.it, ...its]); throw error }
          recs.push(rec);
          its.push(rec.it);
        }
        var padding = [];
        if (chosen.padding !== undefined) {
          try {
            var pad = record(callable(chosen.padding[Symbol.iterator]).call(chosen.padding));
            var more = true;
            for (var i = 0; i < recs.length; i++) {
              var value = undefined;
              if (more) {
                var next = step(pad);
                if (next) value = next.value;
                else more = false;
              }
              padding.push(value);
            }
            if (more) close(pad.it);
          } catch (error) { quietly(its); throw error }
        }
        return zipped(recs, chosen.mode, padding, (results) => results);
      },
      zipKeyed(iterables, options = undefined) {
        object(iterables);
        var chosen = choose(options), recs = [], its = [], keys = [], padding = [];
        try {
          for (const key of Reflect.ownKeys(iterables)) {
            const found = Object.getOwnPropertyDescriptor(iterables, key);
            if (!found || !found.enumerable) continue;
            const value = iterables[key];
            if (value === undefined) continue;
            const rec = flattenable(value, false);
            keys.push(key);
            recs.push(rec);
            its.push(rec.it);
          }
          if (chosen.padding !== undefined) {
            for (const key of keys) padding.push(chosen.padding[key]);
          }
        } catch (error) { quietly(its); throw error }
        return zipped(recs, chosen.mode, padding, (results) => {
          var out = Object.create(null);
          for (var i = 0; i < keys.length; i++) out[keys[i]] = results[i];
          return out;
        });
      },
    });
  })();
})
