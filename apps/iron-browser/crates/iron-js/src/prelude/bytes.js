// Run on first use: see `lazily` in prelude.js.
(function (h) {
  var add = h.add;
  var proto = Object.getPrototypeOf(Uint8Array.prototype);
  var tag = Object.getOwnPropertyDescriptor(proto, Symbol.toStringTag).get;
  var measure = Object.getOwnPropertyDescriptor(proto, 'length').get;
  var validate = proto.keys;
  var table = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  function mine(it) {
    if (tag.call(it) !== 'Uint8Array') throw new TypeError('not a Uint8Array');
  }
  function string(text) {
    if (typeof text !== 'string') throw new TypeError('expected a string');
  }
  function bag(options) {
    if (options === undefined) return {};
    if (options === null || typeof options !== 'object' && typeof options !== 'function') {
      throw new TypeError('options must be an object');
    }
    return options;
  }
  function pick(value, names) {
    if (value === undefined) return names[0];
    if (!names.includes(value)) throw new TypeError('unknown option value');
    return value;
  }
  function decodeOptions(options) {
    options = bag(options);
    return [pick(options.alphabet, ['base64', 'base64url']),
      pick(options.lastChunkHandling, ['loose', 'strict', 'stop-before-partial'])];
  }
  // What the text holds, up to `max` bytes, and where it went wrong if it did.
  function decode(text, alphabet, last, max) {
    var out = [], chunk = [], read = 0, at = 0, end = text.length;
    function done(upTo) { return { read: upTo, out } }
    function bad() { return { read, out, error: new SyntaxError('invalid base64') } }
    function space() { while (at < end && ' \t\n\f\r'.includes(text[at])) at++ }
    function flush() {
      var n = chunk.length, bits = 0;
      for (var i = 0; i < 4; i++) bits = bits * 64 + (chunk[i] || 0);
      if (last === 'strict' && n < 4 && bits % (n === 2 ? 65536 : 256)) return false;
      for (var j = 0; j < n - 1; j++) out.push(bits >> (16 - 8 * j) & 255);
      return true;
    }
    if (max === 0) return done(0);
    for (;;) {
      space();
      if (at === end) {
        if (chunk.length) {
          if (last === 'stop-before-partial') return done(read);
          if (last === 'strict' || chunk.length === 1) return bad();
          flush();
        }
        return done(end);
      }
      var c = text[at++];
      if (c === '=') {
        if (chunk.length < 2) return bad();
        space();
        if (chunk.length === 2) {
          if (at === end) return last === 'stop-before-partial' ? done(read) : bad();
          if (text[at] === '=') { at++; space() }
        }
        if (at < end || !flush()) return bad();
        return done(end);
      }
      if (alphabet === 'base64url') {
        if (c === '+' || c === '/') return bad();
        c = c === '-' ? '+' : c === '_' ? '/' : c;
      }
      var value = table.indexOf(c);
      if (value < 0) return bad();
      var room = max - out.length;
      if (room === 1 && chunk.length === 2 || room === 2 && chunk.length === 3) return done(read);
      chunk.push(value);
      if (chunk.length === 4) {
        flush();
        chunk = [];
        read = at;
        if (out.length === max) return done(read);
      }
    }
  }
  function unhex(text, max) {
    var out = [], read = 0;
    function bad() { return { read, out, error: new SyntaxError('invalid hex') } }
    if (text.length % 2) return bad();
    while (read < text.length && out.length < max) {
      var pair = text.slice(read, read + 2);
      if (!/^[0-9a-fA-F]{2}$/.test(pair)) return bad();
      out.push(parseInt(pair, 16));
      read += 2;
    }
    return { read, out };
  }
  function whole(found) {
    if (found.error) throw found.error;
    return new Uint8Array(found.out);
  }
  // Writes into `target`; what came before a mistake stays written.
  function into(target, found) {
    var out = found.out;
    for (var i = 0; i < out.length; i++) target[i] = out[i];
    if (found.error) throw found.error;
    return { read: found.read, written: out.length };
  }
  add(Uint8Array, {
    fromBase64(text, options = undefined) {
      string(text);
      var [alphabet, last] = decodeOptions(options);
      return whole(decode(text, alphabet, last, Infinity));
    },
    fromHex(text) {
      string(text);
      return whole(unhex(text, Infinity));
    },
  });
  add(Uint8Array.prototype, {
    setFromBase64(text, options = undefined) {
      mine(this);
      string(text);
      var [alphabet, last] = decodeOptions(options);
      validate.call(this);
      return into(this, decode(text, alphabet, last, measure.call(this)));
    },
    setFromHex(text) {
      mine(this);
      string(text);
      validate.call(this);
      var max = measure.call(this);
      if (text.length % 2) throw new SyntaxError('invalid hex');
      return into(this, unhex(text, max));
    },
    toBase64(options = undefined) {
      mine(this);
      options = bag(options);
      var alphabet = pick(options.alphabet, ['base64', 'base64url']);
      var omit = !!options.omitPadding;
      validate.call(this);
      var parts = [];
      for (var i = 0, n = measure.call(this); i < n; i++) parts.push(String.fromCharCode(this[i]));
      var text = btoa(parts.join(''));
      if (alphabet === 'base64url') text = text.replace(/\+/g, '-').replace(/\//g, '_');
      return omit ? text.replace(/=+$/, '') : text;
    },
    toHex() {
      mine(this);
      validate.call(this);
      var parts = [];
      for (var i = 0, n = measure.call(this); i < n; i++) parts.push(this[i].toString(16).padStart(2, '0'));
      return parts.join('');
    },
  });
  function hex(c) {
    var code = c.charCodeAt(0);
    return code < 256 ? '\\x' + code.toString(16).padStart(2, '0')
      : '\\u' + code.toString(16).padStart(4, '0');
  }
  add(RegExp, {
    escape(text) {
      if (typeof text !== 'string') throw new TypeError('RegExp.escape needs a string');
      return text
        .replace(/[\^$\\.*+?()[\]{}|\/]/g, '\\$&')
        .replace(/[,\-=<>#&!%:;@~'"` ]/g, hex)
        .replace(/[\n\r\t\v\f]/g, function (c) {
          return { '\n': '\\n', '\r': '\\r', '\t': '\\t', '\v': '\\v', '\f': '\\f' }[c];
        })
        .replace(/[\s\ud800-\udfff]/g, function (c) { return c === ' ' ? c : hex(c) })
        .replace(/^[0-9A-Za-z]/, hex);
    },
  });


})
