//! ECMAScript regular expressions.
//!
//! The pattern is parsed into a tree, compiled into a small instruction program
//! and run by a backtracking matcher with an explicit stack, so matching never
//! recurses. A step budget ends catastrophic patterns (the result is `None`).
//! Text is a list of UTF-16 units (see [`crate::units`]) and positions are
//! offsets in it. With the `u` or `v` flag a pair counts as one character.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::ops::Range;

use crate::regex_data as data;
use crate::units::{Text, code_of, from_code, pair, units};

/// Instructions one search may execute, on top of an allowance per character.
const MATCH_BUDGET: u64 = 20_000_000;
/// shortcut: bounds the memory of one search; raise it if long inputs need it.
const STACK_LIMIT: usize = 2_000_000;
const UNSET: usize = usize::MAX;

#[derive(Clone, Debug)]
pub struct Regex {
    source: String,
    flags: String,
    program: Vec<Inst>,
    sets: Vec<Set>,
    names: Vec<(String, usize)>,
    /// One of these must match the first character of any match.
    first: Option<Vec<Unit>>,
    /// The ASCII characters that may start a match, when `first` is known.
    first_ascii: Ascii,
    /// The ASCII letters every match starts with, as they are.
    prefix: Vec<u8>,
    /// Those that may start each branch and each iteration.
    firsts: Vec<Ascii>,
    /// The greedy run every match starts with, if there is one.
    lead: usize,
    /// Kept from one search to the next.
    scratch: RefCell<Scratch>,
    /// Starts with `^` without the `m` flag.
    anchored: bool,
    unicode: bool,
    slots: usize,
    pub groups: usize,
}

/// A set of ASCII characters.
#[derive(Clone, Copy, Debug, Default)]
struct Ascii([u64; 2]);

impl Ascii {
    fn of(test: impl Fn(u32) -> bool) -> Ascii {
        let mut map = Ascii::default();
        for code in (0..128).filter(|code| test(*code)) {
            map.0[code as usize >> 6] |= 1 << (code & 63);
        }
        map
    }

    /// Whether `code`, below 128, is in the set.
    #[inline(always)]
    fn has(&self, code: u32) -> bool {
        self.0[(code >> 6 & 1) as usize] >> (code & 63) & 1 != 0
    }
}

#[derive(Clone, Debug, Default)]
struct Scratch {
    slots: Vec<usize>,
    stack: Vec<Frame>,
}

/// What a search goes over: units, each a byte when the text is ASCII.
pub trait Subject: Copy {
    /// Whether every unit is ASCII.
    const PLAIN: bool;
    fn size(self) -> usize;
    fn unit(self, at: usize) -> Option<u32>;
    /// Where `prefix` is, from `from` on.
    fn seek(self, prefix: &[u8], from: usize) -> Option<usize>;
}

impl Subject for &[char] {
    const PLAIN: bool = false;

    #[inline(always)]
    fn size(self) -> usize {
        self.len()
    }

    #[inline(always)]
    fn unit(self, at: usize) -> Option<u32> {
        self.get(at).map(|c| u32::from(*c))
    }

    fn seek(self, prefix: &[u8], from: usize) -> Option<usize> {
        let same = |(c, byte): (&char, &u8)| *c == char::from(*byte);
        let mut windows = self.get(from..)?.windows(prefix.len());
        windows
            .position(|part| part.iter().zip(prefix).all(same))
            .map(|at| from + at)
    }
}

/// An ASCII text.
impl Subject for &str {
    const PLAIN: bool = true;

    #[inline(always)]
    fn size(self) -> usize {
        self.len()
    }

    #[inline(always)]
    fn unit(self, at: usize) -> Option<u32> {
        self.as_bytes().get(at).map(|c| u32::from(*c))
    }

    fn seek(self, prefix: &[u8], mut from: usize) -> Option<usize> {
        let first = char::from(*prefix.first()?);
        loop {
            from += self.get(from..)?.find(first)?;
            if self.as_bytes()[from..].starts_with(prefix) {
                return Some(from);
            }
            from += 1;
        }
    }
}

/// A match: character offsets plus the capture positions.
#[derive(Clone, Debug)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    /// `groups[0]` is capture 1.
    pub groups: Vec<Option<(usize, usize)>>,
}

impl Match {
    pub fn group(&self, index: usize) -> Option<(usize, usize)> {
        match index.checked_sub(1) {
            None => Some((self.start, self.end)),
            Some(index) => self.groups.get(index).copied().flatten(),
        }
    }
}

/// Something that consumes exactly one character.
#[derive(Clone, Copy, Debug)]
enum Unit {
    Char(u32),
    Fold(u32),
    /// `.` with the `s` flag.
    Any,
    Dot,
    Set(usize),
}

#[derive(Clone, Debug)]
struct Set {
    class: Class,
    negated: bool,
    fold: bool,
    /// With `v` and `i`, each operand is closed under folding before any
    /// complement is taken.
    closed: bool,
    /// The answers for ASCII, worked out once.
    ascii: Ascii,
}

#[derive(Clone, Debug)]
enum Class {
    Ranges(Vec<(u32, u32)>),
    /// Bit mask of General_Category indexes.
    Category(u32),
    Table(data::Ranges),
    Core(fn(char) -> bool),
    Union(Vec<Class>),
    Not(Box<Class>),
    And(Vec<Class>),
    /// The first class without all the others.
    Minus(Vec<Class>),
}

#[derive(Clone, Copy, Debug)]
enum Assert {
    Start,
    LineStart,
    End,
    LineEnd,
    /// `\b` (true) or `\B`; the second flag widens `\w` for `u` with `i`.
    Boundary(bool, bool),
}

#[derive(Debug)]
enum Node {
    Empty,
    Unit(Unit),
    Assert(Assert),
    Group(usize, Box<Node>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Look {
        behind: bool,
        negate: bool,
        node: Box<Node>,
    },
    Repeat {
        node: Box<Node>,
        min: u32,
        max: u32,
        greedy: bool,
        groups: Range<usize>,
    },
    Backref(usize, bool),
    NamedRef(String, bool),
}

#[derive(Clone, Debug)]
enum Inst {
    One(Unit, bool),
    /// A repeated single character: backtracks by position, not per entry.
    Run {
        unit: Unit,
        min: u32,
        max: u32,
        greedy: bool,
        back: bool,
        /// What follows never matches after giving some back.
        sure: bool,
    },
    /// Continue here, and at the target on failure.
    Split(usize),
    /// The same, when the next character is one the first way can start with
    /// (`firsts` at the second number); else only the target.
    Branch(usize, usize),
    Jump(usize),
    Assert(Assert),
    Save(usize),
    Set(usize, usize),
    Clear(Range<usize>),
    /// Decides between another iteration (next instruction) and `exit`. The
    /// count is in slot `counter`, the iteration's start in `counter + 1`.
    Loop {
        counter: usize,
        min: u32,
        max: u32,
        greedy: bool,
        exit: usize,
        /// What an iteration starts with, in `firsts`; or `UNSET`.
        first: usize,
    },
    Mark(usize),
    Again {
        counter: usize,
        min: u32,
        head: usize,
    },
    Backref(Vec<usize>, bool, bool),
    Look {
        negate: bool,
        next: usize,
    },
    LookEnd,
    Accept,
}

impl Regex {
    pub fn new(source: &str, flags: &str) -> Result<Regex, String> {
        Regex::within(source, flags, crate::stack_floor(crate::MAX_NEST_BYTES))
    }

