//! `Intl` (ECMA-402), made on first use, with locale data written here for
//! English and Spanish; other languages get the English words.
//!
//! shortcut: Latin digits and the Gregorian calendar only; more locale data when
//! a site needs it.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::JsError;
use crate::builtin::*;
use crate::stdlib::{argument, fail, list_of};
use crate::value::{ObjId, Value};
use crate::vm::Engine;

pub(crate) mod date;
pub(crate) mod number;
mod text;

pub(crate) use number::number_to_locale_string;

// ------------------------------------------------------------------- locales

/// A parsed language tag.
#[derive(Clone, Default)]
pub(crate) struct Tag {
    pub language: String,
    pub script: String,
    pub region: String,
    pub variants: Vec<String>,
    /// The `-u-` keywords.
    pub keywords: Vec<(String, String)>,
    /// Other extensions, as written.
    pub rest: String,
}

fn alphanumeric(part: &str) -> bool {
    !part.is_empty() && part.len() <= 8 && part.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn alphabetic(part: &str) -> bool {
    part.bytes().all(|b| b.is_ascii_alphabetic())
}

fn title(part: &str) -> String {
    let mut out = part.to_ascii_lowercase();
    if let Some(first) = out.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    out
}

impl Tag {
    pub fn parse(text: &str) -> Option<Tag> {
        if text.len() > 200 {
            return None;
        }
        let parts: Vec<&str> = text.split('-').collect();
        if !parts.iter().all(|part| alphanumeric(part)) {
            return None;
        }
        let language = parts[0];
        if !alphabetic(language) || !matches!(language.len(), 2 | 3 | 5..=8) {
            return None;
        }
        let mut tag = Tag {
            language: language.to_ascii_lowercase(),
            ..Tag::default()
        };
        let mut at = 1;
        if let Some(part) = parts.get(at)
            && part.len() == 4
            && alphabetic(part)
        {
            tag.script = title(part);
            at += 1;
        }
        if let Some(part) = parts.get(at)
            && ((part.len() == 2 && alphabetic(part))
                || (part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit())))
        {
            tag.region = part.to_ascii_uppercase();
            at += 1;
        }
        while let Some(part) = parts.get(at) {
            let digit = part.as_bytes()[0].is_ascii_digit();
            if !(part.len() >= 5 || (part.len() == 4 && digit)) {
                break;
            }
            let variant = part.to_ascii_lowercase();
            if tag.variants.contains(&variant) {
                return None;
            }
            tag.variants.push(variant);
            at += 1;
        }
        tag.variants.sort();
        let mut seen = Vec::new();
        while let Some(singleton) = parts.get(at) {
            if singleton.len() != 1 {
                return None;
            }
            let singleton = singleton.to_ascii_lowercase();
            if seen.contains(&singleton) {
                return None;
            }
            seen.push(singleton.clone());
            let start = at + 1;
            at = start;
            let least = if singleton == "x" { 1 } else { 2 };
            while at < parts.len() && parts[at].len() >= least {
                at += 1;
            }
            if singleton == "x" {
                at = parts.len();
            }
            if at == start {
                return None;
            }
            let body = &parts[start..at];
            if singleton == "u" {
                let mut key: Option<(String, Vec<String>)> = None;
                for part in body {
                    let part = part.to_ascii_lowercase();
                    if part.len() == 2 {
                        if let Some((name, values)) = key.take() {
                            tag.keywords.push((name, values.join("-")));
                        }
                        key = Some((part, Vec::new()));
                    } else if let Some((_, values)) = &mut key {
                        values.push(part);
                    }
                }
                if let Some((name, values)) = key {
                    tag.keywords.push((name, values.join("-")));
                }
                for (_, value) in &mut tag.keywords {
                    if value == "true" {
                        value.clear();
                    }
                }
                tag.keywords.sort();
            } else {
                tag.rest.push('-');
                tag.rest.push_str(&singleton);
                for part in body {
                    tag.rest.push('-');
                    tag.rest.push_str(&part.to_ascii_lowercase());
                }
            }
        }
        Some(tag)
    }

    pub fn base_name(&self) -> String {
        let mut out = self.language.clone();
        for part in [&self.script, &self.region]
            .into_iter()
            .chain(&self.variants)
        {
            if !part.is_empty() {
                out.push('-');
                out.push_str(part);
            }
        }
        out
    }

    pub fn text(&self) -> String {
        let mut out = self.base_name();
        if !self.keywords.is_empty() {
            out.push_str("-u");
            for (key, value) in &self.keywords {
                out.push('-');
                out.push_str(key);
                if !value.is_empty() {
                    out.push('-');
                    out.push_str(value);
                }
            }
        }
        out.push_str(&self.rest);
        out
    }

    pub fn keyword(&self, key: &str) -> Option<&str> {
        let found = self.keywords.iter().find(|k| k.0 == key)?;
        Some(&found.1)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lang {
    En,
    Es,
}

/// The locale a formatter works in.
#[derive(Clone)]
pub(crate) struct Locale {
    pub lang: Lang,
    /// What `resolvedOptions().locale` says.
    pub name: String,
    pub region: String,
    pub tag: Tag,
}

impl Locale {
    pub fn es(&self) -> bool {
        self.lang == Lang::Es
    }
}

fn supported(tag: &Tag) -> bool {
    matches!(tag.language.as_str(), "en" | "es")
}

/// `CanonicalizeLocaleList`.
pub(crate) fn locale_list(engine: &mut Engine, locales: &Value) -> Result<Vec<Tag>, JsError> {
    let items = match locales {
        Value::Undefined => Vec::new(),
        Value::Str(_) => alloc::vec![locales.clone()],
        Value::Null => return fail("TypeError: invalid locale list"),
        value if slots::<Tag>(engine, value).is_some() => alloc::vec![value.clone()],
        value => list_of(engine, value)?,
    };
    let mut out: Vec<Tag> = Vec::new();
    for item in items.iter().take(1000) {
        let tag = if let Some(tag) = slots::<Tag>(engine, item) {
            (*tag).clone()
        } else {
            if !matches!(item, Value::Str(_)) && !is_object(engine, item) {
                return fail("TypeError: locale must be a string or an object");
            }
            let text = engine.text_of(item)?;
            let Some(tag) = Tag::parse(&text) else {
                return fail(format!("RangeError: invalid language tag: {text}"));
            };
            tag
        };
        if !out.iter().any(|known| known.text() == tag.text()) {
            out.push(tag);
        }
    }
    Ok(out)
}

pub(crate) fn resolve_locale(engine: &mut Engine, locales: &Value) -> Result<Locale, JsError> {
    let list = locale_list(engine, locales)?;
    let tag = list
        .into_iter()
        .find(supported)
        .or_else(|| Tag::parse("en-US"))
        .unwrap_or_default();
    let lang = if tag.language == "es" {
        Lang::Es
    } else {
        Lang::En
    };
    let region = match tag.region.as_str() {
        "" if lang == Lang::Es => "ES".to_string(),
        "" => "US".to_string(),
        region => region.to_string(),
    };
    Ok(Locale {
        lang,
        name: tag.base_name(),
        region,
        tag,
    })
}

fn supported_locales_of(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let list = locale_list(engine, &argument(args, 0))?;
    let bag = options(engine, argument(args, 1))?;
    choice(engine, &bag, "localeMatcher", &["lookup", "best fit"])?;
    let names = list.iter().filter(|tag| supported(tag));
    let names = names.map(|tag| Value::str(&tag.text())).collect();
    Ok(array(engine, names))
}

fn canonical_locales(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let list = locale_list(engine, &argument(args, 0))?;
    let names = list.iter().map(|tag| Value::str(&tag.text())).collect();
    Ok(array(engine, names))
}

fn supported_values_of(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let key = engine.text_of(&argument(args, 0))?;
    let mut list: Vec<String> = match key.as_str() {
        "calendar" => alloc::vec!["gregory".into(), "iso8601".into()],
        "collation" => alloc::vec!["emoji".into(), "eor".into()],
        "currency" => number::CURRENCIES.iter().map(|c| c.0.into()).collect(),
        "numberingSystem" => alloc::vec!["latn".into()],
        "timeZone" => crate::zone::names().map(String::from).collect(),
        "unit" => number::UNITS.iter().map(|u| u.0.into()).collect(),
        _ => return fail(format!("RangeError: invalid key: {key}")),
    };
    list.sort();
    let list = list.iter().map(|name| Value::str(name)).collect();
    Ok(array(engine, list))
}

// ------------------------------------------------------------------- objects

/// An object with these properties, as `resolvedOptions` and the parts are.
pub(crate) fn record(engine: &mut Engine, fields: &[(&str, Value)]) -> Value {
    let fields: Vec<_> = fields
        .iter()
        .filter(|field| field.1 != Value::Undefined)
        .cloned()
        .collect();
    engine.object(&fields)
}

pub(crate) fn parts_array(engine: &mut Engine, parts: &[(&str, String)]) -> Value {
    let list = parts
        .iter()
        .map(|(kind, value)| {
            record(
                engine,
                &[("type", Value::str(kind)), ("value", Value::str(value))],
            )
        })
        .collect();
    array(engine, list)
}

pub(crate) fn join(parts: &[(&str, String)]) -> String {
    parts.iter().map(|part| part.1.as_str()).collect()
}

/// The data behind `this`, which must be what `name` makes.
pub(crate) fn expect<T: core::any::Any>(
    engine: &Engine,
    this: &Value,
    name: &str,
) -> Result<alloc::rc::Rc<T>, JsError> {
    match slots::<T>(engine, this) {
        Some(data) => Ok(data),
        None => fail(format!("TypeError: this is not an Intl.{name}")),
    }
}

/// Stores `data` in the object being constructed; some classes may also be
/// called without `new`.
pub(crate) fn store<T: core::any::Any>(
    engine: &mut Engine,
    this: Value,
    name: &str,
    callable: bool,
    data: T,
) -> Res {
    match constructing(engine, &this, name) {
        Ok(id) => {
            set_slots(engine, id, data);
            Ok(this)
        }
        Err(_) if callable => Ok(make(engine, name, data)),
        Err(error) => Err(error),
    }
}

/// The getter of `format` and `compare`: one function bound to `this`.
pub(crate) fn bound(
    engine: &mut Engine,
    this: &Value,
    length: u8,
    code: crate::vm::NativeFn,
) -> Res {
    let Value::Object(id) = this else {
        return fail("TypeError: incompatible receiver");
    };
    let known = engine.heap().get_property(*id, "$bound");
    if known != Value::Undefined {
        return Ok(known);
    }
    let target = Value::Object(function(engine, "", length, code));
    let bound = invoke(engine, &target, "bind", alloc::vec![this.clone()])?;
    hidden(engine, *id, "$bound", bound.clone());
    Ok(bound)
}

// ------------------------------------------------------------------ Collator

struct Collator {
    locale: Locale,
    usage: String,
    sensitivity: String,
    numeric: bool,
    ignore_punctuation: bool,
    case_first: String,
}

impl Collator {
    fn new(engine: &mut Engine, locales: &Value, bag: &Value) -> Result<Collator, JsError> {
        let locale = resolve_locale(engine, locales)?;
        let bag = options(engine, bag.clone())?;
        let usage = choice(engine, &bag, "usage", &["sort", "search"])?;
        choice(engine, &bag, "localeMatcher", &["lookup", "best fit"])?;
        let numeric = read(engine, &bag, "numeric")?;
        let numeric = match numeric {
            Value::Undefined => locale.tag.keyword("kn").is_some_and(|v| v != "false"),
            value => value.truthy(),
        };
        let case_first = choice(engine, &bag, "caseFirst", &["upper", "lower", "false"])?;
        let sensitivity = choice(
            engine,
            &bag,
            "sensitivity",
            &["base", "accent", "case", "variant"],
        )?;
        let punctuation = read(engine, &bag, "ignorePunctuation")?.truthy();
        Ok(Collator {
            locale,
            usage: usage.unwrap_or("sort".into()),
            sensitivity: sensitivity.unwrap_or("variant".into()),
            numeric,
            ignore_punctuation: punctuation,
            case_first: case_first.unwrap_or("false".into()),
        })
    }

    fn compare(&self, left: &str, right: &str) -> f64 {
        let strip = |text: &str| -> String {
            text.chars()
                .filter(|c| !self.ignore_punctuation || c.is_alphanumeric())
                .collect()
        };
        let [letters, accent, mut case] = crate::strings::collate_levels(
            &strip(left),
            &strip(right),
            self.numeric,
            self.locale.lang == Lang::Es,
        );
        if self.case_first == "upper" {
            case = case.reverse();
        }
        let order = match self.sensitivity.as_str() {
            "base" => letters,
            "accent" => letters.then(accent),
            "case" => letters.then(case),
            _ => letters.then(accent).then(case),
        };
        match order {
            Ordering::Less => -1.0,
            Ordering::Equal => 0.0,
            Ordering::Greater => 1.0,
        }
    }
}

/// `String.prototype.localeCompare`.
pub(crate) fn compare(
    engine: &mut Engine,
    locales: &Value,
    bag: &Value,
    left: &str,
    right: &str,
) -> Result<f64, JsError> {
    Ok(Collator::new(engine, locales, bag)?.compare(left, right))
}

fn collator(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = Collator::new(engine, &argument(args, 0), &argument(args, 1))?;
    store(engine, this, "Collator", true, data)
}

fn collator_run(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect::<Collator>(engine, &this, "Collator")?;
    let left = engine.text_of(&argument(args, 0))?;
    let right = engine.text_of(&argument(args, 1))?;
    Ok(Value::Number(data.compare(&left, &right)))
}

fn collator_compare(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    expect::<Collator>(engine, &this, "Collator")?;
    bound(engine, &this, 2, collator_run)
}

fn collator_options(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let data = expect::<Collator>(engine, &this, "Collator")?;
    Ok(record(
        engine,
        &[
            ("locale", Value::str(&data.locale.name)),
            ("usage", Value::str(&data.usage)),
            ("sensitivity", Value::str(&data.sensitivity)),
            ("ignorePunctuation", Value::Bool(data.ignore_punctuation)),
            ("collation", Value::str("default")),
            ("numeric", Value::Bool(data.numeric)),
            ("caseFirst", Value::str(&data.case_first)),
        ],
    ))
}

// ---------------------------------------------------------------- ListFormat

struct ListFormat {
    locale: Locale,
    kind: String,
    style: String,
}

impl ListFormat {
    fn parts(&self, items: &[String]) -> Vec<(&'static str, String)> {
        let es = self.locale.es();
        let narrow = self.style == "narrow";
        let mut out = Vec::new();
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                let last = index + 1 == items.len();
                let between = if !last {
                    if self.kind == "unit" && narrow && !es {
                        " "
                    } else {
                        ", "
                    }
                } else {
                    let lower = item.to_lowercase();
                    let two = items.len() == 2;
                    match (self.kind.as_str(), es) {
                        // "y" and "o" change before their own sound.
                        ("conjunction", true)
                            if lower.starts_with('i') || lower.starts_with("hi") =>
                        {
                            " e "
                        }
                        ("conjunction", true) => " y ",
                        ("disjunction", true)
                            if lower.starts_with('o') || lower.starts_with("ho") =>
                        {
                            " u "
                        }
                        ("disjunction", true) => " o ",
                        ("disjunction", false) if two => " or ",
                        ("disjunction", false) => ", or ",
                        ("conjunction", false) if self.style == "long" && two => " and ",
                        ("conjunction", false) if self.style == "long" => ", and ",
                        ("conjunction", false) if self.style == "short" && two => " & ",
                        ("conjunction", false) if self.style == "short" => ", & ",
                        ("unit", true) if two => " y ",
                        _ if narrow && self.kind == "unit" => " ",
                        _ => ", ",
                    }
                };
                out.push(("literal", between.to_string()));
            }
            out.push(("element", item.clone()));
        }
        out
    }
}

