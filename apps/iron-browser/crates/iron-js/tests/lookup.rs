//! Cached property reads against `Reflect.get`, which walks the chain afresh,
//! while the chains change under them.

use iron_js::{Engine, Limits, Value};

const SCRIPT: &str = r#"
var seed = SEED;
function rand(n) { seed = (seed * 1103515245 + 12345) % 2147483648; return (seed >> 16) % n; }
var keys = ['a', 'b', 'c', 'call', 'x', 'size', 'toString', 'missing'];
var objects = [];
for (var i = 0; i < 10; i++) objects.push(Object.create(i ? objects[i - 1] : Object.prototype));
function F() {}
objects.push(F, function () {}, [1, 2], Math.max, new Date(0), /a/, Object.create(null),
  new F(), Object.create(F), Object.create([3]));
var next = 0;
function change() {
  var o = objects[rand(objects.length)], k = keys[rand(keys.length - 1)], what = rand(9), v = ++next;
  if (what < 3) Reflect.set(o, k, v);
  else if (what == 3) delete o[k];
  else if (what == 4) Reflect.defineProperty(o, k, { get: function () { return v; }, configurable: true });
  else if (what == 5) Reflect.defineProperty(o, k, { value: v, writable: true, configurable: true });
  else if (what == 6) Reflect.setPrototypeOf(o, rand(5) ? objects[rand(objects.length)] : null);
  else if (what == 7) Reflect.setPrototypeOf(o, Object.prototype);
  else Reflect.set(F.prototype = rand(2) ? {} : F.prototype, k, v);
}
// One site per key, shared by every receiver, and one computed site.
var sites = [
  function (o) { return o.a; }, function (o) { return o.b; }, function (o) { return o.c; },
  function (o) { return o.call; }, function (o) { return o.x; }, function (o) { return o.size; },
  function (o) { return o.toString; }, function (o) { return o.missing; }];
var wrong = '';
for (var step = 0; step < 1500 && !wrong; step++) {
  change();
  for (var i = 0; i < objects.length; i++) {
    for (var j = 0; j < keys.length; j++) {
      var o = objects[i], fresh = Reflect.get(o, keys[j]), site = sites[j](o), computed = o[keys[j]];
      if (site !== fresh || computed !== fresh)
        wrong = 'step ' + step + ' object ' + i + ' ' + keys[j] + ': ' + site + ' / ' + computed + ' / ' + fresh;
    }
  }
}
wrong
"#;

#[test]
fn cached_reads_follow_every_change_of_the_chain() {
    for seed in [1, 7, 12345] {
        let mut engine = Engine::new(Limits {
            max_steps: 200_000_000,
            max_memory: 2_000_000,
            ..Limits::default()
        });
        let found = engine
            .eval(&SCRIPT.replace("SEED", &seed.to_string()))
            .unwrap();
        assert_eq!(found, Value::str(""), "seed {seed}");
    }
}

/// The table is not cleared by a collection: an id handed out again has to
/// fail the checks of what was cached for its last owner.
#[test]
fn cached_reads_survive_ids_being_freed_and_reused() {
    let mut engine = Engine::new(Limits::default());
    engine
        .eval(
            "var make = function (v, deep) {
               var proto = { k: v }; if (deep) proto = Object.create(proto);
               return Object.create(proto);
             };
             var read = function (o) { return [o.k, o.none].join(); };",
        )
        .unwrap();
    let mut freed = 0;
    for round in 0..50 {
        let found = engine
            .eval(&format!(
                "var o = []; for (var i = 0; i < 40; i++) o.push(make('r{round}', i % 2));
                 var bad = o.filter(function (x) {{ return read(x) !== 'r{round},'; }}).length;
                 o = null; bad"
            ))
            .unwrap();
        assert_eq!(found, Value::Number(0.0), "round {round}");
        freed += engine.collect();
    }
    assert!(freed > 1000, "nothing was freed to be reused: {freed}");
}
