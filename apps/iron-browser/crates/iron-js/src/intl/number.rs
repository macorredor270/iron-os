//! `Intl.NumberFormat`: decimal, percent, currency, unit and compact forms.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::*;

/// Code, symbol, decimals, English and Spanish names (singular, plural).
pub(crate) const CURRENCIES: &[(&str, &str, u8, [&str; 4])] = &[
    (
        "USD",
        "$",
        2,
        [
            "US dollar",
            "US dollars",
            "dólar estadounidense",
            "dólares estadounidenses",
        ],
    ),
    ("EUR", "€", 2, ["euro", "euros", "euro", "euros"]),
    (
        "GBP",
        "£",
        2,
        [
            "British pound",
            "British pounds",
            "libra esterlina",
            "libras esterlinas",
        ],
    ),
    (
        "JPY",
        "¥",
        0,
        ["Japanese yen", "Japanese yen", "yen", "yenes"],
    ),
    (
        "CNY",
        "CN¥",
        2,
        ["Chinese yuan", "Chinese yuan", "yuan", "yuanes"],
    ),
    (
        "CHF",
        "CHF",
        2,
        [
            "Swiss franc",
            "Swiss francs",
            "franco suizo",
            "francos suizos",
        ],
    ),
    (
        "CAD",
        "CA$",
        2,
        [
            "Canadian dollar",
            "Canadian dollars",
            "dólar canadiense",
            "dólares canadienses",
        ],
    ),
    (
        "AUD",
        "A$",
        2,
        [
            "Australian dollar",
            "Australian dollars",
            "dólar australiano",
            "dólares australianos",
        ],
    ),
    (
        "MXN",
        "MX$",
        2,
        [
            "Mexican peso",
            "Mexican pesos",
            "peso mexicano",
            "pesos mexicanos",
        ],
    ),
    (
        "ARS",
        "ARS",
        2,
        [
            "Argentine peso",
            "Argentine pesos",
            "peso argentino",
            "pesos argentinos",
        ],
    ),
    (
        "COP",
        "COP",
        2,
        [
            "Colombian peso",
            "Colombian pesos",
            "peso colombiano",
            "pesos colombianos",
        ],
    ),
    (
        "CLP",
        "CLP",
        0,
        [
            "Chilean peso",
            "Chilean pesos",
            "peso chileno",
            "pesos chilenos",
        ],
    ),
    (
        "BRL",
        "R$",
        2,
        [
            "Brazilian real",
            "Brazilian reals",
            "real brasileño",
            "reales brasileños",
        ],
    ),
    (
        "INR",
        "₹",
        2,
        [
            "Indian rupee",
            "Indian rupees",
            "rupia india",
            "rupias indias",
        ],
    ),
    (
        "KRW",
        "₩",
        0,
        [
            "South Korean won",
            "South Korean won",
            "won surcoreano",
            "wones surcoreanos",
        ],
    ),
    (
        "SEK",
        "SEK",
        2,
        [
            "Swedish krona",
            "Swedish kronor",
            "corona sueca",
            "coronas suecas",
        ],
    ),
    (
        "NOK",
        "NOK",
        2,
        [
            "Norwegian krone",
            "Norwegian kroner",
            "corona noruega",
            "coronas noruegas",
        ],
    ),
    (
        "DKK",
        "DKK",
        2,
        [
            "Danish krone",
            "Danish kroner",
            "corona danesa",
            "coronas danesas",
        ],
    ),
    (
        "PLN",
        "PLN",
        2,
        ["Polish zloty", "Polish zlotys", "esloti", "eslotis"],
    ),
    (
        "RUB",
        "RUB",
        2,
        [
            "Russian ruble",
            "Russian rubles",
            "rublo ruso",
            "rublos rusos",
        ],
    ),
    (
        "HKD",
        "HK$",
        2,
        [
            "Hong Kong dollar",
            "Hong Kong dollars",
            "dólar hongkonés",
            "dólares hongkoneses",
        ],
    ),
    (
        "NZD",
        "NZ$",
        2,
        [
            "New Zealand dollar",
            "New Zealand dollars",
            "dólar neozelandés",
            "dólares neozelandeses",
        ],
    ),
    (
        "PEN",
        "PEN",
        2,
        [
            "Peruvian sol",
            "Peruvian soles",
            "sol peruano",
            "soles peruanos",
        ],
    ),
    (
        "BHD",
        "BHD",
        3,
        [
            "Bahraini dinar",
            "Bahraini dinars",
            "dinar bareiní",
            "dinares bareiníes",
        ],
    ),
    (
        "KWD",
        "KWD",
        3,
        [
            "Kuwaiti dinar",
            "Kuwaiti dinars",
            "dinar kuwaití",
            "dinares kuwaitíes",
        ],
    ),
];