    /// [`Regex::new`] with the stack not to go below: groups nest as far as that.
    pub(crate) fn within(source: &str, flags: &str, floor: usize) -> Result<Regex, String> {
        let mut seen = String::new();
        for flag in flags.chars() {
            if !"dgimsuvy".contains(flag) || seen.contains(flag) {
                return Err(alloc::format!(
                    "SyntaxError: Invalid flags supplied to RegExp constructor '{flags}'"
                ));
            }
            seen.push(flag);
        }
        let fail = |message: &str| {
            alloc::format!("SyntaxError: Invalid regular expression: /{source}/{flags}: {message}")
        };
        if flags.contains('u') && flags.contains('v') {
            return Err(alloc::format!(
                "SyntaxError: Invalid flags supplied to RegExp constructor '{flags}'"
            ));
        }
        let whole = flags.contains(['u', 'v']);
        let mut parser = Parser {
            chars: if whole {
                source.chars().map(code_of).collect()
            } else {
                units(source).map(code_of).collect()
            },
            at: 0,
            unicode: whole,
            sets_mode: flags.contains('v'),
            fold: flags.contains('i'),
            multiline: flags.contains('m'),
            dot_all: flags.contains('s'),
            total_groups: 0,
            has_names: false,
            groups: 0,
            names: Vec::new(),
            sets: Vec::new(),
            depth: 0,
            floor,
        };
        parser.prescan();
        let (root, _) = parser.disjunction().map_err(fail)?;
        if parser.at < parser.chars.len() {
            return Err(fail("Unmatched ')'"));
        }
        let mut compiler = Compiler {
            program: Vec::new(),
            names: &parser.names,
            slots: 2 * (parser.groups + 1),
            firsts: Vec::new(),
        };
        compiler.emit(&root, false).map_err(fail)?;
        compiler.program.push(Inst::Accept);
        let (program, slots) = (compiler.program, compiler.slots);
        let firsts = compiler.firsts;
        let anchored = match &root {
            Node::Concat(items) => matches!(items.first(), Some(Node::Assert(Assert::Start))),
            node => matches!(node, Node::Assert(Assert::Start)),
        };
        let first = first_units(&root);
        let mut prefix = Vec::new();
        literal_prefix(&root, &mut prefix);
        let mut regex = Regex {
            source: escaped(source),
            flags: String::from(flags),
            program,
            first: None,
            first_ascii: Ascii::default(),
            prefix,
            firsts: Vec::new(),
            lead: UNSET,
            scratch: RefCell::default(),
            anchored,
            unicode: parser.unicode,
            slots,
            groups: parser.groups,
            names: parser.names,
            sets: parser.sets,
        };
        for index in 0..regex.sets.len() {
            regex.sets[index].ascii = Ascii::of(|code| regex.in_set(index, code));
        }
        let start = |units: &[Unit]| {
            // One letter needs no search, and most patterns start so.
            if let [Unit::Char(expected)] = *units {
                return Ascii::of(|code| code == expected);
            }
            Ascii::of(|code| units.iter().any(|unit| regex.accepts(*unit, code)))
        };
        let starts = firsts.iter().map(|units| start(units)).collect();
        let first_ascii = first.as_deref().map(start).unwrap_or_default();
        regex.firsts = starts;
        regex.first_ascii = first_ascii;
        for at in 0..regex.program.len() {
            let settled = regex.settles(at);
            if let Inst::Run { sure, .. } = &mut regex.program[at] {
                *sure = settled;
            }
        }
        regex.lead = regex.leading_run();
        regex.first = first;
        Ok(regex)
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn flags(&self) -> &str {
        &self.flags
    }

    pub fn is_global(&self) -> bool {
        self.flags.contains('g')
    }

    pub fn is_sticky(&self) -> bool {
        self.flags.contains('y')
    }

    pub fn is_case_insensitive(&self) -> bool {
        self.flags.contains('i')
    }

    /// Group names with their capture numbers, in pattern order.
    pub fn names(&self) -> &[(String, usize)] {
        &self.names
    }

    /// First match at or after `from` (character offset).
    pub fn find(&self, text: &str, from: usize) -> Option<Match> {
        let chars: Vec<char> = units(text).collect();
        self.find_in(&chars[..], from)
    }

    /// Whether the greedy run at `at` never does better by giving back some of
    /// what it took: what follows cannot match any of it, or always matches.
    fn settles(&self, at: usize) -> bool {
        let Inst::Run {
            unit,
            greedy: true,
            back: run_back,
            ..
        } = self.program[at]
        else {
            return false;
        };
        let refuses = |code: u32| !self.accepts(unit, code);
        let mut next = at + 1;
        for _ in 0..16 {
            match self.program[next] {
                Inst::Save(_) => next += 1,
                Inst::Jump(target) => next = target,
                Inst::One(Unit::Char(code), back)
                | Inst::Run {
                    unit: Unit::Char(code),
                    min: 1..,
                    back,
                    ..
                } => return back == run_back && refuses(code),
                Inst::One(Unit::Fold(code), back) => {
                    return back == run_back && case_variants(code).into_iter().all(refuses);
                }
                Inst::Assert(Assert::End) => return !run_back,
                Inst::Assert(Assert::LineEnd) => {
                    return !run_back && [0x0a, 0x0d, 0x2028, 0x2029].into_iter().all(refuses);
                }
                Inst::Accept => return true,
                _ => return false,
            }
        }
        false
    }

    /// The run without end that starts every match. When a match that starts
    /// somewhere fails, so does one that starts further into the same run: it
    /// could go on only from places the first one tried.
    fn leading_run(&self) -> usize {
        let start = self
            .program
            .iter()
            .position(|inst| !matches!(inst, Inst::Save(_)));
        // What a group holds depends on where it started.
        let remembers = |inst: &Inst| matches!(inst, Inst::Backref(..));
        match start.map(|at| (at, &self.program[at])) {
            Some((
                at,
                Inst::Run {
                    max: u32::MAX,
                    greedy: true,
                    back: false,
                    ..
                },
            )) if !self.program.iter().any(remembers) => at,
            _ => UNSET,
        }
    }

    /// [`Regex::find_in`] over an ASCII text or its units.
    pub(crate) fn find_text(&self, text: &Text, units: &[char], from: usize) -> Option<Match> {
        match text.plain() {
            Some(plain) => self.find_in(plain, from),
            None => self.find_in(units, from),
        }
    }

    pub fn find_in<S: Subject>(&self, chars: S, from: usize) -> Option<Match> {
        let mut scratch = self.scratch.take();
        scratch.slots.clear();
        scratch.slots.resize(self.slots, UNSET);
        let mut vm = Vm {
            regex: self,
            chars,
            slots: scratch.slots,
            stack: scratch.stack,
            steps: MATCH_BUDGET + 64 * chars.size() as u64,
            lead_end: 0,
        };
        let found = self.search(&mut vm, from);
        vm.stack.clear();
        // What one long search needed is not kept for ever.
        vm.stack.shrink_to(1024);
        self.scratch.replace(Scratch {
            slots: vm.slots,
            stack: vm.stack,
        });
        found
    }

    fn search<S: Subject>(&self, vm: &mut Vm<S>, from: usize) -> Option<Match> {
        let chars = vm.chars;
        let once = self.anchored || self.is_sticky();
        let mut start = from;
        // A search never starts inside a pair.
        if self.unicode
            && !S::PLAIN
            && start > 0
            && let (Some(high), Some(low)) = (chars.unit(start - 1), chars.unit(start))
            && whole(high, low).is_some()
        {
            start += 1;
        }
        while start <= chars.size() {
            if !once && !self.prefix.is_empty() {
                start = chars.seek(&self.prefix, start)?;
            } else if !once && self.first.is_some() {
                // Past the ASCII characters that cannot start a match, each
                // of which is a whole step.
                while let Some(code) = chars.unit(start)
                    && code < 128
                    && !self.first_ascii.has(code)
                {
                    start += 1;
                }
            }
            let possible = match &self.first {
                Some(units) => vm.next_to(start, false).is_some_and(|(code, _)| {
                    if code < 128 {
                        return self.first_ascii.has(code);
                    }
                    units.iter().any(|unit| self.accepts(*unit, code))
                }),
                None => true,
            };
            vm.lead_end = start;
            if possible {
                if let Some(end) = vm.run(start) {
                    let groups = vm.slots[2..2 * (self.groups + 1)]
                        .chunks(2)
                        .map(|pair| {
                            (pair[0] != UNSET && pair[1] != UNSET).then(|| (pair[0], pair[1]))
                        })
                        .collect();
                    return Some(Match { start, end, groups });
                }
                if vm.steps == 0 {
                    return None;
                }
            }
            if once {
                return None;
            }
            let next = vm.next_to(start, false).map_or(start + 1, |(_, next)| next);
            start = next.max(vm.lead_end);
        }
        None
    }

    pub fn test(&self, text: &str) -> bool {
        self.find(text, 0).is_some()
    }

    pub fn find_all(&self, text: &str) -> Vec<Match> {
        let chars: Vec<char> = units(text).collect();
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(found) = self.find_in(&chars[..], at) {
            // An empty match must not be found again.
            at = found.end + usize::from(found.start == found.end);
            out.push(found);
        }
        out
    }

    fn accepts(&self, unit: Unit, code: u32) -> bool {
        match unit {
            Unit::Char(expected) => code == expected,
            Unit::Fold(expected) => same_letter(code, expected, self.unicode),
            Unit::Any => true,
            Unit::Dot => !is_line_end(code),
            Unit::Set(index) => {
                if code < 128 {
                    self.sets[index].ascii.has(code)
                } else {
                    self.in_set(index, code)
                }
            }
        }
    }

    fn in_set(&self, index: usize, code: u32) -> bool {
        let set = &self.sets[index];
        if set.closed {
            let mut variants = case_variants(code);
            variants.retain(|other| *other == code || same_letter(code, *other, self.unicode));
            return set.class.contains_any(&variants) != set.negated;
        }
        let inside = set.class.contains(code)
            || (set.fold
                && case_variants(code).into_iter().any(|other| {
                    other != code
                        && same_letter(code, other, self.unicode)
                        && set.class.contains(other)
                }));
        inside != set.negated
    }
}

impl Class {
    /// Whether one of `variants` is in each leaf the operations ask about.
    fn contains_any(&self, variants: &[u32]) -> bool {
        match self {
            Class::Union(parts) => parts.iter().any(|part| part.contains_any(variants)),
            Class::Not(inner) => !inner.contains_any(variants),
            Class::And(parts) => parts.iter().all(|part| part.contains_any(variants)),
            Class::Minus(parts) => {
                parts[0].contains_any(variants)
                    && !parts[1..].iter().any(|part| part.contains_any(variants))
            }
            leaf => variants.iter().any(|code| leaf.contains(*code)),
        }
    }

