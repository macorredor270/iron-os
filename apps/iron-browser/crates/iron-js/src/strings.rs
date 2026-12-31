//! `String` and `RegExp`. Positions are characters, not UTF-16 units.
// shortcut: `length` and `charCodeAt` differ from browsers for characters past
// U+FFFF; fixing it means storing texts as UTF-16.

use crate::units::Text;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};
use core::cmp::Ordering;

use crate::JsError;
use crate::array::{integer, position};
use crate::known::Known;
use crate::regex::{Match, Regex};
use crate::stdlib::{argument, constructor, fail, is_callable, make_array, text_argument};
use crate::units;
use crate::value::{Attr, ObjId, Object, Proto, Slot, Value, is_space};
use crate::vm::{Engine, NativeFn};

type Res = Result<Value, JsError>;

/// Longest text a method may build.
const MAX_TEXT: usize = 1 << 27;

fn this_text(engine: &mut Engine, this: &Value) -> Result<Text, JsError> {
    match this {
        Value::Str(text) => Ok(text.clone()),
        Value::Undefined | Value::Null | Value::Tdz => {
            fail("TypeError: String.prototype method called on null or undefined")
        }
        other => engine.text_of(other),
    }
}

/// One unit as a text.
fn letter(c: char) -> Value {
    Value::Str(Text::from(&*c.encode_utf8(&mut [0; 4])))
}

/// A text to search with patterns: its units apart when they are not bytes.
struct Units {
    text: Text,
    chars: Option<Rc<[char]>>,
}

impl Units {
    fn of(engine: &mut Engine, text: &Text) -> Units {
        let chars = text.plain().is_none().then(|| engine.chars_of(text));
        Units {
            text: text.clone(),
            chars,
        }
    }

    fn len(&self) -> usize {
        self.text.units_len()
    }

    fn find(&self, regex: &Regex, from: usize) -> Option<Match> {
        let chars = self.chars.as_deref().unwrap_or(&[]);
        regex.find_text(&self.text, chars, from)
    }

    fn cut(&self, from: usize, to: usize) -> Value {
        Value::Str(self.text.slice_units(from, to))
    }
}

/// The byte where `needle`, which is not empty, is in `text`.
fn seek_bytes(text: &str, needle: &str) -> Option<usize> {
    // The library's search prepares itself, which short needles do not repay.
    if needle.len() > 16 || !needle.is_ascii() {
        return text.find(needle);
    }
    let first = char::from(needle.as_bytes()[0]);
    let mut from = 0;
    loop {
        from += text[from..].find(first)?;
        if text.as_bytes()[from..].starts_with(needle.as_bytes()) {
            return Some(from);
        }
        from += 1;
    }
}

fn found(place: Option<usize>) -> Res {
    Ok(Value::Number(place.map_or(-1.0, |place| place as f64)))
}

/// Where `needle` is in `chars`, starting the search at `from`.
fn seek(chars: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return (from <= chars.len()).then_some(from);
    }
    let last = chars.len().checked_sub(needle.len())?;
    (from..=last).find(|at| chars[*at..].starts_with(needle))
}

/// The unit where `needle` is in `text`, starting the search at unit `from`.
/// A needle with half a pair may match inside a character, so only then are
/// the units compared one by one.
fn search(text: &Text, needle: &str, from: usize) -> Option<usize> {
    if !units::is_well_formed(needle) {
        let chars: Vec<char> = units::units(text).collect();
        let needle: Vec<char> = units::units(needle).collect();
        return seek(&chars, &needle, from);
    }
    if needle.is_empty() {
        return (from <= text.units_len()).then_some(from);
    }
    let (mut byte, second) = text.byte_of(from);
    if second {
        byte += text[byte..].chars().next()?.len_utf8();
    }
    seek_bytes(&text[byte..], needle).map(|at| text.unit_of(byte + at))
}

/// Whether the units of `text` from `at` on are those of `needle`.
fn sits_at(text: &Text, needle: &str, at: usize) -> bool {
    let end = at + units::count(needle);
    end <= text.units_len() && *text.slice_units(at, end) == *needle
}

/// The first argument as text, shared when it is one already, so that what is
/// cached about it lasts from call to call.
fn shared_argument(engine: &mut Engine, args: &[Value]) -> Result<Text, JsError> {
    text_argument(engine, args, 0)
}

/// The needle of `includes` and company, which cannot be a regular expression.
fn needle(engine: &mut Engine, args: &[Value]) -> Result<Text, JsError> {
    if is_regexp(engine, &argument(args, 0))? {
        return fail("TypeError: First argument must not be a regular expression");
    }
    text_argument(engine, args, 0)
}

// ------------------------------------------------------------------- reading

fn char_at(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let at = integer(engine, args, 0, 0.0)?;
    let found = (at >= 0.0).then(|| engine.char_at(&text, at as usize));
    Ok(found.flatten().map_or_else(|| Value::str(""), letter))
}

/// `charCodeAt` gives `NaN` past the end; `codePointAt`, `undefined`.
fn code_at<const POINT: bool>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let at = integer(engine, args, 0, 0.0)?;
    let found = (at >= 0.0).then(|| engine.char_at(&text, at as usize));
    Ok(match found.flatten() {
        Some(c) => {
            let whole = POINT
                .then(|| engine.char_at(&text, at as usize + 1))
                .flatten()
                .and_then(|next| units::pair(c, next));
            Value::Number(f64::from(units::code_of(whole.unwrap_or(c))))
        }
        None if POINT => Value::Undefined,
        None => Value::Number(f64::NAN),
    })
}

fn at(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let index = integer(engine, args, 0, 0.0)?;
    let length = text.units_len() as f64;
    let index = if index < 0.0 { index + length } else { index };
    let found = (index >= 0.0).then(|| text.unit_at(index as usize));
    Ok(found.flatten().map_or(Value::Undefined, letter))
}

/// A position clamped to the text; negative ones are the start.
fn clamped(
    engine: &mut Engine,
    args: &[Value],
    index: usize,
    length: usize,
    default: usize,
) -> Result<usize, JsError> {
    let at = integer(engine, args, index, default as f64)?;
    Ok(at.clamp(0.0, length as f64) as usize)
}

fn index_of(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let needle = text_argument(engine, args, 0)?;
    let from = clamped(engine, args, 1, text.units_len(), 0)?;
    found(search(&text, &needle, from))
}

