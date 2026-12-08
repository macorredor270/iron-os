//! `Math` as scripts see it: trigonometry, logarithms, roots and `random`.

use iron_js::{Engine, Limits, Value};

fn number(source: &str) -> f64 {
    let mut engine = Engine::new(Limits::default());
    match engine.eval(source) {
        Ok(Value::Number(value)) => value,
        other => panic!("`{source}` gave {other:?}"),
    }
}

fn close(source: &str, expected: f64) {
    let value = number(source);
    assert!(
        (value - expected).abs() <= 1.0e-9 * (1.0 + expected.abs()),
        "`{source}` gave {value}, expected {expected}"
    );
}

#[test]
fn trigonometry_matches_the_usual_values() {
    close("Math.sin(Math.PI / 6)", 0.5);
    close("Math.cos(Math.PI / 3)", 0.5);
    close("Math.tan(Math.PI / 4)", 1.0);
    close("Math.atan2(1, 1)", core::f64::consts::FRAC_PI_4);
    close("Math.asin(1)", core::f64::consts::FRAC_PI_2);
    close("Math.acos(-1)", core::f64::consts::PI);
    close("Math.atan(Infinity)", core::f64::consts::FRAC_PI_2);
}

#[test]
fn logarithms_roots_and_constants() {
    assert_eq!(number("Math.log2(1024)"), 10.0);
    assert_eq!(number("Math.log10(1e6)"), 6.0);
    assert_eq!(number("Math.cbrt(-27)"), -3.0);
    assert_eq!(number("Math.hypot(3, 4, 12)"), 13.0);
    assert_eq!(number("Math.hypot(NaN, Infinity)"), f64::INFINITY);
    close("Math.SQRT2 * Math.SQRT1_2", 1.0);
    close("Math.LN2 * Math.LOG2E", 1.0);
    close("Math.tanh(1)", 0.761_594_155_955_764_9);
}

#[test]
fn random_stays_in_unit_interval_and_varies() {
    let mut engine = Engine::new(Limits::default());
    let value = engine
        .eval(
            "var seen = {}; var ok = true; \
             for (var i = 0; i < 200; i++) { var r = Math.random(); \
               if (!(r >= 0 && r < 1)) ok = false; seen[r] = 1; } \
             ok && Object.keys(seen).length > 190",
        )
        .unwrap();
    assert_eq!(value, Value::Bool(true));
}