    fn contains(&self, code: u32) -> bool {
        match self {
            Class::Ranges(ranges) => ranges.iter().any(|&(a, b)| a <= code && code <= b),
            Class::Category(mask) => {
                let runs = data::CATEGORY_RUNS;
                let index = runs.partition_point(|run| run >> 5 <= code);
                mask & (1 << (runs[index - 1] & 31)) != 0
            }
            Class::Table(table) => {
                // Odd: between a first and its last code point.
                let index = table.partition_point(|bound| *bound <= code);
                index % 2 == 1 || (index > 0 && table[index - 1] == code)
            }
            Class::Core(test) => char::from_u32(code).is_some_and(test),
            Class::Union(parts) => parts.iter().any(|part| part.contains(code)),
            Class::Not(inner) => !inner.contains(code),
            Class::And(parts) => parts.iter().all(|part| part.contains(code)),
            Class::Minus(parts) => {
                parts[0].contains(code) && !parts[1..].iter().any(|part| part.contains(code))
            }
        }
    }
}

/// Letters with more case forms than one lower and one upper.
const ORBITS: &[&str] = &[
    "sSſ",
    "kK\u{212a}",
    "µμΜ",
    "åÅ\u{212b}",
    "ßẞ",
    "βΒϐ",
    "εΕϵ",
    "θΘϑϴ",
    "\u{345}ιΙ\u{1fbe}",
    "κΚϰ",
    "πΠϖ",
    "ρΡϱ",
    "σΣς",
    "φΦϕ",
    "ωΩ\u{2126}",
    "ṡṠẛ",
    "Ǆǅǆ",
    "Ǉǈǉ",
    "Ǌǋǌ",
    "Ǳǲǳ",
    "вВᲀ",
    "дДᲁ",
    "оОᲂ",
    "сСᲃ",
    "тТᲄᲅ",
    "ъЪᲆ",
    "ѣѢᲇ",
    "Ꙋꙋᲈ",
    // The dotless i folds to nothing else.
    "ı",
    "\u{390}\u{1fd3}",
    "\u{3b0}\u{1fe3}",
    "\u{fb05}\u{fb06}",
];

/// Every character that case folding may treat like `code`, itself included.
/// shortcut: built on `char` case mappings plus `ORBITS`, not CaseFolding.txt.
fn case_variants(code: u32) -> Vec<u32> {
    let Some(c) = char::from_u32(code) else {
        return vec![code];
    };
    // Of ASCII, only these two have partners further away.
    if c.is_ascii() && !matches!(c, 'k' | 'K' | 's' | 'S') {
        return match c.is_ascii_alphabetic() {
            true => vec![code, code ^ 32],
            false => vec![code],
        };
    }
    if let Some(orbit) = ORBITS.iter().find(|orbit| orbit.contains(c)) {
        return orbit.chars().map(u32::from).collect();
    }
    // Greek letters with iota: the title case is the only partner.
    match code {
        0x1f80..=0x1faf => return vec![code, code ^ 8],
        0x1fb3 | 0x1fbc => return vec![0x1fb3, 0x1fbc],
        0x1fc3 | 0x1fcc => return vec![0x1fc3, 0x1fcc],
        0x1ff3 | 0x1ffc => return vec![0x1ff3, 0x1ffc],
        _ => {}
    }
    let single = |mut mapped: core::char::ToLowercase| match (mapped.next(), mapped.next()) {
        (Some(one), None) => u32::from(one),
        _ => code,
    };
    let mut upper = c.to_uppercase();
    let upper = match (upper.next(), upper.next()) {
        (Some(one), None) => u32::from(one),
        _ => code,
    };
    vec![code, single(c.to_lowercase()), upper]
}

fn same_letter(a: u32, b: u32, unicode: bool) -> bool {
    if a < 128 && b < 128 {
        return a == b || a ^ b == 32 && matches!(a | 32, 0x61..=0x7a);
    }
    // ASCII has partners outside of it only with full folding.
    if !unicode && (a < 128 || b < 128) {
        return false;
    }
    // Only full Unicode folding links these to another letter.
    let unicode_only = |c| {
        matches!(
            c,
            0x17f | 0x212a | 0x212b | 0x2126 | 0x1e9e | 0x3f4 | 0x1fd3 | 0x1fe3 | 0xfb05
        ) || matches!(
            c,
            0x1f80..=0x1faf | 0x1fb3 | 0x1fbc | 0x1fc3 | 0x1fcc | 0x1ff3 | 0x1ffc
        )
    };
    a == b || ((unicode || !(unicode_only(a) || unicode_only(b))) && case_variants(a).contains(&b))
}

/// `source` as it can stand between two slashes.
fn escaped(source: &str) -> String {
    if source.is_empty() {
        return String::from("(?:)");
    }
    let mut out = String::with_capacity(source.len());
    let (mut in_class, mut quoted) = (false, false);
    for c in source.chars() {
        let line_end = match c {
            '\n' => "n",
            '\r' => "r",
            '\u{2028}' => "u2028",
            '\u{2029}' => "u2029",
            _ => "",
        };
        if !quoted && (!line_end.is_empty() || (c == '/' && !in_class)) {
            out.push('\\');
        }
        match line_end {
            "" => out.push(c),
            name => out.push_str(name),
        }
        if !quoted {
            match c {
                '[' => in_class = true,
                ']' => in_class = false,
                _ => {}
            }
        }
        quoted = c == '\\' && !quoted;
    }
    out
}

fn is_line_end(code: u32) -> bool {
    matches!(code, 0x0a | 0x0d | 0x2028 | 0x2029)
}

fn digit_ranges() -> Vec<(u32, u32)> {
    vec![(0x30, 0x39)]
}

fn word_ranges(wide: bool) -> Vec<(u32, u32)> {
    let mut ranges = vec![(0x30, 0x39), (0x41, 0x5a), (0x5f, 0x5f), (0x61, 0x7a)];
    if wide {
        ranges.extend([(0x17f, 0x17f), (0x212a, 0x212a)]);
    }
    ranges
}

/// WhiteSpace and LineTerminator, which is what `\s` means.
fn space_ranges() -> Vec<(u32, u32)> {
    vec![
        (0x09, 0x0d),
        (0x20, 0x20),
        (0xa0, 0xa0),
        (0x1680, 0x1680),
        (0x2000, 0x200a),
        (0x2028, 0x2029),
        (0x202f, 0x202f),
        (0x205f, 0x205f),
        (0x3000, 0x3000),
        (0xfeff, 0xfeff),
    ]
}

const CATEGORIES: &str = "LuLlLtLmLoMnMcMeNdNlNoPcPdPsPePiPfPoSmScSkSoZsZlZpCcCfCsCoCn";
const LONG_CATEGORIES: &[(&str, &str)] = &[
    ("Letter", "L"),
    ("Cased_Letter", "LC"),
    ("Uppercase_Letter", "Lu"),
    ("Lowercase_Letter", "Ll"),
    ("Titlecase_Letter", "Lt"),
    ("Modifier_Letter", "Lm"),
    ("Other_Letter", "Lo"),
    ("Mark", "M"),
    ("Combining_Mark", "M"),
    ("Nonspacing_Mark", "Mn"),
    ("Spacing_Mark", "Mc"),
    ("Enclosing_Mark", "Me"),
    ("Number", "N"),
    ("Decimal_Number", "Nd"),
    ("digit", "Nd"),
    ("Letter_Number", "Nl"),
    ("Other_Number", "No"),
    ("Punctuation", "P"),
    ("punct", "P"),
    ("Connector_Punctuation", "Pc"),
    ("Dash_Punctuation", "Pd"),
    ("Open_Punctuation", "Ps"),
    ("Close_Punctuation", "Pe"),
    ("Initial_Punctuation", "Pi"),
    ("Final_Punctuation", "Pf"),
    ("Other_Punctuation", "Po"),
    ("Symbol", "S"),
    ("Math_Symbol", "Sm"),
    ("Currency_Symbol", "Sc"),
    ("Modifier_Symbol", "Sk"),
    ("Other_Symbol", "So"),
    ("Separator", "Z"),
    ("Space_Separator", "Zs"),
    ("Line_Separator", "Zl"),
    ("Paragraph_Separator", "Zp"),
    ("Other", "C"),
    ("Control", "Cc"),
    ("cntrl", "Cc"),
    ("Format", "Cf"),
    ("Surrogate", "Cs"),
    ("Private_Use", "Co"),
    ("Unassigned", "Cn"),
];

fn category(name: &str) -> Option<Class> {
    let short = LONG_CATEGORIES
        .iter()
        .find(|(long, _)| *long == name)
        .map_or(name, |(_, short)| short);
    let mut mask = 0u32;
    for index in 0..CATEGORIES.len() / 2 {
        let code = &CATEGORIES[2 * index..2 * index + 2];
        let cased = short == "LC" && matches!(code, "Lu" | "Ll" | "Lt");
        if code == short || (short.len() == 1 && code.starts_with(short)) || cased {
            mask |= 1 << index;
        }
    }
    (mask != 0).then_some(Class::Category(mask))
}

fn script(name: &str, extensions: bool) -> Option<Class> {
    let (_, _, own, extended) = data::SCRIPTS
        .iter()
        .find(|(long, short, ..)| *long == name || *short == name)
        // The second names two scripts still answer to.
        .or_else(|| match name {
            "Qaac" => data::SCRIPTS.iter().find(|script| script.0 == "Coptic"),
            "Qaai" => data::SCRIPTS.iter().find(|script| script.0 == "Inherited"),
            _ => None,
        })?;
    Some(Class::Table(if extensions && !extended.is_empty() {
        extended
    } else {
        own
    }))
}

/// The library may know a newer Unicode than the tables: nothing they leave
/// unassigned has a property.
fn assigned(test: fn(char) -> bool) -> Option<Class> {
    Some(Class::And(vec![
        Class::Core(test),
        Class::Not(Box::new(category("Cn")?)),
    ]))
}

/// The class named inside `\p{…}`.
fn property(text: &str) -> Option<Class> {
    if let Some((key, value)) = text.split_once('=') {
        return match key {
            "General_Category" | "gc" => category(value),
            "Script" | "sc" => script(value, false),
            "Script_Extensions" | "scx" => script(value, true),
            _ => None,
        };
    }
    Some(match text {
        "Alphabetic" | "Alpha" => assigned(char::is_alphabetic)?,
        "Lowercase" | "Lower" => assigned(char::is_lowercase)?,
        "Uppercase" | "Upper" => assigned(char::is_uppercase)?,
        "White_Space" | "space" => Class::Core(char::is_whitespace),
        "ASCII" => Class::Ranges(vec![(0, 0x7f)]),
        "Any" => Class::Ranges(vec![(0, 0x10ffff)]),
        "Assigned" => Class::Not(Box::new(category("Cn")?)),
        _ => {
            let found = data::PROPERTIES
                .iter()
                .find(|(long, short, _)| *long == text || *short == text);
            return match found {
                Some((_, _, ranges)) => Some(Class::Table(ranges)),
                None => category(text),
            };
        }
    })
}

type Parsed<T> = Result<T, &'static str>;
/// A node and the group names it defines.
type Named = (Node, Vec<String>);

/// One member of a class: a single character or a whole set such as `\d`.
enum Member {
    Char(u32),
    Class(Class),
}

impl Member {
    fn into_class(self) -> Class {
        match self {
            Member::Char(c) => Class::Ranges(vec![(c, c)]),
            Member::Class(class) => class,
        }
    }
}

/// An operand of a `v` class: its characters and its longer strings.
struct Operand {
    class: Class,
    strings: Vec<Vec<u32>>,
    single: Option<u32>,
}

struct Parser {
    chars: Vec<u32>,
    at: usize,
    unicode: bool,
    sets_mode: bool,
    fold: bool,
    multiline: bool,
    dot_all: bool,
    total_groups: usize,
    has_names: bool,
    groups: usize,
    names: Vec<(String, usize)>,
    sets: Vec<Set>,
    depth: usize,
    floor: usize,
}

impl Parser {
    /// The walks that emit and drop the groups take less stack than reading them.
    fn too_deep(&self) -> bool {
        !crate::chain_fits(self.depth, self.floor)
    }

