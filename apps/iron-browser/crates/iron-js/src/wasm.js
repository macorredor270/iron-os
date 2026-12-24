(function () {
  var w = globalThis.$iron_wasm;
  delete globalThis.$iron_wasm;
  function uint(value, what) {
    var n = Number(value);
    if (!(n >= 0 && n <= 4294967295)) throw new TypeError(what + ' must be an unsigned integer');
    return Math.floor(n);
  }
  function need(self, type) {
    if (!(self instanceof type)) throw new TypeError(type.name + ' constructor needs new');
  }
  function limit(d, what) {
    if (d === null || typeof d !== 'object') throw new TypeError(what + ' needs a descriptor');
    if (d.initial === undefined) throw new TypeError(what + ' needs initial');
    return [uint(d.initial, 'initial'), d.maximum === undefined ? undefined : uint(d.maximum, 'maximum')];
  }
  class CompileError extends Error {}
  class LinkError extends Error {}
  class RuntimeError extends Error {}
  [CompileError, LinkError, RuntimeError].forEach(function (E) {
    Object.defineProperty(E.prototype, 'name', { value: E.name, writable: true, configurable: true });
  });
  class Module {
    constructor(bytes) { need(this, Module); w.module(this, bytes); }
    static exports(module) { return w.exports(module); }
    static imports(module) { return w.imports(module); }
    static customSections(module, name) { return w.sections(module, String(name)); }
  }
  class Instance {
    constructor(module, imports) {
      need(this, Instance);
      if (imports !== undefined && (imports === null || typeof imports !== 'object'))
        throw new TypeError('imports must be an object');
      var exports = Object.freeze(w.instantiate(module, imports));
      Object.defineProperty(this, 'exports', { value: exports, enumerable: true, configurable: true });
    }
  }
  class Memory {
    constructor(descriptor) {
      need(this, Memory);
      var l = limit(descriptor, 'Memory');
      w.memory(this, l[0], l[1]);
    }
    grow(delta) { return w.memoryGrow(this, uint(delta, 'delta')); }
    get buffer() { return w.memoryBuffer(this); }
  }
  class Table {
    constructor(descriptor, value) {
      need(this, Table);
      var l = limit(descriptor, 'Table');
      w.table(this, String(descriptor.element), l[0], l[1], value, arguments.length > 1);
    }
    get(index) { return w.tableGet(this, uint(index, 'index')); }
    set(index, value) { w.tableSet(this, uint(index, 'index'), value, arguments.length > 1); }
    grow(delta, value) { return w.tableGrow(this, uint(delta, 'delta'), value, arguments.length > 1); }
    get length() { return w.tableLength(this); }
  }
  class Global {
    constructor(descriptor, value) {
      need(this, Global);
      if (descriptor === null || typeof descriptor !== 'object') throw new TypeError('Global needs a descriptor');
      w.global(this, String(descriptor.value), !!descriptor.mutable, value);
    }
    get value() { return w.globalGet(this); }
    set value(v) { w.globalSet(this, v); }
    valueOf() { return w.globalGet(this); }
  }
  function compile(bytes) {
    return new Promise(function (resolve) { resolve(new Module(bytes)); });
  }
  function instantiate(source, imports) {
    // The bytes are read now; the instance is made in a later job.
    if (source instanceof Module)
      return Promise.resolve().then(function () { return new Instance(source, imports); });
    return compile(source).then(function (module) {
      return { module: module, instance: new Instance(module, imports) };
    });
  }
  function bytesOf(source) {
    return Promise.resolve(source).then(function (response) {
      if (!response || typeof response.arrayBuffer !== 'function') throw new TypeError('a Response is needed');
      var type = String(response.headers.get('content-type') || '').trim().toLowerCase();
      if (type !== 'application/wasm') throw new TypeError('incorrect response MIME type, expected application/wasm');
      if (!response.ok) throw new TypeError('HTTP status is not ok');
      return response.arrayBuffer();
    });
  }
  var api = {
    CompileError: CompileError, LinkError: LinkError, RuntimeError: RuntimeError,
    Module: Module, Instance: Instance, Memory: Memory, Table: Table, Global: Global,
    validate: function validate(bytes) { return w.validate(bytes); },
    compile: compile,
    instantiate: instantiate,
    compileStreaming: function compileStreaming(source) { return bytesOf(source).then(compile); },
    instantiateStreaming: function instantiateStreaming(source, imports) {
      return bytesOf(source).then(function (bytes) { return instantiate(bytes, imports); });
    }
  };
  var namespace = {};
  Object.keys(api).forEach(function (key) {
    Object.defineProperty(namespace, key, { value: api[key], writable: true, configurable: true });
  });
  Object.defineProperty(namespace, Symbol.toStringTag, { value: 'WebAssembly', configurable: true });
  Object.defineProperty(globalThis, 'WebAssembly', { value: namespace, writable: true, configurable: true });
  w.init(CompileError, LinkError, RuntimeError, Memory, Table, Global);
})();
