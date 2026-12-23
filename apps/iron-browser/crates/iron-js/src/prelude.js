// Built-ins that are simpler in the language itself.
// shortcut: weak collections and WeakRef hold strongly; pages only see that
// memory lasts longer.
// Plain assignments: a bare engine has no `globalThis`.
(function () {
  WeakMap = function WeakMap(entries) { return new Map(entries) };
  WeakSet = function WeakSet(items) { return new Set(items) };
  WeakRef = function WeakRef(target) { this.deref = function () { return target } };
  Reflect = {
    get: function (target, key) { return target[key] },
    set: function (target, key, value) { target[key] = value; return true },
    has: function (target, key) { return key in target },
    ownKeys: function (target) { return Object.getOwnPropertyNames(target) },
    deleteProperty: function (target, key) { return delete target[key] },
    defineProperty: function (target, key, d) { Object.defineProperty(target, key, d); return true },
    getOwnPropertyDescriptor: function (target, key) { return Object.getOwnPropertyDescriptor(target, key) },
    getPrototypeOf: function (target) { return Object.getPrototypeOf(target) },
    setPrototypeOf: function (target, proto) { Object.setPrototypeOf(target, proto); return true },
    apply: function (f, self, args) { return f.apply(self, args) },
    construct: function (f, args) { return new f(...args) }
  };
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
