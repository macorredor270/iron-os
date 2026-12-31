//! The names and texts of one script, each kept once and known by a number.
//!
//! The lexer, the parser and the compiler handle only [`Name`]s: comparing two
//! is comparing numbers, and an identifier met again allocates nothing.
//! Functions compiled on their first call go on with the [`Names`] of their
//! script, so a number means the same for as long as the script lives.

use alloc::string::String;
use alloc::vec::Vec;

use crate::units::Text;

/// A text of a script's [`Names`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Name(u32);

/// Set for the names of private members, which start with `@@#`.
const PRIVATE: u32 = 1 << 31;
/// Set for the compiler's temporaries, which have no text.
const TEMPORARY: u32 = 1 << 30;

impl Name {
    pub fn is_private(self) -> bool {
        self.0 & PRIVATE != 0
    }

    /// The name of a value the compiler keeps for itself.
    pub fn temporary(number: u32) -> Name {
        Name(TEMPORARY | number)
    }

    pub fn is_temporary(self) -> bool {
        self.0 & TEMPORARY != 0
    }

    /// Where it is among the names, for tables with an entry for each.
    pub fn index(self) -> usize {
        (self.0 & !PRIVATE) as usize
    }

    /// The number of a reserved word among them, which come first.
    pub fn keyword(self) -> Option<u32> {
        (self.0 < KEYWORDS).then_some(self.0)
    }

    pub const fn known(index: u32) -> Name {
        Name(index)
    }
}

impl core::fmt::Debug for Name {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match KNOWN.get(self.0 as usize) {
            Some(text) => write!(f, "{text}"),
            None => write!(f, "#{}", self.index()),
        }
    }
}

/// How many of [`KNOWN`] are reserved words, in the order of
/// [`crate::lexer::Keyword`].
const KEYWORDS: u32 = 39;

macro_rules! known {
    ($($name:ident $text:literal)*) => {
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        enum At { $($name),* }
        $(pub const $name: Name = Name(At::$name as u32);)*
        /// Names every script has from the start.
        const KNOWN: &[&str] = &[$($text),*];
    };
}

known! {
    AWAIT "await" BREAK "break" CASE "case" CATCH "catch" CLASS "class" CONST "const"
    CONTINUE "continue" DEBUGGER "debugger" DEFAULT "default" DELETE "delete" DO "do"
    ELSE "else" ENUM "enum" EXPORT "export" EXTENDS "extends" FALSE "false"
    FINALLY "finally" FOR "for" FUNCTION "function" IF "if" IMPORT "import" IN "in"
    INSTANCEOF "instanceof" LET "let" NEW "new" NULL "null" RETURN "return" SUPER "super"
    SWITCH "switch" THIS "this" THROW "throw" TRUE "true" TRY "try" TYPEOF "typeof"
    VAR "var" VOID "void" WHILE "while" WITH "with" YIELD "yield"
    EMPTY "" ARGUMENTS "arguments" EVAL "eval" UNDEFINED "undefined" USE_STRICT "use strict"
    ASYNC "async" GET "get" SET "set" STATIC "static" OF "of" USING "using" AS "as"
    FROM "from" DEFER "defer" SOURCE "source" META_WORD "meta" TARGET "target"
    ACCESSOR "accessor" CONSTRUCTOR "constructor" PROTOTYPE "prototype" PROTO "__proto__"
    IMPLEMENTS "implements" INTERFACE "interface" PACKAGE "package" PRIVATE_WORD "private"
    PROTECTED "protected" PUBLIC "public" TYPE "type" JSON "json" LENGTH "length"
    APPLY "apply" CALL "call" NEXT "next" DONE "done" VALUE "value" USE "use" FAIL "fail"
    GLOBAL_THIS "globalThis" NEW_TARGET "new.target" STAR_DEFAULT "*default*"
    META "@@meta" IMPORT_CALL "@@import" MODULES "@@m" ITERATOR "@@it" STEP "@@step"
    OPEN "@@open" CAUGHT "@@caught" HELD "@@held" USING_CALL "@@using" FAILURE "@@failure"
    ARGS "@@args" FIELDS "$fields" STATIC_BLOCK "$static" IRON_EVAL "$iron_eval"
    ASYNC_ITERATOR "$iron_async_iterator" ASYNC_CLOSE "$iron_async_close"
    ASYNC_DELEGATE "$iron_async_delegate" EXPORT_CALL "__export" REQUIRE "__require"
    STAR "__star" DEFER_NAMESPACE "\0defer"
}

