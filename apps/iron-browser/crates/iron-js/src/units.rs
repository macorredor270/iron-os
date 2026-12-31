//! UTF-16 code units on top of UTF-8 strings.
//!
//! Scripts index text by UTF-16 unit and may cut a pair in half. Half a pair
//! has no form in UTF-8, so it is kept as one of the last 2048 private
//! characters (`U+10F800` and up), and two halves that meet become one
//! character again.
//! shortcut: a page cannot use those private characters for itself.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, UnsafeCell};
use core::cmp::Ordering;
use core::mem::{ManuallyDrop, MaybeUninit};
use core::ptr::{NonNull, null, null_mut};

// shortcut: a lone surrogate is kept as a private-use character, so a real
// U+10F800..10FFFF reads as one; keeping them apart needs another string form.
const HALVES: u32 = 0x10f800;

fn is_half(c: char) -> bool {
    u32::from(c) >= HALVES
}

/// The text form of a code unit or code point.
pub fn from_code(code: u32) -> char {
    match code {
        0xd800..=0xdfff => char::from_u32(code - 0xd800 + HALVES),
        _ => char::from_u32(code),
    }
    .unwrap_or('\u{fffd}')
}

/// The code unit, or the code point of a whole character.
pub fn code_of(c: char) -> u32 {
    match u32::from(c) {
        code if code >= HALVES => code - HALVES + 0xd800,
        code => code,
    }
}

/// The character two halves make.
pub fn pair(high: char, low: char) -> Option<char> {
    let (high, low) = (code_of(high), code_of(low));
    ((0xd800..0xdc00).contains(&high) && (0xdc00..0xe000).contains(&low))
        .then(|| char::from_u32(0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00)))
        .flatten()
}

/// The UTF-16 units of `text`, one `char` each.
pub fn units(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().flat_map(|c| {
        let code = u32::from(c);
        if code < 0x10000 || is_half(c) {
            [Some(c), None]
        } else {
            let code = code - 0x10000;
            [
                Some(from_code(0xd800 + (code >> 10))),
                Some(from_code(0xdc00 + (code & 0x3ff))),
            ]
        }
        .into_iter()
        .flatten()
    })
}

pub fn count(text: &str) -> usize {
    let bytes = text.as_bytes();
    if bytes.is_ascii() {
        return bytes.len();
    }
    if bytes.contains(&0xf4) {
        return text.chars().map(width).sum();
    }
    // Every byte but those that go on with a character, and one more for the
    // characters of four.
    let units = |b: &u8| usize::from(b & 0xc0 != 0x80) + usize::from(*b >= 0xf0);
    bytes.iter().map(units).sum()
}

/// `text` with its halves joined, or `None` if there are none to join.
pub fn joined(text: &str) -> Option<String> {
    // Every half starts with this byte.
    if !text.as_bytes().contains(&0xf4) {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek().and_then(|next| pair(c, *next)) {
            Some(whole) => {
                chars.next();
                out.push(whole);
            }
            None => out.push(c),
        }
    }
    Some(out)
}

/// The text of a list of code units or code points.
pub fn from_codes(codes: impl IntoIterator<Item = u32>) -> String {
    let text: String = codes.into_iter().map(from_code).collect();
    joined(&text).unwrap_or(text)
}

pub fn is_well_formed(text: &str) -> bool {
    !text.chars().any(is_half)
}

/// `text` as it leaves the engine: a lone half becomes `U+FFFD`.
pub fn well_formed(text: &str) -> String {
    text.chars()
        .map(|c| if is_half(c) { '\u{fffd}' } else { c })
        .collect()
}

/// Units between two marks of a text that is not ASCII.
const STRIDE: usize = 64;

/// How many units `c` is.
fn width(c: char) -> usize {
    1 + usize::from(u32::from(c) >= 0x10000 && !is_half(c))
}

/// The half `second` of a character past U+FFFF.
fn half(c: char, second: bool) -> char {
    let code = u32::from(c) - 0x10000;
    from_code(if second {
        0xdc00 + (code & 0x3ff)
    } else {
        0xd800 + (code >> 10)
    })
}