fn last_index_of(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let needle = text_argument(engine, args, 0)?;
    let last = match engine.number_of(&argument(args, 1))? {
        from if from.is_nan() => text.units_len(),
        from => from.max(0.0) as usize,
    };
    let Some(end) = text.units_len().checked_sub(units::count(&needle)) else {
        return found(None);
    };
    let last = last.min(end);
    if needle.is_empty() || !units::is_well_formed(&needle) {
        return found((0..=last).rfind(|at| sits_at(&text, &needle, *at)));
    }
    let (byte, _) = text.byte_of(last);
    if sits_at(&text, &needle, last) {
        return found(Some(last));
    }
    // Every earlier match ends before one starting at `byte` would.
    let mut end = (byte + needle.len() - 1).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    found(text[..end].rfind(&*needle).map(|at| text.unit_of(at)))
}

fn includes(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let needle = needle(engine, args)?;
    let from = clamped(engine, args, 1, text.units_len(), 0)?;
    Ok(Value::Bool(search(&text, &needle, from).is_some()))
}

fn starts_with(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let needle = needle(engine, args)?;
    let from = clamped(engine, args, 1, text.units_len(), 0)?;
    Ok(Value::Bool(sits_at(&text, &needle, from)))
}

fn ends_with(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let needle = needle(engine, args)?;
    let length = text.units_len();
    let end = clamped(engine, args, 1, length, length)?;
    let start = end.checked_sub(units::count(&needle));
    Ok(Value::Bool(
        start.is_some_and(|at| sits_at(&text, &needle, at)),
    ))
}

// ------------------------------------------------------------------- cutting

fn slice(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let length = text.units_len();
    let start = position(engine, args, 0, length, 0)?;
    let end = position(engine, args, 1, length, length)?;
    Ok(Value::Str(text.slice_units(start, end.max(start))))
}

fn substring(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let length = text.units_len();
    let start = clamped(engine, args, 0, length, 0)?;
    let end = clamped(engine, args, 1, length, length)?;
    Ok(Value::Str(text.slice_units(start.min(end), start.max(end))))
}

fn substr(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let length = text.units_len();
    let start = position(engine, args, 0, length, 0)?;
    let rest = length - start;
    let count = clamped(engine, args, 1, rest, rest)?;
    Ok(Value::Str(text.slice_units(start, start + count)))
}

fn split(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    if let Some(result) = delegate(engine, &this, args, Known::Split)? {
        return Ok(result);
    }
    let text = this_text(engine, &this)?;
    let limit = limit(engine, args)?;
    let separator = text_argument(engine, args, 0)?;
    let parts: Vec<Value> = if limit == 0 {
        Vec::new()
    } else if matches!(argument(args, 0), Value::Undefined) {
        vec![Value::Str(text)]
    } else if separator.is_empty() {
        let mut buffer = [0; 4];
        units::units(&text)
            .take(limit)
            .map(|c| Value::str(c.encode_utf8(&mut buffer)))
            .collect()
    } else if units::is_well_formed(&separator) {
        text.split(&*separator)
            .take(limit)
            .map(|part| Value::Str(part.into()))
            .collect()
    } else {
        let (mut parts, mut done) = (Vec::new(), 0);
        while parts.len() < limit {
            let place = search(&text, &separator, done);
            let end = place.unwrap_or(text.units_len());
            parts.push(Value::Str(text.slice_units(done, end)));
            if place.is_none() {
                break;
            }
            done = end + units::count(&separator);
        }
        parts
    };
    Ok(make_array(engine, parts))
}

fn limit(engine: &mut Engine, args: &[Value]) -> Result<usize, JsError> {
    Ok(match argument(args, 1) {
        Value::Undefined => usize::MAX,
        value => Value::Number(engine.number_of(&value)?).to_uint32(engine.heap()) as usize,
    })
}

fn trim<const START: bool, const END: bool>(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let mut rest = &*text;
    if START {
        rest = rest.trim_start_matches(is_space);
    }
    if END {
        rest = rest.trim_end_matches(is_space);
    }
    if rest.len() == text.len() {
        return Ok(Value::Str(text));
    }
    let start = rest.as_ptr() as usize - text.as_ptr() as usize;
    Ok(Value::Str(text.part(start, start + rest.len())))
}

// ------------------------------------------------------------------ building

fn lower(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    if text.plain().is_some() && !text.bytes().any(|b| b.is_ascii_uppercase()) {
        return Ok(Value::Str(text));
    }
    Ok(Value::str(&text.to_lowercase()))
}

fn upper(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    if text.plain().is_some() && !text.bytes().any(|b| b.is_ascii_lowercase()) {
        return Ok(Value::Str(text));
    }
    Ok(Value::str(&text.to_uppercase()))
}

fn pad<const START: bool>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let wanted = integer(engine, args, 0, 0.0)?;
    let filler = match argument(args, 1) {
        Value::Undefined => Text::from(" "),
        value => engine.text_of(&value)?,
    };
    let missing = wanted - text.units_len() as f64;
    if missing <= 0.0 || filler.is_empty() {
        return Ok(Value::Str(text));
    }
    if missing > MAX_TEXT as f64 {
        return fail("RangeError: Invalid string length");
    }
    let filler: Vec<char> = units::units(&filler).collect();
    let filler: String = filler.iter().cycle().take(missing as usize).collect();
    Ok(Value::str(&if START {
        filler + &text
    } else {
        format!("{text}{filler}")
    }))
}

fn repeat(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let count = integer(engine, args, 0, 0.0)?;
    if !(0.0..f64::INFINITY).contains(&count) {
        return fail("RangeError: Invalid count value");
    }
    if count * text.len() as f64 > MAX_TEXT as f64 {
        return fail("RangeError: Invalid string length");
    }
    Ok(Value::str(&text.repeat(if text.is_empty() {
        0
    } else {
        count as usize
    })))
}

fn concat(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let mut text = this_text(engine, &this)?;
    for value in args {
        let more = engine.text_of(value)?;
        text = match text.join(&more) {
            Some(text) => text,
            None => return fail("RangeError: Invalid string length"),
        };
    }
    Ok(Value::Str(text))
}

fn itself(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    match this {
        Value::Object(id) => match engine.heap().primitive_of(id) {
            Some(value @ Value::Str(_)) => Ok(value),
            _ => fail("TypeError: this is not a string"),
        },
        Value::Str(_) => Ok(this),
        _ => fail("TypeError: this is not a string"),
    }
}

