// Built-ins that are simpler in the language itself.
// shortcut: weak collections and WeakRef hold strongly; pages only see that
// memory lasts longer.
// Plain assignments: a bare engine has no `globalThis`.
(function () {
  WeakMap = function WeakMap(entries) { return new Map(entries) };
  WeakSet = function WeakSet(items) { return new Set(items) };
  WeakRef = function WeakRef(target) { this.deref = function () { return target } };
  AggregateError = class AggregateError extends Error {
    constructor(errors, message, options) {
      super(message, options);
      Object.defineProperty(this, 'errors',
        { value: Array.from(errors), writable: true, configurable: true });
    }
  };
  Object.defineProperty(AggregateError.prototype, 'name',
    { value: 'AggregateError', writable: true, configurable: true });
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
  Promise.all = function all(list) { return each(list, keep, end, fulfil) };
  Promise.race = function race(list) { return each(list, end, end, function () {}) };
  Promise.any = function any(list) {
    return each(list, end, keep, function (out, resolve, reject) {
      reject(new AggregateError(out, 'All promises were rejected'));
    });
  };
  Promise.allSettled = function allSettled(list) {
    return each(list, function (store) {
      return function (value) { store({ status: 'fulfilled', value: value }) };
    }, function (store) {
      return function (reason) { store({ status: 'rejected', reason: reason }) };
    }, fulfil);
  };
  Promise.withResolvers = function withResolvers() {
    var made = {};
    made.promise = new Promise(function (resolve, reject) {
      made.resolve = resolve;
      made.reject = reject;
    });
    return made;
  };
  var proto = Promise.prototype;
  if (proto && !proto.finally) proto.finally = function (done) {
    return this.then(
      function (value) { return Promise.resolve(done()).then(function () { return value }) },
      function (reason) { return Promise.resolve(done()).then(function () { throw reason }) });
  };
})();
$iron_async_iterator = function (source) {
  var make = source[Symbol.asyncIterator] || source[Symbol.iterator];
  return make.call(source);
};
