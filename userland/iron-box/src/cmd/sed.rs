//! `sed`: the commands of POSIX and the usual ones of GNU.

use super::regex::{Caps, Regex};
use super::*;
use alloc::vec;

enum Address {
    Line(u64),
    Last,
    Match(usize),
    /// `first~step`
    Step(u64, u64),
    /// `,+n`
    Plus(u64),
    /// `,~n`
    Multiple(u64),
}

enum Action {
    /// `{`: where the block ends.
    Block(usize),
    End,
    Text(u8, Vec<u8>),
    Substitute {
        re: usize,
        to: Vec<u8>,
        global: bool,
        nth: usize,
        print: bool,
        file: Option<usize>,
    },
    Translate(alloc::boxed::Box<[u8; 256]>),
    /// `b`, `t` or `T`, and where to.
    Jump(u8, usize),
    Quit(u8, i32),
    Read(String),
    Write(usize),
    /// A command that is one letter.
    Plain(u8),
}

struct Command {
    from: Option<Address>,
    to: Option<Address>,
    negate: bool,
    action: Action,
    /// Inside its range; the line that ends it, once known.
    active: bool,
    until: Option<u64>,
}

struct Script<'a> {
    s: &'a [u8],
    i: usize,
    ere: bool,
    regexes: Vec<Regex>,
    last: Option<usize>,
    files: Vec<String>,
}

/// Why a script is not valid.
type Parsed<T> = Result<T, &'static str>;