fn iterate(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let chars = engine.chars_of(&text);
    let items = chars.iter().map(|c| letter(*c)).collect();
    Ok(engine.iterator_over(items))
}

fn is_well_formed(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    Ok(Value::Bool(units::is_well_formed(&text)))
}

fn to_well_formed(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    Ok(Value::str(&units::well_formed(&text)))
}

// ------------------------------------------------------ accents and collation

/// Combining marks with the letters that take them, composed and bare.
const MARKS: &[(char, &str, &str)] = &[
    ('\u{300}', "ÀÈÌÒÙàèìòùǸǹẀẁỲỳ", "AEIOUaeiouNnWwYy"),
    (
        '\u{301}',
        "ÁÉÍÓÚÝáéíóúýĆćĹĺŃńŔŕŚśŹźǴǵḰḱḾḿṔṕẂẃ",
        "AEIOUYaeiouyCcLlNnRrSsZzGgKkMmPpWw",
    ),
    (
        '\u{302}',
        "ÂÊÎÔÛâêîôûĈĉĜĝĤĥĴĵŜŝŴŵŶŷẐẑ",
        "AEIOUaeiouCcGgHhJjSsWwYyZz",
    ),
    ('\u{303}', "ÃÑÕãñõĨĩŨũẼẽỸỹṼṽ", "ANOanoIiUuEeYyVv"),
    ('\u{304}', "ĀāĒēĪīŌōŪūȲȳḠḡ", "AaEeIiOoUuYyGg"),
    ('\u{306}', "ĂăĔĕĞğĬĭŎŏŬŭ", "AaEeGgIiOoUu"),
    ('\u{307}', "ĊċĖėĠġİŻżȦȧȮȯṀṁṠṡ", "CcEeGgIZzAaOoMmSs"),
    ('\u{308}', "ÄËÏÖÜäëïöüÿŸẄẅẌẍ", "AEIOUaeiouyYWwXx"),
    ('\u{30a}', "ÅåŮů", "AaUu"),
    ('\u{30b}', "ŐőŰű", "OoUu"),
    (
        '\u{30c}',
        "ČčĎďĚěŇňŘřŠšŤťŽžǍǎǏǐǑǒǓǔǦǧǨǩ",
        "CcDdEeNnRrSsTtZzAaIiOoUuGgKk",
    ),
    ('\u{323}', "ẠạẸẹỊịỌọỤụỴỵḌḍḤḥṢṣṬṭ", "AaEeIiOoUuYyDdHhSsTt"),
    ('\u{327}', "ÇçĢģĶķĻļŅņŖŗŞşŢţȨȩ", "CcGgKkLlNnRrSsTtEe"),
    ('\u{328}', "ĄąĘęĮįŲųǪǫ", "AaEeIiUuOo"),
];

/// A letter without its mark, and the mark.
fn decompose(c: char) -> Option<(char, char)> {
    if c < '\u{c0}' {
        return None;
    }
    MARKS.iter().find_map(|(mark, composed, bare)| {
        let place = composed.chars().position(|other| other == c)?;
        Some((bare.chars().nth(place)?, *mark))
    })
}

fn compose(bare: char, mark: char) -> Option<char> {
    let (_, composed, letters) = MARKS.iter().find(|(other, ..)| *other == mark)?;
    let place = letters.chars().position(|letter| letter == bare)?;
    composed.chars().nth(place)
}

// shortcut: Latin letters with one mark and full-width forms; other scripts
// come back as they are, until the engine has the Unicode tables.
fn normalize(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = this_text(engine, &this)?;
    let form = match argument(args, 0) {
        Value::Undefined => Text::from("NFC"),
        value => engine.text_of(&value)?,
    };
    let (compatible, composed) = match form.as_str() {
        "NFC" => (false, true),
        "NFD" => (false, false),
        "NFKC" => (true, true),
        "NFKD" => (true, false),
        _ => {
            return fail(
                "RangeError: The normalization form should be one of NFC, NFD, NFKC, NFKD.",
            );
        }
    };
    if text.is_ascii() {
        return Ok(Value::Str(text));
    }
    let mut out: Vec<char> = Vec::with_capacity(text.len());
    let mut push = |c: char| match decompose(c) {
        Some((bare, mark)) => out.extend([bare, mark]),
        None => out.push(c),
    };
    for c in text.chars() {
        match c {
            '\u{ff01}'..='\u{ff5e}' if compatible => {
                push(char::from_u32(u32::from(c) - 0xfee0).unwrap_or(c));
            }
            '\u{a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{3000}' if compatible => push(' '),
            'ﬀ' if compatible => "ff".chars().for_each(&mut push),
            'ﬁ' if compatible => "fi".chars().for_each(&mut push),
            'ﬂ' if compatible => "fl".chars().for_each(&mut push),
            '…' if compatible => "...".chars().for_each(&mut push),
            '™' if compatible => "TM".chars().for_each(&mut push),
            '¹' if compatible => push('1'),
            '²' if compatible => push('2'),
            '³' if compatible => push('3'),
            c => push(c),
        }
    }
    if composed {
        let parts = core::mem::take(&mut out);
        for c in parts {
            match out.last().and_then(|last| compose(*last, c)) {
                Some(whole) => {
                    out.pop();
                    out.push(whole);
                }
                None => out.push(c),
            }
        }
    }
    Ok(Value::str(&out.iter().collect::<String>()))
}

/// Kind of character and its letter, which decide first; then accent and case.
/// In Spanish `ñ` is a letter of its own, between `n` and `o`.
fn weight(c: char, spanish: bool) -> ((u8, char, bool), char, bool) {
    let (bare, mut mark) = decompose(c).unwrap_or((c, '\0'));
    let own = spanish && mark == '\u{303}' && matches!(bare, 'n' | 'N');
    if own {
        mark = '\0';
    }
    let letter = bare.to_lowercase().next().unwrap_or(bare);
    let kind = match bare {
        c if is_space(c) => 0,
        c if c.is_numeric() => 2,
        c if c.is_alphabetic() => 3,
        _ => 1,
    };
    ((kind, letter, own), mark, bare.is_uppercase())
}

/// The run of digits at the start of `chars`, without leading zeros.
fn digits(chars: &[char]) -> (&[char], &[char]) {
    let end = chars.iter().take_while(|c| c.is_ascii_digit()).count();
    let zeros = chars[..end].iter().take_while(|c| **c == '0').count();
    (&chars[zeros..end], &chars[end..])
}

