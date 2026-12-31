//! Random functions, compiled and interpreted (`tests/fuzz.js`).
//! `FUZZ=from,count` when building tries others.

use iron_js::{Engine, Limits, Value};

fn agree(from: u32, count: u32) {
    let mut engine = Engine::new(Limits {
        max_steps: u64::MAX,
        max_memory: 200_000,
        ..Limits::default()
    });
    let script = format!("{}\nrun({from}, {count})", include_str!("fuzz.js"));
    match engine.eval(&script) {
        Ok(Value::Str(answer)) => assert!(answer.is_empty(), "{answer}"),
        Ok(_) => panic!("no answer"),
        Err(error) => panic!("{}", error.message),
    }
}

#[test]
fn compiled_and_interpreted_agree() {
    agree(1, 300);
}

#[test]
fn compiled_and_interpreted_agree_elsewhere() {
    let more = option_env!("FUZZ").and_then(|text| {
        let (from, count) = text.split_once(',')?;
        Some((from.parse().ok()?, count.parse().ok()?))
    });
    let (from, count) = more.unwrap_or((1001, 300));
    agree(from, count);
}