impl Script<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }
    fn blanks(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.i += 1;
        }
    }
    fn number(&mut self) -> Option<u64> {
        let start = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        core::str::from_utf8(&self.s[start..self.i])
            .ok()?
            .parse()
            .ok()
    }
    /// Text up to `delim`, which loses its backslash; other escapes stay.
    fn part(&mut self, delim: u8, regex: bool) -> Parsed<Vec<u8>> {
        let mut out = Vec::new();
        let mut set = false;
        loop {
            let c = self.peek().ok_or("falta el delimitador")?;
            self.i += 1;
            match c {
                b'\\' => {
                    let e = self.peek().ok_or("barra al final")?;
                    self.i += 1;
                    if e == delim {
                        out.push(e);
                    } else if e == b'n' && regex && set {
                        out.push(b'\n');
                    } else {
                        out.extend_from_slice(&[c, e]);
                    }
                }
                b'[' if regex && !set => {
                    set = true;
                    out.push(c);
                    // `[]a]` and `[^]a]` hold a bracket.
                    for first in [b'^', b']'] {
                        if self.peek() == Some(first) {
                            out.push(first);
                            self.i += 1;
                        }
                    }
                }
                b']' if set => {
                    set = false;
                    out.push(c);
                }
                _ if c == delim && !set => return Ok(out),
                _ => out.push(c),
            }
        }
    }
    /// Compiles a regular expression; an empty one is the last again.
    fn regex(&mut self, source: &[u8], icase: bool) -> Parsed<usize> {
        if source.is_empty() {
            return self.last.ok_or("no hay expresión anterior");
        }
        let re = Regex::new(source, self.ere, icase).ok_or("expresión regular no válida")?;
        self.regexes.push(re);
        self.last = Some(self.regexes.len() - 1);
        Ok(self.regexes.len() - 1)
    }
    fn address(&mut self, second: bool) -> Parsed<Option<Address>> {
        Ok(Some(match self.peek() {
            Some(b'$') => {
                self.i += 1;
                Address::Last
            }
            Some(b'0'..=b'9') => {
                let n = self.number().ok_or("número no válido")?;
                if self.peek() == Some(b'~') && !second {
                    self.i += 1;
                    Address::Step(n, self.number().unwrap_or(0))
                } else {
                    Address::Line(n)
                }
            }
            Some(c @ (b'+' | b'~')) if second => {
                self.i += 1;
                let n = self.number().ok_or("número no válido")?;
                if c == b'+' {
                    Address::Plus(n)
                } else {
                    Address::Multiple(n)
                }
            }
            Some(c @ (b'/' | b'\\')) => {
                self.i += 1;
                let delim = if c == b'\\' {
                    self.i += 1;
                    *self.s.get(self.i - 1).ok_or("falta el delimitador")?
                } else {
                    b'/'
                };
                let source = self.part(delim, true)?;
                let icase = self.peek() == Some(b'I');
                self.i += usize::from(icase);
                Address::Match(self.regex(&source, icase)?)
            }
            _ => return Ok(None),
        }))
    }
    /// A label or file name: to the end of the line (labels also to a `;`).
    fn word(&mut self, label: bool) -> String {
        self.blanks();
        let start = self.i;
        while let Some(c) = self.peek() {
            if c == b'\n' || (label && matches!(c, b';' | b'}')) {
                break;
            }
            self.i += 1;
        }
        text(&self.s[start..self.i]).trim_end().into()
    }
    /// The text of `a`, `i` and `c`: after `a\` and a line break, or beside it.
    fn text(&mut self) -> Parsed<Vec<u8>> {
        self.blanks();
        if self.peek() == Some(b'\\') {
            self.i += 1;
            let start = self.i;
            self.blanks();
            if self.peek() == Some(b'\n') {
                self.i += 1;
            } else {
                self.i = start;
            }
        }
        let mut out = Vec::new();
        while let Some(c) = self.peek() {
            self.i += 1;
            match c {
                b'\n' => break,
                b'\\' => {
                    let Some(e) = self.peek() else { break };
                    self.i += 1;
                    out.push(if e == b't' { b'\t' } else { e });
                }
                _ => out.push(c),
            }
        }
        out.push(b'\n');
        Ok(out)
    }
    fn file(&mut self) -> Parsed<usize> {
        let name = self.word(false);
        if name.is_empty() {
            return Err("falta el nombre del archivo");
        }
        if let Some(at) = self.files.iter().position(|f| *f == name) {
            return Ok(at);
        }
        self.files.push(name);
        Ok(self.files.len() - 1)
    }

    fn parse(&mut self) -> Parsed<Vec<Command>> {
        let mut program: Vec<Command> = Vec::new();
        let mut open = Vec::new();
        let mut labels: Vec<(String, usize)> = Vec::new();
        let mut jumps: Vec<(usize, String)> = Vec::new();
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b';')) {
                self.i += 1;
            }
            if self.peek().is_none() {
                break;
            }
            let from = self.address(false)?;
            self.blanks();
            let mut to = None;
            if from.is_some() && self.peek() == Some(b',') {
                self.i += 1;
                self.blanks();
                to = Some(self.address(true)?.ok_or("falta la segunda dirección")?);
                self.blanks();
            }
            if matches!(from, Some(Address::Line(0))) && !matches!(to, Some(Address::Match(_))) {
                return Err("la línea 0 solo vale en 0,/expresión/");
            }
            let mut negate = false;
            while matches!(self.peek(), Some(b'!' | b' ')) {
                negate |= self.peek() == Some(b'!');
                self.i += 1;
            }
            let c = self.peek().ok_or("falta la orden")?;
            self.i += 1;
            let action = match c {
                b'#' => {
                    while self.peek().is_some_and(|c| c != b'\n') {
                        self.i += 1;
                    }
                    continue;
                }
                b'{' => {
                    open.push(program.len());
                    Action::Block(0)
                }
                b'}' => {
                    let start = open.pop().ok_or("} sin {")?;
                    let end = program.len();
                    program[start].action = Action::Block(end);
                    Action::End
                }
                b':' => {
                    let name = self.word(true);
                    if name.is_empty() {
                        return Err("etiqueta vacía");
                    }
                    labels.push((name, program.len()));
                    continue;
                }
                b'a' | b'i' | b'c' => Action::Text(c, self.text()?),
                b's' => self.substitute()?,
                b'y' => {
                    let delim = self.peek().ok_or("falta el delimitador")?;
                    self.i += 1;
                    let plain = |v: Vec<u8>| {
                        let mut out = Vec::new();
                        let mut i = 0;
                        while i < v.len() {
                            if v[i] == b'\\' && i + 1 < v.len() {
                                i += 1;
                                out.push(if v[i] == b'n' { b'\n' } else { v[i] });
                            } else {
                                out.push(v[i]);
                            }
                            i += 1;
                        }
                        out
                    };
                    let from = plain(self.part(delim, false)?);
                    let to = plain(self.part(delim, false)?);
                    if from.len() != to.len() {
                        return Err("y necesita dos textos igual de largos");
                    }
                    let mut map = alloc::boxed::Box::new([0u8; 256]);
                    for (i, slot) in map.iter_mut().enumerate() {
                        *slot = i as u8;
                    }
                    for (f, t) in from.into_iter().zip(to) {
                        map[usize::from(f)] = t;
                    }
                    Action::Translate(map)
                }
                b'b' | b't' | b'T' => {
                    jumps.push((program.len(), self.word(true)));
                    Action::Jump(c, 0)
                }
                b'q' | b'Q' => {
                    self.blanks();
                    Action::Quit(c, self.number().unwrap_or(0) as i32)
                }
                b'r' => Action::Read(self.word(false)),
                b'w' => Action::Write(self.file()?),
                b'd' | b'D' | b'p' | b'P' | b'n' | b'N' | b'h' | b'H' | b'g' | b'G' | b'x'
                | b'=' | b'l' | b'z' | b'F' => Action::Plain(c),
                _ => return Err("orden desconocida"),
            };
            if !matches!(action, Action::Block(_) | Action::Text(..)) {
                self.blanks();
                if !matches!(self.peek(), None | Some(b'\n' | b';' | b'}' | b'#')) {
                    return Err("sobra texto tras la orden");
                }
            }
            program.push(Command {
                from,
                to,
                negate,
                action,
                active: false,
                until: None,
            });
        }
        if !open.is_empty() {
            return Err("{ sin }");
        }
        let end = program.len();
        for (at, name) in jumps {
            let target = if name.is_empty() {
                end
            } else {
                labels
                    .iter()
                    .find(|l| l.0 == name)
                    .ok_or("etiqueta desconocida")?
                    .1
            };
            if let Action::Jump(_, to) = &mut program[at].action {
                *to = target;
            }
        }
        Ok(program)
    }

    fn substitute(&mut self) -> Parsed<Action> {
        let delim = self.peek().ok_or("falta el delimitador")?;
        if matches!(delim, b'\n' | b'\\') {
            return Err("delimitador no válido");
        }
        self.i += 1;
        let source = self.part(delim, true)?;
        let to = self.part(delim, false)?;
        let (mut global, mut nth, mut print, mut icase, mut file) = (false, 1, false, false, None);
        while let Some(c) = self.peek() {
            match c {
                b'g' => global = true,
                b'p' => print = true,
                b'i' | b'I' => icase = true,
                b'm' | b'M' => {}
                b'1'..=b'9' => {
                    nth = self.number().ok_or("número no válido")? as usize;
                    continue;
                }
                b'w' => {
                    self.i += 1;
                    file = Some(self.file()?);
                    break;
                }
                _ => break,
            }
            self.i += 1;
        }
        Ok(Action::Substitute {
            re: self.regex(&source, icase)?,
            to,
            global,
            nth,
            print,
            file,
        })
    }
}