fn list_format(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    constructing(engine, &this, "ListFormat")?;
    let locale = resolve_locale(engine, &argument(args, 0))?;
    let bag = options(engine, argument(args, 1))?;
    let kind = choice(
        engine,
        &bag,
        "type",
        &["conjunction", "disjunction", "unit"],
    )?;
    let style = choice(engine, &bag, "style", &["long", "short", "narrow"])?;
    let data = ListFormat {
        locale,
        kind: kind.unwrap_or("conjunction".into()),
        style: style.unwrap_or("long".into()),
    };
    store(engine, this, "ListFormat", false, data)
}

fn list_items(engine: &mut Engine, value: &Value) -> Result<Vec<String>, JsError> {
    if *value == Value::Undefined {
        return Ok(Vec::new());
    }
    let array_constructor = engine.global_value("Array");
    let items = invoke(
        engine,
        &array_constructor,
        "from",
        alloc::vec![value.clone()],
    )?;
    list_of(engine, &items)?
        .into_iter()
        .map(|item| match item {
            Value::Str(text) => Ok(text.to_string()),
            _ => fail("TypeError: list elements must be strings"),
        })
        .collect()
}

fn list_run(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect::<ListFormat>(engine, &this, "ListFormat")?;
    let items = list_items(engine, &argument(args, 0))?;
    Ok(Value::str(&join(&data.parts(&items))))
}