/// The order by letters, by accents and by case.
pub(crate) fn collate_levels(
    left: &str,
    right: &str,
    numeric: bool,
    spanish: bool,
) -> [Ordering; 3] {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let (mut a, mut b) = (&left[..], &right[..]);
    let (mut accent, mut case) = (Ordering::Equal, Ordering::Equal);
    loop {
        let (Some(first), Some(second)) = (a.first(), b.first()) else {
            return [a.len().cmp(&b.len()), accent, case];
        };
        if numeric && first.is_ascii_digit() && second.is_ascii_digit() {
            let ((one, a_rest), (two, b_rest)) = (digits(a), digits(b));
            let order = one.len().cmp(&two.len()).then_with(|| one.cmp(two));
            if order.is_ne() {
                return [order, accent, case];
            }
            (a, b) = (a_rest, b_rest);
            continue;
        }
        let (one, two) = (weight(*first, spanish), weight(*second, spanish));
        let order = one.0.cmp(&two.0);
        if order.is_ne() {
            return [order, accent, case];
        }
        accent = accent.then(one.1.cmp(&two.1));
        case = case.then(one.2.cmp(&two.2));
        (a, b) = (&a[1..], &b[1..]);
    }
}

fn locale_compare(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let left = this_text(engine, &this)?;
    let right = text_argument(engine, args, 0)?;
    let (locales, options) = (argument(args, 1), argument(args, 2));
    let order = crate::intl::compare(engine, &locales, &options, &left, &right)?;
    Ok(Value::Number(order))
}

fn delegate(
    engine: &mut Engine,
    this: &Value,
    args: &[Value],
    key: Known,
) -> Result<Option<Value>, JsError> {
    if this.is_nullish() {
        return fail("TypeError: String.prototype method called on null or undefined");
    }
    let Some(pattern @ Value::Object(_)) = args.first() else {
        return Ok(None);
    };
    let method = engine.read_known(pattern, key)?;
    if method.is_nullish() {
        return Ok(None);
    }
    // The page changed nothing: what the method would do in the end.
    if let Some(native) = kept_native(engine, pattern, &method) {
        let second = argument(args, 1);
        return native(engine, pattern.clone(), &[this.clone(), second]).map(Some);
    }
    let mut passed = vec![this.clone()];
    passed.extend(args.get(1..).unwrap_or(&[]).iter().cloned());
    engine
        .call_function(method, pattern.clone(), passed)
        .map(Some)
}

/// `match`, `matchAll` and `search` of something that is not a pattern object.
fn with_pattern<const HOW: u8>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let (key, flags) = match HOW {
        0 => (Known::Match, ""),
        1 => (Known::MatchAll, "g"),
        _ => (Known::Search, ""),
    };
    if HOW == 1 {
        check_global(engine, args, "matchAll")?;
    }
    if let Some(result) = delegate(engine, &this, args, key)? {
        return Ok(result);
    }
    let text = this_text(engine, &this)?;
    let source = match argument(args, 0) {
        Value::Undefined => Text::default(),
        value => engine.text_of(&value)?,
    };
    let regex = engine.make_regex(&source, flags)?;
    let method = engine.read_known(&regex, key)?;
    engine.call_function(method, regex, vec![Value::Str(text)])
}

fn check_global(engine: &mut Engine, args: &[Value], method: &str) -> Result<(), JsError> {
    let pattern = argument(args, 0);
    if is_regexp(engine, &pattern)? {
        let flags = engine.read_known(&pattern, Known::Flags)?;
        if flags.is_nullish() || !engine.text_of(&flags)?.contains('g') {
            return fail(format!(
                "TypeError: String.prototype.{method} called with a non-global RegExp argument"
            ));
        }
    }
    Ok(())
}

fn replace<const ALL: bool>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    if ALL {
        check_global(engine, args, "replaceAll")?;
    }
    if let Some(result) = delegate(engine, &this, args, Known::Replace)? {
        return Ok(result);
    }
    let text = this_text(engine, &this)?;
    let needle = text_argument(engine, args, 0)?;
    let replacement = Replacement::of(engine, args)?;
    let mut matches = Vec::new();
    let (size, mut from) = (units::count(&needle), 0);
    while let Some(start) = search(&text, &needle, from) {
        let end = start + size;
        matches.push(Match {
            start,
            end,
            groups: Vec::new(),
        });
        if !ALL {
            break;
        }
        from = end.max(start + 1);
    }
    let subject = Units { text, chars: None };
    substitute(engine, &subject, &matches, &[], &replacement)
}

enum Replacement {
    Function(Value),
    Template(Text),
}

impl Replacement {
    fn of(engine: &mut Engine, args: &[Value]) -> Result<Replacement, JsError> {
        let value = argument(args, 1);
        if is_callable(engine, &value) {
            return Ok(Replacement::Function(value));
        }
        Ok(Replacement::Template(engine.text_of(&value)?))
    }
}

/// `text` with every match replaced.
fn substitute(
    engine: &mut Engine,
    subject: &Units,
    matches: &[Match],
    names: &[(String, usize)],
    replacement: &Replacement,
) -> Res {
    let text = &subject.text;
    if matches.is_empty() {
        return Ok(Value::Str(text.clone()));
    }
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    let function = match replacement {
        Replacement::Function(function) => function,
        Replacement::Template(_) => &Value::Undefined,
    };
    engine.calling(function, &Value::Undefined, |engine, calls| {
        for found in matches {
            text.push_units(done, found.start, &mut out);
            done = found.end;
            match replacement {
                Replacement::Template(template) => expand(template, text, found, names, &mut out),
                Replacement::Function(_) => {
                    let mut args = Vec::with_capacity(found.groups.len() + 4);
                    args.push(subject.cut(found.start, found.end));
                    args.extend(captures(subject, found));
                    args.push(Value::Number(found.start as f64));
                    args.push(Value::Str(text.clone()));
                    if !names.is_empty() {
                        args.push(named(engine, &args[1..], names));
                    }
                    let result = calls.call_with(engine, args)?;
                    out.push_str(&engine.text_of(&result)?);
                }
            }
            if out.len() > MAX_TEXT {
                return fail("RangeError: Invalid string length");
            }
        }
        Ok(Value::Undefined)
    })?;
    text.push_units(done, text.units_len(), &mut out);
    Ok(Value::Str(match units::joined(&out) {
        Some(whole) => whole.into(),
        None => out.into(),
    }))
}