/// Writes the replacement: `&`, `\1`, `\n` and the case changes `\U \L \u \l \E`.
fn expand(to: &[u8], line: &[u8], caps: &Caps, out: &mut Vec<u8>) {
    let (mut case, mut once) = (0u8, 0u8);
    let mut push = |bytes: &[u8], case: u8, once: &mut u8| {
        for &b in bytes {
            let how = if *once != 0 { *once } else { case };
            *once = 0;
            out.push(match how {
                b'U' | b'u' => b.to_ascii_uppercase(),
                b'L' | b'l' => b.to_ascii_lowercase(),
                _ => b,
            });
        }
    };
    let mut i = 0;
    while i < to.len() {
        let c = to[i];
        i += 1;
        let group = |n: usize| caps[n].map_or(&[][..], |(s, e)| &line[s..e]);
        match c {
            b'&' => push(group(0), case, &mut once),
            b'\\' if i < to.len() => {
                let e = to[i];
                i += 1;
                match e {
                    b'0'..=b'9' => push(group(usize::from(e - b'0')), case, &mut once),
                    b'U' | b'L' => case = e,
                    b'E' => case = 0,
                    b'u' | b'l' => once = e,
                    b'n' => push(b"\n", 0, &mut once),
                    b't' => push(b"\t", 0, &mut once),
                    _ => push(&[e], case, &mut once),
                }
            }
            _ => push(&[c], case, &mut once),
        }
    }
}

