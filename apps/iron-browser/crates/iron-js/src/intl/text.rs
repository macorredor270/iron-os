//! `Intl.PluralRules`, `RelativeTimeFormat`, `Segmenter`, `DisplayNames` and
//! `Locale`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::number::{Decimal, NumberFormat};
use super::*;

// --------------------------------------------------------------- PluralRules

struct PluralRules {
    locale: Locale,
    ordinal: bool,
    format: NumberFormat,
}

/// The CLDR category of a number already formatted as `parts`.
fn category(locale: &Locale, ordinal: bool, parts: &[(&str, String)]) -> &'static str {
    let find = |kind: &str| -> String {
        parts
            .iter()
            .filter(|part| part.0 == kind)
            .map(|part| part.1.as_str())
            .collect()
    };
    let (integer, fraction) = (find("integer"), find("fraction"));
    if integer.is_empty() {
        return "other";
    }
    let tail: u32 = integer[integer.len().saturating_sub(2)..]
        .parse()
        .unwrap_or(0);
    if ordinal {
        if locale.es() || !fraction.is_empty() {
            return "other";
        }
        return match (tail % 10, tail) {
            (1, t) if t != 11 => "one",
            (2, t) if t != 12 => "two",
            (3, t) if t != 13 => "few",
            _ => "other",
        };
    }
    let is_one = integer == "1";
    if locale.es() {
        if is_one && fraction.bytes().all(|b| b == b'0') {
            "one"
        } else if fraction.is_empty() && integer.len() > 6 && integer.ends_with("000000") {
            "many"
        } else {
            "other"
        }
    } else if is_one && fraction.is_empty() {
        "one"
    } else {
        "other"
    }
}

fn plural_rules(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    constructing(engine, &this, "PluralRules")?;
    let bag = options(engine, argument(args, 1))?;
    let kind = choice(engine, &bag, "type", &["cardinal", "ordinal"])?;
    let mut format = NumberFormat::new(engine, &argument(args, 0), &bag)?;
    let data = PluralRules {
        locale: format.locale.clone(),
        ordinal: kind.is_some_and(|k| k == "ordinal"),
        format: {
            format.locale.lang = Lang::En;
            format
        },
    };
    store(engine, this, "PluralRules", false, data)
}

impl PluralRules {
    fn select(&self, engine: &mut Engine, value: &Value) -> Result<&'static str, JsError> {
        let value = engine.number_of(value)?;
        if !value.is_finite() {
            return Ok("other");
        }
        let parts = self.format.parts(Decimal::of(value));
        Ok(category(&self.locale, self.ordinal, &parts))
    }
}

fn select(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect::<PluralRules>(engine, &this, "PluralRules")?;
    Ok(Value::str(data.select(engine, &argument(args, 0))?))
}

fn select_range(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect::<PluralRules>(engine, &this, "PluralRules")?;
    let (start, end) = (argument(args, 0), argument(args, 1));
    if start == Value::Undefined || end == Value::Undefined {
        return fail("TypeError: start and end are required");
    }
    if engine.number_of(&start)?.is_nan() {
        return fail("RangeError: a range end is NaN");
    }
    if engine.number_of(&end)?.is_nan() {
        return fail("RangeError: a range end is NaN");
    }
    Ok(Value::str(data.select(engine, &end)?))
}

fn plural_options(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let data = expect::<PluralRules>(engine, &this, "PluralRules")?;
    let kind = if data.ordinal { "ordinal" } else { "cardinal" };
    let categories: &[&str] = match (data.locale.es(), data.ordinal) {
        (false, true) => &["few", "one", "two", "other"],
        (false, false) => &["one", "other"],
        (true, true) => &["other"],
        (true, false) => &["one", "many", "other"],
    };
    let categories = categories.iter().map(|c| Value::str(c)).collect();
    let categories = array(engine, categories);
    Ok(record(
        engine,
        &[
            ("locale", Value::str(&data.locale.name)),
            ("type", Value::str(kind)),
            ("pluralCategories", categories),
        ],
    ))
}

// -------------------------------------------------------- RelativeTimeFormat