fn captures<'a>(subject: &'a Units, found: &'a Match) -> impl Iterator<Item = Value> + 'a {
    found.groups.iter().map(|group| match group {
        Some((start, end)) => subject.cut(*start, *end),
        None => Value::Undefined,
    })
}

/// The `groups` object: named captures. A name may be used by several, of
/// which one took part.
fn named(engine: &mut Engine, captures: &[Value], names: &[(String, usize)]) -> Value {
    let heap = engine.heap_mut();
    let groups = heap.alloc_plain();
    heap.set_prototype(groups, None);
    for (name, number) in names {
        let value = captures.get(number - 1).cloned();
        let value = value.unwrap_or(Value::Undefined);
        if value != Value::Undefined || heap.attributes(groups, name).is_none() {
            heap.set_property(groups, name, value);
        }
    }
    Value::Object(groups)
}

/// Writes a template, with its `$1`, `$&`, `$<name>` and the like.
fn expand(template: &str, text: &Text, found: &Match, names: &[(String, usize)], out: &mut String) {
    let mut rest = template;
    while let Some(place) = rest.find('$') {
        out.push_str(&rest[..place]);
        rest = &rest[place + 1..];
        let bytes = rest.as_bytes();
        let digit = |at: usize| bytes.get(at).and_then(|c| char::from(*c).to_digit(10));
        let used = match bytes.first() {
            Some(b'$') => {
                out.push('$');
                1
            }
            Some(b'&') => {
                text.push_units(found.start, found.end, out);
                1
            }
            Some(b'`') => {
                text.push_units(0, found.start, out);
                1
            }
            Some(b'\'') => {
                text.push_units(found.end, text.units_len(), out);
                1
            }
            Some(b'<') if !names.is_empty() => match rest.find('>') {
                Some(end) => {
                    let wanted = &rest[1..end];
                    for (_, number) in names.iter().filter(|(name, _)| *name == wanted) {
                        if let Some(Some((from, to))) = found.groups.get(number - 1) {
                            text.push_units(*from, *to, out);
                        }
                    }
                    end + 1
                }
                None => 0,
            },
            _ => {
                let count = found.groups.len();
                let valid = |number: usize| (1..=count).contains(&number);
                let one = digit(0).map(|digit| digit as usize);
                let two = one.and_then(|first| Some(first * 10 + digit(1)? as usize));
                let (number, used) = match (one, two) {
                    (_, Some(number)) if valid(number) => (number, 2),
                    (Some(number), _) if valid(number) => (number, 1),
                    _ => (0, 0),
                };
                if used > 0
                    && let Some((from, to)) = found.groups[number - 1]
                {
                    text.push_units(from, to, out);
                }
                used
            }
        };
        if used == 0 {
            out.push('$');
        }
        rest = &rest[used..];
    }
    out.push_str(rest);
}

// -------------------------------------------------------------------- RegExp

fn regex_of(engine: &Engine, this: &Value) -> Result<(ObjId, Rc<Regex>), JsError> {
    if let Value::Object(id) = this
        && let Some(Object::RegExp { regex, .. }) = engine.heap().get(*id)
    {
        return Ok((*id, regex.clone()));
    }
    fail("TypeError: this is not a RegExp object")
}

/// Where the next search starts. `lastIndex` holds any value and is converted
/// each time, though only a global or sticky expression goes by it.
fn last_index(engine: &mut Engine, id: ObjId, regex: &Regex) -> Result<usize, JsError> {
    let Some(Object::RegExp { last_index, .. }) = engine.heap().get(id) else {
        return Ok(0);
    };
    let number = engine.number_of(&last_index.clone())?;
    // `as` takes NaN and the negatives to zero, as `ToLength` does.
    let moves = regex.is_global() || regex.is_sticky();
    Ok(if moves { number as usize } else { 0 })
}

fn set_last_index(
    engine: &mut Engine,
    id: ObjId,
    regex: &Regex,
    place: usize,
) -> Result<(), JsError> {
    if (regex.is_global() || regex.is_sticky())
        && let Some(Object::RegExp {
            last_index, fixed, ..
        }) = engine.heap_mut().get_mut(id)
    {
        if *fixed {
            return fail("TypeError: Cannot assign to read only property 'lastIndex'");
        }
        *last_index = Value::Number(place as f64);
    }
    Ok(())
}

/// The next match, leaving `lastIndex` after it.
fn advance(
    engine: &mut Engine,
    this: &Value,
    text: &Text,
) -> Result<Option<(Rc<Regex>, Match)>, JsError> {
    let (id, regex) = regex_of(engine, this)?;
    let from = last_index(engine, id, &regex)?;
    let found = Units::of(engine, text).find(&regex, from);
    let place = found.as_ref().map_or(0, |found| found.end);
    set_last_index(engine, id, &regex, place)?;
    Ok(found.map(|found| (regex, found)))
}

/// What `exec` gives: the captures, with `index`, `input` and `groups`.
fn result_of(engine: &mut Engine, regex: &Regex, text: &Text, found: &Match) -> Value {
    let cut = |(start, end): (usize, usize)| Value::Str(text.slice_units(start, end));
    let mut items = Vec::with_capacity(found.groups.len() + 1);
    items.push(cut((found.start, found.end)));
    items.extend(
        found
            .groups
            .iter()
            .map(|group| group.map_or(Value::Undefined, cut)),
    );
    let groups = match regex.names() {
        [] => Value::Undefined,
        names => named(engine, &items[1..], names),
    };
    let result = make_array(engine, items);
    let values = [
        Value::Number(found.start as f64),
        Value::Str(text.clone()),
        groups,
    ];
    if let Value::Object(id) = result {
        for (key, value) in [Known::Index, Known::Input, Known::Groups]
            .into_iter()
            .zip(values)
        {
            let key = engine.known[key as usize].clone();
            engine.heap_mut().add_to_array(id, &key, value);
        }
    }
    if regex.flags().contains('d') {
        let mut places = Vec::new();
        for range in core::iter::once(&Some((found.start, found.end))).chain(&found.groups) {
            places.push(match range {
                Some((start, end)) => {
                    let range = [start, end].map(|at| Value::Number(*at as f64));
                    make_array(engine, range.to_vec())
                }
                None => Value::Undefined,
            });
        }
        let groups = match regex.names() {
            [] => Value::Undefined,
            names => named(engine, &places[1..], names),
        };
        let indices = make_array(engine, places);
        engine.set_property_value(&indices, "groups", groups);
        engine.set_property_value(&result, "indices", indices);
    }
    result
}

