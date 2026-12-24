// Run on first use: see `lazily` in prelude.js.
(function (h) {
  var add = h.add;
  function bytes(length, read) {
    var out = new Uint8Array(length);
    for (var i = 0; i < length; i++) out[i] = read(i);
    return out;
  }
  add(Uint8Array, {
    fromBase64(text, options) {
      if (options && options.alphabet === 'base64url') {
        text = text.replace(/-/g, '+').replace(/_/g, '/');
      }
      try {
        text = atob(text);
      } catch (error) {
        throw new SyntaxError('invalid base64');
      }
      return bytes(text.length, function (i) { return text.charCodeAt(i) });
    },
    fromHex(text) {
      if (text.length % 2 || /[^0-9a-f]/i.test(text)) throw new SyntaxError('invalid hex');
      return bytes(text.length / 2, function (i) { return parseInt(text.substr(i * 2, 2), 16) });
    },
  });
  add(Uint8Array.prototype, {
    toBase64(options) {
      var parts = [];
      for (var byte of this) parts.push(String.fromCharCode(byte));
      var text = btoa(parts.join(''));
      if (options && options.alphabet === 'base64url') {
        text = text.replace(/\+/g, '-').replace(/\//g, '_');
      }
      return options && options.omitPadding ? text.replace(/=+$/, '') : text;
    },
    toHex() {
      var parts = [];
      for (var byte of this) parts.push(byte.toString(16).padStart(2, '0'));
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