/// Identifier, short symbol, English and Spanish names (singular, plural).
pub(crate) const UNITS: &[(&str, &str, [&str; 4])] = &[
    ("acre", "ac", ["acre", "acres", "acre", "acres"]),
    ("bit", "bit", ["bit", "bits", "bit", "bits"]),
    ("byte", "byte", ["byte", "bytes", "byte", "bytes"]),
    (
        "celsius",
        "°C",
        [
            "degree Celsius",
            "degrees Celsius",
            "grado Celsius",
            "grados Celsius",
        ],
    ),
    (
        "centimeter",
        "cm",
        ["centimeter", "centimeters", "centímetro", "centímetros"],
    ),
    ("day", "day", ["day", "days", "día", "días"]),
    ("degree", "deg", ["degree", "degrees", "grado", "grados"]),
    (
        "fahrenheit",
        "°F",
        [
            "degree Fahrenheit",
            "degrees Fahrenheit",
            "grado Fahrenheit",
            "grados Fahrenheit",
        ],
    ),
    (
        "fluid-ounce",
        "fl oz",
        [
            "fluid ounce",
            "fluid ounces",
            "onza líquida",
            "onzas líquidas",
        ],
    ),
    ("foot", "ft", ["foot", "feet", "pie", "pies"]),
    ("gallon", "gal", ["gallon", "gallons", "galón", "galones"]),
    (
        "gigabit",
        "Gb",
        ["gigabit", "gigabits", "gigabit", "gigabits"],
    ),
    (
        "gigabyte",
        "GB",
        ["gigabyte", "gigabytes", "gigabyte", "gigabytes"],
    ),
    ("gram", "g", ["gram", "grams", "gramo", "gramos"]),
    (
        "hectare",
        "ha",
        ["hectare", "hectares", "hectárea", "hectáreas"],
    ),
    ("hour", "hr", ["hour", "hours", "hora", "horas"]),
    ("inch", "in", ["inch", "inches", "pulgada", "pulgadas"]),
    (
        "kilobit",
        "kb",
        ["kilobit", "kilobits", "kilobit", "kilobits"],
    ),
    (
        "kilobyte",
        "kB",
        ["kilobyte", "kilobytes", "kilobyte", "kilobytes"],
    ),
    (
        "kilogram",
        "kg",
        ["kilogram", "kilograms", "kilogramo", "kilogramos"],
    ),
    (
        "kilometer",
        "km",
        ["kilometer", "kilometers", "kilómetro", "kilómetros"],
    ),
    ("liter", "L", ["liter", "liters", "litro", "litros"]),
    (
        "megabit",
        "Mb",
        ["megabit", "megabits", "megabit", "megabits"],
    ),
    (
        "megabyte",
        "MB",
        ["megabyte", "megabytes", "megabyte", "megabytes"],
    ),
    ("meter", "m", ["meter", "meters", "metro", "metros"]),
    (
        "microsecond",
        "μs",
        [
            "microsecond",
            "microseconds",
            "microsegundo",
            "microsegundos",
        ],
    ),
    ("mile", "mi", ["mile", "miles", "milla", "millas"]),
    (
        "milliliter",
        "mL",
        ["milliliter", "milliliters", "mililitro", "mililitros"],
    ),
    (
        "millimeter",
        "mm",
        ["millimeter", "millimeters", "milímetro", "milímetros"],
    ),
    (
        "millisecond",
        "ms",
        ["millisecond", "milliseconds", "milisegundo", "milisegundos"],
    ),
    ("minute", "min", ["minute", "minutes", "minuto", "minutos"]),
    ("month", "mth", ["month", "months", "mes", "meses"]),
    (
        "nanosecond",
        "ns",
        ["nanosecond", "nanoseconds", "nanosegundo", "nanosegundos"],
    ),
    ("ounce", "oz", ["ounce", "ounces", "onza", "onzas"]),
    (
        "percent",
        "%",
        ["percent", "percent", "por ciento", "por ciento"],
    ),
    (
        "petabyte",
        "PB",
        ["petabyte", "petabytes", "petabyte", "petabytes"],
    ),
    ("pound", "lb", ["pound", "pounds", "libra", "libras"]),
    (
        "second",
        "sec",
        ["second", "seconds", "segundo", "segundos"],
    ),
    ("stone", "st", ["stone", "stones", "stone", "stones"]),
    (
        "terabit",
        "Tb",
        ["terabit", "terabits", "terabit", "terabits"],
    ),
    (
        "terabyte",
        "TB",
        ["terabyte", "terabytes", "terabyte", "terabytes"],
    ),
    ("week", "wk", ["week", "weeks", "semana", "semanas"]),
    ("yard", "yd", ["yard", "yards", "yarda", "yardas"]),
    ("year", "yr", ["year", "years", "año", "años"]),
];

