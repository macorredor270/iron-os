// Web APIs over those of `web.js`: streams, crypto.subtle, IndexedDB, caches,
// workers and what a page moves, draws or measures with.
(function (w) {
  'use strict';
  const web = w.$iron_web, { dispatch, report, domError, has, publish } = web;
  const bytes = w.$iron_dom.bytes, raw = w.$iron_binary;
  w.$iron_origin = w.$iron_dom.origin;
  const run = (f, self, ...args) => new Promise((resolve) => resolve(f && f.apply(self, args)));
  const quiet = (promise) => { promise.catch(() => {}); return promise; };
  function defer() {
    const d = {};
    d.promise = new Promise((resolve, reject) => { d.resolve = resolve; d.reject = reject; });
    return d;
  }
  const fromRaw = (text) => Uint8Array.from(text, (c) => c.charCodeAt(0));
  const publishAll = (all) => Object.keys(all).forEach((name) => publish(name, all[name]));

  // ---- streams ----
  class CountQueuingStrategy {
    constructor(init) { this.highWaterMark = init.highWaterMark; }
    size() { return 1; }
  }
  class ByteLengthQueuingStrategy {
    constructor(init) { this.highWaterMark = init.highWaterMark; }
    size(chunk) { return chunk.byteLength; }
  }
  function strategy(target, given, mark) {
    given = given || {};
    target._mark = given.highWaterMark === undefined ? mark : Number(given.highWaterMark);
    if (!(target._mark >= 0)) throw new RangeError('invalid highWaterMark');
    target._size = (chunk) => (given.size ? Number(given.size(chunk)) : 1);
    target._queue = [];
    target._total = 0;
  }
  class ReadableStreamDefaultController {
    get desiredSize() {
      const state = this._stream._state;
      return state === 'errored' ? null : state === 'closed' ? 0 : this._mark - this._total;
    }
    enqueue(chunk) {
      const stream = this._stream;
      if (this._closing || stream._state !== 'readable') throw new TypeError('the stream takes no more data');
      if (stream._reads.length) stream._reads.shift().resolve({ value: chunk, done: false });
      else {
        const size = this._size(chunk);
        this._queue.push([chunk, size]);
        this._total += size;
      }
      pull(this);
    }
    close() {
      if (this._closing || this._stream._state !== 'readable') throw new TypeError('the stream is already closed');
      this._closing = true;
      if (!this._queue.length) finish(this._stream);
    }
    error(reason) { fail(this._stream, reason); }
  }
  class ReadableByteStreamController extends ReadableStreamDefaultController {
    get byobRequest() { return null; }
  }
  function pull(controller) {
    const stream = controller._stream;
    if (!controller._started || controller._closing || stream._state !== 'readable') return;
    if (!stream._reads.length && !(controller.desiredSize > 0)) return;
    if (controller._pulling) { controller._again = true; return; }
    controller._pulling = true;
    run(controller._source.pull, controller._source, controller).then(() => {
      controller._pulling = false;
      if (controller._again) { controller._again = false; pull(controller); }
    }, (error) => fail(stream, error));
  }
  function finish(stream) {
    stream._state = 'closed';
    stream._reads.splice(0).forEach((read) => read.resolve({ value: undefined, done: true }));
    if (stream._reader) stream._reader._closed.resolve();
  }
  function fail(stream, error) {
    if (stream._state !== 'readable') return;
    stream._state = 'errored';
    stream._error = error;
    stream._controller._queue = [];
    stream._reads.splice(0).forEach((read) => read.reject(error));
    if (stream._reader) stream._reader._closed.reject(error);
  }
  function readFrom(stream) {
    stream._disturbed = true;
    if (stream._state === 'errored') return Promise.reject(stream._error);
    const controller = stream._controller;
    if (controller._queue.length) {
      const [value, size] = controller._queue.shift();
      controller._total -= size;
      if (controller._closing && !controller._queue.length) finish(stream);
      else pull(controller);
      return Promise.resolve({ value, done: false });
    }
    if (stream._state === 'closed') return Promise.resolve({ value: undefined, done: true });
    const read = defer();
    stream._reads.push(read);
    pull(controller);
    return read.promise;
  }
  function cancel(stream, reason) {
    stream._disturbed = true;
    if (stream._state === 'closed') return Promise.resolve();
    if (stream._state === 'errored') return Promise.reject(stream._error);
    const controller = stream._controller;
    controller._queue = [];
    finish(stream);
    return run(controller._source.cancel, controller._source, reason).then(() => undefined);
  }
  class ReadableStreamDefaultReader {
    constructor(stream) {
      if (!(stream instanceof ReadableStream)) throw new TypeError('expected a ReadableStream');
      if (stream._reader) throw new TypeError('the stream is locked');
      this._stream = stream;
      stream._reader = this;
      this._closed = defer();
      quiet(this._closed.promise);
      if (stream._state === 'closed') this._closed.resolve();
      if (stream._state === 'errored') this._closed.reject(stream._error);
    }
    get closed() { return this._closed.promise; }
    read() {
      return this._stream ? readFrom(this._stream) : Promise.reject(new TypeError('the reader was released'));
    }
    cancel(reason) {
      return this._stream ? cancel(this._stream, reason) : Promise.reject(new TypeError('the reader was released'));
    }
    releaseLock() {
      const stream = this._stream, error = new TypeError('the reader was released');
      if (!stream) return;
      stream._reads.splice(0).forEach((read) => read.reject(error));
      stream._reader = this._stream = null;
      this._closed.reject(error);
      this._closed = defer();
      quiet(this._closed.promise);
      this._closed.reject(error);
    }
  }
  class ReadableStreamBYOBReader extends ReadableStreamDefaultReader {
    read(view) {
      if (!ArrayBuffer.isView(view) || !view.byteLength) return Promise.reject(new TypeError('expected a view'));
      const stream = this._stream;
      return super.read().then((result) => {
        const target = new Uint8Array(view.buffer, view.byteOffset, view.byteLength);
        if (result.done) return { value: target.subarray(0, 0), done: true };
        const chunk = fromRaw(raw(result.value)), count = Math.min(chunk.length, target.length);
        target.set(chunk.subarray(0, count));
        if (count < chunk.length) {
          stream._controller._queue.unshift([chunk.subarray(count), 0]);
          if (stream._state === 'closed') { stream._state = 'readable'; stream._controller._closing = true; }
        }
        return { value: new view.constructor(view.buffer, view.byteOffset, count / (view.BYTES_PER_ELEMENT || 1)), done: false };
      });
    }
  }
  class ReadableStream {
    constructor(source, queuing) {
      source = source || {};
      this._state = 'readable';
      this._reads = [];
      this._reader = null;
      this._disturbed = false;
      const isBytes = source.type === 'bytes';
      if (source.type !== undefined && !isBytes) throw new TypeError('invalid source type');
      const controller = this._controller = new (isBytes ? ReadableByteStreamController : ReadableStreamDefaultController)();
      controller._stream = this;
      controller._source = source;
      strategy(controller, queuing, isBytes ? 0 : 1);
      const started = source.start ? source.start(controller) : undefined;
      Promise.resolve(started).then(() => { controller._started = true; pull(controller); },
        (error) => fail(this, error));
    }
    get locked() { return !!this._reader; }
    getReader(options) {
      return options && options.mode === 'byob' ? new ReadableStreamBYOBReader(this) : new ReadableStreamDefaultReader(this);
    }
    cancel(reason) {
      return this._reader ? Promise.reject(new TypeError('the stream is locked')) : cancel(this, reason);
    }
    tee() {
      const reader = this.getReader(), open = [null, null], gone = defer(), reasons = [];
      let reading = false;
      const both = (f) => open.forEach((controller) => { if (controller) f(controller); });
      const pullBoth = () => {
        if (reading) return;
        reading = true;
        reader.read().then((result) => {
          reading = false;
          both((controller) => (result.done ? controller.close() : controller.enqueue(result.value)));
        }, (error) => both((controller) => controller.error(error)));
      };
      return [0, 1].map((i) => new ReadableStream({
        start(controller) { open[i] = controller; },
        pull: pullBoth,
        cancel(reason) {
          open[i] = null;
          reasons[i] = reason;
          if (!open[0] && !open[1]) reader.cancel(reasons).then(gone.resolve, gone.reject);
          return gone.promise;
        }
      }));
    }
    pipeThrough(pair, options) {
      quiet(this.pipeTo(pair.writable, options));
      return pair.readable;
    }
    pipeTo(target, options) {
      const { preventClose, preventAbort, preventCancel, signal } = options || {};
      if (!(target instanceof WritableStream)) return Promise.reject(new TypeError('expected a WritableStream'));
      if (this.locked || target.locked) return Promise.reject(new TypeError('the stream is locked'));
      const reader = this.getReader(), writer = target.getWriter(), stop = defer();
      quiet(stop.promise);
      if (signal) {
        if (signal.aborted) stop.reject(signal.reason);
        else signal.addEventListener('abort', () => stop.reject(signal.reason));
      }
      writer.closed.catch(stop.reject);
      return (async () => {
        let last;
        try {
          for (;;) {
            await Promise.race([stop.promise, writer.ready]);
            const { value, done } = await Promise.race([stop.promise, reader.read()]);
            if (done) break;
            last = quiet(writer.write(value));
          }
          await last;
          if (!preventClose) await writer.close();
        } catch (error) {
          if (!preventAbort) await quiet(writer.abort(error)).catch(() => {});
          if (!preventCancel) quiet(reader.cancel(error));
          throw error;
        } finally {
          reader.releaseLock();
          writer.releaseLock();
        }
      })();
    }
    async *values(options) {
      const reader = this.getReader();
      let over = false;
      try {
        for (;;) {
          const { value, done } = await reader.read().catch((error) => { over = true; throw error; });
          if (done) { over = true; return; }
          yield value;
        }
      } finally {
        if (!over && !(options && options.preventCancel)) await reader.cancel();
        reader.releaseLock();
      }
    }
    static from(items) {
      const iterator = items[Symbol.asyncIterator] ? items[Symbol.asyncIterator]() : items[Symbol.iterator]();
      return new ReadableStream({
        async pull(controller) {
          const { value, done } = await iterator.next();
          if (done) controller.close();
          else controller.enqueue(await value);
        },
        cancel(reason) { return iterator.return && iterator.return(reason); }
      }, { highWaterMark: 0 });
    }
  }
  ReadableStream.prototype[Symbol.asyncIterator] = ReadableStream.prototype.values;

  class WritableStreamDefaultController {
    constructor(stream) { this._stream = stream; this._abort = new w.AbortController(); }
    get signal() { return this._abort.signal; }
    error(reason) { spoil(this._stream, reason); }
  }
  function advance(stream) {
    if (stream._busy || stream._state !== 'writable' || !stream._queue.length) return;
    const [chunk, size, done, closes] = stream._queue[0], sink = stream._sink;
    stream._busy = true;
    run(closes ? sink.close : sink.write, sink, ...(closes ? [] : [chunk, stream._controller])).then(() => {
      stream._busy = false;
      if (stream._state !== 'writable') return done.reject(stream._error);
      stream._queue.shift();
      stream._total -= size;
      if (closes) { stream._state = 'closed'; stream._closed.resolve(); }
      done.resolve();
      if (room(stream) > 0 || closes) stream._ready.resolve();
      advance(stream);
    }, (error) => { stream._busy = false; spoil(stream, error); });
  }
  function room(stream) { return stream._mark - stream._total; }
  function spoil(stream, error) {
    if (stream._state !== 'writable') return;
    stream._state = 'errored';
    stream._error = error;
    stream._queue.splice(0).forEach((entry) => entry[2].reject(error));
    stream._ready.reject(error);
    stream._ready = defer();
    quiet(stream._ready.promise);
    stream._ready.reject(error);
    stream._closed.reject(error);
    stream._controller._abort.abort(error);
  }
  function put(stream, chunk, closes) {
    if (stream._state === 'errored') return Promise.reject(stream._error);
    if (stream._state === 'closed' || stream._closing) return Promise.reject(new TypeError('the stream is closed'));
    const size = closes ? 0 : stream._size(chunk), done = defer();
    stream._queue.push([chunk, size, done, closes]);
    stream._total += size;
    if (closes) stream._closing = true;
    else if (room(stream) <= 0) { stream._ready = defer(); quiet(stream._ready.promise); }
    advance(stream);
    return done.promise;
  }
  function abort(stream, reason) {
    if (stream._state !== 'writable') return Promise.resolve();
    spoil(stream, reason);
    return run(stream._sink.abort, stream._sink, reason).then(() => undefined);
  }
  class WritableStreamDefaultWriter {
    constructor(stream) {
      if (!(stream instanceof WritableStream)) throw new TypeError('expected a WritableStream');
      if (stream._writer) throw new TypeError('the stream is locked');
      this._stream = stream;
      stream._writer = this;
    }
    _held() {
      if (!this._stream) throw new TypeError('the writer was released');
      return this._stream;
    }
    get closed() { return this._stream ? this._stream._closed.promise : Promise.reject(new TypeError('the writer was released')); }
    get ready() { return this._stream ? this._stream._ready.promise : Promise.reject(new TypeError('the writer was released')); }
    get desiredSize() {
      const stream = this._held();
      return stream._state === 'errored' ? null : stream._state === 'closed' ? 0 : room(stream);
    }
    async write(chunk) { return put(this._held(), chunk, false); }
    async close() { return put(this._held(), undefined, true); }
    async abort(reason) { return abort(this._held(), reason); }
    releaseLock() {
      if (this._stream) this._stream._writer = null;
      this._stream = null;
    }
  }
  class WritableStream {
    constructor(sink, queuing) {
      this._sink = sink = sink || {};
      this._state = 'writable';
      this._writer = null;
      this._busy = true;
      this._closing = false;
      strategy(this, queuing, 1);
      this._closed = defer();
      quiet(this._closed.promise);
      this._ready = defer();
      quiet(this._ready.promise);
      if (this._mark > 0) this._ready.resolve();
      this._controller = new WritableStreamDefaultController(this);
      const started = sink.start ? sink.start(this._controller) : undefined;
      Promise.resolve(started).then(() => { this._busy = false; advance(this); }, (error) => spoil(this, error));
    }
    get locked() { return !!this._writer; }
    getWriter() { return new WritableStreamDefaultWriter(this); }
    async close() { return this.getWriter()._once('close'); }
    async abort(reason) { return this.getWriter()._once('abort', reason); }
  }
  WritableStreamDefaultWriter.prototype._once = function (method, reason) {
    const result = this[method](reason);
    this.releaseLock();
    return result;
  };
  class TransformStreamDefaultController {
    get desiredSize() { return this._out.desiredSize; }
    enqueue(chunk) { this._out.enqueue(chunk); }
    error(reason) { this._out.error(reason); spoil(this._writable, reason); }
    terminate() {
      this._out.close();
      spoil(this._writable, new TypeError('the stream was terminated'));
    }
  }
  class TransformStream {
    constructor(transformer, writing, reading) {
      transformer = transformer || {};
      const controller = new TransformStreamDefaultController();
      let gate = null;
      const open = () => { if (gate) { gate.resolve(); gate = null; } };
      this.readable = new ReadableStream({
        start(out) { controller._out = out; },
        pull: open,
        cancel(reason) {
          spoil(controller._writable, reason);
          open();
          return run(transformer.cancel, transformer, reason);
        }
      }, { highWaterMark: 0, ...reading });
      const out = controller._out, failing = (error) => { out.error(error); throw error; };
      const ready = defer();
      this.writable = controller._writable = new WritableStream({
        start: () => ready.promise,
        async write(chunk) {
          while (out._stream._state === 'readable' && !out._stream._reads.length && !(out.desiredSize > 0)) {
            gate = defer();
            await gate.promise;
          }
          if (!transformer.transform) return controller.enqueue(chunk);
          await run(transformer.transform, transformer, chunk, controller).catch(failing);
        },
        async close() {
          await run(transformer.flush, transformer, controller).catch(failing);
          if (out._stream._state === 'readable' && !out._closing) out.close();
        },
        abort(reason) { out.error(reason); }
      }, writing);
      ready.resolve(run(transformer.start, transformer, controller).catch(failing));
    }
  }
  class TextDecoderStream extends TransformStream {
    constructor(label, options) {
      const decoder = new w.TextDecoder(label, options);
      const push = (text, controller) => { if (text) controller.enqueue(text); };
      super({
        transform(chunk, controller) { push(decoder.decode(chunk, { stream: true }), controller); },
        flush(controller) { push(decoder.decode(), controller); }
      });
      this.encoding = decoder.encoding; this.fatal = decoder.fatal; this.ignoreBOM = decoder.ignoreBOM;
    }
  }
  class TextEncoderStream extends TransformStream {
    constructor() {
      const encoder = new w.TextEncoder();
      let half = '';
      super({
        transform(chunk, controller) {
          let text = half + chunk;
          half = /[\ud800-\udbff]$/.test(text) ? text.slice(-1) : '';
          if (half) text = text.slice(0, -1);
          if (text) controller.enqueue(encoder.encode(text));
        },
        flush(controller) { if (half) controller.enqueue(encoder.encode(half)); }
      });
      this.encoding = 'utf-8';
    }
  }
  // shortcut: unpacks once it has the whole input.
  class DecompressionStream extends TransformStream {
    constructor(format) {
      if (!['gzip', 'deflate', 'deflate-raw'].includes(format)) throw new TypeError('unsupported format ' + format);
      let input = '';
      super({
        transform(chunk) { input += raw(chunk); },
        flush(controller) {
          const out = bytes('inflate', format, input);
          if (out === null) throw new TypeError('the compressed data is not valid');
          if (out) controller.enqueue(fromRaw(out));
        }
      });
    }
  }
  // shortcut: packs once it has the whole input.
  class CompressionStream extends TransformStream {
    constructor(format) {
      if (!['gzip', 'deflate', 'deflate-raw'].includes(format)) throw new TypeError('unsupported format ' + format);
      let input = '';
      super({
        transform(chunk) {
          if (input.length + chunk.byteLength > 32 << 20) throw new RangeError('too much to compress');
          input += raw(chunk);
        },
        flush(controller) { controller.enqueue(fromRaw(bytes('deflate', format, input))); }
      });
    }
  }
  // A body as a stream, and the bytes of a stream as a body.
  Object.defineProperty(web.Body.prototype, 'body', { configurable: true, enumerable: true, get() {
    if (!this._stream && this._body !== null) {
      this._stream = new ReadableStream({ type: 'bytes', pull: (controller) => {
        const all = typeof this._body === 'string' ? new w.TextEncoder().encode(this._body) : this._body.slice();
        if (all.length) controller.enqueue(all);
        controller.close();
      } });
    }
    return this._stream;
  } });
  web.drain = async function (stream) {
    const reader = stream.getReader(), chunks = [];
    for (;;) {
      const { value, done } = await reader.read();
      if (done) return new w.Blob(chunks)._bytes;
      if (!(value instanceof Uint8Array)) throw new TypeError('a body is made of Uint8Array chunks');
      chunks.push(value);
    }
  };
  w.Blob.prototype.stream = function () { return new w.Response(this).body; };
  publishAll({ CountQueuingStrategy, ByteLengthQueuingStrategy, ReadableStreamDefaultController,
    ReadableByteStreamController, ReadableStreamDefaultReader, ReadableStreamBYOBReader, ReadableStream,
    WritableStreamDefaultController, WritableStreamDefaultWriter, WritableStream,
    TransformStreamDefaultController, TransformStream, TextDecoderStream, TextEncoderStream, DecompressionStream,
    CompressionStream });

  // ---- atob and btoa, with the errors of a browser ----
  for (const name of ['atob', 'btoa']) {
    const native = w[name];
    publish(name, function (text) {
      if (!arguments.length) throw new TypeError('1 argument required');
      try { return native(String(text)); } catch (error) {
        throw domError('InvalidCharacterError', name === 'atob' ? 'the string is not base64' : 'the string has characters past U+00FF');
      }
    });
  }

  // ---- crypto.subtle ----
  // shortcut: hashes, HMAC, HKDF, PBKDF2, AES-GCM, AES-CBC and AES-CTR with keys of 128
  // and 256 bits; no public keys.
  class CryptoKey {
    constructor() { throw new TypeError('Illegal constructor'); }
  }
  const secrets = new WeakMap(), sizes = { 'SHA-1': 20, 'SHA-256': 32, 'SHA-384': 48, 'SHA-512': 64 };
  function named(algorithm) {
    const given = typeof algorithm === 'string' ? { name: algorithm } : { ...algorithm };
    given.name = String(given.name).toUpperCase();
    if (given.hash) given.hash = named(given.hash);
    return given;
  }
  function input(data) {
    const text = raw(data);
    if (text === null || data instanceof w.Blob) throw new TypeError('expected an ArrayBuffer or a view');
    return text;
  }
  function output(text, name) {
    if (text === null) throw domError(name || 'OperationError');
    return fromRaw(text).buffer;
  }
  function hashName(name) {
    if (!has(sizes, name)) throw domError('NotSupportedError', 'unsupported hash ' + name);
    return name;
  }
  function makeKey(algorithm, secret, extractable, usages) {
    const key = Object.create(CryptoKey.prototype);
    Object.assign(key, { type: 'secret', extractable: !!extractable, algorithm, usages: Array.from(usages) });
    secrets.set(key, secret);
    return key;
  }
  function secretOf(key, algorithm, usage) {
    if (!(key instanceof CryptoKey)) throw new TypeError('expected a CryptoKey');
    if (key.algorithm.name !== algorithm.name || !key.usages.includes(usage)) {
      throw domError('InvalidAccessError', 'the key is not for this operation');
    }
    return secrets.get(key);
  }
  function crypt(open) {
    return async function (algorithm, key, data) {
      algorithm = named(algorithm);
      const secret = secretOf(key, algorithm, open ? 'decrypt' : 'encrypt'), text = input(data);
      if (algorithm.name === 'AES-GCM') {
        if (algorithm.tagLength !== undefined && algorithm.tagLength !== 128) throw domError('NotSupportedError');
        const extra = algorithm.additionalData ? input(algorithm.additionalData) : '';
        return output(bytes(open ? 'open' : 'seal', 'AES-GCM', secret, input(algorithm.iv), text, extra));
      }
      if (algorithm.name === 'AES-CBC') return output(bytes(open ? 'open' : 'seal', 'AES-CBC', secret, input(algorithm.iv), text));
      return output(bytes('', 'AES-CTR', secret, input(algorithm.counter), text, Number(algorithm.length)));
    };
  }
  class SubtleCrypto {
    async digest(algorithm, data) { return output(bytes('digest', hashName(named(algorithm).name), input(data))); }
    async importKey(format, data, algorithm, extractable, usages) {
      algorithm = named(algorithm);
      let secret;
      if (format === 'raw') secret = input(data);
      else if (format === 'jwk' && data.kty === 'oct') secret = w.atob(data.k.replace(/-/g, '+').replace(/_/g, '/'));
      else throw domError('NotSupportedError', 'unsupported key format');
      const length = secret.length * 8;
      if (/^AES-(GCM|CTR|CBC|KW)$/.test(algorithm.name)) {
        if (length !== 128 && length !== 256) throw domError('DataError', 'unsupported key length');
        algorithm.length = length;
      } else if (algorithm.name === 'HMAC') {
        hashName(algorithm.hash.name);
        algorithm.length = length;
      } else if (algorithm.name !== 'HKDF' && algorithm.name !== 'PBKDF2') {
        throw domError('NotSupportedError', 'unsupported algorithm ' + algorithm.name);
      }
      return makeKey(algorithm, secret, extractable, usages);
    }
    async exportKey(format, key) {
      if (!key.extractable) throw domError('InvalidAccessError', 'the key is not extractable');
      const secret = secrets.get(key);
      if (format === 'raw') return fromRaw(secret).buffer;
      if (format !== 'jwk') throw domError('NotSupportedError', 'unsupported key format');
      const size = key.algorithm.name === 'HMAC' ? 'HS' + key.algorithm.hash.name.slice(4)
        : 'A' + key.algorithm.length + key.algorithm.name.slice(4);
      return { kty: 'oct', alg: size, ext: true, key_ops: key.usages.slice(),
        k: w.btoa(secret).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '') };
    }
    async generateKey(algorithm, extractable, usages) {
      algorithm = named(algorithm);
      const hmac = algorithm.name === 'HMAC';
      const length = algorithm.length || (hmac && (/^SHA-(384|512)$/.test(algorithm.hash.name) ? 1024 : 512));
      if (!length) throw domError('NotSupportedError', 'unsupported algorithm ' + algorithm.name);
      return this.importKey('raw', w.crypto.getRandomValues(new Uint8Array(length / 8)), algorithm, extractable, usages);
    }
    async sign(algorithm, key, data) {
      algorithm = named(algorithm);
      return output(bytes('hmac', key.algorithm.hash.name, secretOf(key, algorithm, 'sign'), input(data)), 'NotSupportedError');
    }
    async verify(algorithm, key, signature, data) {
      algorithm = named(algorithm);
      const right = bytes('hmac', key.algorithm.hash.name, secretOf(key, algorithm, 'verify'), input(data));
      return right !== null && right === input(signature);
    }
    async deriveBits(algorithm, key, length) {
      algorithm = named(algorithm);
      const usage = key.usages && key.usages.includes('deriveKey') ? 'deriveKey' : 'deriveBits';
      const secret = secretOf(key, algorithm, usage), salt = input(algorithm.salt), size = length / 8;
      return output(algorithm.name === 'HKDF'
        ? bytes('hkdf', algorithm.hash.name, secret, salt, input(algorithm.info), size)
        : bytes('pbkdf2', algorithm.hash.name, secret, salt, String(algorithm.iterations), size));
    }
    async deriveKey(algorithm, key, wanted, extractable, usages) {
      wanted = named(wanted);
      const length = wanted.length || sizes[wanted.hash && wanted.hash.name] * 8 || 256;
      return this.importKey('raw', await this.deriveBits(algorithm, key, length), wanted, extractable, usages);
    }
  }
  SubtleCrypto.prototype.encrypt = crypt(false);
  SubtleCrypto.prototype.decrypt = crypt(true);
  class Crypto {
    get subtle() { return subtle; }
  }
  const subtle = new SubtleCrypto();
  Object.setPrototypeOf(w.crypto, Object.assign(Crypto.prototype, { getRandomValues: w.crypto.getRandomValues,
    randomUUID: w.crypto.randomUUID }));
  delete w.crypto.getRandomValues;
  delete w.crypto.randomUUID;
  publishAll({ Crypto, SubtleCrypto, CryptoKey });

  // ---- IndexedDB ----
  // shortcut: databases live as long as the page, like its storage.
  const rank = (key) => (typeof key === 'number' ? 1 : key instanceof Date ? 2 : typeof key === 'string' ? 3
    : key instanceof ArrayBuffer || ArrayBuffer.isView(key) ? 4 : Array.isArray(key) ? 5 : 0);
  const validKey = (key) => (Array.isArray(key) ? key.every(validKey) : rank(key) > 0 && key === key);
  function checkedKey(key) {
    if (!validKey(key) || (key instanceof Date && isNaN(key.getTime()))) throw domError('DataError', 'the key is not valid');
    return key;
  }
  function compare(a, b) {
    const kind = rank(a), other = rank(b);
    if (kind !== other) return kind < other ? -1 : 1;
    if (kind === 5) {
      for (let i = 0; i < a.length && i < b.length; i += 1) {
        const order = compare(a[i], b[i]);
        if (order) return order;
      }
      return Math.sign(a.length - b.length);
    }
    if (kind === 2) { a = a.getTime(); b = b.getTime(); }
    if (kind === 4) { a = raw(a); b = raw(b); }
    return a < b ? -1 : a > b ? 1 : 0;
  }
  // The key at a path in a value, or undefined.
  function keyAt(value, path) {
    if (Array.isArray(path)) {
      const keys = path.map((part) => keyAt(value, part));
      return keys.includes(undefined) ? undefined : keys;
    }
    if (path === '') return value;
    return path.split('.').reduce((at, name) => (at === null || at === undefined ? undefined : at[name]), value);
  }
  class IDBKeyRange {
    constructor(lower, upper, lowerOpen, upperOpen) {
      Object.assign(this, { lower, upper, lowerOpen: !!lowerOpen, upperOpen: !!upperOpen });
    }
    static only(key) { return new IDBKeyRange(checkedKey(key), key); }
    static lowerBound(key, open) { return new IDBKeyRange(checkedKey(key), undefined, open, true); }
    static upperBound(key, open) { return new IDBKeyRange(undefined, checkedKey(key), true, open); }
    static bound(lower, upper, lowerOpen, upperOpen) {
      const order = compare(checkedKey(lower), checkedKey(upper));
      if (order > 0 || (order === 0 && (lowerOpen || upperOpen))) throw domError('DataError', 'the range is empty');
      return new IDBKeyRange(lower, upper, lowerOpen, upperOpen);
    }
    includes(key) {
      const low = this.lower === undefined ? 1 : compare(key, this.lower);
      const high = this.upper === undefined ? -1 : compare(key, this.upper);
      return (low > 0 || (low === 0 && !this.lowerOpen)) && (high < 0 || (high === 0 && !this.upperOpen));
    }
  }
  const everything = new IDBKeyRange();
  const rangeOf = (query) => (query === undefined || query === null ? everything
    : query instanceof IDBKeyRange ? query : IDBKeyRange.only(query));
  // Where an entry goes in a sorted list: the first not before it.
  function place(list, key, primary) {
    let from = 0, to = list.length;
    while (from < to) {
      const middle = (from + to) >> 1, entry = list[middle];
      const order = compare(entry.key, key) || (primary === undefined ? 0 : compare(entry.primary, primary));
      if (order < 0) from = middle + 1;
      else to = middle;
    }
    return from;
  }
  function within(list, range) {
    let at = range.lower === undefined ? 0 : place(list, range.lower);
    const found = [];
    for (; at < list.length; at += 1) {
      if (range.includes(list[at].key)) found.push(list[at]);
      else if (range.upper !== undefined && compare(list[at].key, range.upper) >= 0) break;
    }
    return found;
  }
  function indexList(data, index) {
    if (index.stamp === data.stamp) return index.list;
    const list = [];
    data.records.forEach((record) => {
      const key = keyAt(record.value, index.keyPath);
      const keys = index.multiEntry && Array.isArray(key)
        ? key.filter((k, i) => validKey(k) && key.findIndex((other) => validKey(other) && !compare(k, other)) === i) : [key];
      keys.forEach((k) => { if (k !== undefined && validKey(k)) list.push({ key: k, primary: record.key, value: record.value }); });
    });
    list.sort((a, b) => compare(a.key, b.key) || compare(a.primary, b.primary));
    index.stamp = data.stamp;
    return index.list = list;
  }
  let stamps = 0;
  class DOMStringList extends Array {
    static get [Symbol.species]() { return Array; }
    item(i) { return i in this ? this[i] : null; }
    contains(name) { return this.includes(name); }
  }
  const names = (object) => DOMStringList.from(Object.keys(object).sort());

  class IDBRequest extends w.EventTarget {
    constructor(source, transaction) {
      super();
      Object.assign(this, { source, transaction, readyState: 'pending', onsuccess: null, onerror: null,
        _result: undefined, _error: null });
    }
    $up() { return this.transaction; }
    get result() { this._settled(); return this._result; }
    get error() { this._settled(); return this._error; }
    _settled() { if (this.readyState === 'pending') throw domError('InvalidStateError', 'the request has not finished'); }
  }
  class IDBOpenDBRequest extends IDBRequest {
    constructor() { super(null, null); this.onupgradeneeded = this.onblocked = null; }
  }
  class IDBVersionChangeEvent extends w.Event {
    constructor(type, init) {
      super(type, init);
      this.oldVersion = init ? init.oldVersion || 0 : 0;
      this.newVersion = init && init.newVersion !== undefined ? init.newVersion : null;
    }
  }
  class IDBTransaction extends w.EventTarget {
    constructor(db, scope, mode, options) {
      super();
      Object.assign(this, { db, mode, durability: (options && options.durability) || 'default', error: null,
        oncomplete: null, onabort: null, onerror: null, _scope: scope, _queue: [], _undo: new Map(), _over: false });
      db._data.active.push(this);
      setTimeout(() => this._run(), 0);
    }
    $up() { return this.db; }
    get objectStoreNames() { return DOMStringList.from(this._scope.slice().sort()); }
    objectStore(name) {
      if (this._over) throw domError('InvalidStateError', 'the transaction is over');
      if (!this._scope.includes(name) || !has(this.db._data.stores, name)) {
        throw domError('NotFoundError', "there is no object store '" + name + "' in this transaction");
      }
      return new IDBObjectStore(this, this.db._data.stores[name]);
    }
    _ask(source, work) {
      if (this._over) throw domError('TransactionInactiveError', 'the transaction is over');
      const request = work instanceof IDBRequest ? work : new IDBRequest(source, this);
      this._queue.push([request, source]);
      if (!(work instanceof IDBRequest)) request._work = work;
      return request;
    }
    _write(data) {
      if (this.mode === 'readonly') throw domError('ReadOnlyError', 'the transaction is read-only');
      if (this._over) throw domError('TransactionInactiveError', 'the transaction is over');
      return data;
    }
    _keep(data) {
      if (!this._undo.has(data)) {
        this._undo.set(data, [data.records, data.next]);
        data.records = data.records.slice();
      }
      data.stamp = ++stamps;
    }
    // One at a time over the same stores, unless both only read.
    _waits() {
      const active = this.db._data.active;
      return active.slice(0, active.indexOf(this)).some((other) =>
        (this.mode !== 'readonly' || other.mode !== 'readonly') &&
        other._scope.some((name) => this._scope.includes(name)));
    }
    _run() {
      if (this._over || this._waits()) return;
      while (this._queue.length && !this._over) {
        const [request] = this._queue.shift();
        try {
          request._result = request._work();
          request._error = null;
          request.readyState = 'done';
          dispatch(request, new w.Event('success'), true);
        } catch (error) {
          request._result = undefined;
          request._error = error;
          request.readyState = 'done';
          if (dispatch(request, new w.Event('error', { bubbles: true, cancelable: true }), true)) this._abort(error);
        }
      }
      if (!this._over) this._end('complete');
    }
    commit() {}
    abort() {
      if (this._over) throw domError('InvalidStateError', 'the transaction is over');
      this._abort(null);
    }
    _abort(error) {
      if (this._over) return;
      this.error = error;
      this._undo.forEach(([records, next], data) => { data.records = records; data.next = next; data.stamp = ++stamps; });
      if (this._before) Object.assign(this.db._data, this._before);
      const left = this._queue.splice(0), gone = domError('AbortError', 'the transaction was aborted');
      left.forEach(([request]) => {
        request._error = gone;
        request.readyState = 'done';
        dispatch(request, new w.Event('error', { bubbles: true, cancelable: true }), true);
      });
      this._end('abort');
    }
    _end(type) {
      this._over = true;
      const active = this.db._data.active;
      active.splice(active.indexOf(this), 1);
      dispatch(this, new w.Event(type, { bubbles: type === 'abort' }), true);
      if (this._after) this._after(type);
      active.slice().forEach((other) => setTimeout(() => other._run(), 0));
    }
  }
  // What object stores and indexes read alike.
  class Source {
    _read(query, limit, pick) {
      const range = rangeOf(query);
      return this.transaction._ask(this, () => {
        const found = within(this._list(), range);
        return (limit ? found.slice(0, limit) : found).map(pick);
      });
    }
    _first(query, pick) {
      if (query === undefined || query === null) throw domError('DataError', 'a key is required');
      const range = rangeOf(query);
      return this.transaction._ask(this, () => within(this._list(), range).slice(0, 1).map(pick)[0]);
    }
    get(query) { return this._first(query, (entry) => structuredClone(entry.value)); }
    getKey(query) { return this._first(query, (entry) => entry.primary); }
    getAll(query, limit) { return this._read(query, limit, (entry) => structuredClone(entry.value)); }
    getAllKeys(query, limit) { return this._read(query, limit, (entry) => entry.primary); }
    count(query) {
      const range = rangeOf(query);
      return this.transaction._ask(this, () => within(this._list(), range).length);
    }
    openCursor(query, direction) { return this._cursor(IDBCursorWithValue, query, direction); }
    openKeyCursor(query, direction) { return this._cursor(IDBCursor, query, direction); }
    _cursor(Kind, query, direction) {
      const cursor = new Kind(this, rangeOf(query), direction || 'next');
      return cursor.request = this.transaction._ask(this, () => cursor._step(1));
    }
  }
  class IDBIndex extends Source {
    constructor(store, index) {
      super();
      Object.assign(this, { objectStore: store, name: index.name, keyPath: index.keyPath, unique: index.unique,
        multiEntry: index.multiEntry, transaction: store.transaction, _index: index });
    }
    _list() { return indexList(this.objectStore._data, this._index); }
  }
  class IDBObjectStore extends Source {
    constructor(transaction, data) {
      super();
      Object.assign(this, { transaction, name: data.name, keyPath: data.keyPath, autoIncrement: data.auto, _data: data });
    }
    get indexNames() { return names(this._data.indexes); }
    _list() { return this._data.records; }
    add(value, key) { return this._put(value, key, true); }
    put(value, key) { return this._put(value, key, false); }
    _put(value, key, fresh, source) {
      const data = this.transaction._write(this._data);
      value = structuredClone(value);
      if (data.keyPath !== null) {
        if (key !== undefined) throw domError('DataError', 'the store takes the key from the value');
        key = keyAt(value, data.keyPath);
      }
      if (key !== undefined) key = structuredClone(checkedKey(key));
      else if (!data.auto) throw domError('DataError', 'a key is required');
      return this.transaction._ask(source || this, () => {
        this.transaction._keep(data);
        if (key === undefined) {
          key = data.next++;
          if (data.keyPath !== null) {
            const path = data.keyPath.split('.'), last = path.pop();
            path.reduce((at, name) => at[name] = at[name] || {}, value)[last] = key;
          }
        } else if (typeof key === 'number' && key >= data.next) data.next = Math.floor(key) + 1;
        const at = place(data.records, key), old = data.records[at], taken = old && compare(old.key, key) === 0;
        if (taken && fresh) throw domError('ConstraintError', 'the key already exists');
        Object.values(data.indexes).filter((index) => index.unique).forEach((index) => {
          const wanted = keyAt(value, index.keyPath), list = indexList(data, index);
          (index.multiEntry && Array.isArray(wanted) ? wanted : [wanted]).forEach((k) => {
            const same = k !== undefined && validKey(k) && list[place(list, k)];
            if (same && !compare(same.key, k) && compare(same.primary, key)) {
              throw domError('ConstraintError', "the index '" + index.name + "' already has that key");
            }
          });
        });
        data.records.splice(at, taken ? 1 : 0, { key, primary: key, value });
        data.stamp = ++stamps;
        return key;
      });
    }
    delete(query) {
      const data = this.transaction._write(this._data), range = rangeOf(query);
      if (range === everything) throw domError('DataError', 'a key is required');
      return this.transaction._ask(this, () => {
        this.transaction._keep(data);
        data.records = data.records.filter((record) => !range.includes(record.key));
      });
    }
    clear() {
      const data = this.transaction._write(this._data);
      return this.transaction._ask(this, () => { this.transaction._keep(data); data.records = []; });
    }
    index(name) {
      if (!has(this._data.indexes, name)) throw domError('NotFoundError', "there is no index '" + name + "'");
      return new IDBIndex(this, this._data.indexes[name]);
    }
    createIndex(name, keyPath, options) {
      this.transaction.db._upgrading();
      name = String(name);
      if (has(this._data.indexes, name)) throw domError('ConstraintError', "the index '" + name + "' already exists");
      const { unique, multiEntry } = options || {};
      this._data.indexes[name] = { name, keyPath: Array.isArray(keyPath) ? keyPath.map(String) : String(keyPath),
        unique: !!unique, multiEntry: !!multiEntry, stamp: -1, list: [] };
      return this.index(name);
    }
    deleteIndex(name) {
      this.transaction.db._upgrading();
      this.index(name);
      delete this._data.indexes[name];
    }
  }
  class IDBCursor {
    constructor(source, range, direction) {
      Object.assign(this, { source, direction, key: undefined, primaryKey: undefined, _range: range });
    }
    _step(count, key, primary) {
      const stamp = this._store()._data.stamp, back = this.direction.startsWith('prev');
      if (this._stamp !== stamp) { this._stamp = stamp; this._seen = within(this.source._list(), this._range); }
      const list = this._seen;
      const unique = this.direction.endsWith('unique');
      let entry = null, at = back ? list.length - 1 : 0;
      if (this.key !== undefined) {
        at = place(list, this.key, this.primaryKey);
        if (back) at -= 1;
        else if (at < list.length && !compare(list[at].key, this.key) && !compare(list[at].primary, this.primaryKey)) at += 1;
      }
      let last = this.key;
      for (; at >= 0 && at < list.length; at += back ? -1 : 1) {
        const candidate = list[at];
        if (unique && last !== undefined && compare(candidate.key, last) === 0) continue;
        if (key !== undefined) {
          const order = compare(candidate.key, key) || (primary === undefined ? 0 : compare(candidate.primary, primary));
          if (back ? order > 0 : order < 0) continue;
        }
        last = candidate.key;
        count -= 1;
        if (!count) { entry = candidate; break; }
      }
      if (!entry) { this.key = this.primaryKey = this.value = undefined; this._done = true; return null; }
      if (back && unique) entry = list[place(list, entry.key)];
      this.key = entry.key;
      this.primaryKey = entry.primary;
      if (this instanceof IDBCursorWithValue) this.value = structuredClone(entry.value);
      this._waiting = false;
      return this;
    }
    _move(...step) {
      if (this._waiting || this._done) throw domError('InvalidStateError', 'the cursor is moving or past the end');
      this.source.transaction._ask(this.source, this.request);
      this._waiting = true;
      this.request.readyState = 'pending';
      this.request._work = () => this._step(...step);
    }
    advance(count) {
      if (!(count > 0)) throw new TypeError('the count must be positive');
      this._move(count);
    }
    continue(key) { this._move(1, key); }
    continuePrimaryKey(key, primary) { this._move(1, key, primary); }
    _store() { return this.source.objectStore || this.source; }
    update(value) {
      const store = this._store();
      return store._put(value, store.keyPath === null ? this.primaryKey : undefined, false, this);
    }
    delete() { return this._store().delete(this.primaryKey); }
  }
  class IDBCursorWithValue extends IDBCursor {}
  class IDBDatabase extends w.EventTarget {
    constructor(data) {
      super();
      Object.assign(this, { name: data.name, version: data.version, _data: data, _closed: false,
        onabort: null, onclose: null, onerror: null, onversionchange: null });
      data.open.push(this);
    }
    get objectStoreNames() { return names(this._data.stores); }
    _upgrading() {
      if (!this._upgrade || this._upgrade._over) throw domError('InvalidStateError', 'only while the version changes');
    }
    createObjectStore(name, options) {
      this._upgrading();
      name = String(name);
      const stores = this._data.stores, { keyPath = null, autoIncrement = false } = options || {};
      if (has(stores, name)) throw domError('ConstraintError', "the object store '" + name + "' already exists");
      stores[name] = { name, keyPath: keyPath === null || Array.isArray(keyPath) ? keyPath : String(keyPath),
        auto: !!autoIncrement, next: 1, records: [], indexes: {}, stamp: ++stamps };
      this._upgrade._scope.push(name);
      return this._upgrade.objectStore(name);
    }
    deleteObjectStore(name) {
      this._upgrading();
      if (!has(this._data.stores, name)) throw domError('NotFoundError', "there is no object store '" + name + "'");
      delete this._data.stores[name];
      this._upgrade._scope.splice(this._upgrade._scope.indexOf(name), 1);
    }
    transaction(scope, mode, options) {
      if (this._closed) throw domError('InvalidStateError', 'the database is closed');
      scope = typeof scope === 'string' ? [scope] : Array.from(scope, String);
      if (!scope.length) throw domError('InvalidAccessError', 'no object store was named');
      scope.forEach((name) => {
        if (!has(this._data.stores, name)) throw domError('NotFoundError', "there is no object store '" + name + "'");
      });
      mode = mode || 'readonly';
      if (mode !== 'readonly' && mode !== 'readwrite') throw new TypeError('invalid mode');
      return new IDBTransaction(this, scope, mode, options);
    }
    close() {
      if (this._closed) return;
      this._closed = true;
      const data = this._data;
      data.open = data.open.filter((db) => db !== this);
      if (!data.open.length) data.waiting.splice(0).forEach((next) => setTimeout(next, 0));
    }
  }
  const databases = {};
  // Others that hold the database are asked to let go of it, and waited for.
  function alone(data, request, newVersion, next) {
    if (data.open.length) {
      const change = { oldVersion: data.version, newVersion };
      data.open.slice().forEach((db) => dispatch(db, new IDBVersionChangeEvent('versionchange', change), true));
      if (data.open.length) {
        dispatch(request, new IDBVersionChangeEvent('blocked', change), true);
        data.waiting.push(() => alone(data, request, newVersion, next));
        return;
      }
    }
    next();
  }
  function settle(request, result, error, event) {
    request.readyState = 'done';
    request._result = result;
    request._error = error;
    dispatch(request, event || new w.Event(error ? 'error' : 'success', { bubbles: !!error, cancelable: !!error }), true);
  }
  class IDBFactory {
    open(name, version) {
      name = String(name);
      if (version !== undefined && !(Math.floor(version) >= 1)) throw new TypeError('the version must be positive');
      const request = new IDBOpenDBRequest();
      setTimeout(() => {
        const fresh = !has(databases, name);
        const data = fresh ? databases[name] = { name, version: 0, stores: {}, active: [], open: [], waiting: [] } : databases[name];
        const wanted = version === undefined ? data.version || 1 : Math.floor(version);
        if (wanted < data.version) return settle(request, undefined, domError('VersionError', 'a newer version exists'));
        if (wanted === data.version) return settle(request, new IDBDatabase(data), null);
        alone(data, request, wanted, () => {
          const before = { version: data.version, stores: {} };
          Object.keys(data.stores).forEach((key) => {
            before.stores[key] = { ...data.stores[key], indexes: { ...data.stores[key].indexes } };
          });
          data.version = wanted;
          const db = new IDBDatabase(data);
          const upgrade = db._upgrade = request.transaction = new IDBTransaction(db, Object.keys(data.stores), 'versionchange');
          upgrade._before = before;
          upgrade._after = (type) => {
            request.transaction = null;
            if (type === 'complete') return settle(request, db, null);
            db.close();
            if (!before.version) delete databases[name];
            settle(request, undefined, domError('AbortError', 'the version change was aborted'));
          };
          settle(request, db, null,
            new IDBVersionChangeEvent('upgradeneeded', { oldVersion: before.version, newVersion: wanted }));
        });
      }, 0);
      return request;
    }
    deleteDatabase(name) {
      name = String(name);
      const request = new IDBOpenDBRequest();
      setTimeout(() => {
        const data = databases[name];
        if (!data) return settle(request, undefined, null);
        alone(data, request, null, () => {
          delete databases[name];
          settle(request, undefined, null, new IDBVersionChangeEvent('success', { oldVersion: data.version }));
        });
      }, 0);
      return request;
    }
    async databases() { return Object.values(databases).map(({ name, version }) => ({ name, version })); }
    cmp(a, b) { return compare(checkedKey(a), checkedKey(b)); }
  }
  publishAll({ DOMStringList, IDBKeyRange, IDBRequest, IDBOpenDBRequest, IDBVersionChangeEvent, IDBTransaction,
    IDBIndex, IDBObjectStore, IDBCursor, IDBCursorWithValue, IDBDatabase, IDBFactory, indexedDB: new IDBFactory() });

  // ---- caches ----
  // shortcut: they live as long as the page.
  const requestOf = (from) => (from instanceof w.Request ? from : new w.Request(from));
  class Cache {
    constructor() { this._list = []; }
    _find(query, options) {
      const { ignoreSearch, ignoreMethod } = options || {}, wanted = requestOf(query);
      const address = (url) => (ignoreSearch ? url.split('#')[0].split('?')[0] : url.split('#')[0]);
      if (wanted.method !== 'GET' && !ignoreMethod) return [];
      return this._list.filter(([request]) => address(request.url) === address(wanted.url));
    }
    async match(query, options) { return (await this.matchAll(query, options))[0]; }
    async matchAll(query, options) {
      return (query === undefined ? this._list : this._find(query, options)).map((entry) => entry[1].clone());
    }
    async keys(query, options) { return (query === undefined ? this._list : this._find(query, options)).map((entry) => entry[0]); }
    async put(query, response) {
      const request = requestOf(query);
      if (request.method !== 'GET' || response.status === 206) throw new TypeError('the response cannot be cached');
      const kept = new w.Response(await response.bytes(), response);
      kept.url = response.url;
      await this.delete(request);
      this._list.push([request, kept]);
    }
    async add(query) { return this.addAll([query]); }
    async addAll(queries) {
      const answers = await Promise.all(Array.from(queries, async (query) => {
        const response = await w.fetch(query);
        if (!response.ok) throw new TypeError('the request failed');
        return [query, response];
      }));
      await Promise.all(answers.map(([query, response]) => this.put(query, response)));
    }
    async delete(query, options) {
      const gone = this._find(query, options);
      this._list = this._list.filter((entry) => !gone.includes(entry));
      return gone.length > 0;
    }
  }
  class CacheStorage {
    constructor() { this._all = new Map(); }
    async open(name) {
      if (!this._all.has(name)) this._all.set(name, new Cache());
      return this._all.get(name);
    }
    async has(name) { return this._all.has(name); }
    async delete(name) { return this._all.delete(name); }
    async keys() { return Array.from(this._all.keys()); }
    async match(query, options) {
      for (const cache of this._all.values()) {
        const found = await cache.match(query, options);
        if (found) return found;
      }
      return undefined;
    }
  }
  publishAll({ Cache, CacheStorage, caches: new CacheStorage() });

  // ---- BroadcastChannel, Worker, EventSource ----
  // shortcut: there is one page, so a channel reaches only its own.
  const channels = [];
  class BroadcastChannel extends w.EventTarget {
    constructor(name) {
      super();
      this.name = String(name);
      this.onmessage = this.onmessageerror = null;
      channels.push(this);
    }
    postMessage(data) {
      if (!channels.includes(this)) throw domError('InvalidStateError', 'the channel is closed');
      channels.forEach((other) => {
        if (other === this || other.name !== this.name) return;
        const copy = structuredClone(data);
        setTimeout(() => {
          if (channels.includes(other)) other.dispatchEvent(new w.MessageEvent('message', { data: copy, origin: w.origin }));
        }, 0);
      });
    }
    close() { if (channels.includes(this)) channels.splice(channels.indexOf(this), 1); }
  }
  // shortcut: a worker takes turns with the page on the same thread and sees
  // its built-ins; what it declares at the top is not on `self`; no imports.
  const hidden = ['document', 'window', 'parent', 'top', 'frames', 'localStorage', 'sessionStorage', 'history', 'alert'];
  class Worker extends w.EventTarget {
    constructor(address, options) {
      super();
      this.onmessage = this.onerror = this.onmessageerror = null;
      const url = web.pageUrl(address), worker = this;
      if (!/^(blob|data):/.test(url) && new w.URL(url).origin !== new w.URL(web.pageUrl('')).origin) {
        throw domError('SecurityError', 'the script of a worker must be of the same origin');
      }
      const inside = new w.EventTarget(), own = Object.create(null);
      const post = (target, data) => {
        const copy = structuredClone(data);
        setTimeout(() => { if (!worker._dead) target.dispatchEvent(new w.MessageEvent('message', { data: copy })); }, 0);
      };
      const execute = (code) => {
        new Function('$scope', 'with ($scope) { (function () {' + code + '\n}).call($scope); }')(scope);
      };
      const scope = new Proxy(own, {
        has: () => true,
        get: (_, key) => (key in own ? own[key] : hidden.includes(key) || typeof key === 'symbol' ? undefined : w[key]),
        set: (_, key, value) => { own[key] = value; return true; }
      });
      ['addEventListener', 'removeEventListener', 'dispatchEvent'].forEach((name) => { own[name] = inside[name].bind(inside); });
      ['message', 'error', 'messageerror'].forEach((type) => {
        Object.defineProperty(inside, 'on' + type, { get: () => own['on' + type] });
      });
      Object.assign(own, { self: scope, globalThis: scope, name: String((options && options.name) || ''),
        onmessage: null, location: new w.URL(url),
        postMessage: (data) => post(worker, data),
        close: () => worker.terminate(),
        importScripts: (...urls) => urls.forEach((from) => {
          const kept = web.local(new w.URL(from, url).href);
          if (!kept) throw domError('NetworkError', 'a worker can only import what the page holds');
          execute(new w.TextDecoder().decode(kept._bytes));
        }) });
      this._dead = false;
      this._ready = false;
      this._inbox = [];
      this._post = (data) => post(inside, data);
      w.fetch(url).then((response) => {
        if (!response.ok) throw domError('NetworkError', 'the script of the worker did not load');
        return response.text();
      }).then((code) => {
        if (this._dead) return;
        execute(code);
        this._ready = true;
        this._inbox.splice(0).forEach(this._post);
      }).catch((error) => {
        const event = new w.ErrorEvent('error', { message: String(error), error, cancelable: true });
        if (this.dispatchEvent(event)) report(error, 'worker');
      });
    }
    postMessage(data) {
      if (this._ready) this._post(data);
      else this._inbox.push(structuredClone(data));
    }
    terminate() { this._dead = true; }
  }
  // shortcut: the host only hands over whole answers and these never end, so
  // every connection fails; when it can stream, read `text/event-stream`.
  class EventSource extends w.EventTarget {
    constructor(url, options) {
      super();
      this.url = web.pageUrl(url);
      this.withCredentials = !!(options && options.withCredentials);
      this.readyState = 0;
      this.onopen = this.onmessage = this.onerror = null;
      setTimeout(() => {
        if (this.readyState === 2) return;
        this.readyState = 2;
        this.dispatchEvent(new w.Event('error'));
      }, 0);
    }
    close() { this.readyState = 2; }
  }
  ['CONNECTING', 'OPEN', 'CLOSED'].forEach((name, i) => { EventSource[name] = EventSource.prototype[name] = i; });
  publishAll({ BroadcastChannel, Worker, EventSource });

  // ---- matrices, pixels, drag data, notifications ----
  const identity = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1];
  // Two matrices by columns, `a` applied last.
  function multiply(a, b) {
    return identity.map((_, i) => {
      const row = i % 4, column = i - row;
      return a[row] * b[column] + a[row + 4] * b[column + 1] + a[row + 8] * b[column + 2] + a[row + 12] * b[column + 3];
    });
  }
  function parseTransform(text) {
    let out = identity;
    const list = String(text).trim();
    if (!list || list === 'none') return out;
    for (const [, name, body] of list.matchAll(/([a-z0-9]+)\(([^)]*)\)/gi)) {
      const v = body.split(/[\s,]+/).filter(Boolean).map((part) => {
        const number = parseFloat(part);
        return /rad$/.test(part) ? number * 180 / Math.PI : /turn$/.test(part) ? number * 360 : number;
      });
      const step = new DOMMatrix();
      if (name === 'matrix' || name === 'matrix3d') step._load(v);
      else if (name === 'translate' || name === 'translate3d') step.translateSelf(v[0], v[1], v[2]);
      else if (name === 'translateX') step.translateSelf(v[0]);
      else if (name === 'translateY') step.translateSelf(0, v[0]);
      else if (name === 'translateZ') step.translateSelf(0, 0, v[0]);
      else if (name === 'scale' || name === 'scale3d') step.scaleSelf(v[0], v[1], v[2]);
      else if (name === 'scaleX') step.scaleSelf(v[0], 1);
      else if (name === 'scaleY') step.scaleSelf(1, v[0]);
      else if (name === 'rotate' || name === 'rotateZ') step.rotateSelf(v[0]);
      else if (name === 'rotateX') step.rotateAxisAngleSelf(1, 0, 0, v[0]);
      else if (name === 'rotateY') step.rotateAxisAngleSelf(0, 1, 0, v[0]);
      else if (name === 'skewX') step.skewXSelf(v[0]);
      else if (name === 'skewY') step.skewYSelf(v[0]);
      else throw domError('SyntaxError', 'invalid transform ' + name);
      out = multiply(out, step._m);
    }
    return out;
  }
  class DOMMatrixReadOnly {
    constructor(init) {
      this._m = identity.slice();
      if (typeof init === 'string') this._m = parseTransform(init).slice();
      else if (init !== undefined) this._load(Array.from(init));
    }
    _load(v) {
      if (v.length === 6) this._m = [v[0], v[1], 0, 0, v[2], v[3], 0, 0, 0, 0, 1, 0, v[4], v[5], 0, 1];
      else if (v.length === 16) this._m = v.map(Number);
      else throw new TypeError('a matrix has 6 or 16 numbers');
    }
    get is2D() { return [2, 3, 6, 7, 8, 9, 11, 14].every((i) => this._m[i] === 0) && this._m[10] === 1 && this._m[15] === 1; }
    get isIdentity() { return this._m.every((value, i) => value === identity[i]); }
    static fromMatrix(other) { return new this(matrixOf(other)._m); }
    static fromFloat32Array(array) { return new this(array); }
    static fromFloat64Array(array) { return new this(array); }
    inverse() { return new DOMMatrix(this._m).invertSelf(); }
    flipX() { return this.scale(-1, 1); }
    flipY() { return this.scale(1, -1); }
    transformPoint(point) {
      const { x = 0, y = 0, z = 0, w: q = 1 } = point || {}, m = this._m;
      return new w.DOMPoint(...[0, 1, 2, 3].map((i) => m[i] * x + m[i + 4] * y + m[i + 8] * z + m[i + 12] * q));
    }
    toFloat32Array() { return new Float32Array(this._m); }
    toFloat64Array() { return new Float64Array(this._m); }
    toString() {
      const m = this._m;
      return this.is2D ? 'matrix(' + [m[0], m[1], m[4], m[5], m[12], m[13]].join(', ') + ')' : 'matrix3d(' + m.join(', ') + ')';
    }
    toJSON() {
      const out = { is2D: this.is2D, isIdentity: this.isIdentity };
      fields.forEach(([name, i]) => { out[name] = this._m[i]; });
      return out;
    }
  }
  function matrixOf(other) {
    if (other instanceof DOMMatrixReadOnly) return other;
    const out = new DOMMatrix();
    fields.forEach(([name, i]) => { if (other && other[name] !== undefined) out._m[i] = Number(other[name]); });
    return out;
  }
  class DOMMatrix extends DOMMatrixReadOnly {
    multiplySelf(other) { this._m = multiply(this._m, matrixOf(other)._m); return this; }
    preMultiplySelf(other) { this._m = multiply(matrixOf(other)._m, this._m); return this; }
    translateSelf(x = 0, y = 0, z = 0) {
      return this.multiplySelf(new DOMMatrix([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, x, y, z, 1]));
    }
    scaleSelf(x = 1, y = x, z = 1, ox = 0, oy = 0, oz = 0) {
      return this.translateSelf(ox, oy, oz).multiplySelf(new DOMMatrix([x, 0, 0, 0, 0, y, 0, 0, 0, 0, z, 0, 0, 0, 0, 1]))
        .translateSelf(-ox, -oy, -oz);
    }
    scale3dSelf(scale, ox, oy, oz) { return this.scaleSelf(scale, scale, scale, ox, oy, oz); }
    rotateSelf(x = 0, y, z) {
      if (y === undefined && z === undefined) { z = x; x = 0; }
      return this.rotateAxisAngleSelf(0, 0, 1, z || 0).rotateAxisAngleSelf(0, 1, 0, y || 0).rotateAxisAngleSelf(1, 0, 0, x);
    }
    rotateFromVectorSelf(x = 0, y = 0) { return this.rotateSelf(Math.atan2(y, x) * 180 / Math.PI); }
    rotateAxisAngleSelf(x = 0, y = 0, z = 0, angle = 0) {
      const size = Math.hypot(x, y, z);
      if (!size || !angle) return this;
      x /= size; y /= size; z /= size;
      const quarter = angle % 90 === 0 ? ((angle / 90) % 4 + 4) % 4 : -1;
      const s = quarter < 0 ? Math.sin(angle * Math.PI / 180) : [0, 1, 0, -1][quarter];
      const c = quarter < 0 ? Math.cos(angle * Math.PI / 180) : [1, 0, -1, 0][quarter], t = 1 - c;
      return this.multiplySelf(new DOMMatrix([t * x * x + c, t * x * y + s * z, t * x * z - s * y, 0,
        t * x * y - s * z, t * y * y + c, t * y * z + s * x, 0, t * x * z + s * y, t * y * z - s * x, t * z * z + c, 0,
        0, 0, 0, 1]));
    }
    skewXSelf(angle = 0) { return this.multiplySelf(new DOMMatrix([1, 0, Math.tan(angle * Math.PI / 180), 1, 0, 0])); }
    skewYSelf(angle = 0) { return this.multiplySelf(new DOMMatrix([1, Math.tan(angle * Math.PI / 180), 0, 1, 0, 0])); }
    setMatrixValue(text) { this._m = parseTransform(text).slice(); return this; }
    // Gauss-Jordan; one that cannot be inverted is all NaN.
    invertSelf() {
      const rows = [0, 1, 2, 3].map((r) => [0, 1, 2, 3].map((c) => this._m[r + c * 4]).concat([0, 1, 2, 3].map((c) => +(r === c))));
      for (let c = 0; c < 4; c += 1) {
        const pivot = [0, 1, 2, 3].slice(c).reduce((best, r) => (Math.abs(rows[r][c]) > Math.abs(rows[best][c]) ? r : best), c);
        if (!rows[pivot][c]) { this._m = identity.map(() => NaN); return this; }
        [rows[c], rows[pivot]] = [rows[pivot], rows[c]];
        const by = rows[c][c];
        rows[c] = rows[c].map((value) => value / by);
        rows.forEach((row, r) => {
          if (r !== c) { const times = row[c]; rows[r] = row.map((value, i) => value - times * rows[c][i]); }
        });
      }
      this._m = identity.map((_, i) => rows[i % 4][4 + Math.floor(i / 4)] + 0);
      return this;
    }
  }
  const fields = [['a', 0], ['b', 1], ['c', 4], ['d', 5], ['e', 12], ['f', 13]];
  identity.forEach((_, i) => fields.push(['m' + (Math.floor(i / 4) + 1) + (i % 4 + 1), i]));
  fields.forEach(([name, i]) => {
    const get = function () { return this._m[i]; };
    Object.defineProperty(DOMMatrixReadOnly.prototype, name, { configurable: true, enumerable: true, get });
    Object.defineProperty(DOMMatrix.prototype, name, { configurable: true, enumerable: true, get,
      set(value) { this._m[i] = Number(value); } });
  });
  // Each `…Self` has its twin that leaves the matrix alone.
  ['multiply', 'translate', 'scale', 'scale3d', 'rotate', 'rotateFromVector', 'rotateAxisAngle', 'skewX', 'skewY'].forEach((name) => {
    Object.defineProperty(DOMMatrixReadOnly.prototype, name, { configurable: true, writable: true,
      value(...args) { return new DOMMatrix(this._m)[name + 'Self'](...args); } });
  });
  class ImageData {
    constructor(data, width, height) {
      const given = data instanceof Uint8ClampedArray;
      if (!given) { height = width; width = data; }
      width >>>= 0;
      if (!width) throw domError('IndexSizeError', 'the size is zero');
      if (given && (data.length % (width * 4) || (height !== undefined && data.length !== width * height * 4))) {
        throw domError('InvalidStateError', 'the data does not fit the size');
      }
      height = given ? data.length / width / 4 : height >>> 0;
      if (!height) throw domError('IndexSizeError', 'the size is zero');
      Object.assign(this, { data: given ? data : new Uint8ClampedArray(width * height * 4), width, height, colorSpace: 'srgb' });
    }
  }
  class DataTransfer {
    constructor() {
      Object.assign(this, { dropEffect: 'none', effectAllowed: 'all', files: [], _data: {} });
    }
    get types() { return Object.keys(this._data); }
    get items() {
      return this.types.map((type) => ({ kind: 'string', type, getAsFile: () => null,
        getAsString: (take) => { setTimeout(take, 0, this._data[type]); } }));
    }
    _type(type) {
      type = String(type).toLowerCase();
      return type === 'text' ? 'text/plain' : type === 'url' ? 'text/uri-list' : type;
    }
    setData(type, data) { this._data[this._type(type)] = String(data); }
    getData(type) { return has(this._data, this._type(type)) ? this._data[this._type(type)] : ''; }
    clearData(type) { if (type === undefined) this._data = {}; else delete this._data[this._type(type)]; }
    setDragImage() {}
  }
  // There is nowhere to show one, and a page is told so.
  class Notification extends w.EventTarget {
    constructor(title, options) {
      super();
      Object.assign(this, { title: String(title), body: '', onclick: null, onclose: null, onerror: null, onshow: null }, options);
      setTimeout(() => this.dispatchEvent(new w.Event('error')), 0);
    }
    close() {}
    static get permission() { return 'denied'; }
    static async requestPermission(then) { if (then) then('denied'); return 'denied'; }
  }
  publishAll({ DOMMatrixReadOnly, DOMMatrix, WebKitCSSMatrix: DOMMatrix, ImageData, DataTransfer, Notification });
})(window);