    fn peek_at(&self, ahead: usize) -> Option<char> {
        let code = *self.chars.get(self.at + ahead)?;
        Some(from_code(code))
    }

    fn peek(&self) -> Option<char> {
        self.peek_at(0)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += 1;
        Some(c)
    }

    fn eat(&mut self, text: &str) -> bool {
        let found = text
            .chars()
            .enumerate()
            .all(|(i, c)| self.peek_at(i) == Some(c));
        if found {
            self.at += text.len();
        }
        found
    }

    /// Counts the groups first: whether `\2` or `\k` is a reference depends on
    /// groups that may come later.
    fn prescan(&mut self) {
        let mut in_class = false;
        while let Some(c) = self.bump() {
            match c {
                '\\' => self.at += 1,
                '[' => in_class = true,
                ']' => in_class = false,
                '(' if !in_class => {
                    if self.peek() != Some('?') {
                        self.total_groups += 1;
                    } else if self.peek_at(1) == Some('<')
                        && !matches!(self.peek_at(2), Some('=' | '!'))
                    {
                        self.total_groups += 1;
                        self.has_names = true;
                    }
                }
                _ => {}
            }
        }
        self.at = 0;
    }

    fn disjunction(&mut self) -> Parsed<Named> {
        self.depth += 1;
        if self.too_deep() {
            return Err("Regular expression too large");
        }
        let mut branches = Vec::new();
        let mut names = Vec::new();
        loop {
            let (branch, found) = self.alternative()?;
            branches.push(branch);
            names.extend(found);
            if !self.eat("|") {
                break;
            }
        }
        self.depth -= 1;
        let node = match branches.len() {
            1 => branches.pop().unwrap_or(Node::Empty),
            _ => Node::Alt(branches),
        };
        Ok((node, names))
    }

    fn alternative(&mut self) -> Parsed<Named> {
        let mut items = Vec::new();
        let mut names: Vec<String> = Vec::new();
        while !matches!(self.peek(), None | Some('|' | ')')) {
            let before = self.groups + 1;
            let (atom, found, repeatable) = self.term()?;
            if found.iter().any(|name| names.contains(name)) {
                return Err("Duplicate capture group name");
            }
            names.extend(found);
            let node = match self.quantifier()? {
                None => atom,
                Some(_) if !repeatable => {
                    // Only lookarounds are groups that cannot be repeated.
                    return Err(match atom {
                        Node::Look { .. } => "Invalid quantifier",
                        _ => "Nothing to repeat",
                    });
                }
                Some((min, max, greedy)) => Node::Repeat {
                    node: Box::new(atom),
                    min,
                    max,
                    greedy,
                    groups: before..self.groups + 1,
                },
            };
            items.push(node);
        }
        let node = match items.len() {
            0 => Node::Empty,
            1 => items.pop().unwrap_or(Node::Empty),
            _ => Node::Concat(items),
        };
        Ok((node, names))
    }

    fn number(&mut self) -> Option<u32> {
        let mut value = None;
        while let Some(digit) = self.peek().and_then(|c| c.to_digit(10)) {
            self.at += 1;
            value = Some(
                value
                    .unwrap_or(0u32)
                    .saturating_mul(10)
                    .saturating_add(digit),
            );
        }
        value
    }

    /// `{n}`, `{n,}` or `{n,m}`; consumes nothing if it is none of them.
    fn braces(&mut self) -> Option<(u32, u32)> {
        let saved = self.at;
        if self.eat("{")
            && let Some(min) = self.number()
        {
            let max = match self.eat(",") {
                true => self.number().unwrap_or(u32::MAX),
                false => min,
            };
            if self.eat("}") {
                return Some((min, max));
            }
        }
        self.at = saved;
        None
    }

    fn quantifier(&mut self) -> Parsed<Option<(u32, u32, bool)>> {
        let (min, max) = if self.eat("*") {
            (0, u32::MAX)
        } else if self.eat("+") {
            (1, u32::MAX)
        } else if self.eat("?") {
            (0, 1)
        } else if let Some(bounds) = self.braces() {
            bounds
        } else if self.unicode && self.peek() == Some('{') {
            return Err("Incomplete quantifier");
        } else {
            return Ok(None);
        };
        if min > max {
            return Err("numbers out of order in {} quantifier");
        }
        Ok(Some((min, max, !self.eat("?"))))
    }

    fn literal(&self, code: u32) -> Node {
        Node::Unit(if self.fold {
            Unit::Fold(code)
        } else {
            Unit::Char(code)
        })
    }

    fn set(&mut self, class: Class, negated: bool) -> Node {
        self.sets.push(Set {
            class,
            negated,
            fold: self.fold,
            closed: self.fold && self.sets_mode,
            ascii: Ascii::default(),
        });
        Node::Unit(Unit::Set(self.sets.len() - 1))
    }