struct RelativeTime {
    locale: Locale,
    style: String,
    auto: bool,
    format: NumberFormat,
}

/// Unit, short forms (English, Spanish singular and plural).
const PERIODS: &[(&str, [&str; 3])] = &[
    ("second", ["sec.", "s", "s"]),
    ("minute", ["min.", "min", "min"]),
    ("hour", ["hr.", "h", "h"]),
    ("day", ["day", "d", "d"]),
    ("week", ["wk.", "sem.", "sem."]),
    ("month", ["mo.", "mes", "meses"]),
    ("quarter", ["qtr.", "trim.", "trim."]),
    ("year", ["yr.", "año", "años"]),
];

const PERIODS_ES: &[(&str, &str, &str, bool)] = &[
    ("second", "segundo", "segundos", false),
    ("minute", "minuto", "minutos", false),
    ("hour", "hora", "horas", true),
    ("day", "día", "días", false),
    ("week", "semana", "semanas", true),
    ("month", "mes", "meses", false),
    ("quarter", "trimestre", "trimestres", false),
    ("year", "año", "años", false),
];

fn relative_time(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    constructing(engine, &this, "RelativeTimeFormat")?;
    let locale = resolve_locale(engine, &argument(args, 0))?;
    let bag = options(engine, argument(args, 1))?;
    let style = choice(engine, &bag, "style", &["long", "short", "narrow"])?;
    let numeric = choice(engine, &bag, "numeric", &["always", "auto"])?;
    let name = Value::str(&locale.name);
    let data = RelativeTime {
        format: NumberFormat::new(engine, &name, &Value::Undefined)?,
        locale,
        style: style.unwrap_or("long".into()),
        auto: numeric.is_some_and(|n| n == "auto"),
    };
    store(engine, this, "RelativeTimeFormat", false, data)
}

/// The words `numeric: 'auto'` says instead of -2..2.
fn phrase(es: bool, unit: &str, value: f64) -> Option<String> {
    if value != crate::math::trunc(value) || !(-2.0..=2.0).contains(&value) {
        return None;
    }
    let n = value as i64;
    if es {
        let word = match (unit, n) {
            ("second", 0) => "ahora",
            ("minute", 0) => "este minuto",
            ("hour", 0) => "esta hora",
            ("day", -2) => "anteayer",
            ("day", -1) => "ayer",
            ("day", 0) => "hoy",
            ("day", 1) => "mañana",
            ("day", 2) => "pasado mañana",
            _ => "",
        };
        if !word.is_empty() {
            return Some(word.to_string());
        }
        let (_, one, _, feminine) = PERIODS_ES.iter().find(|p| p.0 == unit)?;
        if matches!(unit, "second" | "minute" | "hour" | "day") {
            return None;
        }
        return Some(match n {
            -1 => format!("{} {one} pasad{}", article(*feminine), ending(*feminine)),
            0 => format!("est{} {one}", if *feminine { "a" } else { "e" }),
            1 => format!("{} próxim{} {one}", article(*feminine), ending(*feminine)),
            _ => return None,
        });
    }
    Some(match (unit, n) {
        ("second", 0) => "now".to_string(),
        ("minute" | "hour", 0) => format!("this {unit}"),
        ("day", -1) => "yesterday".to_string(),
        ("day", 0) => "today".to_string(),
        ("day", 1) => "tomorrow".to_string(),
        ("week" | "month" | "quarter" | "year", -1) => format!("last {unit}"),
        ("week" | "month" | "quarter" | "year", 0) => format!("this {unit}"),
        ("week" | "month" | "quarter" | "year", 1) => format!("next {unit}"),
        _ => return None,
    })
}

fn article(feminine: bool) -> &'static str {
    if feminine { "la" } else { "el" }
}

fn ending(feminine: bool) -> &'static str {
    if feminine { "a" } else { "o" }
}