/// Bytes a text keeps next to its counts.
const INLINE: usize = 24;
/// Joining makes a copy below this length, and only notes the two parts above.
const COPIED: usize = 512;
/// A cut at least this long shares the bytes of the text it is from.
const SHARED: usize = 256;
/// Longest text, in bytes: joining does not go further.
pub const MAX_JOINED: usize = 1 << 27;
/// `Data::units` before anyone asked.
const UNKNOWN: u32 = u32::MAX;

/// Where the bytes of a text are.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Inline,
    /// An allocation of its own, as a `String` has.
    Heap,
    /// In another text, which is flat.
    Cut,
    /// In two others, one after the other; `bytes` is null.
    Joined,
}

#[repr(C)]
union Held {
    inline: [MaybeUninit<u8>; INLINE],
    /// The capacity of the allocation.
    room: usize,
    whole: ManuallyDrop<Text>,
    parts: ManuallyDrop<(Text, Text)>,
}

struct Data {
    count: Cell<u32>,
    /// Of the bytes, or 0 before anyone asked.
    hash: Cell<u32>,
    bytes: Cell<*const u8>,
    len: Cell<u32>,
    /// The length in UTF-16 units: `len` when it is ASCII.
    units: Cell<u32>,
    /// A `Box`, or null: where the units are, if it is not ASCII.
    marks: Cell<*mut Marks>,
    kind: Cell<Kind>,
    held: UnsafeCell<Held>,
}

struct Marks {
    /// Byte and unit of the first character at or after each stride.
    list: Vec<(u32, u32)>,
    /// Those of the last character asked for: the next one is mostly near.
    last: Cell<(u32, u32)>,
}

/// The text of a string value: shared, and grown in place by its only owner.
/// It derefs to `str`, so that hosts need not know how it is held.
///
/// Joining two long texts takes no copy: the result remembers both, and puts
/// them together the first time somebody reads it.
#[repr(transparent)]
pub struct Text(NonNull<Data>);

/// A hash of a text, never 0.
#[inline]
pub(crate) fn hash_of(text: &str) -> u32 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mix = |hash: u64, word: u64| {
        let wide = u128::from(hash ^ word) * u128::from(K);
        (wide as u64) ^ ((wide >> 64) as u64)
    };
    let bytes = text.as_bytes();
    let mut hash = K ^ bytes.len() as u64;
    let mut rest = bytes;
    while let Some((word, more)) = rest.split_first_chunk::<8>() {
        hash = mix(hash, u64::from_le_bytes(*word));
        rest = more;
    }
    // The tail in one number; its length is in the seed.
    let tail = match *rest {
        [] => 0,
        [a] => u64::from(a),
        [a, b] => u64::from(u16::from_le_bytes([a, b])),
        [a, b, c] => u64::from(u32::from_le_bytes([a, b, c, 0])),
        _ => {
            let low = [rest[0], rest[1], rest[2], rest[3]];
            let end = rest.len();
            let high = [rest[end - 4], rest[end - 3], rest[end - 2], rest[end - 1]];
            u64::from(u32::from_le_bytes(low)) | u64::from(u32::from_le_bytes(high)) << 32
        }
    };
    let hash = mix(hash, tail);
    ((hash ^ (hash >> 32)) as u32).max(1)
}

/// The first byte of the character after the one at `at`, and its units.
#[inline(always)]
fn step(bytes: &[u8], at: usize) -> (usize, usize) {
    match bytes[at] {
        0..0x80 => (at + 1, 1),
        0x80..0xe0 => (at + 2, 1),
        0xe0..0xf0 => (at + 3, 1),
        // The halves are the last of plane 16: see `HALVES`.
        0xf4 if bytes[at + 1] == 0x8f && bytes[at + 2] >= 0xa0 => (at + 4, 1),
        _ => (at + 4, 2),
    }
}

impl Text {
    pub fn as_str(&self) -> &str {
        self
    }

