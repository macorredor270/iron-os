//! End-to-end tests: source text in, [`Value`] out.

use iron_js::{Engine, Limits, Value};

fn new_engine() -> Engine {
    Engine::new(Limits {
        max_steps: 500_000,
        max_memory: 20_000,
        ..Limits::default()
    })
}

fn eval(source: &str) -> Value {
    let mut engine = new_engine();
    match engine.eval(source) {
        Ok(value) => value,
        Err(error) => panic!("`{source}` failed: {}", error.message),
    }
}

fn number(source: &str) -> f64 {
    match eval(source) {
        Value::Number(value) => value,
        other => panic!("`{source}` gave {:?}, expected a number", other),
    }
}

fn text(source: &str) -> String {
    match eval(source) {
        Value::Str(value) => value.to_string(),
        other => panic!("`{source}` gave {:?}, expected a string", other),
    }
}

fn boolean(source: &str) -> bool {
    match eval(source) {
        Value::Bool(value) => value,
        other => panic!("`{source}` gave {:?}, expected a boolean", other),
    }
}

fn value_text(value: Value) -> String {
    match value {
        Value::Str(value) => value.to_string(),
        other => panic!("{other:?} is not a string"),
    }
}

#[test]
fn then_adopts_a_returned_promise() {
    let mut engine = new_engine();
    engine
        .eval("var out = 'pending'; Promise.resolve(1).then(function () { return Promise.resolve('ok'); }).then(function (value) { out = value; });")
        .unwrap();
    engine.run_microtasks().unwrap();
    assert_eq!(value_text(engine.eval("out").unwrap()), "ok");
}

#[test]
fn then_waits_for_a_pending_adopted_promise() {
    let mut engine = new_engine();
    engine
        .eval("var out = 'pending'; var resolveInner; Promise.resolve(1).then(function () { return new Promise(function (resolve) { resolveInner = resolve; }); }).then(function (value) { out = value; });")
        .unwrap();
    engine.run_microtasks().unwrap();
    assert_eq!(value_text(engine.eval("out").unwrap()), "pending");
    engine.eval("resolveInner('late')").unwrap();
    engine.run_microtasks().unwrap();
    assert_eq!(value_text(engine.eval("out").unwrap()), "late");
}

#[test]
fn error_name_and_message_are_writable() {
    assert_eq!(
        text("var e = new Error('boom'); e.name = 'NotSupportedError'; e.name + ':' + e.message"),
        "NotSupportedError:boom"
    );
}

fn fails(source: &str) {
    let mut engine = new_engine();
    assert!(engine.eval(source).is_err(), "`{source}` should fail");
}

#[test]
fn arithmetic_and_precedence() {
    assert_eq!(number("1 + 2 * 3"), 7.0);
    assert_eq!(number("(1 + 2) * 3"), 9.0);
    assert_eq!(number("2 ** 3 ** 2"), 512.0);
    assert_eq!(number("10 / 4"), 2.5);
    assert_eq!(number("7 % 3"), 1.0);
    assert_eq!(number("-7 % 3"), -1.0);
    assert_eq!(number("1 - 2 - 3"), -4.0);
    assert_eq!(number("~5"), -6.0);
    assert_eq!(number("1 << 3"), 8.0);
    assert_eq!(number("-1 >>> 28"), 15.0);
}

#[test]
fn strings_and_coercion() {
    assert_eq!(text("'a' + 1"), "a1");
    assert_eq!(text("1 + '2'"), "12");
    assert_eq!(number("'3' * '4'"), 12.0);
    assert_eq!(text("'x' + true"), "xtrue");
    assert_eq!(text("`a${1 + 1}b`"), "a2b");
}

#[test]
fn variables_and_assignment() {
    assert_eq!(number("var x = 1; x = x + 2; x"), 3.0);
    assert_eq!(number("let y = 2; y += 3; y"), 5.0);
    assert_eq!(number("let z = 10; z *= 2; z -= 5; z"), 15.0);
    assert_eq!(number("const c = 4; c * 2"), 8.0);
    assert_eq!(number("var a = 1, b = 2; a + b"), 3.0);
}