impl RelativeTime {
    fn parts(
        &self,
        engine: &mut Engine,
        args: &[Value],
    ) -> Result<(Vec<(&'static str, String)>, &'static str), JsError> {
        let value = engine.number_of(&argument(args, 0))?;
        let unit = engine.text_of(&argument(args, 1))?;
        let singular = unit.strip_suffix('s').unwrap_or(&unit);
        let Some((name, short)) = PERIODS.iter().find(|p| p.0 == singular) else {
            return fail(format!("RangeError: invalid unit argument: {unit}"));
        };
        if !value.is_finite() {
            return fail("RangeError: invalid time value");
        }
        let es = self.locale.es();
        if self.auto
            && let Some(text) = phrase(es, name, value)
        {
            return Ok((alloc::vec![("literal", text)], name));
        }
        let past = value.is_sign_negative();
        let number = self.format.parts(Decimal::of(crate::math::abs(value)));
        let one = category(&self.locale, false, &number) == "one";
        let word = if self.style != "long" {
            short[if es { 1 + usize::from(!one) } else { 0 }].to_string()
        } else if es {
            let found = PERIODS_ES.iter().find(|p| p.0 == *name);
            let words = found.map(|p| if one { p.1 } else { p.2 });
            words.unwrap_or_default().to_string()
        } else {
            format!("{name}{}", if one { "" } else { "s" })
        };
        let word = if !es && *name == "day" && !one {
            "days".to_string()
        } else {
            word
        };
        let mut out = Vec::new();
        let before = match (es, past) {
            (true, true) => "hace ",
            (true, false) => "dentro de ",
            (false, false) => "in ",
            (false, true) => "",
        };
        if !before.is_empty() {
            out.push(("literal", before.to_string()));
        }
        out.extend(number);
        let after = if !es && past { " ago" } else { "" };
        out.push(("literal", format!(" {word}{after}")));
        Ok((out, name))
    }
}

fn relative_format(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect::<RelativeTime>(engine, &this, "RelativeTimeFormat")?;
    let (parts, _) = data.parts(engine, args)?;
    Ok(Value::str(&join(&parts)))
}

fn relative_parts(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect::<RelativeTime>(engine, &this, "RelativeTimeFormat")?;
    let (parts, unit) = data.parts(engine, args)?;
    let list = parts
        .iter()
        .map(|(kind, value)| {
            let unit = if *kind == "literal" {
                Value::Undefined
            } else {
                Value::str(unit)
            };
            record(
                engine,
                &[
                    ("type", Value::str(kind)),
                    ("value", Value::str(value)),
                    ("unit", unit),
                ],
            )
        })
        .collect();
    Ok(array(engine, list))
}

fn relative_options(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let data = expect::<RelativeTime>(engine, &this, "RelativeTimeFormat")?;
    let numeric = if data.auto { "auto" } else { "always" };
    Ok(record(
        engine,
        &[
            ("locale", Value::str(&data.locale.name)),
            ("style", Value::str(&data.style)),
            ("numeric", Value::str(numeric)),
            ("numberingSystem", Value::str("latn")),
        ],
    ))
}

// ----------------------------------------------------------------- Segmenter

struct Segmenter {
    locale: Locale,
    granularity: String,
}

struct Segments {
    text: String,
    granularity: String,
}

/// Marks and joiners that stay with the character before them.
fn extends(c: char) -> bool {
    matches!(u32::from(c),
        0x300..=0x36f | 0x483..=0x489 | 0x591..=0x5c7 | 0x610..=0x61a | 0x64b..=0x65f
        | 0x900..=0x903 | 0x93a..=0x94f | 0x951..=0x957 | 0xe31 | 0xe34..=0xe3a
        | 0xe47..=0xe4e | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x200c..=0x200d
        | 0x20d0..=0x20ff | 0x3099..=0x309a | 0xfe00..=0xfe0f | 0xfe20..=0xfe2f
        | 0x1f3fb..=0x1f3ff | 0xe0020..=0xe007f)
}

fn regional(c: char) -> bool {
    ('\u{1f1e6}'..='\u{1f1ff}').contains(&c)
}

/// The length in bytes of the grapheme cluster at the start of `text`.
///
/// shortcut: marks of the common scripts, emoji sequences and flags; not the
/// whole of UAX 29 (no Hangul jamo or Indic conjuncts).
fn grapheme(text: &str) -> usize {
    let mut chars = text.char_indices().peekable();
    let Some((_, first)) = chars.next() else {
        return 0;
    };
    if first == '\r' {
        return if text[1..].starts_with('\n') { 2 } else { 1 };
    }
    let mut previous = first;
    let mut flags = usize::from(regional(first));
    while let Some(&(at, c)) = chars.peek() {
        let joined = !previous.is_control()
            && (extends(c) || previous == '\u{200d}' || (flags == 1 && regional(c)));
        if !joined {
            return at;
        }
        flags += usize::from(regional(c));
        previous = c;
        chars.next();
    }
    text.len()
}

fn word_like(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn ideograph(c: char) -> bool {
    matches!(u32::from(c), 0x3040..=0x30ff | 0x3400..=0x9fff | 0xf900..=0xfaff)
}

/// The length of the next word or sentence.
fn segment(text: &str, granularity: &str) -> usize {
    match granularity {
        "word" => {
            let Some(first) = text.chars().next() else {
                return 0;
            };
            if first == ' ' {
                return text.len() - text.trim_start_matches(' ').len();
            }
            // shortcut: each Chinese or Japanese character is a word; needs a
            // dictionary.
            if !word_like(first) || ideograph(first) {
                return grapheme(text);
            }
            let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
            let letter = |c: Option<char>| c.is_some_and(|c| c.is_alphabetic());
            let mut previous = None;
            let mut chars = text.char_indices();
            while let Some((at, c)) = chars.next() {
                let next = chars.clone().next().map(|n| n.1);
                let inside = (word_like(c) && !ideograph(c))
                    || (at > 0 && extends(c))
                    || (matches!(c, '\'' | '’' | '.' | ':') && letter(previous) && letter(next))
                    || (matches!(c, '.' | ',') && digit(previous) && digit(next));
                if !inside {
                    return at;
                }
                previous = Some(c);
            }
            text.len()
        }
        "sentence" => {
            let mut ended = false;
            let mut space = false;
            for (at, c) in text.char_indices() {
                if c == '\n' {
                    return at + 1;
                }
                if matches!(c, '.' | '!' | '?' | '。' | '！' | '？') {
                    if space {
                        return at;
                    }
                    ended = true;
                } else if ended && c.is_whitespace() {
                    space = true;
                } else if ended && !matches!(c, '"' | '\'' | ')' | ']' | '”' | '’') {
                    if space {
                        return at;
                    }
                    ended = false;
                }
            }
            text.len()
        }
        _ => grapheme(text),
    }
}

fn segment_record(
    engine: &mut Engine,
    data: &Segments,
    part: &str,
    index: usize,
    input: &Value,
) -> Value {
    let like = if data.granularity == "word" {
        Value::Bool(part.chars().any(|c| c.is_alphanumeric()))
    } else {
        Value::Undefined
    };
    record(
        engine,
        &[
            ("segment", Value::str(part)),
            ("index", Value::Number(index as f64)),
            ("input", input.clone()),
            ("isWordLike", like),
        ],
    )
}

fn segmenter(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    constructing(engine, &this, "Segmenter")?;
    let locale = resolve_locale(engine, &argument(args, 0))?;
    let bag = options(engine, argument(args, 1))?;
    let granularity = choice(
        engine,
        &bag,
        "granularity",
        &["grapheme", "word", "sentence"],
    )?;
    let data = Segmenter {
        locale,
        granularity: granularity.unwrap_or("grapheme".into()),
    };
    store(engine, this, "Segmenter", false, data)
}

fn segmenter_segment(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect::<Segmenter>(engine, &this, "Segmenter")?;
    let text = engine.text_of(&argument(args, 0))?;
    let segments = Segments {
        text: text.into(),
        granularity: data.granularity.clone(),
    };
    Ok(make(engine, "Segments", segments))
}

fn containing(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect::<Segments>(engine, &this, "Segments")?;
    let index = match argument(args, 0) {
        Value::Undefined => 0.0,
        value => engine.number_of(&value)?,
    };
    let index = if index.is_nan() {
        0.0
    } else {
        crate::math::trunc(index)
    };
    if index < 0.0 {
        return Ok(Value::Undefined);
    }
    let (mut at, mut units) = (0, 0);
    while at < data.text.len() {
        let length = segment(&data.text[at..], &data.granularity).max(1);
        let part = &data.text[at..at + length];
        let size = crate::units::count(part);
        if index < (units + size) as f64 {
            let input = Value::str(&data.text);
            return Ok(segment_record(engine, &data, part, units, &input));
        }
        at += length;
        units += size;
    }
    Ok(Value::Undefined)
}

/// The iterator of `Segments`, over a list made at once.
///
/// shortcut: texts past 100 000 segments are refused; a lazy iterator then.
fn segments_iterator(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let data = expect::<Segments>(engine, &this, "Segments")?;
    let input = Value::str(&data.text);
    let mut list = Vec::new();
    let (mut at, mut units) = (0, 0);
    while at < data.text.len() {
        let length = segment(&data.text[at..], &data.granularity).max(1);
        let part = &data.text[at..at + length];
        list.push(segment_record(engine, &data, part, units, &input));
        at += length;
        units += crate::units::count(part);
        if list.len() > 100_000 {
            return fail("RangeError: too many segments");
        }
    }
    let list = array(engine, list);
    invoke(engine, &list, "values", Vec::new())
}

fn segmenter_options(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let data = expect::<Segmenter>(engine, &this, "Segmenter")?;
    Ok(record(
        engine,
        &[
            ("locale", Value::str(&data.locale.name)),
            ("granularity", Value::str(&data.granularity)),
        ],
    ))
}

// -------------------------------------------------------------- DisplayNames

/// Code, English name, Spanish name.
type Names = &'static [(&'static str, &'static str, &'static str)];