    /// One atom or assertion, and whether a quantifier may follow it.
    fn term(&mut self) -> Parsed<(Node, Vec<String>, bool)> {
        let start = self.at;
        let c = self.bump().ok_or("Unexpected end")?;
        let atom = |node| Ok((node, Vec::new(), true));
        let assertion = |assert| Ok((Node::Assert(assert), Vec::new(), false));
        match c {
            '^' if self.multiline => assertion(Assert::LineStart),
            '^' => assertion(Assert::Start),
            '$' if self.multiline => assertion(Assert::LineEnd),
            '$' => assertion(Assert::End),
            '.' if self.dot_all => atom(Node::Unit(Unit::Any)),
            '.' => atom(Node::Unit(Unit::Dot)),
            '(' => self.group(),
            '[' if self.sets_mode => atom(self.set_class()?),
            '[' => atom(self.class()?),
            '\\' if self.sets_mode && self.peek() == Some('p') => {
                self.at = start;
                if let Some(operand) = self.string_property() {
                    return atom(self.string_set(operand, false));
                }
                self.at = start + 1;
                let class = self.class_escape()?.ok_or("Invalid escape")?;
                atom(self.set(class, false))
            }
            '*' | '+' | '?' => Err("Nothing to repeat"),
            '{' | '}' | ']' if self.unicode => Err("Lone quantifier brackets"),
            '{' => {
                self.at = start;
                if self.braces().is_some() {
                    return Err("Nothing to repeat");
                }
                self.at = start + 1;
                atom(self.literal(u32::from('{')))
            }
            '\\' => {
                let wide = self.unicode && self.fold;
                match self.peek() {
                    Some(b @ ('b' | 'B')) => {
                        self.at += 1;
                        assertion(Assert::Boundary(b == 'b', wide))
                    }
                    Some('1'..='9') => {
                        let saved = self.at;
                        let index = self.number().unwrap_or(0) as usize;
                        if index <= self.total_groups {
                            return atom(Node::Backref(index, self.fold));
                        }
                        if self.unicode {
                            return Err("Invalid escape");
                        }
                        self.at = saved;
                        let code = self.character_escape(false)?;
                        atom(self.literal(code))
                    }
                    Some('k') if self.unicode || self.has_names => {
                        self.at += 1;
                        if !self.eat("<") {
                            return Err("Invalid named reference");
                        }
                        let name = self.group_name()?;
                        atom(Node::NamedRef(name, self.fold))
                    }
                    _ => match self.class_escape()? {
                        Some(class) => atom(self.set(class, false)),
                        None => {
                            let code = self.character_escape(false)?;
                            atom(self.literal(code))
                        }
                    },
                }
            }
            other => atom(self.literal(code_of(other))),
        }
    }

    /// The rest of a group, after `(`.
    fn group(&mut self) -> Parsed<(Node, Vec<String>, bool)> {
        let mut capture = None;
        let mut look = None;
        let mut name = None;
        let outer = (self.fold, self.multiline, self.dot_all);
        if !self.eat("?") {
            self.groups += 1;
            capture = Some(self.groups);
        } else if self.eat("=") {
            look = Some((false, false));
        } else if self.eat("!") {
            look = Some((false, true));
        } else if self.eat("<=") {
            look = Some((true, false));
        } else if self.eat("<!") {
            look = Some((true, true));
        } else if self.eat("<") {
            let found = self.group_name()?;
            self.groups += 1;
            capture = Some(self.groups);
            self.names.push((found.clone(), self.groups));
            name = Some(found);
        } else if !self.eat(":") {
            self.modifiers()?;
        }
        let (inner, mut names) = self.disjunction()?;
        if !self.eat(")") {
            return Err("Unterminated group");
        }
        (self.fold, self.multiline, self.dot_all) = outer;
        if let Some(name) = name {
            if names.contains(&name) {
                return Err("Duplicate capture group name");
            }
            names.push(name);
        }
        let node = match (capture, look) {
            (Some(index), _) => Node::Group(index, Box::new(inner)),
            (None, Some((behind, negate))) => Node::Look {
                behind,
                negate,
                node: Box::new(inner),
            },
            (None, None) => inner,
        };
        // Annex B lets a lookahead be repeated.
        let repeatable = look.is_none_or(|(behind, _)| !behind && !self.unicode);
        Ok((node, names, repeatable))
    }

    /// `ims-ims:` after `(?`.
    fn modifiers(&mut self) -> Parsed<()> {
        let mut enable = true;
        let mut seen = String::new();
        loop {
            match self.bump() {
                Some(':') if !enable && seen.is_empty() => return Err("Invalid flag group"),
                Some(':') => return Ok(()),
                Some('-') if enable => enable = false,
                Some(flag @ ('i' | 'm' | 's')) if !seen.contains(flag) => {
                    seen.push(flag);
                    match flag {
                        'i' => self.fold = enable,
                        'm' => self.multiline = enable,
                        _ => self.dot_all = enable,
                    }
                }
                Some('i' | 'm' | 's') => return Err("Repeated flag in flag group"),
                _ => return Err("Invalid group"),
            }
        }
    }

    /// An identifier up to `>`.
    fn group_name(&mut self) -> Parsed<String> {
        const BAD: &str = "Invalid capture group name";
        let mut name = String::new();
        loop {
            let mut c = self.bump().ok_or(BAD)?;
            if c == '>' && !name.is_empty() {
                return Ok(name);
            }
            if c == '\\' {
                if !self.eat("u") {
                    return Err(BAD);
                }
                c = self
                    .unicode_escape(true)
                    .and_then(char::from_u32)
                    .ok_or(BAD)?;
            }
            // shortcut: `char` classes instead of ID_Start and ID_Continue.
            let valid = c == '$'
                || c == '_'
                || c.is_alphabetic()
                || (!name.is_empty()
                    && (c.is_alphanumeric() || matches!(c, '\u{200c}' | '\u{200d}')));
            if !valid {
                return Err(BAD);
            }
            name.push(c);
        }
    }

    fn hex(&mut self, length: usize) -> Option<u32> {
        let mut value = 0;
        for i in 0..length {
            value = value * 16 + self.peek_at(i)?.to_digit(16)?;
        }
        self.at += length;
        Some(value)
    }

    /// What follows `\u`; `None` (nothing consumed) if it is malformed.
    fn unicode_escape(&mut self, unicode: bool) -> Option<u32> {
        let saved = self.at;
        if unicode && self.eat("{") {
            let mut value = 0u32;
            let mut digits = 0;
            while let Some(digit) = self.peek().and_then(|c| c.to_digit(16)) {
                self.at += 1;
                digits += 1;
                value = value.saturating_mul(16).saturating_add(digit);
            }
            if digits > 0 && value <= 0x10ffff && self.eat("}") {
                return Some(value);
            }
            self.at = saved;
            return None;
        }
        let high = self.hex(4)?;
        let after = self.at;
        if unicode && (0xd800..0xdc00).contains(&high) && self.eat("\\u") {
            match self.hex(4) {
                Some(low @ 0xdc00..0xe000) => {
                    return Some(0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00));
                }
                _ => self.at = after,
            }
        }
        Some(high)
    }

    /// `\d \D \w \W \s \S \p \P`, after the backslash.
    fn class_escape(&mut self) -> Parsed<Option<Class>> {
        let Some(c) = self.peek() else {
            return Ok(None);
        };
        let class = match c.to_ascii_lowercase() {
            'd' => Class::Ranges(digit_ranges()),
            's' => Class::Ranges(space_ranges()),
            'w' => Class::Ranges(word_ranges(self.unicode && self.fold)),
            'p' if self.unicode => {
                self.at += 1;
                if !self.eat("{") {
                    return Err("Invalid property name");
                }
                let mut name = String::new();
                loop {
                    match self.bump() {
                        Some('}') => break,
                        Some(c) => name.push(c),
                        None => return Err("Invalid property name"),
                    }
                }
                self.at -= 1;
                property(&name).ok_or("Invalid property name")?
            }
            _ => return Ok(None),
        };
        self.at += 1;
        Ok(Some(if c.is_ascii_uppercase() {
            Class::Not(Box::new(class))
        } else {
            class
        }))
    }

    /// The character an escape stands for, after the backslash.
    fn character_escape(&mut self, in_class: bool) -> Parsed<u32> {
        let c = self.bump().ok_or("\\ at end of pattern")?;
        Ok(match c {
            't' => 9,
            'n' => 10,
            'v' => 11,
            'f' => 12,
            'r' => 13,
            'b' if in_class => 8,
            '-' if in_class => u32::from('-'),
            'c' => match self.peek() {
                Some(l)
                    if l.is_ascii_alphabetic()
                        || (in_class && !self.unicode && (l.is_ascii_digit() || l == '_')) =>
                {
                    self.at += 1;
                    u32::from(l) % 32
                }
                _ if self.unicode => return Err("Invalid Unicode escape"),
                // A lone `\c` is a backslash followed by `c`.
                _ => {
                    self.at -= 1;
                    u32::from('\\')
                }
            },
            '0' if !self.peek().is_some_and(|d| d.is_ascii_digit()) => 0,
            '0' if self.unicode => return Err("Invalid decimal escape"),
            '0'..='7' if !self.unicode => {
                let mut value = c.to_digit(8).unwrap_or(0);
                while let Some(digit) = self.peek().and_then(|d| d.to_digit(8))
                    && value * 8 + digit <= 0o377
                {
                    self.at += 1;
                    value = value * 8 + digit;
                }
                value
            }
            'x' => match self.hex(2) {
                Some(value) => value,
                None if self.unicode => return Err("Invalid escape"),
                None => u32::from('x'),
            },
            'u' => match self.unicode_escape(self.unicode) {
                Some(value) => value,
                None if self.unicode => return Err("Invalid Unicode escape"),
                None => u32::from('u'),
            },
            other if self.unicode && !"^$\\.*+?()[]{}|/".contains(other) => {
                return Err("Invalid escape");
            }
            'k' if self.has_names => return Err("Invalid escape"),
            other => code_of(other),
        })
    }

