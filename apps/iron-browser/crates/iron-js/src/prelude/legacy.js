// Run on first use: see `lazily` in prelude.js.
(function (h) {
  var add = h.add;
  add(Date.prototype, {
    getYear() { return this.getFullYear() - 1900 },
    setYear(year) {
      year = Math.trunc(year);
      return this.setFullYear(year >= 0 && year <= 99 ? year + 1900 : year);
    },
  });
  // `name` and `length` as the specification's own functions have them.
  [['anchor', 'a', 'name'], ['big', 'big'], ['blink', 'blink'], ['bold', 'b'], ['fixed', 'tt'],
    ['fontcolor', 'font', 'color'], ['fontsize', 'font', 'size'], ['italics', 'i'],
    ['link', 'a', 'href'], ['small', 'small'], ['strike', 'strike'], ['sub', 'sub'],
    ['sup', 'sup']].forEach(function ([name, element, attribute]) {
    function make(self, value) {
      'use strict';
      if (self === null || self === undefined) {
        throw new TypeError('String.prototype.' + name + ' called on null or undefined');
      }
      var text = `${self}`;
      var extra = attribute ? ' ' + attribute + '="' + `${value}`.replace(/"/g, '&quot;') + '"' : '';
      return '<' + element + extra + '>' + text + '</' + element + '>';
    }
    var method = attribute
      ? { m(value) { 'use strict'; return make(this, value) } }.m
      : { m() { 'use strict'; return make(this) } }.m;
    Object.defineProperty(method, 'name', { value: name, writable: false, configurable: true });
    add(String.prototype, { [name]: method });
  });
})