const LANGUAGES: Names = &[
    ("ar", "Arabic", "árabe"),
    ("ca", "Catalan", "catalán"),
    ("de", "German", "alemán"),
    ("el", "Greek", "griego"),
    ("en", "English", "inglés"),
    ("en-GB", "British English", "inglés británico"),
    ("en-US", "American English", "inglés estadounidense"),
    ("es", "Spanish", "español"),
    ("es-ES", "European Spanish", "español de España"),
    ("es-MX", "Mexican Spanish", "español de México"),
    ("eu", "Basque", "euskera"),
    ("fr", "French", "francés"),
    ("gl", "Galician", "gallego"),
    ("he", "Hebrew", "hebreo"),
    ("hi", "Hindi", "hindi"),
    ("it", "Italian", "italiano"),
    ("ja", "Japanese", "japonés"),
    ("ko", "Korean", "coreano"),
    ("nl", "Dutch", "neerlandés"),
    ("pl", "Polish", "polaco"),
    ("pt", "Portuguese", "portugués"),
    ("ru", "Russian", "ruso"),
    ("sv", "Swedish", "sueco"),
    ("tr", "Turkish", "turco"),
    ("uk", "Ukrainian", "ucraniano"),
    ("zh", "Chinese", "chino"),
];

const REGIONS: Names = &[
    ("AR", "Argentina", "Argentina"),
    ("AT", "Austria", "Austria"),
    ("AU", "Australia", "Australia"),
    ("BE", "Belgium", "Bélgica"),
    ("BR", "Brazil", "Brasil"),
    ("CA", "Canada", "Canadá"),
    ("CH", "Switzerland", "Suiza"),
    ("CL", "Chile", "Chile"),
    ("CN", "China", "China"),
    ("CO", "Colombia", "Colombia"),
    ("DE", "Germany", "Alemania"),
    ("DK", "Denmark", "Dinamarca"),
    ("ES", "Spain", "España"),
    ("FI", "Finland", "Finlandia"),
    ("FR", "France", "Francia"),
    ("GB", "United Kingdom", "Reino Unido"),
    ("GR", "Greece", "Grecia"),
    ("IE", "Ireland", "Irlanda"),
    ("IN", "India", "India"),
    ("IT", "Italy", "Italia"),
    ("JP", "Japan", "Japón"),
    ("KR", "South Korea", "Corea del Sur"),
    ("MX", "Mexico", "México"),
    ("NL", "Netherlands", "Países Bajos"),
    ("NO", "Norway", "Noruega"),
    ("NZ", "New Zealand", "Nueva Zelanda"),
    ("PE", "Peru", "Perú"),
    ("PL", "Poland", "Polonia"),
    ("PT", "Portugal", "Portugal"),
    ("RU", "Russia", "Rusia"),
    ("SE", "Sweden", "Suecia"),
    ("US", "United States", "Estados Unidos"),
    ("UY", "Uruguay", "Uruguay"),
    ("VE", "Venezuela", "Venezuela"),
];

