//! `Intl` with our own English and Spanish data.

use iron_js::{Engine, Limits};

fn run(source: &str) -> String {
    let mut engine = Engine::new(Limits::default());
    let value = engine.eval(source).expect(source);
    value.to_js_string(engine.heap())
}

#[test]
fn numbers() {
    let out = run("[
        new Intl.NumberFormat('en-US', {style: 'currency', currency: 'USD'}).format(-1234.5),
        (1234567.891).toLocaleString('es-ES'),
        new Intl.NumberFormat('es-ES', {style: 'currency', currency: 'EUR'}).format(1234.5),
        new Intl.NumberFormat('en', {notation: 'compact'}).format(1234567),
        new Intl.NumberFormat('en', {style: 'percent'}).format(0.256),
        (1.005).toLocaleString('en', {maximumFractionDigits: 2}),
        new Intl.NumberFormat('en', {style: 'unit', unit: 'kilometer-per-hour'}).format(50),
        12345n.toLocaleString(),
    ].join('|')");
    assert_eq!(
        out,
        "-$1,234.50|1.234.567,891|1234,50\u{a0}€|1.2M|26%|1.01|50 km/h|12,345"
    );
}

#[test]
fn dates() {
    let out = run("var d = new Date(Date.UTC(2026, 0, 5, 15, 4, 5));
    [
        d.toLocaleString(),
        d.toLocaleDateString('es-ES'),
        d.toLocaleDateString('en-US', {weekday: 'long', year: 'numeric', month: 'long', day: 'numeric'}),
        d.toLocaleDateString('es', {month: 'long', year: 'numeric'}),
        d.toLocaleTimeString('es-ES', {timeZone: 'Europe/Madrid'}),
        new Intl.DateTimeFormat('en-GB', {dateStyle: 'medium'}).format(d),
        [d].toLocaleString('en-US', {timeZone: 'America/New_York'}),
    ].join('|')");
    assert_eq!(
        out,
        "1/5/2026, 3:04:05 PM|5/1/2026|Monday, January 5, 2026|enero de 2026|16:04:05|5 Jan 2026|1/5/2026, 10:04:05 AM"
    );
}

#[test]
fn words() {
    let out = run("[
        new Intl.PluralRules('en', {type: 'ordinal'}).select(23),
        new Intl.RelativeTimeFormat('en', {numeric: 'auto'}).format(-1, 'day'),
        new Intl.RelativeTimeFormat('es').format(-3, 'days'),
        new Intl.ListFormat('es').format(['a', 'b', 'c']),
        ['z', 'á', 'a'].sort(new Intl.Collator('es').compare).join(''),
        'a'.localeCompare('A', undefined, {sensitivity: 'base'}),
        [...new Intl.Segmenter().segment('a\\u{1f1ea}\\u{1f1f8}')].length,
        [...new Intl.Segmenter('en', {granularity: 'word'}).segment(\"It's 1.5 km\")]
            .filter(s => s.isWordLike).length,
        new Intl.DisplayNames('es', {type: 'region'}).of('ES'),
        new Intl.Locale('es-latn-es').toString(),
        Intl.getCanonicalLocales('EN-us')[0],
        typeof Intl,
    ].join('|')");
    assert_eq!(
        out,
        "few|yesterday|hace 3 días|a, b y c|aáz|0|2|3|España|es-Latn-ES|en-US|object"
    );
}

#[test]
fn spanish_sorts_enye_as_its_own_letter() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let out = engine
        .eval("['oso','ñu','nube','nz'].sort((a,b)=>a.localeCompare(b,'es')).join()")
        .unwrap();
    assert_eq!(out.to_js_string(engine.heap()), "nube,nz,ñu,oso");
}