/// What the legacy static properties of `RegExp` read.
#[derive(Default)]
pub(crate) struct Legacy {
    /// `%RegExp%`, the only receiver they accept.
    constructor: ObjId,
    /// `exec` and the methods of [`KEPT`] as they were made.
    kept: [Option<ObjId>; 5],
    input: Text,
    /// The text of the last match, which setting `input` leaves alone.
    text: Text,
    found: Option<Match>,
}

fn remember(engine: &mut Engine, text: Text, found: Match) {
    engine.legacy.input = text.clone();
    engine.legacy.text = text;
    engine.legacy.found = Some(found);
}

fn check_legacy(engine: &Engine, this: &Value) -> Result<(), JsError> {
    if matches!(this, Value::Object(id) if *id == engine.legacy.constructor) {
        return Ok(());
    }
    fail("TypeError: this is not the RegExp constructor")
}

/// `RegExp.$1`, `lastMatch` and the like, each named by its short symbol.
fn legacy<const WHAT: u8>(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    check_legacy(engine, &this)?;
    let Legacy {
        input, text, found, ..
    } = &engine.legacy;
    if WHAT == b'_' {
        return Ok(Value::Str(input.clone()));
    }
    let range = found.as_ref().and_then(|found| match WHAT {
        b'&' => Some((found.start, found.end)),
        b'`' => Some((0, found.start)),
        b'\'' => Some((found.end, text.units_len())),
        b'+' => found.groups.last().copied().flatten(),
        digit => found.group(usize::from(digit - b'0')),
    });
    Ok(Value::Str(
        range.map_or_else(Text::default, |(from, to)| text.slice_units(from, to)),
    ))
}

fn set_input(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    check_legacy(engine, &this)?;
    engine.legacy.input = shared_argument(engine, args)?;
    Ok(Value::Undefined)
}

fn exec(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let text = shared_argument(engine, args)?;
    Ok(match advance(engine, &this, &text)? {
        Some((regex, found)) => {
            let result = result_of(engine, &regex, &text, &found);
            remember(engine, text, found);
            result
        }
        None => Value::Null,
    })
}

fn test(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    if !engine.is_object(&this) {
        return fail("TypeError: RegExp.prototype.test called on something that is no object");
    }
    let text = shared_argument(engine, args)?;
    if !is_untouched(engine, &this) {
        let own = engine.read_known(&this, Known::Exec)?;
        let same = matches!(own, Value::Object(id) if engine.legacy.kept[0] == Some(id));
        if !same && is_callable(engine, &own) {
            let result = engine.call_function(own, this, vec![Value::Str(text)])?;
            if result != Value::Null && !engine.is_object(&result) {
                return fail("TypeError: exec gave something that is no object");
            }
            return Ok(Value::Bool(result != Value::Null));
        }
    }
    Ok(Value::Bool(match advance(engine, &this, &text)? {
        Some((_, found)) => {
            remember(engine, text, found);
            true
        }
        None => false,
    }))
}

/// The native method behind each protocol method of `prelude/regexp.js`, in
/// the order they are handed to [`keep`], after `exec`.
const KEPT: [NativeFn; 4] = [regex_match, regex_replace, regex_search, regex_split];

/// Remembers the functions a pattern starts with, to tell if a page put others.
fn keep(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    for (kept, value) in args.iter().enumerate().take(5) {
        if let Value::Object(id) = value {
            engine.legacy.kept[kept] = Some(*id);
            // Never collected, so that no other function has its number.
            engine.pin(value.clone());
        }
    }
    Ok(Value::Undefined)
}

/// Whether a pattern has nothing of its own and the `exec` all start with.
/// shortcut: flag getters replaced on the prototype go unnoticed.
fn is_untouched(engine: &mut Engine, pattern: &Value) -> bool {
    let Value::Object(id) = pattern else {
        return false;
    };
    matches!(engine.heap().get(*id), Some(Object::RegExp { .. }))
        && !engine.heap().has_extras(*id)
        && has_kept(engine, Known::Exec, engine.legacy.kept[0])
}

/// Whether `RegExp.prototype[key]` is the function `kept`.
fn has_kept(engine: &mut Engine, key: Known, kept: Option<ObjId>) -> bool {
    kept.is_some()
        && matches!(engine.known_slot(Proto::RegExp.id(), key),
            Some(Slot::Data(Value::Object(id))) if Some(id) == kept)
}

/// What `method` of an untouched pattern comes down to.
fn kept_native(engine: &mut Engine, pattern: &Value, method: &Value) -> Option<NativeFn> {
    let Value::Object(method) = method else {
        return None;
    };
    let kept = &engine.legacy.kept[1..];
    let which = kept.iter().position(|kept| *kept == Some(*method))?;
    if !is_untouched(engine, pattern) {
        return None;
    }
    // Splitting makes another pattern, by way of the constructor.
    if which == 3 {
        let made_by = Some(engine.legacy.constructor);
        let (_, regex) = regex_of(engine, pattern).ok()?;
        if regex.is_sticky() || !has_kept(engine, Known::Constructor, made_by) {
            return None;
        }
    }
    Some(KEPT[which])
}

/// Every match of a global expression from `from`, or just the next one.
fn matches(regex: &Regex, subject: &Units, mut from: usize) -> Vec<Match> {
    let mut all = Vec::new();
    while let Some(found) = subject.find(regex, from) {
        from = found.end + usize::from(found.start == found.end);
        all.push(found);
        if !regex.is_global() {
            break;
        }
    }
    all
}

fn regex_match(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let (id, regex) = regex_of(engine, &this)?;
    if !regex.is_global() {
        return exec(engine, this, args);
    }
    let text = shared_argument(engine, args)?;
    let subject = Units::of(engine, &text);
    set_last_index(engine, id, &regex, 0)?;
    let mut found = matches(&regex, &subject, 0);
    let items: Vec<Value> = found
        .iter()
        .map(|found| Value::Str(text.slice_units(found.start, found.end)))
        .collect();
    let Some(last) = found.pop() else {
        return Ok(Value::Null);
    };
    remember(engine, text, last);
    Ok(make_array(engine, items))
}