const SCRIPTS: Names = &[
    ("Arab", "Arabic", "árabe"),
    ("Cyrl", "Cyrillic", "cirílico"),
    ("Grek", "Greek", "griego"),
    ("Hans", "Simplified Han", "han simplificado"),
    ("Hant", "Traditional Han", "han tradicional"),
    ("Hebr", "Hebrew", "hebreo"),
    ("Latn", "Latin", "latino"),
];

const FIELDS: Names = &[
    ("era", "era", "era"),
    ("year", "year", "año"),
    ("quarter", "quarter", "trimestre"),
    ("month", "month", "mes"),
    ("weekOfYear", "week", "semana"),
    ("weekday", "day of the week", "día de la semana"),
    ("day", "day", "día"),
    ("dayPeriod", "AM/PM", "a. m./p. m."),
    ("hour", "hour", "hora"),
    ("minute", "minute", "minuto"),
    ("second", "second", "segundo"),
    ("timeZoneName", "time zone", "zona horaria"),
];

struct DisplayNames {
    locale: Locale,
    kind: String,
    style: String,
    fallback: String,
}

fn display_names(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    constructing(engine, &this, "DisplayNames")?;
    let locale = resolve_locale(engine, &argument(args, 0))?;
    let bag = argument(args, 1);
    if !is_object(engine, &bag) {
        return fail("TypeError: options must be an object");
    }
    let style = choice(engine, &bag, "style", &["narrow", "short", "long"])?;
    let kind = choice(
        engine,
        &bag,
        "type",
        &[
            "language",
            "region",
            "script",
            "currency",
            "calendar",
            "dateTimeField",
        ],
    )?;
    let fallback = choice(engine, &bag, "fallback", &["code", "none"])?;
    let Some(kind) = kind else {
        return fail("TypeError: type is required");
    };
    let data = DisplayNames {
        locale,
        kind,
        style: style.unwrap_or("long".into()),
        fallback: fallback.unwrap_or("code".into()),
    };
    store(engine, this, "DisplayNames", false, data)
}