/// A decimal number: `0.d₁d₂… × 10^exp`, no leading or trailing zeros.
#[derive(Clone, Default)]
pub(crate) struct Decimal {
    pub negative: bool,
    digits: Vec<u8>,
    exp: i32,
    /// `NaN` or an infinity, as its text.
    special: Option<&'static str>,
}

impl Decimal {
    pub fn of(value: f64) -> Decimal {
        let negative = value.is_sign_negative() && !value.is_nan();
        if !value.is_finite() {
            let special = Some(if value.is_nan() { "NaN" } else { "∞" });
            return Decimal {
                negative,
                special,
                ..Decimal::default()
            };
        }
        // The shortest digits that give the value back, `d.ddde±x`.
        let text = format!("{:e}", value.abs());
        let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
        let exp: i32 = exp.parse().unwrap_or(0);
        Decimal::from_digits(negative, mantissa.replace('.', ""), exp + 1)
    }

    fn from_digits(negative: bool, digits: String, exp: i32) -> Decimal {
        let mut out = Decimal {
            negative,
            digits: digits.bytes().map(|b| b.wrapping_sub(b'0')).collect(),
            exp,
            special: None,
        };
        out.normalize();
        out
    }

    /// An integer written in decimal, as a BigInt prints.
    pub fn integer(text: &str) -> Decimal {
        let (negative, digits) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let exp = digits.len().min(i32::MAX as usize) as i32;
        Decimal::from_digits(negative, digits.to_string(), exp)
    }

    fn normalize(&mut self) {
        let zeros = self.digits.iter().take_while(|d| **d == 0).count();
        self.digits.drain(..zeros);
        self.exp -= zeros as i32;
        while self.digits.last() == Some(&0) {
            self.digits.pop();
        }
        if self.digits.is_empty() {
            self.exp = 0;
        }
    }

    pub fn is_zero(&self) -> bool {
        self.digits.is_empty() && self.special.is_none()
    }

    /// Power of ten of the first digit.
    pub fn magnitude(&self) -> i32 {
        if self.is_zero() { 0 } else { self.exp - 1 }
    }

    pub fn shift(&mut self, by: i32) {
        if !self.is_zero() {
            self.exp += by;
        }
    }

    /// Keeps the digits before the position `keep`, rounding by `mode`.
    fn round(&mut self, keep: i32, mode: &str) {
        if self.special.is_some() || keep >= self.digits.len() as i32 {
            return;
        }
        let at = keep.max(0) as usize;
        // How the dropped part compares with half a unit; it is never zero.
        let half = if keep < 0 {
            core::cmp::Ordering::Less
        } else {
            let first = self.digits.get(at).copied().unwrap_or(0);
            first.cmp(&5).then(if self.digits.len() > at + 1 {
                core::cmp::Ordering::Greater
            } else {
                core::cmp::Ordering::Equal
            })
        };
        let odd = at > 0 && self.digits[at - 1] % 2 == 1;
        let negative = self.negative;
        let tie = |up: bool| half.is_gt() || (half.is_eq() && up);
        let up = match mode {
            "ceil" => !negative,
            "floor" => negative,
            "expand" => true,
            "trunc" => false,
            "halfCeil" => tie(!negative),
            "halfFloor" => tie(negative),
            "halfTrunc" => half.is_gt(),
            "halfEven" => tie(odd),
            _ => !half.is_lt(),
        };
        self.digits.truncate(at);
        if keep < 0 {
            self.digits.clear();
        }
        if up {
            let mut index = self.digits.len();
            loop {
                if index == 0 {
                    // One unit at the position kept.
                    self.digits.insert(0, 1);
                    self.exp = if keep <= 0 {
                        self.exp - keep + 1
                    } else {
                        self.exp + 1
                    };
                    break;
                }
                index -= 1;
                if self.digits[index] < 9 {
                    self.digits[index] += 1;
                    break;
                }
                self.digits[index] = 0;
            }
        }
        self.normalize();
    }