    fn member(&mut self) -> Parsed<Member> {
        match self.bump().ok_or("Unterminated character class")? {
            '\\' => match self.class_escape()? {
                Some(class) => Ok(Member::Class(class)),
                None => Ok(Member::Char(self.character_escape(true)?)),
            },
            other => Ok(Member::Char(code_of(other))),
        }
    }

    /// The rest of a class, after `[`, without the `v` flag.
    fn class(&mut self) -> Parsed<Node> {
        let negated = self.eat("^");
        let mut ranges = Vec::new();
        let mut parts = Vec::new();
        while !self.eat("]") {
            let first = self.member()?;
            if self.peek() == Some('-') && !matches!(self.peek_at(1), None | Some(']')) {
                self.at += 1;
                match (first, self.member()?) {
                    (Member::Char(a), Member::Char(b)) if a <= b => ranges.push((a, b)),
                    (Member::Char(_), Member::Char(_)) => {
                        return Err("Range out of order in character class");
                    }
                    _ if self.unicode => return Err("Invalid character class"),
                    (a, b) => parts.extend([
                        a.into_class(),
                        Member::Char(u32::from('-')).into_class(),
                        b.into_class(),
                    ]),
                }
            } else {
                match first {
                    Member::Char(c) => ranges.push((c, c)),
                    Member::Class(class) => parts.push(class),
                }
            }
        }
        let class = if parts.is_empty() {
            Class::Ranges(ranges)
        } else {
            parts.push(Class::Ranges(ranges));
            Class::Union(parts)
        };
        Ok(self.set(class, negated))
    }

    /// A class with the `v` flag, after `[`. Strings become alternatives.
    fn set_class(&mut self) -> Parsed<Node> {
        let negated = self.peek() == Some('^');
        let operand = self.nested_class()?;
        Ok(self.string_set(operand, negated))
    }

    /// A class that may also hold strings, which are tried before its
    /// characters.
    fn string_set(&mut self, operand: Operand, negated: bool) -> Node {
        let Operand {
            class, mut strings, ..
        } = operand;
        let set = self.set(class, false);
        if negated || strings.is_empty() {
            return set;
        }
        // Longest first; the empty string comes after the single characters.
        strings.sort_by_key(|s| core::cmp::Reverse(s.len()));
        let mut branches = Vec::new();
        let mut empty = false;
        for string in strings {
            if string.is_empty() {
                empty = true;
            } else {
                let items = string.iter().map(|&c| self.literal(c)).collect();
                branches.push(Node::Concat(items));
            }
        }
        branches.push(set);
        if empty {
            branches.push(Node::Empty);
        }
        Node::Alt(branches)
    }

    /// `\p{…}` naming a property of strings, which only `v` has.
    fn string_property(&mut self) -> Option<Operand> {
        let all = self.eat("\\p{RGI_Emoji}");
        let mut singles = Vec::new();
        let mut strings = Vec::new();
        for (name, bounds, sequences) in data::STRING_PROPERTIES {
            if all || self.eat(&alloc::format!("\\p{{{name}}}")) {
                singles.extend(bounds.chunks(2).map(|pair| (pair[0], pair[1])));
                strings.extend(
                    sequences
                        .split_whitespace()
                        .map(|sequence| sequence.chars().map(u32::from).collect()),
                );
                if !all {
                    break;
                }
            }
        }
        (!singles.is_empty() || !strings.is_empty()).then_some(Operand {
            class: Class::Ranges(singles),
            strings,
            single: None,
        })
    }

    fn nested_class(&mut self) -> Parsed<Operand> {
        self.depth += 1;
        if self.too_deep() {
            return Err("Regular expression too large");
        }
        const MIXED: &str = "Invalid set operation in character class";
        let negated = self.eat("^");
        let mut parts = Vec::new();
        let mut strings: Vec<Vec<u32>> = Vec::new();
        let mut operator = None;
        let mut first = true;
        let mut ranged = false;
        while !self.eat("]") {
            let next = if self.eat("&&") {
                Some('&')
            } else if self.eat("--") {
                Some('-')
            } else {
                None
            };
            if next == Some('&') && self.peek() == Some('&') {
                return Err("Invalid character in character class");
            }
            match (operator, next) {
                // The first operator fixes the kind of the whole class.
                (None, Some(op)) if parts.len() == 1 && !ranged => operator = Some(op),
                (Some(a), Some(b)) if a == b => {}
                (None, None) => {}
                _ => return Err(MIXED),
            }
            let mut operand = self.operand()?;
            if operator.is_none()
                && let Some(a) = operand.single
                && self.peek() == Some('-')
                && self.peek_at(1) != Some('-')
            {
                self.at += 1;
                let b = self.operand()?.single.ok_or("Invalid character class")?;
                if a > b {
                    return Err("Range out of order in character class");
                }
                operand.class = Class::Ranges(vec![(a, b)]);
                ranged = true;
            }
            match operator {
                _ if first => strings = operand.strings,
                Some('&') => strings.retain(|s| operand.strings.contains(s)),
                Some(_) => strings.retain(|s| !operand.strings.contains(s)),
                None => strings.extend(operand.strings),
            }
            first = false;
            parts.push(operand.class);
        }
        self.depth -= 1;
        let mut class = match operator {
            Some('&') => Class::And(parts),
            Some(_) => Class::Minus(parts),
            None => Class::Union(parts),
        };
        if negated {
            if !strings.is_empty() {
                return Err("Negated character class may contain strings");
            }
            class = Class::Not(Box::new(class));
        }
        Ok(Operand {
            class,
            strings,
            single: None,
        })
    }

    fn operand(&mut self) -> Parsed<Operand> {
        const BAD: &str = "Invalid character in character class";
        let simple = |member: Member| Operand {
            single: match member {
                Member::Char(c) => Some(c),
                Member::Class(_) => None,
            },
            class: member.into_class(),
            strings: Vec::new(),
        };
        if self.eat("[") {
            return self.nested_class();
        }
        if let Some(operand) = self.string_property() {
            return Ok(operand);
        }
        if self.eat("\\q{") {
            let mut strings = Vec::new();
            let mut singles = Vec::new();
            let mut string = Vec::new();
            loop {
                let c = self.bump().ok_or("Unterminated character class")?;
                if c == '}' || c == '|' {
                    match string.as_slice() {
                        &[one] => singles.push((one, one)),
                        _ => strings.push(string.clone()),
                    }
                    string.clear();
                    if c == '}' {
                        break;
                    }
                } else if c == '\\' {
                    string.push(self.set_escape()?);
                } else {
                    string.push(code_of(c));
                }
            }
            return Ok(Operand {
                class: Class::Ranges(singles),
                strings,
                single: None,
            });
        }
        let c = self.peek().ok_or("Unterminated character class")?;
        if c == '\\' {
            self.at += 1;
            return Ok(simple(match self.class_escape()? {
                Some(class) => Member::Class(class),
                None => Member::Char(self.set_escape()?),
            }));
        }
        if "(){}/-|".contains(c)
            || ("&!#$%*+,.:;<=>?@^`~".contains(c) && self.peek_at(1) == Some(c))
        {
            return Err(BAD);
        }
        self.at += 1;
        Ok(simple(Member::Char(code_of(c))))
    }

    /// An escaped character in a `v` class, which may also escape punctuators.
    fn set_escape(&mut self) -> Parsed<u32> {
        match self.peek() {
            Some(c) if "&-!#%,:;<=>@`~".contains(c) => {
                self.at += 1;
                Ok(u32::from(c))
            }
            _ => self.character_escape(true),
        }
    }
}

struct Compiler<'a> {
    program: Vec<Inst>,
    names: &'a [(String, usize)],
    slots: usize,
    firsts: Vec<Vec<Unit>>,
}

