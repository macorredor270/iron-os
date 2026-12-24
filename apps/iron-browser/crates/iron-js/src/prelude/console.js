// Run on first use: see `lazily` in prelude.js.
(function (h) {
  var add = h.add;
  // The rest of `console`; a page that calls a missing method stops there.
  var log = console.log, now = Date.now, counts = Object.create(null), timers = Object.create(null);
  var label = function (name) { return name === undefined ? 'default' : String(name); };
  var elapsed = function (name, rest) {
    name = label(name);
    if (name in timers) log.apply(console, [name + ': ' + (now() - timers[name]) + ' ms'].concat(rest));
  };
  var extra = {
    assert: function (ok) {
      if (!ok) log.apply(console, ['Assertion failed'].concat([].slice.call(arguments, 1)));
    },
    clear: function () {},
    count: function (name) {
      name = label(name);
      counts[name] = (counts[name] || 0) + 1;
      log(name + ': ' + counts[name]);
    },
    countReset: function (name) { delete counts[label(name)]; },
    dir: function (value) { log(value); },
    dirxml: log,
    group: log,
    groupCollapsed: log,
    groupEnd: function () {},
    table: function (value) { log(value); },
    time: function (name) { timers[label(name)] = now(); },
    timeEnd: function (name) { elapsed(name, []); delete timers[label(name)]; },
    timeLog: function (name) { elapsed(name, [].slice.call(arguments, 1)); },
  };
  add(console, extra);
})