    /// The integer and fraction digits, padded as asked.
    fn split(&self, min_integer: u32, min_fraction: u32) -> (String, String) {
        let digit = |at: i32| -> char {
            let digit = usize::try_from(at)
                .ok()
                .and_then(|at| self.digits.get(at))
                .copied()
                .unwrap_or(0);
            char::from(b'0' + digit)
        };
        let whole: String = (0..self.exp).map(digit).collect();
        let mut integer = "0".repeat((min_integer as usize).saturating_sub(whole.len()));
        integer.push_str(&whole);
        let decimals = (self.digits.len() as i32 - self.exp).max(min_fraction as i32);
        let fraction = (0..decimals).map(|i| digit(self.exp + i)).collect();
        (integer, fraction)
    }
}

#[derive(Clone)]
pub(crate) struct NumberFormat {
    pub locale: Locale,
    style: String,
    currency: String,
    currency_display: String,
    accounting: bool,
    unit: String,
    unit_display: String,
    notation: String,
    compact_long: bool,
    sign: String,
    grouping: String,
    min_integer: u32,
    fraction: Option<(u32, u32)>,
    significant: Option<(u32, u32)>,
    rounding: String,
    strip_zeros: bool,
}

fn digits_option(
    engine: &mut Engine,
    bag: &Value,
    name: &str,
    low: u32,
    high: u32,
) -> Result<Option<u32>, JsError> {
    let value = read(engine, bag, name)?;
    if value == Value::Undefined {
        return Ok(None);
    }
    let number = engine.number_of(&value)?;
    if !(number >= f64::from(low) && number <= f64::from(high)) {
        return fail(format!("RangeError: {name} value is out of range"));
    }
    Ok(Some(number as u32))
}

fn currency_data(
    code: &str,
) -> Option<&'static (&'static str, &'static str, u8, [&'static str; 4])> {
    CURRENCIES.iter().find(|c| c.0 == code)
}

fn unit_data(name: &str) -> Option<&'static (&'static str, &'static str, [&'static str; 4])> {
    UNITS.iter().find(|u| u.0 == name)
}