impl Compiler<'_> {
    /// Keeps what a match of `node` starts with, if that is known; its place.
    fn first(&mut self, node: &Node, back: bool) -> Option<usize> {
        // An easy way out for the patterns that nest without end.
        let units = (!back).then(|| first_units(node)).flatten()?;
        (units.len() <= 64).then(|| {
            self.firsts.push(units);
            self.firsts.len() - 1
        })
    }

    /// Appends the code for `node`; `back` runs it right to left (lookbehind).
    fn emit(&mut self, node: &Node, back: bool) -> Parsed<()> {
        let at = self.program.len();
        match node {
            Node::Empty => {}
            Node::Unit(unit) => self.program.push(Inst::One(*unit, back)),
            Node::Assert(assert) => self.program.push(Inst::Assert(*assert)),
            Node::Group(index, inner) => {
                let (open, close) = (2 * index, 2 * index + 1);
                self.program
                    .push(Inst::Save(if back { close } else { open }));
                self.emit(inner, back)?;
                self.program
                    .push(Inst::Save(if back { open } else { close }));
            }
            Node::Concat(items) => {
                for i in 0..items.len() {
                    let item = &items[if back { items.len() - 1 - i } else { i }];
                    self.emit(item, back)?;
                }
            }
            Node::Alt(branches) => {
                let mut jumps = Vec::new();
                for (i, branch) in branches.iter().enumerate() {
                    let split = self.program.len();
                    let last = i + 1 == branches.len();
                    let first = if last { None } else { self.first(branch, back) };
                    if !last {
                        self.program.push(Inst::Split(0));
                    }
                    self.emit(branch, back)?;
                    if !last {
                        jumps.push(self.program.len());
                        self.program.push(Inst::Jump(0));
                        let other = self.program.len();
                        self.program[split] = match first {
                            Some(first) => Inst::Branch(other, first),
                            None => Inst::Split(other),
                        };
                    }
                }
                for jump in jumps {
                    self.program[jump] = Inst::Jump(self.program.len());
                }
            }
            Node::Look {
                behind,
                negate,
                node,
            } => {
                self.program.push(Inst::Jump(0));
                self.emit(node, *behind)?;
                self.program.push(Inst::LookEnd);
                self.program[at] = Inst::Look {
                    negate: *negate,
                    next: self.program.len(),
                };
            }
            Node::Repeat {
                node,
                min,
                max,
                greedy,
                groups,
            } => {
                let (min, max, greedy) = (*min, *max, *greedy);
                if let Node::Unit(unit) = **node {
                    self.program.push(Inst::Run {
                        unit,
                        min,
                        max,
                        greedy,
                        back,
                        sure: false,
                    });
                    return Ok(());
                }
                let first = self.first(node, back).unwrap_or(UNSET);
                let counter = self.slots;
                self.slots += 2;
                self.program.push(Inst::Set(counter, 0));
                let head = self.program.len();
                self.program.push(Inst::Jump(0));
                self.program.push(Inst::Mark(counter + 1));
                if !groups.is_empty() {
                    self.program
                        .push(Inst::Clear(2 * groups.start..2 * groups.end));
                }
                self.emit(node, back)?;
                self.program.push(Inst::Again { counter, min, head });
                self.program[head] = Inst::Loop {
                    counter,
                    min,
                    max,
                    greedy,
                    exit: self.program.len(),
                    first,
                };
            }
            Node::Backref(index, fold) => {
                self.program.push(Inst::Backref(vec![*index], *fold, back));
            }
            Node::NamedRef(name, fold) => {
                let indexes: Vec<usize> = self
                    .names
                    .iter()
                    .filter(|(other, _)| other == name)
                    .map(|(_, index)| *index)
                    .collect();
                if indexes.is_empty() {
                    return Err("Invalid named capture referenced");
                }
                self.program.push(Inst::Backref(indexes, *fold, back));
            }
        }
        Ok(())
    }
}

/// The units one of which must start a match; `None` if that is not known.
fn first_units(node: &Node) -> Option<Vec<Unit>> {
    match node {
        Node::Unit(unit) => Some(vec![*unit]),
        Node::Group(_, inner) => first_units(inner),
        Node::Repeat { node, min, .. } if *min > 0 => first_units(node),
        Node::Concat(items) => items
            .iter()
            .find(|item| !matches!(item, Node::Empty | Node::Assert(_) | Node::Look { .. }))
            .and_then(first_units),
        Node::Alt(branches) => {
            let mut units = Vec::new();
            for branch in branches {
                units.extend(first_units(branch)?);
            }
            Some(units)
        }
        _ => None,
    }
}

/// Adds the ASCII letters a match of `node` starts with; false where what comes
/// after them is not known to follow.
fn literal_prefix(node: &Node, prefix: &mut Vec<u8>) -> bool {
    match node {
        Node::Empty => true,
        // These look around the place and take nothing.
        Node::Assert(_) | Node::Look { .. } => prefix.is_empty(),
        Node::Unit(Unit::Char(code @ 0..128)) => {
            prefix.push(*code as u8);
            true
        }
        Node::Group(_, inner) => literal_prefix(inner, prefix),
        Node::Concat(items) => items.iter().all(|item| literal_prefix(item, prefix)),
        Node::Repeat { node, min: 1.., .. } => {
            literal_prefix(node, prefix);
            false
        }
        _ => false,
    }
}

/// The character two units make.
fn whole(high: u32, low: u32) -> Option<char> {
    pair(char::from_u32(high)?, char::from_u32(low)?)
}

#[derive(Clone, Debug)]
enum Frame {
    /// Resume at `pc`.
    Retry { pc: usize, pos: usize },
    /// Restore a slot.
    Undo { slot: usize, value: usize },
    /// Give back one character of a greedy run, down to `limit`.
    Shorter {
        pc: usize,
        pos: usize,
        limit: usize,
        back: bool,
    },
    /// Take one more character in the lazy run at `pc`.
    Longer { pc: usize, pos: usize, count: u32 },
    Look {
        negate: bool,
        next: usize,
        pos: usize,
    },
}

struct Vm<'a, S> {
    regex: &'a Regex,
    chars: S,
    slots: Vec<usize>,
    stack: Vec<Frame>,
    steps: u64,
    /// Where the leading run got to.
    lead_end: usize,
}

