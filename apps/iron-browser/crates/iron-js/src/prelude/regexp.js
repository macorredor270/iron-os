// Run on first use: see `lazily` in prelude.js. The protocol methods as the
// specification writes them, so that pages can watch and replace each step; an
// untouched RegExp takes the native path.
(function (h) {
  'use strict';
  var add = h.define, tag = h.tag;
  var proto = RegExp.prototype;
  var { exec, test, plain, match, replace, search, split, apply, max, min, trunc,
    slice, includes, codePointAt, iterator } = h.natives;

  var object = h.object;
  function untouched(rx) { return plain(rx) && rx.exec === exec }
  function length(value) {
    var number = trunc(+value);
    return number > 0 ? min(number, 9007199254740991) : 0;
  }
  function past(text, index, unicode) {
    return unicode && apply(codePointAt, text, [index]) > 0xffff ? index + 2 : index + 1;
  }
  function run(rx, text) {
    var own = rx.exec;
    if (own === exec || typeof own !== 'function') return apply(exec, rx, [text]);
    var result = apply(own, rx, [text]);
    if (result !== null) object(result);
    return result;
  }
  function unicodeIn(flags) { return apply(includes, flags, ['u']) || apply(includes, flags, ['v']) }
  function species(rx) {
    var made = rx.constructor;
    if (made === undefined) return RegExp;
    var kind = object(made)[Symbol.species];
    return kind === undefined || kind === null ? RegExp : kind;
  }
  function substitute(matched, text, position, captures, groups, template) {
    return apply(replace, /\$([$&`']|\d\d?|<[^>]*>)/g, [template, function (all, what) {
      if (what === '$') return '$';
      if (what === '&') return matched;
      if (what === '`') return apply(slice, text, [0, position]);
      if (what === "'") return apply(slice, text, [position + matched.length]);
      if (what[0] === '<') {
        if (groups === undefined) return all;
        var named = groups[apply(slice, what, [1, -1])];
        return named === undefined ? '' : `${named}`;
      }
      var number = +what, rest = '';
      if (number > captures.length && what.length === 2) {
        number = +what[0];
        rest = what[1];
      }
      if (number < 1 || number > captures.length) return all;
      var capture = captures[number - 1];
      return (capture === undefined ? '' : capture) + rest;
    }]);
  }

  var iterators = new WeakMap();
  add(iterator, {
    next() {
      var state = iterators.get(object(this));
      if (state === undefined) throw new TypeError('not a RegExp String Iterator');
      if (state.done) return { value: undefined, done: true };
      var found = run(state.rx, state.text);
      if (found === null) {
        state.done = true;
        return { value: undefined, done: true };
      }
      if (!state.global) state.done = true;
      else if (`${found[0]}` === '') {
        state.rx.lastIndex = past(state.text, length(state.rx.lastIndex), state.unicode);
      }
      return { value: found, done: false };
    },
  });
  tag(iterator, 'RegExp String Iterator');

  var methods = {
    get flags() {
      var rx = object(this);
      return (rx.hasIndices ? 'd' : '') + (rx.global ? 'g' : '') + (rx.ignoreCase ? 'i' : '') +
        (rx.multiline ? 'm' : '') + (rx.dotAll ? 's' : '') + (rx.unicode ? 'u' : '') +
        (rx.unicodeSets ? 'v' : '') + (rx.sticky ? 'y' : '');
    },
    test(string) {
      var rx = object(this), text = `${string}`;
      if (rx.exec === exec) return apply(test, rx, [text]);
      return run(rx, text) !== null;
    },
    [Symbol.match](string) {
      var rx = object(this), text = `${string}`;
      if (untouched(rx)) return apply(match, rx, [text]);
      var flags = `${rx.flags}`;
      if (!flags.includes('g')) return run(rx, text);
      var unicode = unicodeIn(flags), all = [];
      rx.lastIndex = 0;
      for (;;) {
        var found = run(rx, text);
        if (found === null) return all.length ? all : null;
        var matched = `${found[0]}`;
        all.push(matched);
        if (matched === '') rx.lastIndex = past(text, length(rx.lastIndex), unicode);
      }
    },
    [Symbol.matchAll](string) {
      var rx = object(this), text = `${string}`, Kind = species(rx);
      var flags = `${rx.flags}`;
      var matcher = new Kind(rx, flags);
      matcher.lastIndex = length(rx.lastIndex);
      var made = Object.create(iterator);
      iterators.set(made, {
        rx: matcher, text, global: flags.includes('g'), unicode: unicodeIn(flags), done: false,
      });
      return made;
    },
    [Symbol.replace](string, value) {
      var rx = object(this), text = `${string}`;
      if (untouched(rx)) return apply(replace, rx, [text, value]);
      var functional = typeof value === 'function';
      if (!functional) value = `${value}`;
      var flags = `${rx.flags}`, global = apply(includes, flags, ['g']), unicode = unicodeIn(flags);
      if (global) rx.lastIndex = 0;
      // Lists without a prototype: nothing of the page's runs on the way.
      var results = { __proto__: null }, total = 0;
      for (;;) {
        var found = run(rx, text);
        if (found === null) break;
        results[total++] = found;
        if (!global) break;
        if (`${found[0]}` === '') rx.lastIndex = past(text, length(rx.lastIndex), unicode);
      }
      var out = '', done = 0;
      for (var i = 0; i < total; i++) {
        var result = results[i];
        var count = max(length(result.length) - 1, 0);
        var matched = `${result[0]}`;
        var position = max(min(trunc(+result.index) || 0, text.length), 0);
        var captures = { __proto__: null, length: count };
        for (var n = 1; n <= count; n++) {
          var capture = result[n];
          captures[n - 1] = capture === undefined ? undefined : `${capture}`;
        }
        var groups = result.groups, replacement;
        if (functional) {
          var args = { __proto__: null, 0: matched, length: count + 3 };
          for (var k = 0; k < count; k++) args[k + 1] = captures[k];
          args[count + 1] = position;
          args[count + 2] = text;
          if (groups !== undefined) args[args.length++] = groups;
          replacement = `${apply(value, undefined, args)}`;
        } else {
          if (groups === null) throw new TypeError('groups is null');
          if (groups !== undefined) groups = Object(groups);
          replacement = substitute(matched, text, position, captures, groups, value);
        }
        if (position >= done) {
          out += apply(slice, text, [done, position]) + replacement;
          done = position + matched.length;
        }
      }
      return out + apply(slice, text, [done]);
    },
    [Symbol.search](string) {
      var rx = object(this), text = `${string}`;
      if (untouched(rx)) return apply(search, rx, [text]);
      var before = rx.lastIndex;
      if (!Object.is(before, 0)) rx.lastIndex = 0;
      var found = run(rx, text);
      if (!Object.is(rx.lastIndex, before)) rx.lastIndex = before;
      return found === null ? -1 : found.index;
    },
    [Symbol.split](string, limit) {
      var rx = object(this), text = `${string}`;
      if (untouched(rx) && !rx.sticky && rx.constructor === RegExp) {
        return apply(split, rx, [text, limit]);
      }
      var Kind = species(rx), flags = `${rx.flags}`, unicode = unicodeIn(flags);
      var splitter = new Kind(rx, flags.includes('y') ? flags : flags + 'y');
      var parts = [];
      var most = limit === undefined ? 0xffffffff : limit >>> 0;
      if (most === 0) return parts;
      var size = text.length;
      if (size === 0) return run(splitter, text) !== null ? parts : [text];
      var done = 0, at = 0;
      while (at < size) {
        splitter.lastIndex = at;
        var found = run(splitter, text);
        var end = found === null ? done : Math.min(length(splitter.lastIndex), size);
        if (end === done) {
          at = past(text, at, unicode);
          continue;
        }
        parts.push(text.slice(done, at));
        if (parts.length === most) return parts;
        done = end;
        var count = Math.max(length(found.length) - 1, 0);
        for (var n = 1; n <= count; n++) {
          parts.push(found[n]);
          if (parts.length === most) return parts;
        }
        at = done;
      }
      parts.push(text.slice(done));
      return parts;
    },
  };
  Reflect.ownKeys(methods).forEach(function (name) {
    // One the page has deleted stays deleted.
    if (!Object.hasOwn(proto, name)) return;
    var described = Object.getOwnPropertyDescriptor(methods, name);
    described.enumerable = false;
    var made = described.value || described.get;
    Object.defineProperty(made, 'name', { value: made.name, writable: false });
    Object.defineProperty(proto, name, described);
  });
})
