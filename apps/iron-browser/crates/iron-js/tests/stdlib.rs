//! Nivel 5: arrays, cadenas, `Math`, `Object`, `console` y errores.

use iron_js::{Engine, Limits, Value};

fn new_engine() -> Engine {
    Engine::new(Limits {
        max_steps: 500_000,
        max_memory: 20_000,
        ..Limits::default()
    })
}

fn eval(engine: &mut Engine, source: &str) -> Value {
    match engine.eval(source) {
        Ok(value) => value,
        Err(error) => panic!("`{source}` failed: {}", error.message),
    }
}

fn number(source: &str) -> f64 {
    let mut engine = new_engine();
    match eval(&mut engine, source) {
        Value::Number(value) => value,
        other => panic!("`{source}` gave {other:?}"),
    }
}

fn text(source: &str) -> String {
    let mut engine = new_engine();
    match eval(&mut engine, source) {
        Value::Str(value) => value.to_string(),
        other => panic!("`{source}` gave {other:?}"),
    }
}

fn boolean(source: &str) -> bool {
    let mut engine = new_engine();
    match eval(&mut engine, source) {
        Value::Bool(value) => value,
        other => panic!("`{source}` gave {other:?}"),
    }
}

#[test]
fn array_methods() {
    assert_eq!(number("var a = []; a.push(1, 2); a.length"), 2.0);
    assert_eq!(number("var a = [1]; a.push(2)"), 2.0);
    assert_eq!(number("var a = [1, 2]; a.pop()"), 2.0);
    assert_eq!(number("[9, 8].shift()"), 9.0);
    assert_eq!(number("var a = [2]; a.unshift(1); a[0]"), 1.0);
    assert_eq!(text("[1, 2, 3].join('-')"), "1-2-3");
    assert_eq!(text("[1, null, 3].join(',')"), "1,,3");
    assert_eq!(text("[1, 2, 3, 4].slice(1, 3).join(',')"), "2,3");
    assert_eq!(number("[1, 2, 3].indexOf(2)"), 1.0);
    assert_eq!(number("[1, 2].indexOf(9)"), -1.0);
    assert!(boolean("[1, 2].includes(2)"));
    assert_eq!(text("[1, 2].reverse().join('')"), "21");
    assert_eq!(text("[1].concat([2, 3], 4).join('')"), "1234");
}

#[test]
fn array_callbacks() {
    assert_eq!(text("[1, 2, 3].map(x => x * 2).join(',')"), "2,4,6");
    assert_eq!(number("[1, 2, 3, 4].filter(x => x % 2 == 0).length"), 2.0);
    assert_eq!(number("[1, 2, 3].reduce((a, b) => a + b, 0)"), 6.0);
    assert_eq!(number("[1, 2, 3].reduce((a, b) => a + b)"), 6.0);
    let mut engine = new_engine();
    eval(
        &mut engine,
        "var total = 0; [1, 2, 3].forEach(x => { total = total + x })",
    );
    match eval(&mut engine, "total") {
        Value::Number(value) => assert_eq!(value, 6.0),
        other => panic!("forEach lost the writes: {other:?}"),
    }
}

#[test]
fn string_methods() {
    assert_eq!(number("'hola'.length"), 4.0);
    assert_eq!(text("'hola'[1]"), "o");
    assert_eq!(text("'hola'.charAt(1)"), "o");
    assert_eq!(number("'A'.charCodeAt(0)"), 65.0);
    assert_eq!(number("'hola'.indexOf('l')"), 2.0);
    assert_eq!(number("'hola'.indexOf('z')"), -1.0);
    assert_eq!(text("'abcdef'.slice(1, 3)"), "bc");
    assert_eq!(text("'abcdef'.slice(-2)"), "ef");
    assert_eq!(text("'abcdef'.substring(3, 1)"), "bc");
    assert_eq!(text("'Hola'.toUpperCase()"), "HOLA");
    assert_eq!(text("'Hola'.toLowerCase()"), "hola");
    assert_eq!(text("'  x  '.trim()"), "x");
    assert!(boolean("'hola'.includes('ol')"));
    assert!(boolean("'hola'.startsWith('ho')"));
    assert!(boolean("'hola'.endsWith('la')"));
    assert_eq!(number("'a,b,c'.split(',').length"), 3.0);
    assert_eq!(text("'ab'.repeat(2)"), "abab");
    assert_eq!(text("'a-b'.replace('-', '+')"), "a+b");
    assert_eq!(text("'a'.concat('b', 'c')"), "abc");
}