impl<S: Subject> Vm<'_, S> {
    /// Whether the character after `pos` is one of `firsts` at `first`.
    #[inline(always)]
    fn may_start(&self, first: usize, pos: usize) -> bool {
        match self.chars.unit(pos) {
            // The others are for the units themselves to look at.
            Some(code) => code >= 128 || self.regex.firsts[first].has(code),
            None => false,
        }
    }

    /// How far `unit` goes from `pos`, up to `most` times, and how many.
    #[inline]
    fn reach(&self, unit: Unit, mut pos: usize, most: u32) -> (usize, u32) {
        let start = pos;
        let end = self.chars.size().min(pos.saturating_add(most as usize));
        // The ASCII ones, a unit each.
        match unit {
            Unit::Any | Unit::Dot if S::PLAIN => {
                let any = matches!(unit, Unit::Any);
                while pos < end
                    && let Some(code) = self.chars.unit(pos)
                    && (any || !matches!(code, 0x0a | 0x0d))
                {
                    pos += 1;
                }
            }
            Unit::Set(index) => {
                let set = self.regex.sets[index].ascii;
                while pos < end
                    && let Some(code) = self.chars.unit(pos)
                    && code < 128
                    && set.has(code)
                {
                    pos += 1;
                }
            }
            _ => {}
        }
        let mut count = (pos - start) as u32;
        while count < most
            && let Some(next) = self.step(unit, pos, false)
        {
            pos = next;
            count += 1;
        }
        (pos, count)
    }

    /// The character next to `pos` and the position after it.
    #[inline(always)]
    fn next_to(&self, pos: usize, back: bool) -> Option<(u32, usize)> {
        let (index, next) = if back {
            (pos.checked_sub(1)?, pos - 1)
        } else {
            (pos, pos + 1)
        };
        let code = self.chars.unit(index)?;
        if S::PLAIN || code < 0x10000 {
            return Some((code, next));
        }
        if self.regex.unicode {
            let (high, low, past) = if back {
                (next.checked_sub(1), Some(next), next.wrapping_sub(1))
            } else {
                (Some(pos), Some(next), next + 1)
            };
            let at = |place: Option<usize>| place.and_then(|place| self.chars.unit(place));
            if let (Some(high), Some(low)) = (at(high), at(low))
                && let Some(whole) = whole(high, low)
            {
                return Some((whole.into(), past));
            }
        }
        Some((code_of(char::from_u32(code)?), next))
    }

    /// Position after the unit, if it matches next to `pos`.
    #[inline(always)]
    fn step(&self, unit: Unit, pos: usize, back: bool) -> Option<usize> {
        let (code, next) = self.next_to(pos, back)?;
        self.regex.accepts(unit, code).then_some(next)
    }

    #[inline(always)]
    fn set_slot(&mut self, slot: usize, value: usize) {
        let old = self.slots[slot];
        // With nowhere to go back to, a failure ends this start.
        if old != value && self.stack.is_empty() {
            self.slots[slot] = value;
        } else if old != value {
            self.stack.push(Frame::Undo { slot, value: old });
            self.slots[slot] = value;
        }
    }

    fn holds(&self, assert: Assert, pos: usize) -> bool {
        let before = pos.checked_sub(1).and_then(|at| self.chars.unit(at));
        let after = self.chars.unit(pos);
        match assert {
            Assert::Start => before.is_none(),
            Assert::LineStart => before.is_none_or(is_line_end),
            Assert::End => after.is_none(),
            Assert::LineEnd => after.is_none_or(is_line_end),
            Assert::Boundary(want, wide) => {
                let is_word = |code: Option<u32>| {
                    code.and_then(char::from_u32).is_some_and(|c| {
                        c.is_ascii_alphanumeric()
                            || c == '_'
                            || (wide && matches!(c, '\u{17f}' | '\u{212a}'))
                    })
                };
                (is_word(before) != is_word(after)) == want
            }
        }
    }

    fn backref(&self, groups: &[usize], fold: bool, back: bool, pos: usize) -> Option<usize> {
        // With duplicate names at most one of the groups has matched.
        let Some((start, end)) = groups.iter().find_map(|&g| {
            let (start, end) = (self.slots[2 * g], self.slots[2 * g + 1]);
            (start != UNSET && end != UNSET).then_some((start, end))
        }) else {
            return Some(pos);
        };
        let length = end - start;
        let from = if back { pos.checked_sub(length)? } else { pos };
        if from + length > self.chars.size() {
            return None;
        }
        let same = (0..length).all(|at| {
            let units = (self.chars.unit(start + at), self.chars.unit(from + at));
            let (Some(a), Some(b)) = units else {
                return false;
            };
            a == b || (fold && same_letter(a, b, self.regex.unicode))
        });
        same.then_some(if back { from } else { from + length })
    }

    /// Matches at `start` and returns the end. `steps == 0` means it gave up.
    fn run(&mut self, start: usize) -> Option<usize> {
        let regex = self.regex;
        self.slots.fill(UNSET);
        self.stack.clear();
        let (mut pc, mut pos) = (0, start);
        loop {
            if self.steps == 0 || self.stack.len() > STACK_LIMIT {
                self.steps = 0;
                return None;
            }
            self.steps -= 1;
            let mut ok = true;
            let at = pc;
            pc += 1;
            match &regex.program[at] {
                Inst::One(unit, back) => match self.step(*unit, pos, *back) {
                    Some(next) => pos = next,
                    None => ok = false,
                },
                &Inst::Run {
                    unit,
                    min,
                    max,
                    greedy,
                    back,
                    sure,
                } => {
                    if greedy && !back {
                        let (end, count) = self.reach(unit, pos, max);
                        self.steps = self.steps.saturating_sub(u64::from(count));
                        if at == regex.lead {
                            self.lead_end = end;
                        }
                        if count < min {
                            (pc, pos) = self.backtrack()?;
                            continue;
                        }
                        if !sure && count > min {
                            // A unit is a character, but for the pairs.
                            let limit = if S::PLAIN || !regex.unicode {
                                pos + min as usize
                            } else {
                                self.reach(unit, pos, min).0
                            };
                            self.stack.push(Frame::Shorter {
                                pc,
                                pos: end,
                                limit,
                                back,
                            });
                        }
                        pos = end;
                        continue;
                    }
                    let mut count = 0;
                    let goal = if greedy { max } else { min };
                    let mut limit = pos;
                    while count < goal
                        && let Some(next) = self.step(unit, pos, back)
                    {
                        pos = next;
                        count += 1;
                        if count == min {
                            limit = pos;
                        }
                    }
                    self.steps = self.steps.saturating_sub(u64::from(count));
                    if count < min {
                        ok = false;
                    } else if greedy {
                        if pos != limit {
                            self.stack.push(Frame::Shorter {
                                pc,
                                pos,
                                limit,
                                back,
                            });
                        }
                    } else if count < max {
                        self.stack.push(Frame::Longer { pc: at, pos, count });
                    }
                }
                &Inst::Split(other) => self.stack.push(Frame::Retry { pc: other, pos }),
                &Inst::Branch(other, first) => {
                    if self.may_start(first, pos) {
                        self.stack.push(Frame::Retry { pc: other, pos });
                    } else {
                        pc = other;
                    }
                }
                &Inst::Jump(target) => pc = target,
                &Inst::Assert(assert) => ok = self.holds(assert, pos),
                &Inst::Save(slot) => self.set_slot(slot, pos),
                &Inst::Set(slot, value) => {
                    self.set_slot(slot, value);
                    // Saves the old value of the iteration start as well.
                    self.set_slot(slot + 1, UNSET);
                }
                Inst::Clear(range) => {
                    for slot in range.clone() {
                        self.set_slot(slot, UNSET);
                    }
                }
                &Inst::Loop {
                    counter,
                    min,
                    max,
                    greedy,
                    exit,
                    first,
                } => {
                    let count = self.slots[counter];
                    if count < min as usize {
                        // Another iteration is required.
                    } else if (max != u32::MAX && count >= max as usize)
                        || (first != UNSET && !self.may_start(first, pos))
                    {
                        pc = exit;
                    } else if greedy {
                        self.stack.push(Frame::Retry { pc: exit, pos });
                    } else {
                        self.stack.push(Frame::Retry { pc, pos });
                        pc = exit;
                    }
                }
                &Inst::Mark(slot) => self.set_slot(slot, pos),
                &Inst::Again { counter, min, head } => {
                    let count = self.slots[counter];
                    // An optional iteration that consumed nothing would loop.
                    if count >= min as usize && self.slots[counter + 1] == pos {
                        ok = false;
                    } else {
                        self.set_slot(counter, count + 1);
                        pc = head;
                    }
                }
                Inst::Backref(groups, fold, back) => {
                    match self.backref(groups, *fold, *back, pos) {
                        Some(next) => pos = next,
                        None => ok = false,
                    }
                }
                &Inst::Look { negate, next } => {
                    self.stack.push(Frame::Look { negate, next, pos });
                }
                Inst::LookEnd => ok = self.leave_look(&mut pc, &mut pos),
                Inst::Accept => return Some(pos),
            }
            if !ok {
                (pc, pos) = self.backtrack()?;
            }
        }
    }

    /// The body of a lookaround matched: drop its choice points.
    fn leave_look(&mut self, pc: &mut usize, pos: &mut usize) -> bool {
        let Some(base) = self
            .stack
            .iter()
            .rposition(|frame| matches!(frame, Frame::Look { .. }))
        else {
            return false;
        };
        let Frame::Look {
            negate,
            next,
            pos: saved,
        } = self.stack[base]
        else {
            return false;
        };
        if negate {
            for frame in self.stack.drain(base..).rev() {
                if let Frame::Undo { slot, value } = frame {
                    self.slots[slot] = value;
                }
            }
            return false;
        }
        // Captures stay, so their undo records must too.
        let mut keep = base;
        for i in base + 1..self.stack.len() {
            if matches!(self.stack[i], Frame::Undo { .. }) {
                self.stack.swap(keep, i);
                keep += 1;
            }
        }
        self.stack.truncate(keep);
        (*pc, *pos) = (next, saved);
        true
    }

    fn backtrack(&mut self) -> Option<(usize, usize)> {
        while let Some(frame) = self.stack.pop() {
            match frame {
                Frame::Retry { pc, pos } => return Some((pc, pos)),
                Frame::Undo { slot, value } => self.slots[slot] = value,
                Frame::Shorter {
                    pc,
                    pos,
                    limit,
                    back,
                } => {
                    let shorter = if back { pos + 1 } else { pos - 1 };
                    let pos = self.next_to(pos, !back).map_or(shorter, |(_, next)| next);
                    if pos != limit {
                        self.stack.push(Frame::Shorter {
                            pc,
                            pos,
                            limit,
                            back,
                        });
                    }
                    return Some((pc, pos));
                }
                Frame::Longer { pc, pos, count } => {
                    let Inst::Run {
                        unit, max, back, ..
                    } = self.regex.program[pc]
                    else {
                        continue;
                    };
                    if let Some(next) = self.step(unit, pos, back) {
                        if count + 1 < max {
                            self.stack.push(Frame::Longer {
                                pc,
                                pos: next,
                                count: count + 1,
                            });
                        }
                        return Some((pc + 1, next));
                    }
                }
                // A negative lookaround succeeds when its body cannot match.
                Frame::Look { negate, next, pos } => {
                    if negate {
                        return Some((next, pos));
                    }
                }
            }
        }
        None
    }
}

/// Character offset to byte offset in `text`.
pub fn char_to_byte(text: &str, offset: usize) -> usize {
    text.char_indices()
        .nth(offset)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

/// A short description of the regex, as `RegExp.prototype.toString` prints it.
pub fn describe(source: &str, flags: &str) -> String {
    alloc::format!("/{source}/{flags}")
}