    #[inline(always)]
    fn data(&self) -> &Data {
        // SAFETY: counted by this text, so it is there.
        unsafe { self.0.as_ref() }
    }

    fn make(kind: Kind, bytes: *const u8, len: usize, held: Held) -> Text {
        assert!(len < UNKNOWN as usize, "a text is too long");
        let data = Box::new(Data {
            count: Cell::new(1),
            hash: Cell::new(0),
            bytes: Cell::new(bytes),
            len: Cell::new(len as u32),
            units: Cell::new(UNKNOWN),
            marks: Cell::new(null_mut()),
            kind: Cell::new(kind),
            held: UnsafeCell::new(held),
        });
        Text(NonNull::from(Box::leak(data)))
    }

    /// Of at most `INLINE` bytes: `first` and then `second`.
    #[inline]
    fn small(first: &str, second: &str) -> Text {
        let len = first.len() + second.len();
        debug_assert!(len <= INLINE);
        let mut inline = [MaybeUninit::<u8>::uninit(); INLINE];
        let place = inline.as_mut_ptr().cast::<u8>();
        // SAFETY: both fit, one after the other.
        unsafe {
            place.copy_from_nonoverlapping(first.as_ptr(), first.len());
            place
                .add(first.len())
                .copy_from_nonoverlapping(second.as_ptr(), second.len());
        }
        let text = Text::make(Kind::Inline, null(), len, Held { inline });
        text.data().bytes.set(text.data().held.get().cast());
        text
    }

    pub fn ptr_eq(a: &Text, b: &Text) -> bool {
        a.0 == b.0
    }

    #[inline(always)]
    fn is_only(&self) -> bool {
        self.data().count.get() == 1
    }

    /// The length in bytes, which needs no reading.
    #[inline(always)]
    fn size(&self) -> usize {
        self.data().len.get() as usize
    }

    /// The buffer itself if nobody else holds it, or a copy with room for
    /// `more` bytes.
    pub fn into_string(self, more: usize) -> String {
        if self.data().kind.get() == Kind::Heap && self.is_only() {
            return self.take_buffer();
        }
        let mut copy = String::with_capacity(self.size() + more);
        copy.push_str(&self);
        copy
    }

    /// The buffer of a heap text nobody else holds, which is left empty.
    fn take_buffer(&self) -> String {
        let data = self.data();
        debug_assert!(data.kind.get() == Kind::Heap && self.is_only());
        // SAFETY: it came from a `String` with this length and capacity, and
        // the text no longer owns it.
        unsafe {
            let room = (*data.held.get()).room;
            let bytes = data.bytes.replace(data.held.get().cast());
            let string = String::from_raw_parts(bytes.cast_mut(), self.size(), room);
            data.kind.set(Kind::Inline);
            data.len.set(0);
            self.forget_derived();
            string
        }
    }

    fn put_buffer(&self, string: String) {
        let data = self.data();
        let mut string = ManuallyDrop::new(string);
        debug_assert!(string.capacity() > 0);
        data.kind.set(Kind::Heap);
        data.bytes.set(string.as_mut_ptr());
        data.len.set(string.len() as u32);
        // SAFETY: nothing the union held needs dropping: see the callers.
        unsafe { (*data.held.get()).room = string.capacity() };
    }

    /// What was worked out from the bytes, before they change.
    fn forget_derived(&self) {
        let data = self.data();
        data.hash.set(0);
        data.units.set(UNKNOWN);
        let marks = data.marks.replace(null_mut());
        if !marks.is_null() {
            // SAFETY: made by `Box` in `marks`.
            drop(unsafe { Box::from_raw(marks) });
        }
    }

    /// The parts of a joined text.
    #[inline]
    fn parts(&self) -> Option<&(Text, Text)> {
        let data = self.data();
        // SAFETY: `Joined` says which field is there, and it only changes in
        // `flatten`, which borrows none for longer than it needs.
        (data.kind.get() == Kind::Joined).then(|| unsafe { &*(*data.held.get()).parts })
    }

