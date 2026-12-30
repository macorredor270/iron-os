//! Small backtracking regular expressions over bytes (POSIX BRE and ERE).
// shortcut: exponential on nested repetitions; use an NFA if that ever matters.

use alloc::boxed::Box;
use alloc::vec::Vec;

enum Node {
    Byte(u8),
    Any,
    Set(Box<[bool; 256]>),
    Start,
    End,
    /// A word edge: any (`\b`), none (`\B`), its start (`\<`) or its end (`\>`).
    Edge(u8),
    Back(usize),
    Group(usize, Vec<Vec<Node>>),
    Repeat(Box<Node>, u32, u32),
}

pub struct Regex {
    alts: Vec<Vec<Node>>,
    icase: bool,
}

/// Capture slots; index 0 is the whole match.
pub type Caps = [Option<(usize, usize)>; 10];

struct Parser<'a> {
    p: &'a [u8],
    i: usize,
    ere: bool,
    groups: usize,
}

impl Parser<'_> {
    /// Is the operator `c` next? ERE writes it bare, BRE with a backslash.
    fn op(&mut self, c: u8) -> bool {
        let n = if self.ere {
            usize::from(self.p.get(self.i) == Some(&c))
        } else if self.p.get(self.i..self.i + 2) == Some(&[b'\\', c]) {
            2
        } else {
            0
        };
        self.i += n;
        n > 0
    }
    fn alts(&mut self, depth: usize) -> Option<Vec<Vec<Node>>> {
        let mut alts = Vec::new();
        let mut seq: Vec<Node> = Vec::new();
        while self.i < self.p.len() {
            if self.op(b'|') {
                alts.push(core::mem::take(&mut seq));
                continue;
            }
            let save = self.i;
            if self.op(b')') {
                if depth > 0 {
                    self.i = save;
                    break;
                }
                return None;
            }
            let bounds = if seq.is_empty() {
                None
            } else if self.p[self.i] == b'*' {
                self.i += 1;
                Some((0, u32::MAX))
            } else if self.op(b'+') {
                Some((1, u32::MAX))
            } else if self.op(b'?') {
                Some((0, 1))
            } else if self.op(b'{') {
                Some(self.bounds()?)
            } else {
                None
            };
            if let Some((lo, hi)) = bounds {
                let last = seq.pop()?;
                seq.push(Node::Repeat(Box::new(last), lo, hi));
                continue;
            }
            let node = if self.op(b'(') {
                self.groups += 1;
                let n = self.groups;
                let inner = self.alts(depth + 1)?;
                if !self.op(b')') {
                    return None;
                }
                Node::Group(n, inner)
            } else {
                self.atom(seq.is_empty())?
            };
            seq.push(node);
        }
        alts.push(seq);
        Some(alts)
    }
    fn bounds(&mut self) -> Option<(u32, u32)> {
        let num = |p: &mut Self| {
            let mut n = None;
            while let Some(d @ b'0'..=b'9') = p.p.get(p.i) {
                n = Some(
                    n.unwrap_or(0u32)
                        .saturating_mul(10)
                        .saturating_add((d - b'0').into()),
                );
                p.i += 1;
            }
            n
        };
        let lo = num(self)?;
        let hi = if self.p.get(self.i) == Some(&b',') {
            self.i += 1;
            num(self).unwrap_or(u32::MAX)
        } else {
            lo
        };
        self.op(b'}').then_some((lo, hi))
    }
    fn atom(&mut self, first: bool) -> Option<Node> {
        let c = self.p[self.i];
        self.i += 1;
        Some(match c {
            b'.' => Node::Any,
            b'^' if first || self.ere => Node::Start,
            b'$' if self.ere || self.i == self.p.len() || self.p[self.i..].starts_with(b"\\)") => {
                Node::End
            }
            b'[' => self.set()?,
            b'\\' => {
                let e = *self.p.get(self.i)?;
                self.i += 1;
                match e {
                    b'1'..=b'9' => Node::Back((e - b'0').into()),
                    b'n' => Node::Byte(b'\n'),
                    b't' => Node::Byte(b'\t'),
                    b'b' | b'B' | b'<' | b'>' => Node::Edge(e),
                    b'w' | b'W' | b's' | b'S' | b'd' | b'D' => {
                        let mut set = Box::new([false; 256]);
                        for (b, slot) in set.iter_mut().enumerate() {
                            let b = b as u8;
                            let is = if e.eq_ignore_ascii_case(&b'w') {
                                b.is_ascii_alphanumeric() || b == b'_'
                            } else if e.eq_ignore_ascii_case(&b'd') {
                                b.is_ascii_digit()
                            } else {
                                b.is_ascii_whitespace()
                            };
                            *slot = is != e.is_ascii_uppercase();
                        }
                        Node::Set(set)
                    }
                    _ => Node::Byte(e),
                }
            }
            _ => Node::Byte(c),
        })
    }
    fn set(&mut self) -> Option<Node> {
        let mut set = Box::new([false; 256]);
        let negate = self.p.get(self.i) == Some(&b'^');
        self.i += usize::from(negate);
        let start = self.i;
        loop {
            let c = *self.p.get(self.i)?;
            if c == b']' && self.i > start {
                self.i += 1;
                break;
            }
            if c == b'[' && self.p.get(self.i + 1) == Some(&b':') {
                let rest = &self.p[self.i + 2..];
                let end = rest.windows(2).position(|w| w == b":]")?;
                let test: fn(&u8) -> bool = match &rest[..end] {
                    b"alpha" => u8::is_ascii_alphabetic,
                    b"digit" => u8::is_ascii_digit,
                    b"alnum" => u8::is_ascii_alphanumeric,
                    b"space" => u8::is_ascii_whitespace,
                    b"upper" => u8::is_ascii_uppercase,
                    b"lower" => u8::is_ascii_lowercase,
                    b"punct" => u8::is_ascii_punctuation,
                    _ => return None,
                };
                for b in 0..=255u8 {
                    set[usize::from(b)] |= test(&b);
                }
                self.i += end + 4;
                continue;
            }
            self.i += 1;
            if self.p.get(self.i) == Some(&b'-')
                && self.p.get(self.i + 1).is_some_and(|&n| n != b']')
            {
                for b in c..=self.p[self.i + 1] {
                    set[usize::from(b)] = true;
                }
                self.i += 2;
            } else {
                set[usize::from(c)] = true;
            }
        }
        if negate {
            set.iter_mut().for_each(|b| *b = !*b);
        }
        Some(Node::Set(set))
    }
}