#[test]
fn control_flow() {
    assert_eq!(
        number("var s = 0; for (var i = 1; i <= 10; i++) { s += i } s"),
        55.0
    );
    assert_eq!(number("var i = 0; while (i < 5) { i++ } i"), 5.0);
    assert_eq!(number("var i = 0; do { i++ } while (i < 3); i"), 3.0);
    assert_eq!(
        number("var s = 0; for (var i = 0; i < 10; i++) { if (i == 5) break; s += i } s"),
        10.0
    );
    assert_eq!(
        number("var s = 0; for (var i = 0; i < 6; i++) { if (i % 2) continue; s += i } s"),
        6.0
    );
    assert_eq!(
        number(
            "var x = 2; var r; switch (x) { case 1: r = 'one'; break; case 2: r = 'two'; break; default: r = 'many' } r.length"
        ),
        3.0
    );
}

#[test]
fn arrays_and_objects() {
    assert_eq!(number("var a = [1, 2, 3]; a.length"), 3.0);
    assert_eq!(number("var a = [1, 2, 3]; a[1]"), 2.0);
    assert_eq!(number("var a = []; a[2] = 7; a[2]"), 7.0);
    assert_eq!(number("var a = [1, 2]; a[4] = 9; a.length"), 5.0);
    assert_eq!(text("var o = { a: 1, b: 'x' }; o.b"), "x");
    assert_eq!(number("var o = {}; o.k = 3; o.k"), 3.0);
    assert_eq!(number("var k = 'dyn'; var o = { [k]: 4 }; o.dyn"), 4.0);
    assert_eq!(
        number("var o = { a: 1 }; var p = { ...o, b: 2 }; p.a + p.b"),
        3.0
    );
    assert_eq!(number("var a = [1, 2]; var b = [...a, 3]; b.length"), 3.0);
    assert_eq!(
        number("var o = { a: 1, b: 2 }; var n = 0; for (var k in o) { n++ } n"),
        2.0
    );
    assert_eq!(
        number("var t = 0; for (var v of [1, 2, 3]) { t += v } t"),
        6.0
    );
}

#[test]
fn functions_and_closures() {
    assert_eq!(number("function add(a, b) { return a + b } add(2, 3)"), 5.0);
    assert_eq!(
        number("function fact(n) { if (n <= 1) return 1; return n * fact(n - 1) } fact(5)"),
        120.0
    );
    assert_eq!(number("var f = function (x) { return x * 2 }; f(4)"), 8.0);
    assert_eq!(number("var g = x => x + 1; g(1)"), 2.0);
    assert_eq!(number("var h = (a, b) => a * b; h(3, 4)"), 12.0);
    // A closure keeps writing to the variable it captured.
    assert_eq!(
        number(
            "function counter() { var n = 0; return function () { n++; return n } } var c = counter(); c(); c(); c()"
        ),
        3.0
    );
    assert_eq!(
        number("var add = function (a) { return function (b) { return a + b } }; add(2)(3)"),
        5.0
    );
    // A missing argument is `undefined`, never a stale value.
    assert_eq!(
        number("function d(a, b) { return b === undefined ? a : a + b } d(5)"),
        5.0
    );
}

#[test]
fn this_and_methods() {
    assert_eq!(
        number("var o = { v: 2, get2: function () { return this.v * 2 } }; o.get2()"),
        4.0
    );
    assert_eq!(
        number("var o = { v: 3, f() { return this.v } }; o.f()"),
        3.0
    );
}

#[test]
fn logical_operators_short_circuit() {
    assert_eq!(number("0 || 5"), 5.0);
    assert_eq!(number("3 && 4"), 4.0);
    assert_eq!(number("0 && 4"), 0.0);
    assert_eq!(number("null ?? 7"), 7.0);
    assert_eq!(number("0 ?? 7"), 0.0);
    assert_eq!(
        number("var calls = 0; function bump() { calls++; return 1 } 0 && bump(); calls"),
        0.0
    );
}

#[test]
fn typeof_and_comparisons() {
    assert_eq!(text("typeof 1"), "number");
    assert_eq!(text("typeof 'a'"), "string");
    assert_eq!(text("typeof undefined"), "undefined");
    assert_eq!(text("typeof function () {}"), "function");
    assert_eq!(text("typeof {}"), "object");
    assert!(boolean("1 === 1"));
    assert!(!boolean("1 === '1'"));
    assert!(boolean("1 == '1'"));
    assert!(boolean("2 < 3"));
    assert!(boolean("'a' < 'b'"));
    assert!(boolean("'a' in { a: 1 }"));
}

