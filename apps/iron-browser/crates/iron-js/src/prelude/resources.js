// Run on first use: see `lazily` in prelude.js.
(function (h) {
  var global = h.global, add = h.add, define = h.define, tag = h.tag, object = h.object,
    callable = h.callable;
  function SuppressedError(error, suppressed, message) {
    var made = Reflect.construct(Error, [message], new.target || SuppressedError);
    define(made, { error, suppressed });
    return made;
  }
  Object.setPrototypeOf(SuppressedError, Error);
  SuppressedError.prototype = Object.create(Error.prototype);
  define(SuppressedError.prototype,
    { constructor: SuppressedError, name: 'SuppressedError', message: '' });

  // Both stacks keep the calls that release what they hold, newest last.
  function stack(name, async) {
    var held = new WeakMap();
    function of(value) {
      var found = held.get(value);
      if (!found) throw new TypeError('not a ' + name);
      return found;
    }
    function open(value) {
      var self = of(value);
      if (self.done) throw new ReferenceError(name + ' already disposed');
      return self;
    }
    var Stack = { [name]: class {
      constructor() { held.set(this, { done: false, calls: [] }) }
      get disposed() { return of(this).done }
      use(value) {
        var self = open(this), release;
        if (value != null) {
          object(value);
          if (async) release = value[Symbol.asyncDispose];
          if (release == null) release = value[Symbol.dispose];
          callable(release);
          self.calls.push(() => release.call(value));
        }
        return value;
      }
      adopt(value, release) {
        var self = open(this);
        callable(release);
        self.calls.push(() => release(value));
        return value;
      }
      defer(release) {
        var self = open(this);
        callable(release);
        self.calls.push(() => release());
      }
      move() {
        var self = open(this), made = new Stack();
        held.get(made).calls = self.calls;
        self.calls = [];
        self.done = true;
        return made;
      }
    } }[name];
    function drain(self) {
      var calls = self.done ? [] : self.calls;
      self.done = true;
      self.calls = [];
      return calls;
    }
    function chain(failed, error, next) {
      return { error: failed ? new SuppressedError(next, error) : next };
    }
    var method = async ? 'disposeAsync' : 'dispose';
    var dispose = async ? async function disposeAsync() {
      var calls = drain(of(this)), failure;
      while (calls.length) {
        try { await calls.pop()() } catch (e) {
          failure = chain(failure, failure && failure.error, e);
        }
      }
      if (failure) throw failure.error;
    } : function dispose() {
      var calls = drain(of(this)), failure;
      while (calls.length) {
        try { calls.pop()() } catch (e) {
          failure = chain(failure, failure && failure.error, e);
        }
      }
      if (failure) throw failure.error;
    };
    define(Stack.prototype, { [method]: dispose });
    define(Stack.prototype, { [async ? Symbol.asyncDispose : Symbol.dispose]: dispose });
    tag(Stack.prototype, name);
    return Stack;
  }

  add(global, {
    AsyncDisposableStack: stack('AsyncDisposableStack', true),
    DisposableStack: stack('DisposableStack', false),
    SuppressedError,
  });
})
