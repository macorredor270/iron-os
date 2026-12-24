//! `Temporal`, ISO calendar only.

use iron_js::{Engine, Limits};

fn run(source: &str) -> String {
    let mut engine = Engine::new(Limits::default());
    let value = engine.eval(source).expect(source);
    value.to_js_string(engine.heap())
}

#[test]
fn arithmetic_and_zones() {
    let out = run("var d = Temporal.PlainDate.from('2026-01-31');
    var z = Temporal.ZonedDateTime.from('2026-03-28T12:00[Europe/Madrid]');
    [
        d.add({months: 1}),
        d.until('2026-03-01', {largestUnit: 'month'}),
        z.add({days: 1}),
        z.add({hours: 24}).hour,
        Temporal.Duration.from({hours: 25, minutes: 90}).round({largestUnit: 'day'}),
        Temporal.Instant.from('2026-01-01T00:00Z').epochNanoseconds,
        Temporal.PlainTime.from('23:59').toString(),
    ].join(' ')");
    assert_eq!(
        out,
        "2026-02-28 P1M1D 2026-03-29T12:00:00+02:00[Europe/Madrid] 13 P1DT2H30M 1767225600000000000 23:59:00"
    );
}

#[test]
fn other_calendars_are_refused() {
    let out =
        run("try { Temporal.PlainDate.from('2026-01-01[u-ca=hebrew]') } catch (e) { e.name }");
    assert_eq!(out, "RangeError");
}