fn display_of(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect::<DisplayNames>(engine, &this, "DisplayNames")?;
    let code = String::from(engine.text_of(&argument(args, 0))?);
    let es = data.locale.es();
    let invalid = || fail(format!("RangeError: invalid code: {code}"));
    let (code, table) = match data.kind.as_str() {
        "language" => match Tag::parse(&code) {
            Some(tag) if tag.keywords.is_empty() && tag.rest.is_empty() => {
                (tag.base_name(), LANGUAGES)
            }
            _ => return invalid(),
        },
        "region" => {
            if !matches!(code.len(), 2 | 3) || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return invalid();
            }
            (code.to_ascii_uppercase(), REGIONS)
        }
        "script" => {
            if code.len() != 4 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
                return invalid();
            }
            let mut name = code.to_ascii_lowercase();
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            (name, SCRIPTS)
        }
        "currency" => {
            if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
                return invalid();
            }
            let code = code.to_ascii_uppercase();
            let found = super::number::CURRENCIES.iter().find(|c| c.0 == code);
            let name = found.map(|c| c.3[usize::from(es) * 2].to_string());
            return Ok(data.answer(code, name));
        }
        "dateTimeField" => {
            if !FIELDS.iter().any(|f| f.0 == code) {
                return invalid();
            }
            (code.clone(), FIELDS)
        }
        _ => {
            let name = match code.as_str() {
                "gregory" if es => Some("calendario gregoriano"),
                "gregory" => Some("Gregorian Calendar"),
                "iso8601" if es => Some("calendario ISO 8601"),
                "iso8601" => Some("ISO-8601 Calendar"),
                _ => None,
            };
            return Ok(data.answer(code.clone(), name.map(String::from)));
        }
    };
    let found = table.iter().find(|entry| entry.0 == code);
    let name = found.map(|entry| if es { entry.2 } else { entry.1 }.to_string());
    Ok(data.answer(code, name))
}