#[test]
fn math_globals() {
    assert_eq!(number("Math.floor(2.7)"), 2.0);
    assert_eq!(number("Math.ceil(2.1)"), 3.0);
    assert_eq!(number("Math.round(2.5)"), 3.0);
    assert_eq!(number("Math.abs(-4)"), 4.0);
    assert_eq!(number("Math.sqrt(81)"), 9.0);
    assert_eq!(number("Math.pow(2, 10)"), 1024.0);
    assert_eq!(number("Math.min(3, 1, 2)"), 1.0);
    assert_eq!(number("Math.max(3, 1, 2)"), 3.0);
    assert_eq!(number("Math.trunc(-2.9)"), -2.0);
    assert_eq!(number("Math.sign(-3)"), -1.0);
    assert!(boolean("Math.PI > 3.14 && Math.PI < 3.15"));
}

#[test]
fn object_statics() {
    assert_eq!(number("Object.keys({ a: 1, b: 2 }).length"), 2.0);
    assert_eq!(text("Object.keys({ a: 1 }).join(',')"), "a");
    assert_eq!(number("Object.values({ a: 1, b: 2 }).length"), 2.0);
    assert_eq!(number("Object.assign({}, { a: 1 }, { b: 2 }).b"), 2.0);
    assert_eq!(
        number("var p = { greet: 7 }; var o = Object.create(p); o.greet"),
        7.0
    );
    assert_eq!(
        number("var o = {}; Object.defineProperty(o, 'x', { value: 5 }); o.x"),
        5.0
    );
    assert_eq!(
        number("var o = {}; Object.defineProperty(o, 'x', { value: 5 }); o.x = 9; o.x"),
        5.0
    );
    assert_eq!(number("var o = Object.freeze({ a: 1 }); o.a = 2; o.a"), 1.0);
}

#[test]
fn static_helpers() {
    assert!(boolean("Array.isArray([])"));
    assert!(!boolean("Array.isArray('x')"));
    assert_eq!(text("String.fromCharCode(65, 66)"), "AB");
}

#[test]
fn console_captures_output() {
    let mut engine = new_engine();
    eval(&mut engine, "console.log('hola', 1 + 1)");
    eval(&mut engine, "console.log([1, 2], { a: 1 })");
    let logs = engine.take_logs();
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0], "hola 2");
    assert!(logs[1].starts_with("1,2"), "log: {}", logs[1]);
}

#[test]
fn console_has_the_methods_pages_call() {
    let mut engine = new_engine();
    eval(
        &mut engine,
        "console.assert(true, 'no'); console.assert(false, 'yes');
         console.count(); console.count(); console.countReset(); console.count();
         console.group('g'); console.groupEnd(); console.timeEnd('never started');
         console.time(); console.timeEnd(); console.timeEnd();",
    );
    let logs = engine.take_logs();
    assert_eq!(
        logs[..5],
        [
            "Assertion failed yes",
            "default: 1",
            "default: 2",
            "default: 1",
            "g"
        ]
    );
    assert_eq!(logs.len(), 6, "{logs:?}");
    assert!(logs[5].starts_with("default: ") && logs[5].ends_with(" ms"));
}

#[test]
fn error_objects_carry_name_and_message() {
    assert_eq!(text("var e = new Error('boom'); e.message"), "boom");
    assert_eq!(text("var e = new Error('boom'); e.name"), "Error");
    assert_eq!(text("var e = new TypeError('bad'); e.name"), "TypeError");
}

#[test]
fn library_survives_collection() {
    let mut engine = new_engine();
    eval(&mut engine, "var a = [1]; a.push(2)");
    engine.collect();
    match eval(&mut engine, "a.push(3)") {
        Value::Number(value) => assert_eq!(value, 3.0),
        other => panic!("push lost after collect: {other:?}"),
    }
    match eval(&mut engine, "'x'.toUpperCase()") {
        Value::Str(value) => assert_eq!(value.to_string(), "X"),
        other => panic!("string method lost after collect: {other:?}"),
    }
}