fn replace(line: &[u8], re: &Regex, to: &[u8], global: bool, nth: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut at, mut from, mut n, mut any) = (0, 0, 0, false);
    // Where the last match ended: an empty one right there does not count.
    let mut ended = None;
    while from <= line.len() {
        let Some(caps) = re.find(line, from) else {
            break;
        };
        let Some((s, e)) = caps[0] else { break };
        if s == e && ended == Some(s) {
            from = s + 1;
            continue;
        }
        n += 1;
        if n >= nth {
            out.extend_from_slice(&line[at..s]);
            expand(to, line, &caps, &mut out);
            at = e;
            any = true;
            if !global {
                break;
            }
        }
        ended = Some(e);
        from = if e > s { e } else { e + 1 };
    }
    if !any {
        return None;
    }
    out.extend_from_slice(&line[at..]);
    Some(out)
}

/// The lines of the files, one after another, knowing which is the last.
struct Lines<'a> {
    cmd: &'a str,
    files: Vec<&'a str>,
    next: usize,
    input: Option<Input>,
    ahead: Option<Vec<u8>>,
    end: u8,
    status: i32,
}

impl Lines<'_> {
    fn read(&mut self) -> Option<Vec<u8>> {
        loop {
            if let Some(input) = &mut self.input {
                let mut line = Vec::new();
                if input.until(self.end, &mut line) {
                    return Some(line);
                }
                if input.error != 0 {
                    self.status = fail(self.cmd, self.files[self.next - 1], input.error);
                }
                self.input = None;
            }
            let path = *self.files.get(self.next)?;
            self.next += 1;
            match Input::open(path) {
                Ok(input) => self.input = Some(input),
                Err(e) => {
                    fail(self.cmd, path, e);
                    self.status = 2;
                }
            }
        }
    }
    fn take(&mut self) -> Option<Vec<u8>> {
        let line = match self.ahead.take() {
            Some(line) => line,
            None => self.read()?,
        };
        self.ahead = self.read();
        Some(line)
    }
}

enum Sink<'a> {
    Screen(&'a mut Out),
    Memory(&'a mut Vec<u8>),
}

impl Sink<'_> {
    fn put(&mut self, bytes: &[u8]) {
        match self {
            Sink::Screen(out) => out.put(bytes),
            Sink::Memory(v) => v.extend_from_slice(bytes),
        }
    }
}

struct Machine<'a> {
    program: Vec<Command>,
    regexes: Vec<Regex>,
    /// Descriptors of the `w` files.
    files: Vec<usize>,
    lines: Lines<'a>,
    out: Sink<'a>,
    quiet: bool,
    number: u64,
    space: Vec<u8>,
    hold: Vec<u8>,
    /// Text and files to write once the line is done.
    queue: Vec<Vec<u8>>,
    replaced: bool,
}

/// How a cycle ended.
enum End {
    Next,
    /// `D`: again, without reading.
    Again,
    Quit(i32),
}