fn regex_search(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let (_, regex) = regex_of(engine, &this)?;
    let text = shared_argument(engine, args)?;
    let subject = Units::of(engine, &text);
    found(subject.find(&regex, 0).map(|found| found.start))
}

fn regex_replace(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let (id, regex) = regex_of(engine, &this)?;
    let text = shared_argument(engine, args)?;
    let replacement = Replacement::of(engine, args)?;
    let from = last_index(engine, id, &regex)?;
    let subject = Units::of(engine, &text);
    let mut all = matches(&regex, &subject, if regex.is_global() { 0 } else { from });
    let place = match all.last() {
        Some(found) if !regex.is_global() => found.end,
        _ => 0,
    };
    set_last_index(engine, id, &regex, place)?;
    let result = substitute(engine, &subject, &all, regex.names(), &replacement);
    if let Some(last) = all.pop() {
        remember(engine, text, last);
    }
    result
}

fn regex_split(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let (_, regex) = regex_of(engine, &this)?;
    let text = shared_argument(engine, args)?;
    let limit = limit(engine, args)?;
    let subject = Units::of(engine, &text);
    let mut parts = Vec::new();
    let (mut done, mut from) = (0, 0);
    if subject.len() == 0 && subject.find(&regex, 0).is_some() {
        return Ok(make_array(engine, parts));
    }
    while from < subject.len() && parts.len() < limit {
        let Some(found) = subject.find(&regex, from) else {
            break;
        };
        if found.start >= subject.len() {
            break;
        }
        if found.end == done {
            from = found.start + 1;
            continue;
        }
        parts.push(subject.cut(done, found.start));
        parts.extend(captures(&subject, &found));
        done = found.end;
        from = done.max(found.start + usize::from(found.start == found.end));
    }
    parts.push(subject.cut(done, subject.len()));
    parts.truncate(limit);
    Ok(make_array(engine, parts))
}

fn regex_text(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let source = engine.read_known(&this, Known::Source)?;
    let flags = engine.read_known(&this, Known::Flags)?;
    let (source, flags) = (engine.text_of(&source)?, engine.text_of(&flags)?);
    Ok(Value::str(&format!("/{source}/{flags}")))
}

/// Whether the built-in protocol methods may skip the observable steps: a
/// `RegExp` as it was made, with nothing of its own and the usual prototype.
/// shortcut: flag getters replaced on the prototype go unnoticed.
fn plain(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let plain = matches!(args.first(), Some(Value::Object(id))
        if matches!(engine.heap().get(*id), Some(Object::RegExp { .. }))
            && !engine.heap().has_extras(*id)
            && engine.heap().prototype(*id) == Some(Proto::RegExp.id()));
    Ok(Value::Bool(plain))
}

/// The annex B `compile`: the same object with another pattern.
fn compile(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let (id, _) = regex_of(engine, &this)?;
    // A subclass instance may not have its pattern changed under it.
    if engine.heap().prototype(id) != Some(Proto::RegExp.id()) {
        return fail("TypeError: compile is not for subclasses of RegExp");
    }
    let (pattern, flags) = (argument(args, 0), argument(args, 1));
    let (source, flags) = match &pattern {
        Value::Object(other)
            if let Some(Object::RegExp { regex, .. }) = engine.heap().get(*other) =>
        {
            if flags != Value::Undefined {
                return fail("TypeError: cannot give flags with a pattern object");
            }
            (Text::from(regex.source()), Text::from(regex.flags()))
        }
        _ => {
            let mut text = |value: &Value| match value {
                Value::Undefined => Ok(Text::default()),
                value => engine.text_of(value),
            };
            (text(&pattern)?, text(&flags)?)
        }
    };
    let compiled = engine.compiled_regex(&source, &flags)?;
    if let Some(Object::RegExp { regex, .. }) = engine.heap_mut().get_mut(id) {
        *regex = compiled;
    }
    crate::object::write(engine, &this, "lastIndex", Value::Number(0.0))?;
    Ok(this)
}

/// One of the flag accessors, named by its letter.
fn flag<const LETTER: u8>(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    if let Value::Object(id) = this {
        if let Some(Object::RegExp { regex, .. }) = engine.heap().get(id) {
            return Ok(Value::Bool(regex.flags().contains(char::from(LETTER))));
        }
        if id == Proto::RegExp.id() {
            return Ok(Value::Undefined);
        }
    }
    fail("TypeError: this is not a RegExp object")
}

fn source(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    if let Value::Object(id) = this {
        if let Some(Object::RegExp { regex, .. }) = engine.heap().get(id) {
            return Ok(Value::str(regex.source()));
        }
        if id == Proto::RegExp.id() {
            return Ok(Value::str("(?:)"));
        }
    }
    fail("TypeError: this is not a RegExp object")
}

/// `IsRegExp`: what `Symbol.match` says, else whether it is one.
fn is_regexp(engine: &mut Engine, value: &Value) -> Result<bool, JsError> {
    let Value::Object(id) = value else {
        return Ok(false);
    };
    let matcher = engine.read_known(value, Known::Match)?;
    Ok(match matcher {
        Value::Undefined => matches!(engine.heap().get(*id), Some(Object::RegExp { .. })),
        matcher => matcher.truthy(),
    })
}

fn make_regexp(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let called = engine.new_target.is_none();
    let (pattern, flags) = (argument(args, 0), argument(args, 1));
    let alike = is_regexp(engine, &pattern)?;
    if alike && called && flags == Value::Undefined {
        let made_by = engine.read_known(&pattern, Known::Constructor)?;
        if made_by == Value::Object(engine.legacy.constructor) {
            return Ok(pattern);
        }
    }
    let known = match &pattern {
        Value::Object(id) => match engine.heap().get(*id) {
            Some(Object::RegExp { regex, .. }) => Some(regex.clone()),
            _ => None,
        },
        _ => None,
    };
    let (source, flags) = match &known {
        Some(regex) => (
            Value::str(regex.source()),
            match flags {
                Value::Undefined => Value::str(regex.flags()),
                flags => flags,
            },
        ),
        // Something that says it is a pattern hands over its parts.
        None if alike => {
            let source = engine.read_known(&pattern, Known::Source)?;
            let flags = match flags {
                Value::Undefined => engine.read_known(&pattern, Known::Flags)?,
                flags => flags,
            };
            (source, flags)
        }
        None => (pattern, flags),
    };
    let mut text = |value: &Value| match value {
        Value::Undefined => Ok(Text::default()),
        value => engine.text_of(value),
    };
    let (source, flags) = (text(&source)?, text(&flags)?);
    engine.make_regex(&source, &flags)
}