impl DisplayNames {
    fn answer(&self, code: String, name: Option<String>) -> Value {
        match name {
            Some(name) => Value::str(&name),
            None if self.fallback == "code" => Value::str(&code),
            None => Value::Undefined,
        }
    }
}

fn display_options(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let data = expect::<DisplayNames>(engine, &this, "DisplayNames")?;
    Ok(record(
        engine,
        &[
            ("locale", Value::str(&data.locale.name)),
            ("style", Value::str(&data.style)),
            ("type", Value::str(&data.kind)),
            ("fallback", Value::str(&data.fallback)),
        ],
    ))
}

// -------------------------------------------------------------------- Locale

/// Language (and script or region), and its likely script and region.
const LIKELY: &[(&str, &str, &str)] = &[
    ("en", "Latn", "US"),
    ("es", "Latn", "ES"),
    ("fr", "Latn", "FR"),
    ("de", "Latn", "DE"),
    ("it", "Latn", "IT"),
    ("pt", "Latn", "BR"),
    ("ca", "Latn", "ES"),
    ("eu", "Latn", "ES"),
    ("gl", "Latn", "ES"),
    ("nl", "Latn", "NL"),
    ("ru", "Cyrl", "RU"),
    ("uk", "Cyrl", "UA"),
    ("ar", "Arab", "EG"),
    ("he", "Hebr", "IL"),
    ("hi", "Deva", "IN"),
    ("ja", "Jpan", "JP"),
    ("ko", "Kore", "KR"),
    ("zh", "Hans", "CN"),
];

fn locale(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let id = constructing(engine, &this, "Locale")?;
    let source = argument(args, 0);
    let mut tag = match slots::<Tag>(engine, &source) {
        Some(tag) => (*tag).clone(),
        None => {
            if !matches!(source, Value::Str(_)) && !is_object(engine, &source) {
                return fail("TypeError: locale must be a string or an object");
            }
            let text = engine.text_of(&source)?;
            let Some(tag) = Tag::parse(&text) else {
                return fail(format!("RangeError: invalid language tag: {text}"));
            };
            tag
        }
    };
    let bag = options(engine, argument(args, 1))?;
    for (name, slot) in [("language", 0), ("script", 1), ("region", 2)] {
        if let Some(value) = choice(engine, &bag, name, &[])? {
            let mut probe = String::from(if slot == 0 { "" } else { "und-" });
            probe.push_str(&value);
            let parsed = Tag::parse(&probe).filter(|_| !value.contains('-'));
            let got = parsed.map(|p| alloc::vec![p.language, p.script, p.region].swap_remove(slot));
            let Some(got) = got.filter(|g| !g.is_empty()) else {
                return fail(format!("RangeError: invalid {name}: {value}"));
            };
            match slot {
                0 => tag.language = got,
                1 => tag.script = got,
                _ => tag.region = got,
            }
        }
    }
    let mut extra = Vec::new();
    for (name, key) in [
        ("calendar", "ca"),
        ("collation", "co"),
        ("hourCycle", "hc"),
        ("caseFirst", "kf"),
        ("numeric", "kn"),
        ("numberingSystem", "nu"),
    ] {
        let value = read(engine, &bag, name)?;
        if value == Value::Undefined {
            continue;
        }
        let value = if key == "kn" {
            String::from(if value.truthy() { "" } else { "false" })
        } else {
            let text = engine.text_of(&value)?;
            let valid = !text.is_empty()
                && text
                    .split('-')
                    .all(|p| p.len() >= 3 && p.len() <= 8 || key == "hc");
            if !valid || !text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return fail(format!("RangeError: invalid {name}: {text}"));
            }
            text.to_ascii_lowercase()
        };
        extra.push((key.to_string(), value));
    }
    for (key, value) in extra {
        tag.keywords.retain(|k| k.0 != key);
        tag.keywords.push((key, value));
    }
    tag.keywords.sort();
    set_slots(engine, id, tag);
    Ok(this)
}