impl Name {
    /// Words strict mode keeps for itself.
    pub fn is_strict_reserved(self) -> bool {
        matches!(
            self,
            IMPLEMENTS
                | INTERFACE
                | PACKAGE
                | PRIVATE_WORD
                | PROTECTED
                | PUBLIC
                | STATIC
                | YIELD
                | LET
        )
    }
}

const fn hash(bytes: &[u8]) -> u32 {
    const MIX: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut state = bytes.len() as u64;
    let mut rest = bytes;
    while let Some((word, after)) = rest.split_first_chunk::<8>() {
        state = (state.rotate_left(5) ^ u64::from_le_bytes(*word)).wrapping_mul(MIX);
        rest = after;
    }
    let mut word = 0u64;
    while let Some((byte, after)) = rest.split_first() {
        word = word << 8 | *byte as u64;
        rest = after;
    }
    state = (state.rotate_left(5) ^ word).wrapping_mul(MIX);
    (state >> 32) as u32
}

/// An entry of the table: the hash of a name and the name.
type Slot = (u32, Name);
const FREE: Slot = (0, Name(u32::MAX));

const SEED_SIZE: usize = 512;
static SEED: [Slot; SEED_SIZE] = seed();

const fn seed() -> [Slot; SEED_SIZE] {
    let mut table = [FREE; SEED_SIZE];
    let mut index = 0;
    while index < KNOWN.len() {
        let hash = hash(KNOWN[index].as_bytes());
        let mut at = hash as usize % SEED_SIZE;
        while table[at].1.0 != u32::MAX {
            at = (at + 1) % SEED_SIZE;
        }
        table[at] = (hash, Name(index as u32));
        index += 1;
    }
    table
}

#[derive(Default)]
pub struct Names {
    /// Open addressing; its size is a power of two.
    table: Vec<Slot>,
    /// The texts of all but the [`KNOWN`], one after the other.
    bytes: String,
    /// Where in `bytes` each one ends.
    ends: Vec<u32>,
    /// The texts already made into constants, by [`Name::index`].
    texts: Vec<Option<Text>>,
    /// The names of one ASCII character, which minified code is full of.
    letters: Vec<Name>,
}

impl Names {
    pub fn new() -> Names {
        Names {
            table: SEED.to_vec(),
            letters: alloc::vec![FREE.1; 128],
            ..Names::default()
        }
    }

    /// How many there are.
    pub fn len(&self) -> usize {
        KNOWN.len() + self.ends.len()
    }

    /// Whether these are nobody's: taken by whoever uses them now.
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    #[inline]
    pub fn intern(&mut self, text: &str) -> Name {
        let &[letter @ 0..128] = text.as_bytes() else {
            return self.search(text);
        };
        let known = self.letters[usize::from(letter)];
        if known != FREE.1 {
            return known;
        }
        let name = self.search(text);
        self.letters[usize::from(letter)] = name;
        name
    }

    fn search(&mut self, text: &str) -> Name {
        let hash = hash(text.as_bytes());
        let mask = self.table.len() - 1;
        let mut at = hash as usize & mask;
        loop {
            let slot = self.table[at];
            if slot.1 == FREE.1 {
                break;
            }
            if slot.0 == hash && self.str(slot.1) == text {
                return slot.1;
            }
            at = (at + 1) & mask;
        }
        let private = if text.starts_with("@@#") { PRIVATE } else { 0 };
        let name = Name(self.len() as u32 | private);
        self.bytes.push_str(text);
        self.ends.push(self.bytes.len() as u32);
        self.table[at] = (hash, name);
        if self.len() * 2 > self.table.len() {
            self.grow();
        }
        name
    }

    #[cold]
    fn grow(&mut self) {
        let mask = self.table.len() * 2 - 1;
        let old = core::mem::replace(&mut self.table, alloc::vec![FREE; mask + 1]);
        for slot in old.into_iter().filter(|slot| slot.1 != FREE.1) {
            let mut at = slot.0 as usize & mask;
            while self.table[at].1 != FREE.1 {
                at = (at + 1) & mask;
            }
            self.table[at] = slot;
        }
    }

    pub fn str(&self, name: Name) -> &str {
        let index = name.index();
        if let Some(text) = KNOWN.get(index) {
            return text;
        }
        let index = index - KNOWN.len();
        let Some(&end) = self.ends.get(index) else {
            return " ";
        };
        let start = index.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.bytes[start as usize..end as usize]
    }

