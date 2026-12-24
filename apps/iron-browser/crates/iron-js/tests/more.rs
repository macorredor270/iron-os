//! Números, estáticos restantes y temporizadores.

use std::sync::atomic::{AtomicU64, Ordering};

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

fn text(engine: &mut Engine, source: &str) -> String {
    match eval(engine, source) {
        Value::Str(value) => value.to_string(),
        other => panic!("`{source}` gave {other:?}"),
    }
}

fn number(engine: &mut Engine, source: &str) -> f64 {
    match eval(engine, source) {
        Value::Number(value) => value,
        other => panic!("`{source}` gave {other:?}"),
    }
}

fn boolean(engine: &mut Engine, source: &str) -> bool {
    match eval(engine, source) {
        Value::Bool(value) => value,
        other => panic!("`{source}` gave {other:?}"),
    }
}

#[test]
fn number_methods_and_statics() {
    let mut engine = new_engine();
    assert_eq!(text(&mut engine, "(1.234).toFixed(2)"), "1.23");
    assert_eq!(text(&mut engine, "(1).toFixed(2)"), "1.00");
    assert_eq!(text(&mut engine, "(2.5).toFixed(0)"), "3");
    assert!(boolean(&mut engine, "Number.isInteger(2)"));
    assert!(!boolean(&mut engine, "Number.isInteger(2.5)"));
    assert!(boolean(&mut engine, "Number.isSafeInteger(1e15)"));
    assert!(!boolean(&mut engine, "Number.isSafeInteger(1e20)"));
    assert!(!boolean(&mut engine, "Number.isNaN('x')"));
    assert!(boolean(&mut engine, "Number.isNaN(NaN)"));
    assert!(boolean(&mut engine, "Number.isFinite(1)"));
    assert!(!boolean(&mut engine, "Number.isFinite(Infinity)"));
    assert_eq!(
        number(&mut engine, "Number.MAX_SAFE_INTEGER"),
        9_007_199_254_740_991.0
    );
    assert_eq!(number(&mut engine, "Number.parseInt('12px')"), 12.0);
}

#[test]
fn extra_string_methods() {
    let mut engine = new_engine();
    assert_eq!(text(&mut engine, "'5'.padStart(3, '0')"), "005");
    assert_eq!(text(&mut engine, "'5'.padEnd(3, '-')"), "5--");
    assert_eq!(text(&mut engine, "'ab'.padStart(1)"), "ab");
    assert_eq!(number(&mut engine, "'aXaX'.lastIndexOf('X')"), 3.0);
    assert_eq!(number(&mut engine, "'abc'.lastIndexOf('z')"), -1.0);
    assert_eq!(text(&mut engine, "'  x'.trimStart()"), "x");
    assert_eq!(text(&mut engine, "'x  '.trimEnd()"), "x");
    assert_eq!(text(&mut engine, "'a-b-c'.replaceAll('-', '+')"), "a+b+c");
    assert_eq!(text(&mut engine, "'hola'.at(-1)"), "a");
    assert_eq!(text(&mut engine, "'hola'.at(1)"), "o");
}

#[test]
fn extra_array_methods() {
    let mut engine = new_engine();
    assert_eq!(number(&mut engine, "[1, 2, 3].at(-1)"), 3.0);
    assert_eq!(text(&mut engine, "[1, 2, 3].fill(0, 1).join('')"), "100");
    assert_eq!(text(&mut engine, "[1, [2, [3]]].flat().join(',')"), "1,2,3");
    assert_eq!(
        text(&mut engine, "[1, [2, [3]]].flat(2).join(',')"),
        "1,2,3"
    );
    assert_eq!(
        text(&mut engine, "[1, 2].flatMap(x => [x, x]).join('')"),
        "1122"
    );
    assert_eq!(number(&mut engine, "[1, 2, 1].lastIndexOf(1)"), 2.0);
    assert_eq!(number(&mut engine, "Array.from('abc').length"), 3.0);
    assert_eq!(text(&mut engine, "Array.from('abc').join('')"), "abc");
    assert_eq!(number(&mut engine, "Array.of(1, 2, 3).length"), 3.0);
}