impl Machine<'_> {
    fn show(&mut self, bytes: &[u8]) {
        self.out.put(bytes);
        self.out.put(&[self.lines.end]);
    }
    fn at(&self, address: &Address) -> bool {
        match address {
            Address::Line(n) => self.number == *n,
            Address::Last => self.lines.ahead.is_none(),
            Address::Match(re) => self.regexes[*re].find(&self.space, 0).is_some(),
            Address::Step(first, 0) => self.number == *first,
            Address::Step(first, step) => {
                self.number >= *first && (self.number - first).is_multiple_of(*step)
            }
            Address::Plus(_) | Address::Multiple(_) => false,
        }
    }
    fn selected(&mut self, i: usize) -> bool {
        let c = &self.program[i];
        let Some(from) = &c.from else {
            return !c.negate;
        };
        let negate = c.negate;
        let Some(to) = &c.to else {
            return self.at(from) != negate;
        };
        let n = self.number;
        let (inside, active, until) = if c.active {
            let over = match (to, c.until) {
                (_, Some(line)) => n >= line,
                (Address::Line(line), _) => n >= *line,
                (to, _) => self.at(to),
            };
            // A range whose end already went by covers only its first line.
            let past = matches!(to, Address::Line(line) if n > *line);
            (!past, !over, c.until)
        } else if matches!(from, Address::Line(0)) && n == 1 {
            (true, !self.at(to), None)
        } else if self.at(from) {
            let until = match to {
                Address::Plus(k) => Some(n + k),
                Address::Multiple(0) => Some(n),
                Address::Multiple(k) => Some(n.next_multiple_of(*k)),
                Address::Line(line) => Some(*line),
                _ => None,
            };
            (true, until.is_none_or(|u| u > n), until)
        } else {
            (false, false, None)
        };
        let c = &mut self.program[i];
        (c.active, c.until) = (active, until);
        inside != negate
    }
    /// What waits for the end of the line: `a`, `r`.
    fn drain(&mut self) {
        for piece in core::mem::take(&mut self.queue) {
            self.out.put(&piece);
        }
    }
    fn cycle(&mut self) -> End {
        let mut i = 0;
        while i < self.program.len() {
            let here = i;
            i += 1;
            if !self.selected(here) {
                if let Action::Block(end) = self.program[here].action {
                    i = end;
                }
                continue;
            }
            match &self.program[here].action {
                Action::Block(_) | Action::End => {}
                Action::Text(b'a', t) => self.queue.push(t.clone()),
                Action::Text(b'i', t) => {
                    let t = t.clone();
                    self.out.put(&t);
                }
                Action::Text(_, t) => {
                    // A range is replaced as a whole, at its end.
                    let t = t.clone();
                    let c = &self.program[here];
                    if c.to.is_none() || c.negate || !c.active {
                        self.out.put(&t);
                    }
                    return End::Next;
                }
                Action::Substitute {
                    re,
                    to,
                    global,
                    nth,
                    print,
                    file,
                } => {
                    let new = replace(&self.space, &self.regexes[*re], to, *global, *nth);
                    if let Some(new) = new {
                        let (print, file) = (*print, *file);
                        self.space = new;
                        self.replaced = true;
                        if print {
                            let line = self.space.clone();
                            self.show(&line);
                        }
                        if let Some(f) = file {
                            self.save(f);
                        }
                    }
                }
                Action::Translate(map) => {
                    for b in &mut self.space {
                        *b = map[usize::from(*b)];
                    }
                }
                Action::Jump(kind, to) => {
                    let go = match kind {
                        b'b' => true,
                        b't' => core::mem::take(&mut self.replaced),
                        _ => !core::mem::take(&mut self.replaced),
                    };
                    if go {
                        i = *to;
                    }
                }
                Action::Quit(kind, code) => {
                    let (kind, code) = (*kind, *code);
                    if kind == b'q' {
                        self.finish_line();
                    }
                    return End::Quit(code);
                }
                Action::Read(path) => {
                    if let Ok(data) = read_all(path) {
                        self.queue.push(data);
                    }
                }
                Action::Write(f) => {
                    let f = *f;
                    self.save(f);
                }
                Action::Plain(c) => {
                    if let Some(end) = self.plain(*c) {
                        return end;
                    }
                }
            }
        }
        self.finish_line();
        End::Next
    }
    fn save(&mut self, file: usize) {
        let mut line = self.space.clone();
        line.push(b'\n');
        let _ = sys::write_all(self.files[file], &line);
    }
    fn finish_line(&mut self) {
        if !self.quiet {
            let line = core::mem::take(&mut self.space);
            self.show(&line);
            self.space = line;
        }
        self.drain();
    }
    fn plain(&mut self, c: u8) -> Option<End> {
        let first = |s: &[u8]| s.iter().position(|&b| b == b'\n');
        match c {
            b'd' => {
                self.drain();
                return Some(End::Next);
            }
            b'D' => {
                self.drain();
                let Some(at) = first(&self.space) else {
                    return Some(End::Next);
                };
                self.space.drain(..=at);
                return Some(End::Again);
            }
            b'p' => {
                let line = self.space.clone();
                self.show(&line);
            }
            b'P' => {
                let end = first(&self.space).unwrap_or(self.space.len());
                let line = self.space[..end].to_vec();
                self.show(&line);
            }
            b'n' | b'N' => {
                if self.lines.ahead.is_none() {
                    // GNU prints the line when there is no next one.
                    self.finish_line();
                    return Some(End::Quit(0));
                }
                if c == b'n' {
                    self.finish_line();
                    self.space.clear();
                } else {
                    self.drain();
                    self.space.push(b'\n');
                }
                let line = self.lines.take().unwrap_or_default();
                self.space.extend_from_slice(&line);
                self.number += 1;
            }
            b'h' => self.hold.clone_from(&self.space),
            b'g' => self.space.clone_from(&self.hold),
            b'H' | b'G' => {
                let (from, to) = if c == b'H' {
                    (&self.space, &mut self.hold)
                } else {
                    (&self.hold, &mut self.space)
                };
                to.push(b'\n');
                to.extend_from_slice(from);
            }
            b'x' => core::mem::swap(&mut self.space, &mut self.hold),
            b'=' => {
                let line = format!("{}\n", self.number);
                self.out.put(line.as_bytes());
            }
            b'z' => self.space.clear(),
            b'F' => {
                let at = self.lines.next.saturating_sub(1);
                let name = self.lines.files.get(at).copied().unwrap_or("-");
                self.show(name.as_bytes());
            }
            _ => {
                // `l`: the line with what cannot be seen written out.
                let mut line = Vec::new();
                for &b in &self.space {
                    match b {
                        b'\\' => line.extend_from_slice(b"\\\\"),
                        b'\n' => line.extend_from_slice(b"\\n"),
                        b'\t' => line.extend_from_slice(b"\\t"),
                        b' '..=b'~' => line.push(b),
                        _ => line.extend_from_slice(format!("\\{b:03o}").as_bytes()),
                    }
                }
                line.push(b'$');
                self.show(&line);
            }
        }
        None
    }
    fn run(&mut self) -> i32 {
        while let Some(line) = self.lines.take() {
            self.number += 1;
            self.space = line;
            self.replaced = false;
            loop {
                match self.cycle() {
                    End::Next => break,
                    End::Again => {}
                    End::Quit(code) => return code,
                }
            }
            if let Sink::Screen(out) = &self.out
                && out.failed()
            {
                break;
            }
        }
        0
    }
}

