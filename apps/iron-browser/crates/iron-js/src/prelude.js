// Built-ins that are simpler in the language itself.
// shortcut: weak collections and WeakRef hold strongly; pages only see that
// memory lasts longer.
// Plain assignments: a bare engine has no `globalThis`.
(function () {
  WeakMap = function WeakMap(entries) { return new Map(entries) };
  WeakSet = function WeakSet(items) { return new Set(items) };
  WeakRef = function WeakRef(target) { this.deref = function () { return target } };
  if (!Promise.allSettled) Promise.allSettled = function (list) {
    return Promise.all(Array.from(list).map(function (item) {
      return Promise.resolve(item).then(
        function (value) { return { status: 'fulfilled', value: value } },
        function (reason) { return { status: 'rejected', reason: reason } });
    }));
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
