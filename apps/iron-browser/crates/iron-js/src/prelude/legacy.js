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
  [['anchor', 'a', 'name'], ['big', 'big'], ['blink', 'blink'], ['bold', 'b'], ['fixed', 'tt'],
    ['fontcolor', 'font', 'color'], ['fontsize', 'font', 'size'], ['italics', 'i'],
    ['link', 'a', 'href'], ['small', 'small'], ['strike', 'strike'], ['sub', 'sub'],
    ['sup', 'sup']].forEach(function ([name, element, attribute]) {
    add(String.prototype, {
      [name](value) {
        var extra = attribute
          ? ' ' + attribute + '="' + String(value).replace(/"/g, '&quot;') + '"' : '';
        return '<' + element + extra + '>' + this + '</' + element + '>';
      },
    });
  });

})