pub fn sed(a: &[&str]) -> i32 {
    // By hand: `-i` takes its suffix only when joined to it.
    let (mut quiet, mut ere, mut separate, mut end) = (false, false, false, b'\n');
    let mut suffix: Option<&str> = None;
    let mut script: Option<String> = None;
    let mut files = Vec::new();
    let mut add = |piece: &str| match &mut script {
        Some(s) => {
            s.push('\n');
            s.push_str(piece);
        }
        None => script = Some(piece.into()),
    };
    let mut i = 1;
    while i < a.len() {
        let word = a[i];
        i += 1;
        if word == "--" {
            files.extend_from_slice(&a[i..]);
            break;
        }
        if let Some(long) = word.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            match (name, value) {
                ("quiet" | "silent", _) => quiet = true,
                ("regexp-extended", _) => ere = true,
                ("separate", _) => separate = true,
                ("null-data", _) => end = 0,
                ("in-place", v) => suffix = Some(v.unwrap_or("")),
                ("expression", Some(v)) => add(v),
                _ => {
                    warn(a[0], &format!("opción no reconocida: '{word}'"));
                    return 1;
                }
            }
            continue;
        }
        if word.len() < 2 || !word.starts_with('-') {
            files.push(word);
            continue;
        }
        for (at, c) in word.char_indices().skip(1) {
            match c {
                'n' => quiet = true,
                'E' | 'r' => ere = true,
                's' => separate = true,
                'z' => end = 0,
                'u' => {}
                'i' => {
                    suffix = Some(&word[at + 1..]);
                    break;
                }
                'e' | 'f' => {
                    let value = if at + 1 < word.len() {
                        &word[at + 1..]
                    } else if i < a.len() {
                        i += 1;
                        a[i - 1]
                    } else {
                        warn(a[0], &format!("falta el valor de -{c}"));
                        return 1;
                    };
                    if c == 'e' {
                        add(value);
                    } else {
                        match read_all(value) {
                            Ok(data) => add(&text(data.strip_suffix(b"\n").unwrap_or(&data))),
                            Err(e) => return fail(a[0], value, e).max(4),
                        }
                    }
                    break;
                }
                _ => {
                    warn(a[0], &format!("opción no válida -- '{c}'"));
                    return 1;
                }
            }
        }
    }
    let script = match script {
        Some(s) => s,
        None if files.is_empty() => {
            warn(a[0], "falta el guion");
            return 1;
        }
        None => files.remove(0).into(),
    };
    quiet |= script == "#n" || script.starts_with("#n\n");
    if suffix.is_some() && files.is_empty() {
        warn(a[0], "-i necesita archivos");
        return 1;
    }
    // Without -i or -s all files are one stream; else each is its own.
    let groups: Vec<Vec<&str>> = if suffix.is_some() || separate {
        files.iter().map(|f| vec![*f]).collect()
    } else if files.is_empty() {
        vec![vec!["-"]]
    } else {
        vec![files]
    };
    let mut out = Out::new();
    let mut opened: Vec<(String, usize)> = Vec::new();
    let mut status = 0;
    for group in groups {
        let mut parser = Script {
            s: script.as_bytes(),
            i: 0,
            ere,
            regexes: Vec::new(),
            last: None,
            files: Vec::new(),
        };
        let program = match parser.parse() {
            Ok(program) => program,
            Err(why) => {
                warn(a[0], &format!("carácter {}: {why}", parser.i));
                return 1;
            }
        };
        let mut descriptors = Vec::new();
        for name in &parser.files {
            let fd = match opened.iter().find(|o| o.0 == *name) {
                Some(o) => o.1,
                None if name == "/dev/stdout" => 1,
                None => match create(name, 0o666) {
                    Ok(fd) => fd,
                    Err(e) => return fail(a[0], name, e),
                },
            };
            opened.push((name.clone(), fd));
            descriptors.push(fd);
        }
        let path = group[0];
        let mut result = Vec::new();
        let mut machine = Machine {
            program,
            regexes: parser.regexes,
            files: descriptors,
            lines: Lines {
                cmd: a[0],
                files: group,
                next: 0,
                input: None,
                ahead: None,
                end,
                status: 0,
            },
            out: if suffix.is_some() {
                Sink::Memory(&mut result)
            } else {
                Sink::Screen(&mut out)
            },
            quiet,
            number: 0,
            space: Vec::new(),
            hold: Vec::new(),
            queue: Vec::new(),
            replaced: false,
        };
        let code = machine.run();
        let failed = machine.lines.status;
        // With `q` the rest of a file edited in place stays as it was.
        let mut rest = Vec::new();
        if suffix.is_some() {
            while let Some(line) = machine.lines.take() {
                rest.extend_from_slice(&line);
                rest.push(end);
            }
        }
        result.extend_from_slice(&rest);
        if failed != 0 {
            status = failed;
        }
        if let Some(suffix) = suffix
            && failed == 0
        {
            // Write beside the file and rename, so a failure keeps the original.
            let tmp = format!("{path}.sed{}", sys::getpid());
            let written = sys::fstatat(AT_FDCWD, path, true).and_then(|st| {
                let fd = create(&tmp, st.mode & 0o7777)?;
                let r = sys::write_all(fd, &result);
                let _ = sys::close(fd);
                r?;
                if !suffix.is_empty() {
                    let kept = if suffix.contains('*') {
                        suffix.replace('*', super::files::base_name(path))
                    } else {
                        format!("{path}{suffix}")
                    };
                    sys::renameat(AT_FDCWD, path, AT_FDCWD, &kept)?;
                }
                sys::renameat(AT_FDCWD, &tmp, AT_FDCWD, path)
            });
            if let Err(e) = written {
                let _ = sys::unlinkat(AT_FDCWD, &tmp, false);
                status = fail(a[0], path, e);
            }
        }
        if code != 0 {
            status = code;
        }
    }
    out.finish(a[0], status)
}