impl NumberFormat {
    pub fn new(engine: &mut Engine, locales: &Value, bag: &Value) -> Result<Self, JsError> {
        let locale = resolve_locale(engine, locales)?;
        let bag = options(engine, bag.clone())?;
        choice(engine, &bag, "localeMatcher", &["lookup", "best fit"])?;
        choice(engine, &bag, "numberingSystem", &[])?;
        let style = choice(
            engine,
            &bag,
            "style",
            &["decimal", "percent", "currency", "unit"],
        )?
        .unwrap_or("decimal".into());
        let currency = choice(engine, &bag, "currency", &[])?;
        if let Some(code) = &currency
            && !(code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic()))
        {
            return fail(format!("RangeError: invalid currency code {code}"));
        }
        let display = choice(
            engine,
            &bag,
            "currencyDisplay",
            &["code", "symbol", "narrowSymbol", "name"],
        )?;
        let currency_sign = choice(engine, &bag, "currencySign", &["standard", "accounting"])?;
        let unit = choice(engine, &bag, "unit", &[])?;
        if let Some(unit) = &unit {
            let known = |name: &str| unit_data(name).is_some();
            let valid = match unit.split_once("-per-") {
                Some((top, bottom)) => known(top) && known(bottom),
                None => known(unit),
            };
            if !valid {
                return fail(format!("RangeError: invalid unit {unit}"));
            }
        }
        let unit_display = choice(engine, &bag, "unitDisplay", &["short", "narrow", "long"])?;
        if style == "currency" && currency.is_none() {
            return fail("TypeError: currency code is required with currency style");
        }
        if style == "unit" && unit.is_none() {
            return fail("TypeError: unit is required with unit style");
        }
        let notation = choice(
            engine,
            &bag,
            "notation",
            &["standard", "scientific", "engineering", "compact"],
        )?
        .unwrap_or("standard".into());
        let currency = currency.unwrap_or_default().to_ascii_uppercase();
        let standard_money = style == "currency" && notation == "standard";
        let money = currency_data(&currency).map_or(2, |c| u32::from(c.2));
        let min_integer = digits_option(engine, &bag, "minimumIntegerDigits", 1, 21)?.unwrap_or(1);
        let min_fraction = digits_option(engine, &bag, "minimumFractionDigits", 0, 100)?;
        let max_fraction = digits_option(engine, &bag, "maximumFractionDigits", 0, 100)?;
        let min_significant = digits_option(engine, &bag, "minimumSignificantDigits", 1, 21)?;
        let max_significant = digits_option(engine, &bag, "maximumSignificantDigits", 1, 21)?;
        let rounding = choice(
            engine,
            &bag,
            "roundingMode",
            &[
                "ceil",
                "floor",
                "expand",
                "trunc",
                "halfCeil",
                "halfFloor",
                "halfExpand",
                "halfTrunc",
                "halfEven",
            ],
        )?
        .unwrap_or("halfExpand".into());
        let trailing = choice(
            engine,
            &bag,
            "trailingZeroDisplay",
            &["auto", "stripIfInteger"],
        )?;
        let significant = if min_significant.is_some() || max_significant.is_some() {
            let low = min_significant.unwrap_or(1);
            let high = max_significant.unwrap_or(21);
            if high < low {
                return fail("RangeError: maximumSignificantDigits value is out of range");
            }
            Some((low, high))
        } else {
            None
        };
        let fraction = if significant.is_some()
            || (notation == "compact" && min_fraction.is_none() && max_fraction.is_none())
        {
            None
        } else {
            let least = if standard_money { money } else { 0 };
            let most = match style.as_str() {
                _ if standard_money => money,
                "percent" => 0,
                _ => 3,
            };
            let low = min_fraction.unwrap_or(least.min(max_fraction.unwrap_or(least)));
            let high = max_fraction.unwrap_or(most.max(low));
            if high < low {
                return fail("RangeError: maximumFractionDigits value is out of range");
            }
            Some((low, high))
        };
        let compact_long = choice(engine, &bag, "compactDisplay", &["short", "long"])?
            .is_some_and(|d| d == "long");
        let grouping = read(engine, &bag, "useGrouping")?;
        let grouping = match grouping {
            Value::Undefined if notation == "compact" => "min2".into(),
            Value::Undefined => "auto".into(),
            Value::Bool(true) => "always".into(),
            value if !value.truthy() => "false".into(),
            value => {
                let text = engine.text_of(&value)?;
                match text.as_str() {
                    "min2" | "auto" | "always" => text,
                    "true" | "false" => "auto".into(),
                    _ => return fail("RangeError: invalid useGrouping value"),
                }
            }
        };
        let sign = choice(
            engine,
            &bag,
            "signDisplay",
            &["auto", "never", "always", "exceptZero", "negative"],
        )?;
        Ok(NumberFormat {
            locale,
            style,
            currency,
            currency_display: display.unwrap_or("symbol".into()),
            accounting: currency_sign.is_some_and(|s| s == "accounting"),
            unit: unit.unwrap_or_default(),
            unit_display: unit_display.unwrap_or("short".into()),
            notation,
            compact_long,
            sign: sign.unwrap_or("auto".into()),
            grouping: grouping.into(),
            min_integer,
            fraction,
            significant,
            rounding,
            strip_zeros: trailing.is_some_and(|t| t == "stripIfInteger"),
        })
    }

    /// Rounds `value` and says how many fraction digits to pad it to.
    fn round(&self, value: &mut Decimal) -> u32 {
        let (min_fraction, keep) = match (self.significant, self.fraction) {
            (Some((low, high)), _) => {
                value.round(high as i32, &self.rounding);
                let shown = (low as i32 - value.magnitude() - 1).max(0);
                return shown as u32;
            }
            (None, Some((low, high))) => (low, value.exp + high as i32),
            // Compact: two significant digits, or the whole integer.
            (None, None) => (0, value.exp.max(2)),
        };
        value.round(keep, &self.rounding);
        min_fraction
    }

    fn separators(&self) -> (&'static str, &'static str) {
        if self.locale.es() && !matches!(self.locale.region.as_str(), "US" | "MX") {
            (".", ",")
        } else {
            (",", ".")
        }
    }

    fn group(&self, integer: &str, parts: &mut Vec<(&'static str, String)>) {
        let (comma, _) = self.separators();
        let least = match self.grouping.as_str() {
            "false" => usize::MAX,
            "min2" => 5,
            // Spanish leaves four digits together.
            "auto" if self.locale.es() => 5,
            _ => 4,
        };
        let length = integer.len();
        if length < least {
            parts.push(("integer", integer.to_string()));
            return;
        }
        let indian = self.locale.region == "IN";
        let mut run = String::new();
        for (index, digit) in integer.chars().enumerate() {
            let left = length - index;
            let cut = if indian {
                left >= 3 && (left - 3).is_multiple_of(2)
            } else {
                left.is_multiple_of(3)
            };
            if index > 0 && cut {
                parts.push(("integer", core::mem::take(&mut run)));
                parts.push(("group", comma.to_string()));
            }
            run.push(digit);
        }
        parts.push(("integer", run));
    }

    /// The compact divisor (a power of ten) and suffix for a magnitude.
    fn compact(&self, magnitude: i32, one: bool) -> (i32, &'static str, bool) {
        let es = self.locale.es();
        let long = self.compact_long;
        match magnitude {
            ..3 => (0, "", false),
            3..6 => (
                3,
                if es {
                    "mil"
                } else if long {
                    "thousand"
                } else {
                    "K"
                },
                es || long,
            ),
            6..9 => (
                6,
                match (es, long) {
                    (true, true) if one => "millón",
                    (true, true) => "millones",
                    (true, false) => "M",
                    (false, true) => "million",
                    (false, false) => "M",
                },
                es || long,
            ),
            9..12 if es => (6, if long { "millones" } else { "M" }, true),
            9..12 => (9, if long { "billion" } else { "B" }, long),
            _ => (
                12,
                match (es, long) {
                    (true, true) if one => "billón",
                    (true, true) => "billones",
                    (true, false) => "B",
                    (false, true) => "trillion",
                    (false, false) => "T",
                },
                es || long,
            ),
        }
    }

    pub fn parts(&self, mut value: Decimal) -> Vec<(&'static str, String)> {
        let es = self.locale.es();
        let (_, point) = self.separators();
        if self.style == "percent" {
            value.shift(2);
        }
        let mut number: Vec<(&'static str, String)> = Vec::new();
        let mut suffix = None;
        let mut exponent = None;
        let mut compact_grouping = false;
        if let Some(special) = value.special {
            let kind = if special == "NaN" { "nan" } else { "infinity" };
            number.push((kind, special.to_string()));
        } else {
            let mut divisor = 0;
            match self.notation.as_str() {
                "scientific" | "engineering" => {
                    let step = if self.notation == "scientific" { 1 } else { 3 };
                    divisor = value.magnitude().div_euclid(step) * step;
                    value.shift(-divisor);
                }
                "compact" => {
                    divisor = self.compact(value.magnitude(), false).0;
                    value.shift(-divisor);
                }
                _ => {}
            }
            let min_fraction = self.round(&mut value);
            if self.notation == "compact" {
                // Rounding may have reached the next step: 999 999 is 1M.
                let (next, ..) = self.compact(value.magnitude() + divisor, false);
                if next > divisor {
                    value.shift(divisor - next);
                    divisor = next;
                }
                let one = value.exp == 1 && value.digits == [1];
                let (_, text, spaced) = self.compact(divisor, one);
                if !text.is_empty() {
                    suffix = Some((text, spaced));
                }
                compact_grouping = true;
            } else if self.notation != "standard" {
                exponent = Some(divisor);
            }
            let (integer, mut fraction) = value.split(self.min_integer, min_fraction);
            if self.strip_zeros && fraction.bytes().all(|b| b == b'0') {
                fraction.clear();
            }
            let integer = if integer.is_empty() {
                "0".to_string()
            } else {
                integer
            };
            if compact_grouping && integer.len() < 5 {
                number.push(("integer", integer));
            } else {
                self.group(&integer, &mut number);
            }
            if !fraction.is_empty() {
                number.push(("decimal", point.to_string()));
                number.push(("fraction", fraction));
            }
        }
        if let Some(exponent) = exponent {
            number.push(("exponentSeparator", "E".to_string()));
            if exponent < 0 {
                number.push(("exponentMinusSign", "-".to_string()));
            }
            number.push(("exponentInteger", exponent.unsigned_abs().to_string()));
        }
        if let Some((text, spaced)) = suffix {
            if spaced {
                let space = if es { "\u{a0}" } else { " " };
                number.push(("literal", space.to_string()));
            }
            number.push(("compact", text.to_string()));
        }
        self.affixes(value, number)
    }

    /// Puts the sign, the percent, the currency or the unit around the number.
    fn affixes(
        &self,
        value: Decimal,
        number: Vec<(&'static str, String)>,
    ) -> Vec<(&'static str, String)> {
        let es = self.locale.es();
        let zero = value.is_zero() || value.special == Some("NaN");
        let negative = value.negative && value.special != Some("NaN");
        let sign = match self.sign.as_str() {
            "never" => None,
            "always" if !negative => Some(("plusSign", "+")),
            "exceptZero" if zero => None,
            "exceptZero" if !negative => Some(("plusSign", "+")),
            "negative" if zero => None,
            _ if negative => Some(("minusSign", "-")),
            _ => None,
        };
        let accounting = self.accounting
            && !es
            && self.style == "currency"
            && matches!(sign, Some(("minusSign", _)));
        let mut out: Vec<(&'static str, String)> = Vec::new();
        if accounting {
            out.push(("literal", "(".to_string()));
        } else if let Some((kind, text)) = sign {
            out.push((kind, text.to_string()));
        }
        let one = value.exp == 1 && value.digits == [1];
        match self.style.as_str() {
            "percent" => {
                out.extend(number);
                if es {
                    out.push(("literal", "\u{a0}".to_string()));
                }
                out.push(("percentSign", "%".to_string()));
            }
            "currency" => {
                let known = currency_data(&self.currency);
                let symbol = match (self.currency_display.as_str(), known) {
                    ("code", _) | (_, None) => self.currency.clone(),
                    ("name", Some(known)) => {
                        let at = usize::from(es) * 2 + usize::from(!one);
                        known.3[at].to_string()
                    }
                    ("narrowSymbol", Some(known)) => {
                        let symbol = known.1.trim_start_matches(char::is_alphabetic);
                        if symbol.is_empty() {
                            known.1.to_string()
                        } else {
                            symbol.to_string()
                        }
                    }
                    (_, Some(known)) => {
                        // The local dollar is just `$`; Spain writes `US$`.
                        match (self.currency.as_str(), self.locale.region.as_str()) {
                            ("USD", "ES") if es => "US$".to_string(),
                            ("MXN", "MX") | ("CAD", "CA") | ("AUD", "AU") => "$".to_string(),
                            _ => known.1.to_string(),
                        }
                    }
                };
                if self.currency_display == "name" {
                    out.extend(number);
                    out.push(("literal", " ".to_string()));
                    out.push(("currency", symbol));
                } else if es && !matches!(self.locale.region.as_str(), "US" | "MX") {
                    out.extend(number);
                    out.push(("literal", "\u{a0}".to_string()));
                    out.push(("currency", symbol));
                } else {
                    let spaced = symbol.ends_with(char::is_alphabetic);
                    out.push(("currency", symbol));
                    if spaced {
                        out.push(("literal", "\u{a0}".to_string()));
                    }
                    out.extend(number);
                }
            }
            "unit" => {
                let display = self.unit_display.as_str();
                let name = |unit: &str, plural: bool| -> String {
                    let Some(data) = unit_data(unit) else {
                        return unit.to_string();
                    };
                    let at = usize::from(es) * 2 + usize::from(plural);
                    let plural_short = matches!(unit, "day" | "week" | "month" | "year" | "hour");
                    match display {
                        "long" => data.2[at].to_string(),
                        _ if plural_short && es => match unit {
                            "hour" => "h".to_string(),
                            "day" => "d".to_string(),
                            "week" => "sem".to_string(),
                            "month" => "m.".to_string(),
                            _ => "a".to_string(),
                        },
                        _ if plural_short && display == "short" && unit != "hour" && plural => {
                            format!("{}s", data.1)
                        }
                        "narrow" if unit == "hour" => "h".to_string(),
                        "narrow" if plural_short => data.1.chars().take(1).collect(),
                        _ => data.1.to_string(),
                    }
                };
                let text = match self.unit.split_once("-per-") {
                    None => name(&self.unit, !one),
                    Some((top, bottom)) => match (display, top, bottom) {
                        ("long", ..) => {
                            let per = if es { "por" } else { "per" };
                            let bottom = name(bottom, false);
                            format!("{} {per} {bottom}", name(top, !one))
                        }
                        (_, "mile", "hour") => "mph".to_string(),
                        (_, "kilometer", "hour") => "km/h".to_string(),
                        _ => {
                            let bottom = unit_data(bottom).map_or(bottom, |u| u.1);
                            format!("{}/{bottom}", name(top, !one))
                        }
                    },
                };
                out.extend(number);
                let tight = !es && display != "long" && (display == "narrow" || text == "%")
                    || (!es && text.starts_with('°'));
                if !tight {
                    out.push(("literal", " ".to_string()));
                }
                out.push(("unit", text));
            }
            _ => out.extend(number),
        }
        if accounting {
            out.push(("literal", ")".to_string()));
        }
        out
    }

    pub fn format(&self, value: Decimal) -> String {
        join(&self.parts(value))
    }

    /// The value of the argument of `format`: a number or a BigInt.
    fn value(engine: &mut Engine, value: &Value) -> Result<Decimal, JsError> {
        Ok(match value {
            Value::Number(number) => Decimal::of(*number),
            Value::BigInt(_) => Decimal::integer(&value.to_js_string(engine.heap())),
            _ => {
                let primitive = engine.primitive_of(value)?;
                match &primitive {
                    Value::BigInt(_) => NumberFormat::value(engine, &primitive)?,
                    other => Decimal::of(engine.number_of(other)?),
                }
            }
        })
    }
}

/// `Number.prototype.toLocaleString` and the BigInt one.
pub(crate) fn number_to_locale_string(engine: &mut Engine, value: &Value, args: &[Value]) -> Res {
    let format = NumberFormat::new(engine, &argument(args, 0), &argument(args, 1))?;
    let value = NumberFormat::value(engine, value)?;
    Ok(Value::str(&format.format(value)))
}

fn number_format(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = NumberFormat::new(engine, &argument(args, 0), &argument(args, 1))?;
    store(engine, this, "NumberFormat", true, data)
}

fn expect_format(engine: &Engine, this: &Value) -> Result<alloc::rc::Rc<NumberFormat>, JsError> {
    expect(engine, this, "NumberFormat")
}

fn run(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect_format(engine, &this)?;
    let value = NumberFormat::value(engine, &argument(args, 0))?;
    Ok(Value::str(&data.format(value)))
}

fn get_format(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    expect_format(engine, &this)?;
    bound(engine, &this, 1, run)
}

fn to_parts(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect_format(engine, &this)?;
    let value = NumberFormat::value(engine, &argument(args, 0))?;
    let parts = data.parts(value);
    Ok(parts_array(engine, &parts))
}

fn format_range(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect_format(engine, &this)?;
    let (start, end) = (argument(args, 0), argument(args, 1));
    if start == Value::Undefined || end == Value::Undefined {
        return fail("TypeError: start and end are required");
    }
    let start = NumberFormat::value(engine, &start)?;
    let end = NumberFormat::value(engine, &end)?;
    if start.special == Some("NaN") || end.special == Some("NaN") {
        return fail("RangeError: a range end is NaN");
    }
    let (start, end) = (data.format(start), data.format(end));
    let text = if start == end {
        format!("~{start}")
    } else {
        format!("{start}–{end}")
    };
    Ok(Value::str(&text))
}

fn resolved(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let data = expect_format(engine, &this)?;
    let text = Value::str;
    let number = |n: u32| Value::Number(n.into());
    let only = |wanted: bool, value: &str| {
        if wanted {
            Value::str(value)
        } else {
            Value::Undefined
        }
    };
    let money = data.style == "currency";
    let unit = data.style == "unit";
    let mut fields = alloc::vec![
        ("locale", text(&data.locale.name)),
        ("numberingSystem", text("latn")),
        ("style", text(&data.style)),
        ("currency", only(money, &data.currency)),
        ("currencyDisplay", only(money, &data.currency_display)),
        (
            "currencySign",
            only(
                money,
                if data.accounting {
                    "accounting"
                } else {
                    "standard"
                }
            ),
        ),
        ("unit", only(unit, &data.unit)),
        ("unitDisplay", only(unit, &data.unit_display)),
        ("minimumIntegerDigits", number(data.min_integer)),
    ];
    if let Some((low, high)) = data.fraction {
        fields.push(("minimumFractionDigits", number(low)));
        fields.push(("maximumFractionDigits", number(high)));
    }
    if let Some((low, high)) = data.significant {
        fields.push(("minimumSignificantDigits", number(low)));
        fields.push(("maximumSignificantDigits", number(high)));
    }
    let grouping = match data.grouping.as_str() {
        "false" => Value::Bool(false),
        other => text(other),
    };
    let compact = data.notation == "compact";
    fields.extend([
        ("useGrouping", grouping),
        ("notation", text(&data.notation)),
        (
            "compactDisplay",
            only(compact, if data.compact_long { "long" } else { "short" }),
        ),
        ("signDisplay", text(&data.sign)),
        ("roundingIncrement", number(1)),
        ("roundingMode", text(&data.rounding)),
        ("roundingPriority", text("auto")),
        (
            "trailingZeroDisplay",
            text(if data.strip_zeros {
                "stripIfInteger"
            } else {
                "auto"
            }),
        ),
    ]);
    Ok(record(engine, &fields))
}

pub(super) fn install(engine: &mut Engine, intl: ObjId) {
    let prototype = service(
        engine,
        intl,
        "NumberFormat",
        number_format,
        resolved,
        &[
            ("formatToParts", 1, to_parts),
            ("formatRange", 2, format_range),
        ],
    );
    getter(engine, prototype, "format", get_format);
}