#[test]
fn json_round_trip() {
    assert_eq!(
        text("JSON.stringify({ a: 1, b: [true, null, 'x'] })"),
        "{\"a\":1,\"b\":[true,null,\"x\"]}"
    );
    assert_eq!(text("JSON.stringify([1, undefined])"), "[1,null]");
    assert_eq!(text("JSON.stringify('a\"b')"), "\"a\\\"b\"");
    assert_eq!(number("JSON.parse('{\"a\":[1,2]}').a[1]"), 2.0);
    assert_eq!(number("JSON.parse(JSON.stringify({ a: [7] })).a[0]"), 7.0);
    assert_eq!(number("JSON.parse('\"x\\\\ny\"').length"), 3.0);
    assert!(boolean("JSON.stringify(undefined) === undefined"));
    assert_eq!(text("JSON.parse('\"\\\\u00e9\"')"), "é");
}

#[test]
fn json_rejects_bad_input() {
    let mut engine = new_engine();
    assert!(
        engine
            .eval("var o = {}; o.self = o; JSON.stringify(o)")
            .is_err()
    );
    assert!(engine.eval("JSON.parse('{a:1}')").is_err());
    assert!(engine.eval("JSON.parse('{} x')").is_err());
}

#[test]
fn array_extras() {
    assert_eq!(text("[3, 1, 2].sort().join(',')"), "1,2,3");
    assert_eq!(text("[3, 1, 2].sort((a, b) => b - a).join(',')"), "3,2,1");
    assert_eq!(
        text("var a = [1, 2, 3]; var r = a.splice(1, 1, 9); r[0] + ':' + a.join('')"),
        "2:193"
    );
    assert_eq!(number("[1, 2, 3].find(x => x > 1)"), 2.0);
    assert_eq!(number("[1, 2, 3].findIndex(x => x > 1)"), 1.0);
    assert!(boolean("[1, 2].some(x => x == 2)"));
    assert!(boolean("[1, 2].every(x => x > 0)"));
}

#[test]
fn conversion_globals() {
    assert_eq!(number("parseInt('42px')"), 42.0);
    assert_eq!(number("parseInt('0x10')"), 16.0);
    assert_eq!(number("parseInt('-7')"), -7.0);
    assert_eq!(number("parseFloat('3.5rem')"), 3.5);
    assert!(boolean("isNaN('x')"));
    assert!(boolean("isFinite(1)"));
    assert!(!boolean("isFinite(Infinity)"));
}

fn global_number(engine: &mut Engine, name: &str) -> f64 {
    match eval(engine, name) {
        Value::Number(value) => value,
        other => panic!("{name} = {other:?}"),
    }
}

fn global_text(engine: &mut Engine, name: &str) -> String {
    match eval(engine, name) {
        Value::Str(value) => value.to_string(),
        other => panic!("{name} = {other:?}"),
    }
}

#[test]
fn promises_run_their_callbacks_after_the_script() {
    let mut engine = new_engine();
    eval(
        &mut engine,
        "var out = 0; Promise.resolve(1).then(v => { out = v })",
    );
    assert_eq!(global_number(&mut engine, "out"), 1.0);

    eval(
        &mut engine,
        "var chain = 0; Promise.resolve(1).then(v => v + 1).then(v => { chain = v })",
    );
    assert_eq!(global_number(&mut engine, "chain"), 2.0);

    eval(
        &mut engine,
        "var mine = 0; new Promise(res => res(5)).then(v => { mine = v })",
    );
    assert_eq!(global_number(&mut engine, "mine"), 5.0);
}

#[test]
fn rejection_skips_then_and_reaches_catch() {
    let mut engine = new_engine();
    eval(
        &mut engine,
        "var hit = 0; Promise.reject('y').then(() => { hit = 1 }).catch(e => { hit = e.length })",
    );
    assert_eq!(global_number(&mut engine, "hit"), 1.0);

    eval(
        &mut engine,
        "var caught = ''; new Promise((res, rej) => rej('x')).catch(e => { caught = e })",
    );
    assert_eq!(global_text(&mut engine, "caught"), "x");

    eval(
        &mut engine,
        "var late = 0; var p = new Promise(res => { setTimeoutLike = res }); p.then(() => { late = 9 }); setTimeoutLike(1)",
    );
    assert_eq!(global_number(&mut engine, "late"), 9.0);
}

#[test]
fn throwing_in_a_callback_rejects_the_chain() {
    let mut engine = new_engine();
    eval(
        &mut engine,
        "var reason = ''; Promise.resolve(1).then(() => { throw 'boom' }).catch(e => { reason = e })",
    );
    assert_eq!(global_text(&mut engine, "reason"), "boom");
}