    /// Puts a joined text together.
    #[cold]
    #[inline(never)]
    fn flatten(&self) {
        let len = self.size();
        // The buffer of the first part of all, when only this text has it,
        // grows: a text read after each addition is not copied each time.
        let mut first = self;
        let mut alone = true;
        while let Some((left, _)) = first.parts() {
            alone &= left.is_only();
            first = left;
        }
        let kept = alone && first.data().kind.get() == Kind::Heap;
        let mut buffer = if kept {
            let mut buffer = first.take_buffer().into_bytes();
            buffer.reserve(len - buffer.len());
            buffer
        } else {
            Vec::with_capacity(len)
        };
        let start = buffer.len();
        let base = buffer.as_mut_ptr();
        // From the end: most are joined from the left, so few wait.
        let mut waiting = alloc::vec![self];
        let mut end = len;
        while let Some(text) = waiting.pop() {
            if let Some((left, right)) = text.parts() {
                waiting.push(left);
                waiting.push(right);
                continue;
            }
            let part: &str = text;
            end -= part.len();
            // SAFETY: the lengths of the parts add up to `len`, for which
            // there is room.
            unsafe {
                base.add(end)
                    .copy_from_nonoverlapping(part.as_ptr(), part.len())
            };
        }
        debug_assert_eq!(end, start);
        // SAFETY: `start..len` was just written with whole texts.
        let string = unsafe {
            buffer.set_len(len);
            String::from_utf8_unchecked(buffer)
        };
        let data = self.data();
        // SAFETY: the parts are taken out before anything goes over them.
        let parts = unsafe { ManuallyDrop::take(&mut (*data.held.get()).parts) };
        self.put_buffer(string);
        drop_parts(parts);
    }

    /// `self` with `more` after it, or `None` if that is too long.
    pub fn join(self, more: &Text) -> Option<Text> {
        let (size, added) = (self.size(), more.size());
        if added == 0 {
            return Some(self);
        }
        if size == 0 {
            return Some(more.clone());
        }
        let total = size + added;
        if total > MAX_JOINED {
            return None;
        }
        // Two halves of a pair that meet become one character.
        if more.first_byte() == 0xf4 {
            let whole = String::from(&*self) + more;
            return Some(joined(&whole).unwrap_or(whole).into());
        }
        if total <= INLINE {
            return Some(Text::small(&self, more));
        }
        let kind = self.data().kind.get();
        if self.is_only() && kind == Kind::Heap && !Text::ptr_eq(&self, more) {
            let units = self.data().units.get();
            let more_units = more.data().units.get();
            let mut buffer = self.take_buffer();
            buffer.push_str(more);
            self.put_buffer(buffer);
            if units != UNKNOWN && more_units != UNKNOWN {
                self.data().units.set(units + more_units);
            }
            return Some(self);
        }
        if total < COPIED {
            // Room to grow, as more often follows.
            let mut buffer = String::with_capacity(total.next_power_of_two());
            buffer.push_str(&self);
            buffer.push_str(more);
            return Some(buffer.into());
        }
        let units = self.units_len() + more.units_len();
        let parts = ManuallyDrop::new((self, more.clone()));
        let text = Text::make(Kind::Joined, null(), total, Held { parts });
        text.data().units.set(units as u32);
        Some(text)
    }

    /// The first byte of a text that has some.
    fn first_byte(&self) -> u8 {
        let mut first = self;
        while let Some((left, _)) = first.parts() {
            first = left;
        }
        first.as_bytes()[0]
    }

    /// The bytes `from..to`, which are whole characters.
    pub fn part(&self, from: usize, to: usize) -> Text {
        let part = &self[from..to];
        if part.len() < SHARED {
            return Text::from(part);
        }
        if part.len() == self.size() {
            return self.clone();
        }
        let whole = match self.data().kind.get() {
            // SAFETY: `Cut` says which field is there.
            Kind::Cut => unsafe { (*(*self.data().held.get()).whole).clone() },
            _ => self.clone(),
        };
        let whole = ManuallyDrop::new(whole);
        let text = Text::make(Kind::Cut, part.as_ptr(), part.len(), Held { whole });
        if self.data().units.get() == self.data().len.get() {
            text.data().units.set(part.len() as u32);
        }
        text
    }