fn tag_of(engine: &Engine, this: &Value) -> Result<alloc::rc::Rc<Tag>, JsError> {
    expect(engine, this, "Locale")
}

/// A part of the tag, `undefined` when it has none.
fn field<const N: usize>(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let tag = tag_of(engine, &this)?;
    let keyword = |key: &str| tag.keyword(key).map(String::from);
    let text = match N {
        0 => Some(tag.language.clone()),
        1 => Some(tag.script.clone()).filter(|s| !s.is_empty()),
        2 => Some(tag.region.clone()).filter(|s| !s.is_empty()),
        3 => Some(tag.base_name()),
        4 => keyword("ca"),
        5 => keyword("co"),
        6 => keyword("hc"),
        7 => keyword("kf"),
        8 => keyword("nu"),
        _ => return Ok(Value::Bool(tag.keyword("kn").is_some_and(|v| v != "false"))),
    };
    Ok(text.map_or(Value::Undefined, |text| Value::str(&text)))
}

fn locale_text(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    Ok(Value::str(&tag_of(engine, &this)?.text()))
}

fn maximize(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let mut tag = (*tag_of(engine, &this)?).clone();
    if let Some((_, script, region)) = LIKELY.iter().find(|l| l.0 == tag.language) {
        if tag.script.is_empty() {
            tag.script = String::from(*script);
        }
        if tag.region.is_empty() {
            tag.region = String::from(*region);
        }
    }
    Ok(make(engine, "Locale", tag))
}

fn minimize(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let mut tag = (*tag_of(engine, &this)?).clone();
    if let Some((_, script, region)) = LIKELY.iter().find(|l| l.0 == tag.language) {
        if tag.script == *script {
            tag.script.clear();
        }
        if tag.region == *region {
            tag.region.clear();
        }
    }
    Ok(make(engine, "Locale", tag))
}

pub(super) fn install(engine: &mut Engine, intl: ObjId) {
    let prototype = service(
        engine,
        intl,
        "PluralRules",
        plural_rules,
        plural_options,
        &[("select", 1, select), ("selectRange", 2, select_range)],
    );
    let _ = prototype;
    service(
        engine,
        intl,
        "RelativeTimeFormat",
        relative_time,
        relative_options,
        &[
            ("format", 2, relative_format),
            ("formatToParts", 2, relative_parts),
        ],
    );
    service(
        engine,
        intl,
        "Segmenter",
        segmenter,
        segmenter_options,
        &[("segment", 1, segmenter_segment)],
    );
    let segments = namespace(engine, "Segments");
    remember(engine, "Segments", segments);
    methods(engine, segments, &[("containing", 1, containing)]);
    let iterator = function(engine, "[Symbol.iterator]", 0, segments_iterator);
    hidden(engine, segments, "@@iterator", Value::Object(iterator));
    service(
        engine,
        intl,
        "DisplayNames",
        display_names,
        display_options,
        &[("of", 1, display_of)],
    );
    let (_, prototype) = class(engine, intl, "Locale", 1, locale, "Intl.Locale");
    methods(
        engine,
        prototype,
        &[
            ("toString", 0, locale_text),
            ("maximize", 0, maximize),
            ("minimize", 0, minimize),
        ],
    );
    let fields: [(&str, crate::vm::NativeFn); 10] = [
        ("language", field::<0>),
        ("script", field::<1>),
        ("region", field::<2>),
        ("baseName", field::<3>),
        ("calendar", field::<4>),
        ("collation", field::<5>),
        ("hourCycle", field::<6>),
        ("caseFirst", field::<7>),
        ("numberingSystem", field::<8>),
        ("numeric", field::<9>),
    ];
    for (name, code) in fields {
        getter(engine, prototype, name, code);
    }
}
