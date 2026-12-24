// Run on first use: see `lazily` in prelude.js.
(function (h) {
  var add = h.add, object = h.object, callable = h.callable, resolved = h.resolved, rejected = h.rejected;
  // The combinators, for any constructor. Strict: `this` is the constructor.
  (function () {
    'use strict';
    var Base = Promise, apply = Reflect.apply, keysOf = Reflect.ownKeys,
      describe = Object.getOwnPropertyDescriptor;
    function capability(C) {
      var resolve, reject;
      var promise = new C((yes, no) => {
        if (resolve !== undefined || reject !== undefined) {
          throw new TypeError('the executor was already called');
        }
        resolve = yes;
        reject = no;
      });
      callable(resolve);
      callable(reject);
      return { promise, resolve, reject };
    }
    function combine(C, run) {
      var made = capability(C), reject = made.reject;
      try { run(made, callable(C.resolve)) } catch (error) { reject(error) }
      return made.promise;
    }
    // Waits for every value; `handlers` says what each outcome does.
    function gather(C, resolve, items, made, shape, handlers) {
      var values = [], left = 1, index = 0;
      function finish() { if (--left === 0) handlers.end(shape(values), made) }
      for (const value of items) {
        const i = index++;
        values[i] = undefined;
        const next = apply(resolve, C, [value]);
        let called = false;
        const store = (result) => {
          if (called) return;
          called = true;
          values[i] = result;
          finish();
        };
        const once = () => (result) => store(result);
        left++;
        next.then(handlers.good(once(), made), handlers.bad(once(), made));
      }
      finish();
    }
    var done = (values, made) => { var resolve = made.resolve; resolve(values) };
    var all = { good: (store) => store, bad: (store, made) => made.reject, end: done };
    var settled = {
      good: (store) => (value) => store({ status: 'fulfilled', value }),
      bad: (store) => (reason) => store({ status: 'rejected', reason }),
      end: done,
    };
    // `allSettled` hands one element both outcomes: the first one counts.
    var any = {
      good: (store, made) => made.resolve,
      bad: (store) => store,
      end: (errors, made) => {
        var reject = made.reject;
        reject(new AggregateError(errors, 'All promises were rejected'));
      },
    };
    var same = (values) => values;
    function keyed(C, source, handlers) {
      return combine(C, function (made, resolve) {
        object(source);
        var keys = [], items = [];
        for (const key of keysOf(source)) {
          const found = describe(source, key);
          if (found && found.enumerable) {
            keys.push(key);
            items.push(source[key]);
          }
        }
        gather(C, resolve, items, made, (values) => {
          var out = Object.create(null);
          for (var i = 0; i < keys.length; i++) out[keys[i]] = values[i];
          return out;
        }, handlers);
      });
    }
    add(Promise, {
      all(items) {
        var C = this;
        return combine(C, (made, resolve) => gather(C, resolve, items, made, same, all));
      },
      allSettled(items) {
        var C = this;
        return combine(C, (made, resolve) => gather(C, resolve, items, made, same, settled));
      },
      any(items) {
        var C = this;
        return combine(C, (made, resolve) => gather(C, resolve, items, made, same, any));
      },
      race(items) {
        var C = this;
        return combine(C, (made, resolve) => {
          for (const value of items) {
            apply(resolve, C, [value]).then(made.resolve, made.reject);
          }
        });
      },
      allKeyed(promises) { return keyed(this, promises, all) },
      allSettledKeyed(promises) { return keyed(this, promises, settled) },
      resolve(value) {
        object(this);
        var isObject = value !== null && typeof value === 'object';
        if (this === Base && !(isObject && value instanceof Base && value.constructor !== Base)) {
          return apply(resolved, this, [value]);
        }
        if (isObject && value instanceof Base && value.constructor === this) return value;
        var made = capability(this), resolve = made.resolve;
        resolve(value);
        return made.promise;
      },
      reject(reason) {
        if (this === Base) return apply(rejected, this, [reason]);
        var made = capability(this), reject = made.reject;
        reject(reason);
        return made.promise;
      },
      try(callback, ...args) {
        var made = capability(object(this)), resolve = made.resolve, reject = made.reject;
        try { resolve(callback(...args)) } catch (error) { reject(error) }
        return made.promise;
      },
      withResolvers() { return capability(this) },
    });
    add(Promise.prototype, {
      finally(done) {
        var C = object(this).constructor;
        C = C === undefined ? Base : object(C)[Symbol.species];
        if (C === undefined || C === null) C = Base;
        if (typeof done !== 'function') return this.then(done, done);
        return this.then(
          (value) => C.resolve(done()).then(() => value),
          (reason) => C.resolve(done()).then(() => { throw reason }));
      },
    });
  })();

})