struct Matcher<'a> {
    text: &'a [u8],
    icase: bool,
}

type Cont<'c> = &'c dyn Fn(usize, &mut Caps) -> bool;

impl Matcher<'_> {
    fn single(&self, node: &Node, at: usize) -> bool {
        let Some(&c) = self.text.get(at) else {
            return false;
        };
        match node {
            Node::Byte(b) => c == *b || (self.icase && c.eq_ignore_ascii_case(b)),
            Node::Any => true,
            Node::Set(s) => {
                s[usize::from(c)]
                    || (self.icase
                        && (s[usize::from(c.to_ascii_lowercase())]
                            || s[usize::from(c.to_ascii_uppercase())]))
            }
            _ => false,
        }
    }
    fn seq(&self, nodes: &[Node], at: usize, caps: &mut Caps, k: Cont) -> bool {
        let Some((node, rest)) = nodes.split_first() else {
            return k(at, caps);
        };
        let next = |p: usize, c: &mut Caps| self.seq(rest, p, c, k);
        self.node(node, at, caps, &next)
    }
    fn node(&self, node: &Node, at: usize, caps: &mut Caps, k: Cont) -> bool {
        match node {
            Node::Start => at == 0 && k(at, caps),
            Node::End => at == self.text.len() && k(at, caps),
            Node::Edge(how) => {
                let word =
                    |c: Option<&u8>| c.is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
                let (before, after) = (word(self.text[..at].last()), word(self.text.get(at)));
                let is = match how {
                    b'<' => !before && after,
                    b'>' => before && !after,
                    b'b' => before != after,
                    _ => before == after,
                };
                is && k(at, caps)
            }
            Node::Back(n) => {
                let Some((s, e)) = caps[*n] else {
                    return false;
                };
                self.text[at..].starts_with(&self.text[s..e]) && k(at + e - s, caps)
            }
            Node::Group(n, alts) => alts.iter().any(|alt| {
                let close = |end: usize, c: &mut Caps| {
                    let old = c.get(*n).copied().flatten();
                    if *n < 10 {
                        c[*n] = Some((at, end));
                    }
                    let ok = k(end, c);
                    if !ok && *n < 10 {
                        c[*n] = old;
                    }
                    ok
                };
                self.seq(alt, at, caps, &close)
            }),
            Node::Repeat(inner, lo, hi) => {
                if matches!(**inner, Node::Byte(_) | Node::Any | Node::Set(_)) {
                    // No recursion per byte: count, then back off.
                    let mut n = 0;
                    while n < *hi && self.single(inner, at + n as usize) {
                        n += 1;
                    }
                    (*lo..=n).rev().any(|m| k(at + m as usize, caps))
                } else {
                    self.repeat(inner, *lo, *hi, at, caps, k)
                }
            }
            _ => self.single(node, at) && k(at + 1, caps),
        }
    }
    fn repeat(&self, inner: &Node, lo: u32, hi: u32, at: usize, caps: &mut Caps, k: Cont) -> bool {
        if hi > 0 {
            let again = |p: usize, c: &mut Caps| {
                p != at && self.repeat(inner, lo.saturating_sub(1), hi - 1, p, c, k)
            };
            if self.node(inner, at, caps, &again) {
                return true;
            }
        }
        lo == 0 && k(at, caps)
    }
}

impl Regex {
    pub fn new(pattern: &[u8], ere: bool, icase: bool) -> Option<Regex> {
        let mut p = Parser {
            p: pattern,
            i: 0,
            ere,
            groups: 0,
        };
        let alts = p.alts(0)?;
        Some(Regex { alts, icase })
    }

    /// Leftmost match at or after `from`.
    pub fn find(&self, text: &[u8], from: usize) -> Option<Caps> {
        let m = Matcher {
            text,
            icase: self.icase,
        };
        for start in from..=text.len() {
            let mut caps: Caps = [None; 10];
            let end = core::cell::Cell::new(None);
            let found = |e: usize, c: &mut Caps| {
                c[0] = Some((start, e));
                end.set(Some(*c));
                true
            };
            if self.alts.iter().any(|a| m.seq(a, start, &mut caps, &found)) {
                return end.get();
            }
        }
        None
    }
}