fn list_parts(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect::<ListFormat>(engine, &this, "ListFormat")?;
    let items = list_items(engine, &argument(args, 0))?;
    let parts = data.parts(&items);
    Ok(parts_array(engine, &parts))
}

fn list_options(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let data = expect::<ListFormat>(engine, &this, "ListFormat")?;
    Ok(record(
        engine,
        &[
            ("locale", Value::str(&data.locale.name)),
            ("type", Value::str(&data.kind)),
            ("style", Value::str(&data.style)),
        ],
    ))
}

// ------------------------------------------------------------------- install

/// A class of `Intl` with `resolvedOptions` and, mostly, `supportedLocalesOf`.
pub(crate) fn service(
    engine: &mut Engine,
    intl: ObjId,
    name: &'static str,
    code: crate::vm::NativeFn,
    resolved: crate::vm::NativeFn,
    list: &[Method],
) -> ObjId {
    let tag = format!("Intl.{name}");
    let (id, prototype) = class(engine, intl, name, 0, code, &tag);
    methods(engine, prototype, &[("resolvedOptions", 0, resolved)]);
    methods(engine, prototype, list);
    methods(
        engine,
        id,
        &[("supportedLocalesOf", 1, supported_locales_of)],
    );
    prototype
}

fn get_intl(engine: &mut Engine, _: Value, _: &[Value]) -> Res {
    let intl = match intrinsic(engine, "Intl") {
        Some(id) => id,
        None => create(engine),
    };
    Ok(settle(engine, "Intl", Value::Object(intl)))
}

fn set_intl(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    settle(engine, "Intl", argument(args, 0));
    Ok(Value::Undefined)
}

fn create(engine: &mut Engine) -> ObjId {
    let intl = namespace(engine, "Intl");
    remember(engine, "Intl", intl);
    methods(
        engine,
        intl,
        &[
            ("getCanonicalLocales", 1, canonical_locales),
            ("supportedValuesOf", 1, supported_values_of),
        ],
    );
    let prototype = service(engine, intl, "Collator", collator, collator_options, &[]);
    getter(engine, prototype, "compare", collator_compare);
    service(
        engine,
        intl,
        "ListFormat",
        list_format,
        list_options,
        &[("format", 1, list_run), ("formatToParts", 1, list_parts)],
    );
    number::install(engine, intl);
    date::install(engine, intl);
    text::install(engine, intl);
    intl
}

pub(crate) fn install(engine: &mut Engine) {
    lazy_global(engine, "Intl", get_intl, set_intl);
}