#[test]
fn object_statics_extra() {
    let mut engine = new_engine();
    assert!(boolean(
        &mut engine,
        "Object.getPrototypeOf({}) === Object.prototype"
    ));
    assert!(boolean(&mut engine, "Object.hasOwn({ a: 1 }, 'a')"));
    assert!(!boolean(&mut engine, "Object.hasOwn({ a: 1 }, 'b')"));
    assert_eq!(
        number(&mut engine, "Object.entries({ a: 1, b: 2 }).length"),
        2.0
    );
    assert_eq!(text(&mut engine, "Object.entries({ a: 1 })[0][0]"), "a");
}

#[test]
fn timeouts_wait_for_the_host() {
    let mut engine = new_engine();
    eval(
        &mut engine,
        "var fired = 0; setTimeout(() => { fired = 1 }, 10)",
    );
    assert_eq!(number(&mut engine, "fired"), 0.0);
    assert_eq!(engine.run_timers().unwrap(), 1);
    assert_eq!(number(&mut engine, "fired"), 1.0);
    // Nothing left to run.
    assert_eq!(engine.run_timers().unwrap(), 0);
}

#[test]
fn intervals_repeat_until_cleared() {
    let mut engine = new_engine();
    eval(
        &mut engine,
        "var ticks = 0; var id = setInterval(() => { ticks++ }, 5)",
    );
    assert_eq!(engine.run_timers().unwrap(), 1);
    assert_eq!(engine.run_timers().unwrap(), 1);
    assert_eq!(number(&mut engine, "ticks"), 2.0);
    eval(&mut engine, "clearInterval(id)");
    assert_eq!(engine.run_timers().unwrap(), 0);
    assert_eq!(number(&mut engine, "ticks"), 2.0);
}

#[test]
fn clear_timeout_prevents_the_callback() {
    let mut engine = new_engine();
    eval(
        &mut engine,
        "var hit = 0; var id = setTimeout(() => { hit = 1 }, 1); clearTimeout(id)",
    );
    assert_eq!(engine.run_timers().unwrap(), 0);
    assert_eq!(number(&mut engine, "hit"), 0.0);
}

static CLOCK: AtomicU64 = AtomicU64::new(0);

fn clock() -> u64 {
    CLOCK.load(Ordering::Relaxed)
}

#[test]
fn the_host_clock_decides_when_a_timer_is_due() {
    CLOCK.store(0, Ordering::Relaxed);
    let mut engine = new_engine();
    engine.set_clock(clock);
    eval(
        &mut engine,
        "var late = 0; setTimeout(() => { late = 1 }, 100)",
    );
    assert_eq!(engine.run_timers().unwrap(), 0);
    assert_eq!(number(&mut engine, "late"), 0.0);
    CLOCK.store(150, Ordering::Relaxed);
    assert_eq!(engine.run_timers().unwrap(), 1);
    assert_eq!(number(&mut engine, "late"), 1.0);
}

#[test]
fn timer_callbacks_survive_collection() {
    let mut engine = new_engine();
    eval(
        &mut engine,
        "var saved = 0; setTimeout(() => { saved = 7 }, 1)",
    );
    engine.collect();
    assert_eq!(engine.run_timers().unwrap(), 1);
    assert_eq!(number(&mut engine, "saved"), 7.0);
}

#[test]
fn typed_arrays_do_not_depend_on_a_patched_array() {
    let mut engine = new_engine();
    let source = "Array.prototype.includes = function () { return 'patched' }; \
        delete Array.prototype.join; \
        const t = new Uint8Array([1, 2]); t.includes(2) + ',' + t.join('-')";
    assert_eq!(text(&mut engine, source), "true,1-2");
}

#[test]
fn a_function_name_and_length_can_be_deleted_and_set_again() {
    let mut engine = new_engine();
    let source = "function f(a, b) {} const first = delete f.name && delete f.length; \
        const gone = Object.hasOwn(f, 'name') || Object.hasOwn(f, 'length'); \
        Object.defineProperty(f, 'name', { value: 'g' }); \
        first + ',' + gone + ',' + f.name + ',' + Math.max.length";
    assert_eq!(text(&mut engine, source), "true,false,g,2");
}