    /// The text as a value: one for all the constants that are it.
    pub fn text(&mut self, name: Name) -> Text {
        let index = name.index();
        if self.texts.len() <= index {
            self.texts.resize(self.len().max(index + 1), None);
        }
        if let Some(text) = &self.texts[index] {
            return text.clone();
        }
        let text = Text::from(self.str(name));
        self.texts[index] = Some(text.clone());
        text
    }
}

/// How many entries of a [`NameMap`] are searched one by one.
const FEW: usize = 8;

/// A map from names that keeps them in the order they came.
#[derive(Clone, Debug, PartialEq)]
pub struct NameMap<V> {
    items: Vec<(Name, V)>,
    /// Where each one is, plus one; empty while there are [`FEW`].
    table: Vec<u32>,
}

impl<V> Default for NameMap<V> {
    fn default() -> Self {
        NameMap {
            items: Vec::new(),
            table: Vec::new(),
        }
    }
}

fn spread(name: Name) -> usize {
    (name.0.wrapping_mul(0x9e37_79b1) >> 7) as usize
}

impl<V> NameMap<V> {
    fn find(&self, name: Name) -> Option<usize> {
        if self.table.is_empty() {
            return self.items.iter().position(|item| item.0 == name);
        }
        let mask = self.table.len() - 1;
        let mut at = spread(name) & mask;
        loop {
            let index = (self.table[at] as usize).checked_sub(1)?;
            if self.items[index].0 == name {
                return Some(index);
            }
            at = (at + 1) & mask;
        }
    }

    pub fn get(&self, name: Name) -> Option<&V> {
        self.find(name).map(|at| &self.items[at].1)
    }

    pub fn get_mut(&mut self, name: Name) -> Option<&mut V> {
        self.find(name).map(|at| &mut self.items[at].1)
    }

    pub fn contains(&self, name: Name) -> bool {
        self.find(name).is_some()
    }

    /// What `name` has, after giving it `value` if it had nothing.
    pub fn entry(&mut self, name: Name, value: V) -> &mut V {
        let at = self.find(name).unwrap_or_else(|| {
            self.items.push((name, value));
            if self.items.len() > FEW {
                self.place();
            }
            self.items.len() - 1
        });
        &mut self.items[at].1
    }

    pub fn insert(&mut self, name: Name, value: V) -> Option<V> {
        match self.get_mut(name) {
            Some(old) => Some(core::mem::replace(old, value)),
            None => {
                self.entry(name, value);
                None
            }
        }
    }

    /// Puts the last item in the table.
    fn place(&mut self) {
        if self.items.len() * 2 > self.table.len() {
            self.table = alloc::vec![0; (self.items.len() * 4).next_power_of_two()];
            (0..self.items.len()).for_each(|index| self.place_one(index));
        } else {
            self.place_one(self.items.len() - 1);
        }
    }

    fn place_one(&mut self, index: usize) {
        let mask = self.table.len() - 1;
        let mut at = spread(self.items[index].0) & mask;
        while self.table[at] != 0 {
            at = (at + 1) & mask;
        }
        self.table[at] = index as u32 + 1;
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (Name, &V)> {
        self.items.iter().map(|(name, value)| (*name, value))
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.items.iter_mut().map(|item| &mut item.1)
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_has_one_name() {
        let mut names = Names::new();
        for (index, text) in KNOWN.iter().enumerate() {
            assert_eq!(names.intern(text), Name(index as u32));
        }
        let all: Vec<Name> = (0..5000)
            .map(|i| names.intern(&alloc::format!("name{i}")))
            .collect();
        for (i, name) in all.iter().enumerate() {
            let text = alloc::format!("name{i}");
            assert_eq!(names.intern(&text), *name);
            assert_eq!(names.str(*name), text);
            assert_eq!(&*names.text(*name), text);
        }
        assert!(names.intern("@@#x").is_private());
        assert!(!names.intern("@@x").is_private());
        assert_eq!(WITH.keyword(), Some(KEYWORDS - 2));
        assert_eq!(EMPTY.keyword(), None);
    }

    #[test]
    fn a_map_grows_out_of_a_list() {
        let mut map = NameMap::default();
        for i in 0..100 {
            assert_eq!(map.insert(Name(i * 7), i), None);
            assert_eq!(map.get(Name(i * 7)), Some(&i));
            assert_eq!(map.get(Name(i * 7 + 1)), None);
        }
        assert_eq!(map.insert(Name(0), 5), Some(0));
        assert_eq!(map.iter().count(), 100);
    }
}