    /// The hash of the bytes, worked out once.
    #[inline]
    pub(crate) fn hash(&self) -> u32 {
        match self.data().hash.get() {
            0 => {
                let hash = hash_of(self);
                self.data().hash.set(hash);
                hash
            }
            hash => hash,
        }
    }

    /// The length in UTF-16 units.
    #[inline]
    pub fn units_len(&self) -> usize {
        match self.data().units.get() {
            UNKNOWN => {
                let units = count(self);
                self.data().units.set(units as u32);
                units
            }
            units => units as usize,
        }
    }

    /// The text, if a unit of it is a byte.
    #[inline]
    pub(crate) fn plain(&self) -> Option<&str> {
        self.is_plain().then_some(&**self)
    }

    /// Adds the units from `from` up to `to` to `out`.
    pub(crate) fn push_units(&self, from: usize, to: usize, out: &mut String) {
        match self.plain() {
            Some(text) => out.push_str(&text[from..to]),
            None => out.push_str(&self.slice_units(from, to)),
        }
    }

    /// Whether a unit is a byte.
    #[inline]
    fn is_plain(&self) -> bool {
        self.units_len() == self.size()
    }

    fn marks(&self) -> &Marks {
        let data = self.data();
        if data.marks.get().is_null() {
            let bytes = self.as_bytes();
            let mut list = Vec::with_capacity(self.units_len() / STRIDE + 1);
            let (mut byte, mut unit) = (0, 0);
            while byte < bytes.len() {
                if unit >= list.len() * STRIDE {
                    list.push((byte as u32, unit as u32));
                }
                let (next, units) = step(bytes, byte);
                (byte, unit) = (next, unit + units);
            }
            let last = Cell::new((0, 0));
            data.marks
                .set(Box::into_raw(Box::new(Marks { list, last })));
        }
        // SAFETY: a box, dropped with the text or before its bytes change,
        // which takes its only owner.
        unsafe { &*data.marks.get() }
    }

    /// The byte of the character that holds unit `at`, and whether `at` is its
    /// second half. Past the end it is the end.
    pub fn byte_of(&self, at: usize) -> (usize, bool) {
        if at >= self.units_len() {
            return (self.size(), false);
        }
        if self.is_plain() {
            return (at, false);
        }
        let marks = self.marks();
        let last = marks.last.get();
        let near = at.wrapping_sub(last.1 as usize) < STRIDE;
        let (byte, unit) = if near {
            last
        } else {
            let mut mark = (at / STRIDE).min(marks.list.len() - 1);
            if marks.list[mark].1 as usize > at {
                mark -= 1;
            }
            marks.list[mark]
        };
        let (mut byte, mut unit) = (byte as usize, unit as usize);
        let bytes = self.as_bytes();
        loop {
            let (next, units) = step(bytes, byte);
            if unit + units > at {
                marks.last.set((byte as u32, unit as u32));
                return (byte, at > unit);
            }
            (byte, unit) = (next, unit + units);
        }
    }

    /// The unit at which the character starting at byte `at` begins.
    pub fn unit_of(&self, at: usize) -> usize {
        if self.is_plain() {
            return at;
        }
        let marks = self.marks();
        let mark = marks.list.partition_point(|mark| mark.0 as usize <= at);
        let (byte, unit) = marks.list[mark.saturating_sub(1)];
        unit as usize + count(&self[byte as usize..at])
    }

    /// The code unit at `at`, as [`from_code`] writes it.
    #[inline]
    pub fn unit_at(&self, at: usize) -> Option<char> {
        if at >= self.units_len() {
            return None;
        }
        if self.is_plain() {
            return Some(char::from(self.as_bytes()[at]));
        }
        let (byte, second) = self.byte_of(at);
        let c = self[byte..].chars().next()?;
        Some(if width(c) == 2 { half(c, second) } else { c })
    }