// ------------------------------------------------------------------- statics

fn make(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let wrapped = engine.new_target.is_some();
    let text = match args.first() {
        None => Value::str(""),
        Some(Value::Object(id)) if !wrapped => match engine.heap().get(*id) {
            Some(Object::Symbol { description, .. }) => {
                Value::str(&format!("Symbol({})", description.as_deref().unwrap_or("")))
            }
            _ => Value::str(&engine.text_of(&args[0])?),
        },
        Some(text @ Value::Str(_)) => text.clone(),
        Some(value) => Value::str(&engine.text_of(value)?),
    };
    if wrapped && let Value::Object(id) = this {
        engine.heap_mut().set_hidden_property(id, "$prim", text);
        return Ok(this);
    }
    Ok(text)
}

fn from_char_code(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    if let [Value::Number(code)] = args {
        let code = Value::Number(*code).to_uint32(engine.heap()) & 0xffff;
        return Ok(letter(units::from_code(code)));
    }
    let mut codes = Vec::with_capacity(args.len());
    for value in args {
        codes.push(Value::Number(engine.number_of(value)?).to_uint32(engine.heap()) & 0xffff);
    }
    Ok(Value::str(&units::from_codes(codes)))
}

fn from_code_point(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let mut text = String::new();
    for value in args {
        let code = engine.number_of(value)?;
        if !(0.0..=1_114_111.0).contains(&code) || crate::math::trunc(code) != code {
            return fail(format!(
                "RangeError: Invalid code point {}",
                engine.text_of(value)?
            ));
        }
        text.push(units::from_code(code as u32));
    }
    Ok(Value::str(&text))
}

fn raw(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let strings = engine.read(&argument(args, 0), "raw")?;
    let parts = crate::stdlib::list_of(engine, &strings)?;
    let mut text = String::new();
    for (index, part) in parts.iter().enumerate() {
        text.push_str(&engine.text_of(part)?);
        if index + 1 < parts.len()
            && let Some(value) = args.get(index + 1)
        {
            text.push_str(&engine.text_of(value)?);
        }
    }
    Ok(Value::str(&text))
}

const METHODS: &[(&str, NativeFn)] = &[
    ("at", at),
    ("charAt", char_at),
    ("charCodeAt", code_at::<false>),
    ("codePointAt", code_at::<true>),
    ("concat", concat),
    ("endsWith", ends_with),
    ("includes", includes),
    ("indexOf", index_of),
    ("isWellFormed", is_well_formed),
    ("lastIndexOf", last_index_of),
    ("localeCompare", locale_compare),
    ("match", with_pattern::<0>),
    ("matchAll", with_pattern::<1>),
    ("normalize", normalize),
    ("padEnd", pad::<false>),
    ("padStart", pad::<true>),
    ("repeat", repeat),
    ("replace", replace::<false>),
    ("replaceAll", replace::<true>),
    ("search", with_pattern::<2>),
    ("slice", slice),
    ("split", split),
    ("startsWith", starts_with),
    ("substr", substr),
    ("substring", substring),
    ("toLocaleLowerCase", lower),
    ("toLocaleUpperCase", upper),
    ("toLowerCase", lower),
    ("toString", itself),
    ("toUpperCase", upper),
    ("toWellFormed", to_well_formed),
    ("trim", trim::<true, true>),
    ("trimEnd", trim::<false, true>),
    ("trimStart", trim::<true, false>),
    ("valueOf", itself),
    ("@@iterator", iterate),
];

const REGEX_METHODS: &[(&str, NativeFn)] = &[
    ("exec", exec),
    ("test", test),
    ("toString", regex_text),
    ("@@match", regex_match),
    ("$plain", plain),
    ("$keep", keep),
    ("compile", compile),
    ("@@replace", regex_replace),
    ("@@search", regex_search),
    ("@@split", regex_split),
];

fn install_legacy(engine: &mut Engine, regexp: ObjId) {
    engine.legacy.constructor = regexp;
    let accessors: &[(&[&str], NativeFn)] = &[
        (&["input", "$_"], legacy::<b'_'>),
        (&["lastMatch", "$&"], legacy::<b'&'>),
        (&["lastParen", "$+"], legacy::<b'+'>),
        (&["leftContext", "$`"], legacy::<b'`'>),
        (&["rightContext", "$'"], legacy::<b'\''>),
        (&["$1"], legacy::<b'1'>),
        (&["$2"], legacy::<b'2'>),
        (&["$3"], legacy::<b'3'>),
        (&["$4"], legacy::<b'4'>),
        (&["$5"], legacy::<b'5'>),
        (&["$6"], legacy::<b'6'>),
        (&["$7"], legacy::<b'7'>),
        (&["$8"], legacy::<b'8'>),
        (&["$9"], legacy::<b'9'>),
    ];
    for (names, code) in accessors {
        for name in *names {
            crate::builtin::getter(engine, regexp, name, *code);
        }
    }
    for name in ["input", "$_"] {
        let setter = crate::builtin::function(engine, &format!("set {name}"), 1, set_input);
        engine.heap_mut().define_accessor(
            regexp,
            name,
            Value::Object(setter),
            false,
            Attr::hidden(),
        );
    }
}

pub(crate) fn install(engine: &mut Engine) {
    let statics: &[(&str, NativeFn)] = &[
        ("fromCharCode", from_char_code),
        ("fromCodePoint", from_code_point),
        ("raw", raw),
    ];
    constructor(engine, "String", make, Proto::String, METHODS, statics);
    let regexp = constructor(
        engine,
        "RegExp",
        make_regexp,
        Proto::RegExp,
        REGEX_METHODS,
        &[],
    );
    install_legacy(engine, regexp);
    let getters: &[(&str, NativeFn)] = &[
        ("source", source),
        ("hasIndices", flag::<b'd'>),
        ("global", flag::<b'g'>),
        ("ignoreCase", flag::<b'i'>),
        ("multiline", flag::<b'm'>),
        ("dotAll", flag::<b's'>),
        ("unicode", flag::<b'u'>),
        ("unicodeSets", flag::<b'v'>),
        ("sticky", flag::<b'y'>),
    ];
    for (name, code) in getters {
        crate::builtin::getter(engine, Proto::RegExp.id(), name, *code);
    }
    crate::collections::species(engine, "RegExp");
}