#[test]
fn exceptions() {
    assert_eq!(
        number("var r; try { throw 1 } catch (e) { r = e + 1 } r"),
        2.0
    );
    assert_eq!(
        number("function f() { try { return 1 } finally { } } f()"),
        1.0
    );
    assert_eq!(
        number(
            "var out = []; try { out[0] = 1; throw 2 } catch (e) { out[1] = e } finally { out[2] = 3 } out[1]"
        ),
        2.0
    );
    assert_eq!(
        number("var n = 0; try { try { throw 'x' } finally { n = 1 } } catch (e) { n = n + 10 } n"),
        11.0
    );
    // Uncaught throws come back as an error.
    fails("throw 'boom'");
    assert_eq!(
        number("var r = 0; try { null.x } catch (e) { r = 1 } r"),
        1.0
    );
}

#[test]
fn nested_scopes_and_outer_variables() {
    assert_eq!(number("var x = 1; function f() { return x + 1 } f()"), 2.0);
    assert_eq!(
        number(
            "function outer() { var a = 1; function inner() { a = a + 1; return a } inner(); return a } outer()"
        ),
        2.0
    );
    assert_eq!(number("var a = 1; { let a = 5; } a"), 1.0);
}

#[test]
fn native_functions() {
    fn double(
        _engine: &mut Engine,
        _this: Value,
        args: &[Value],
    ) -> Result<Value, iron_js::JsError> {
        let value = args
            .first()
            .map(|v| v.to_number(_engine.heap()))
            .unwrap_or(Ok(0.0));
        Ok(Value::Number(value.map(|v| v * 2.0).unwrap_or(f64::NAN)))
    }
    let mut engine = new_engine();
    engine.define_native("double", double);
    match engine.eval("double(21)") {
        Ok(Value::Number(value)) => assert_eq!(value, 42.0),
        other => panic!("native call failed: {:?}", other),
    }
}

#[test]
fn limits_stop_hostile_scripts() {
    let mut engine = new_engine();
    assert!(engine.eval("while (true) {}").is_err());

    let mut engine = new_engine();
    assert!(engine.eval("function f() { return f() } f()").is_err());
}

#[test]
fn truncated_and_broken_sources_are_errors() {
    for source in [
        "function f(",
        "var 1 = 2;",
        "let x = ;",
        "if (",
        "var a = [1, 2",
        "return",
        "}",
        "for (;;",
    ] {
        fails(source);
    }
}

#[test]
fn division_by_zero_and_nan_follow_the_language() {
    assert!(number("1 / 0").is_infinite());
    assert!(number("0 / 0").is_nan());
}

#[test]
fn closures_and_globals_survive_collection() {
    let mut engine = new_engine();
    engine
        .eval("var counter = (function () { var n = 0; return function () { n++; return n } })()")
        .unwrap();
    engine.collect();
    match engine.eval("counter()") {
        Ok(Value::Number(value)) => assert_eq!(value, 1.0),
        other => panic!("counter lost: {other:?}"),
    }
}

#[test]
fn temporary_objects_are_reclaimed_between_scripts() {
    let mut engine = new_engine();
    let baseline = engine.live_objects();
    engine
        .eval("var i = 0; var keep = []; while (i < 200) { keep[0] = { a: i, b: [i, i] }; i++ }")
        .unwrap();
    engine.collect();
    let live = engine.live_objects();
    assert!(
        live < baseline + 40,
        "{} objects stayed alive over a baseline of {baseline}",
        live
    );
    assert_eq!(number("1"), 1.0);
    match engine.eval("keep.length") {
        Ok(Value::Number(value)) => assert_eq!(value, 1.0),
        other => panic!("keep was collected: {other:?}"),
    }
}

#[test]
fn strict_evals_cost_no_more_than_sloppy_ones_and_keep_nothing() {
    let mut engine = Engine::new(Limits {
        max_steps: 200_000_000,
        max_memory: 600_000,
        ..Limits::default()
    });
    engine.eval("1").unwrap();
    engine.collect();
    let before = engine.live_objects();
    // Nothing is collected inside a script: the garbage has to fit.
    engine
        .eval("'use strict'; for (var i = 0; i < 65536; i++) eval('({})');")
        .unwrap();
    engine.collect();
    assert!(engine.live_objects() < before + 10);
}

#[test]
fn json_tells_the_reviver_its_source_and_follows_the_replacer_rules() {
    assert_eq!(
        text(
            "var seen = []; JSON.parse('{\"a\":1.50,\"b\":[1e1]}', function (k, v, c) {
               seen.push(c.source); if (k === 'a') this.b = [2]; return v; }); String(seen)"
        ),
        "1.50,,,"
    );
    assert_eq!(
        text("JSON.stringify({a: 1, undefined: 2}, [undefined, new String('a')], new Number(1))"),
        "{\n \"a\": 1\n}"
    );
}