    /// The units from `from` up to `to`.
    pub fn slice_units(&self, from: usize, to: usize) -> Text {
        let to = to.min(self.units_len());
        if from >= to {
            return Text::default();
        }
        if from == 0 && to == self.units_len() {
            return self.clone();
        }
        if self.is_plain() {
            return self.part(from, to);
        }
        let (mut start, cut_start) = self.byte_of(from);
        let (end, cut_end) = self.byte_of(to);
        if !cut_start && !cut_end {
            return self.part(start, end);
        }
        let mut out = String::with_capacity(end.saturating_sub(start) + 4);
        if cut_start && let Some(c) = self[start..].chars().next() {
            out.push(half(c, true));
            start += c.len_utf8();
        }
        if start < end {
            out.push_str(&self[start..end]);
        }
        if cut_end && let Some(c) = self[end..].chars().next() {
            out.push(half(c, false));
        }
        out.into()
    }
}

/// Drops the parts of a joined text, and theirs, without recursion: a text
/// made piece by piece is as deep as it has pieces.
fn drop_parts(parts: (Text, Text)) {
    let mut waiting = Vec::new();
    let mut next = Some(parts);
    while let Some((left, right)) = next {
        for part in [left, right] {
            if part.is_only() && part.data().kind.get() == Kind::Joined {
                waiting.push(part);
            }
        }
        next = waiting.pop().map(|text| {
            let data = text.data();
            // Left as an empty text, so that dropping it is over at once.
            data.kind.set(Kind::Inline);
            data.bytes.set(data.held.get().cast());
            data.len.set(0);
            // SAFETY: it was `Joined`, and nothing reads the parts again.
            unsafe { ManuallyDrop::take(&mut (*data.held.get()).parts) }
        });
    }
}

impl Clone for Text {
    #[inline(always)]
    fn clone(&self) -> Text {
        let count = &self.data().count;
        // shortcut: 2^32 references would take 32 GB, more than a page gets.
        count.set(count.get() + 1);
        Text(self.0)
    }
}

impl Drop for Text {
    #[inline(always)]
    fn drop(&mut self) {
        let count = &self.data().count;
        count.set(count.get() - 1);
        if count.get() == 0 {
            release(self.0);
        }
    }
}

/// Frees a text nobody holds.
#[inline(never)]
fn release(data: NonNull<Data>) {
    // SAFETY: the last text is gone; `kind` says what the union has.
    unsafe {
        let data = Box::from_raw(data.as_ptr());
        let held = &mut *data.held.get();
        match data.kind.get() {
            Kind::Inline => {}
            Kind::Heap => drop(String::from_raw_parts(
                data.bytes.get().cast_mut(),
                data.len.get() as usize,
                held.room,
            )),
            Kind::Cut => ManuallyDrop::drop(&mut held.whole),
            Kind::Joined => drop_parts(ManuallyDrop::take(&mut held.parts)),
        }
        if !data.marks.get().is_null() {
            drop(Box::from_raw(data.marks.get()));
        }
    }
}

impl core::ops::Deref for Text {
    type Target = str;

    #[inline(always)]
    fn deref(&self) -> &str {
        let data = self.data();
        if data.bytes.get().is_null() {
            self.flatten();
        }
        // SAFETY: the bytes of a flat text are a `str` and stay as they are
        // until its only owner, who lends nothing, changes them.
        unsafe {
            let bytes = core::slice::from_raw_parts(data.bytes.get(), data.len.get() as usize);
            core::str::from_utf8_unchecked(bytes)
        }
    }
}

impl PartialEq for Text {
    #[inline]
    fn eq(&self, other: &Text) -> bool {
        if Text::ptr_eq(self, other) {
            return true;
        }
        let (a, b) = (self.data(), other.data());
        let (hash, others) = (a.hash.get(), b.hash.get());
        a.len == b.len && (hash == others || hash == 0 || others == 0) && **self == **other
    }
}

impl Eq for Text {}

impl PartialOrd for Text {
    fn partial_cmp(&self, other: &Text) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Text {
    fn cmp(&self, other: &Text) -> Ordering {
        (**self).cmp(&**other)
    }
}

impl Default for Text {
    fn default() -> Self {
        Text::small("", "")
    }
}

impl From<String> for Text {
    fn from(string: String) -> Self {
        if string.len() <= INLINE {
            return Text::small(&string, "");
        }
        let text = Text::default();
        text.put_buffer(string);
        text
    }
}

impl From<&str> for Text {
    #[inline]
    fn from(text: &str) -> Self {
        if text.len() <= INLINE {
            return Text::small(text, "");
        }
        Text::from(String::from(text))
    }
}

impl From<Text> for String {
    fn from(text: Text) -> String {
        text.into_string(0)
    }
}

impl PartialEq<str> for Text {
    fn eq(&self, other: &str) -> bool {
        self.size() == other.len() && **self == *other
    }
}

impl PartialEq<&str> for Text {
    fn eq(&self, other: &&str) -> bool {
        *self == **other
    }
}

impl core::borrow::Borrow<str> for Text {
    fn borrow(&self) -> &str {
        self
    }
}

impl core::fmt::Debug for Text {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(&**self, f)
    }
}

impl core::fmt::Display for Text {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&**self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_of_a_long_mixed_text() {
        let text = Text::from("a\u{1f600}é".repeat(100));
        let all: Vec<char> = units(&text).collect();
        assert_eq!(text.units_len(), all.len());
        for (at, unit) in all.iter().enumerate() {
            assert_eq!(text.unit_at(at), Some(*unit));
        }
        for from in (0..all.len()).step_by(7) {
            for to in (from..all.len()).step_by(13) {
                let expected: String = all[from..to].iter().collect();
                let expected = joined(&expected).unwrap_or(expected);
                assert_eq!(&*text.slice_units(from, to), expected);
            }
        }
    }

    #[test]
    fn texts_joined_and_cut_are_what_they_would_be() {
        let mut plain = String::new();
        let mut text = Text::default();
        let mut kept = Vec::new();
        for n in 0..3000usize {
            let piece = ["ab", "añ\u{1f600}", "", "0123456789012345678901234567"][n % 4];
            plain.push_str(piece);
            // Held elsewhere half of the time, so that both ways are taken.
            if n % 3 == 0 {
                kept.push((text.clone(), plain.len() - piece.len()));
            }
            if n % 500 == 0 {
                assert_eq!(*text, plain[..plain.len() - piece.len()]);
            }
            text = text.join(&Text::from(piece)).unwrap();
            assert_eq!(text.size(), plain.len());
        }
        assert_eq!(text.units_len(), count(&plain));
        assert_eq!(*text, plain);
        for (text, len) in &kept {
            assert_eq!(**text, plain[..*len]);
        }
        let cut = text.slice_units(1000, 9000);
        assert_eq!(cut.units_len(), 8000);
        let again = cut.slice_units(100, 5000);
        drop((text, cut));
        let units: Vec<char> = units(&plain).skip(1100).take(4900).collect();
        let expected: String = units.iter().collect();
        assert_eq!(*again, joined(&expected).unwrap_or(expected));
        assert_eq!(again.hash(), hash_of(&again));
    }

    #[test]
    fn a_text_of_many_pieces_takes_no_stack() {
        let piece = Text::from("x".repeat(600));
        let (mut left, mut right) = (piece.clone(), piece.clone());
        for _ in 0..200_000 {
            left = left.clone().join(&Text::from("y")).unwrap();
            right = piece.clone().join(&right).unwrap();
            if right.size() > MAX_JOINED / 2 {
                right = piece.clone();
            }
        }
        assert_eq!((left.units_len(), left.len()), (200_600, 200_600));
        drop(right);
        let mut double = piece;
        while let Some(next) = double.clone().join(&double) {
            double = next;
        }
        assert!(double.units_len() > MAX_JOINED / 2);
    }
}
