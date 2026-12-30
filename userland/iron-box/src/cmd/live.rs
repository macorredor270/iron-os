//! Full-screen tools and the ones that read `/proc` or the file system totals.

use super::files::{base_name, human, list};
use super::system::{duration_ms, pause, signal_number, spawn};
use super::text::opts;
use super::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Rows and columns of the terminal on `fd`.
pub fn window(fd: usize) -> (usize, usize) {
    const TIOCGWINSZ: usize = 0x5413;
    let mut size = [0u16; 4];
    let got = sys::ioctl(fd, TIOCGWINSZ, size.as_mut_ptr() as usize);
    match (got, size) {
        (Ok(_), [rows, cols, ..]) if rows > 1 && cols > 0 => (rows.into(), cols.into()),
        _ => (24, 80),
    }
}

/// The keyboard, in character mode until dropped.
pub struct Keys {
    fd: usize,
    saved: Option<sys::Termios>,
}

impl Keys {
    fn open() -> Keys {
        Keys::with(&["-icanon", "-echo", "-isig"])
    }
    /// Every key as it is, also the ones the terminal takes for itself.
    pub fn open_raw() -> Keys {
        Keys::with(&["-icanon", "-echo", "-isig", "-icrnl"])
    }
    fn with(words: &[&str]) -> Keys {
        // Standard input may be the text being paged.
        let fd = sys::openat(AT_FDCWD, "/dev/tty", O_RDONLY | O_CLOEXEC, 0).unwrap_or(2);
        let saved = sys::tcgetattr(fd).ok();
        if let Ok(mut raw) = sys::tcgetattr(fd) {
            for word in words {
                super::system::stty_word(word, &mut raw);
            }
            let _ = sys::tcsetattr(fd, &raw);
        }
        Keys { fd, saved }
    }
    /// Adds what was typed; when `rest` is set, only what comes right away.
    pub fn more(&self, input: &mut Vec<u8>, rest: bool) -> bool {
        let mut fds = [sys::PollFd {
            fd: self.fd as i32,
            events: 1,
            revents: 0,
        }];
        if rest && sys::ppoll(&mut fds, Some(20)) != Ok(1) {
            return false;
        }
        let mut buf = [0u8; 4096];
        match sys::read(self.fd, &mut buf) {
            Ok(n) if n > 0 => {
                input.extend_from_slice(&buf[..n]);
                true
            }
            _ => false,
        }
    }
    /// The next key sequence; `None` after `timeout_ms` or at end of input.
    fn read(&self, timeout_ms: Option<u64>) -> Option<Vec<u8>> {
        let mut fds = [sys::PollFd {
            fd: self.fd as i32,
            events: 1,
            revents: 0,
        }];
        if timeout_ms.is_some() && sys::ppoll(&mut fds, timeout_ms) != Ok(1) {
            return None;
        }
        let mut buf = [0u8; 8];
        match sys::read(self.fd, &mut buf) {
            Ok(n) if n > 0 => Some(buf[..n].to_vec()),
            _ => None,
        }
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        if let Some(saved) = &self.saved {
            let _ = sys::tcsetattr(self.fd, saved);
        }
        if self.fd > 2 {
            let _ = sys::close(self.fd);
        }
    }
}

/// At most `width` columns of a line, with tabs expanded and controls hidden.
pub fn screen_line(line: &[u8], width: usize) -> String {
    let mut out = String::new();
    let mut column = 0;
    for c in String::from_utf8_lossy(line).chars() {
        let step = if c == '\t' { 8 - column % 8 } else { 1 };
        if column + step > width {
            break;
        }
        match c {
            '\t' => out.extend(core::iter::repeat_n(' ', step)),
            c if c.is_control() => out.push('?'),
            c => out.push(c),
        }
        column += step;
    }
    out
}

pub fn less(a: &[&str]) -> i32 {
    // Colours always show; the rest of the usual flags are how it already works.
    let o = opts!(a, "NRrSFXiIeEqQmMnsgK");
    let numbers = o.has(b'N');
    if !sys::is_tty(1) {
        return super::text::head(&[&["head", "-n", "18446744073709551615"], &o.args[..]].concat());
    }
    if o.args.is_empty() && sys::is_tty(0) {
        warn(a[0], "falta el archivo");
        return 2;
    }
    let path = o.args.first().copied().unwrap_or("-");
    let mut input = match Input::open(path) {
        Ok(i) => i,
        Err(e) => return fail(a[0], path, e),
    };
    let keys = Keys::open();
    let mut lines: Vec<Vec<u8>> = Vec::new();
    let mut line = Vec::new();
    let mut top = 0;
    let mut pattern: Option<super::regex::Regex> = None;
    // Lines are read only as far as the screen needs.
    let mut load = |lines: &mut Vec<Vec<u8>>, want: usize| {
        while lines.len() < want && input.line(&mut line) {
            lines.push(line.clone());
        }
    };
    loop {
        let (rows, cols) = window(1);
        let page = rows - 1;
        load(&mut lines, top + page + 1);
        top = top.min(lines.len().saturating_sub(1));
        let mut out = Out::new();
        out.put(b"\x1b[H\x1b[2J");
        for i in top..top + page {
            match lines.get(i) {
                Some(l) if numbers => {
                    let l = screen_line(l, cols.saturating_sub(8));
                    out.line(format!("{:>7} {l}", i + 1).as_bytes());
                }
                Some(l) => out.line(screen_line(l, cols).as_bytes()),
                None => out.line(b"~"),
            }
        }
        let end = if top + page >= lines.len() {
            " (fin)"
        } else {
            ""
        };
        let status = format!("\x1b[7m{path} línea {}{end}, q sale\x1b[0m", top + 1);
        out.put(status.as_bytes());
        out.flush();
        let Some(key) = keys.read(None) else { break };
        let find = |lines: &mut Vec<Vec<u8>>,
                    load: &mut dyn FnMut(&mut Vec<Vec<u8>>, usize),
                    from: usize,
                    re: &super::regex::Regex| {
            let mut i = from;
            loop {
                load(lines, i + 1);
                match lines.get(i) {
                    Some(l) if re.find(l, 0).is_some() => return Some(i),
                    Some(_) => i += 1,
                    None => return None,
                }
            }
        };
        match key.as_slice() {
            b"q" | [3] => break,
            b" " | b"f" | b"\x1b[6~" => {
                if top + page < lines.len() {
                    top += page;
                }
            }
            b"b" | b"\x1b[5~" => top = top.saturating_sub(page),
            b"j" | b"\r" | b"\n" | b"\x1b[B" => {
                if top + page < lines.len() {
                    top += 1;
                }
            }
            b"k" | b"\x1b[A" => top = top.saturating_sub(1),
            b"g" => top = 0,
            b"G" => {
                load(&mut lines, usize::MAX);
                top = lines.len().saturating_sub(page);
            }
            b"/" => {
                let mut typed = Vec::new();
                let _ = sys::write_all(1, b"\r\x1b[K/");
                while let Some(k) = keys.read(None) {
                    match k.as_slice() {
                        b"\r" | b"\n" => break,
                        [127 | 8] => {
                            typed.pop();
                        }
                        [3 | 27] => {
                            typed.clear();
                            break;
                        }
                        k => typed.extend_from_slice(k),
                    }
                    let _ = sys::write_all(1, b"\r\x1b[K/");
                    let _ = sys::write_all(1, &typed);
                }
                pattern =
                    super::regex::Regex::new(&typed, false, false).filter(|_| !typed.is_empty());
                if let Some(re) = &pattern {
                    top = find(&mut lines, &mut load, top, re).unwrap_or(top);
                }
            }
            b"n" => {
                if let Some(re) = &pattern {
                    top = find(&mut lines, &mut load, top + 1, re).unwrap_or(top);
                }
            }
            _ => {}
        }
    }
    let _ = sys::write_all(1, b"\r\x1b[K");
    0
}

pub fn watch(a: &[&str]) -> i32 {
    let o = opts!(a, "+n:");
    let Some(interval) = duration_ms(o.get(b'n').unwrap_or("2")).map(|ms| ms.max(100)) else {
        warn(a[0], "intervalo no válido");
        return 2;
    };
    if o.args.is_empty() {
        warn(a[0], "uso: watch [-n segundos] orden");
        return 2;
    }
    loop {
        let header = format!(
            "\x1b[H\x1b[2JCada {}.{}s: {}\n\n",
            interval / 1000,
            interval % 1000 / 100,
            o.args.join(" ")
        );
        if let Err(e) = sys::write_all(1, header.as_bytes()) {
            return fail(a[0], "stdout", e);
        }
        let status = spawn(a[0], &o.args);
        // Not found, or the command was interrupted: stop.
        if status == 127 || status == 130 {
            return status;
        }
        if let Err(e) = pause(interval) {
            return fail(a[0], "nanosleep", e);
        }
    }
}

pub struct Process {
    pub pid: usize,
    pub ppid: usize,
    pub state: char,
    pub name: String,
    pub command: String,
    pub uid: u32,
    /// CPU time in 1/100 s.
    pub ticks: u64,
    pub rss_kib: u64,
}

/// `/proc/<pid>/stat`; the name is in parentheses and may hold anything.
pub fn parse_stat(data: &str) -> Option<Process> {
    let (head, tail) = data.rsplit_once(')')?;
    let (pid, name) = head.split_once(" (")?;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    // `fields[0]` is field 3 of proc(5).
    let at = |n: usize| fields.get(n - 3)?.parse::<u64>().ok();
    Some(Process {
        pid: pid.trim().parse().ok()?,
        ppid: at(4)? as usize,
        state: fields.first()?.chars().next()?,
        name: String::from(name),
        command: String::new(),
        uid: 0,
        ticks: at(14)? + at(15)?,
        rss_kib: at(24)? * 4,
    })
}

fn processes(cmd: &str) -> Result<Vec<Process>, i32> {
    let names = list("/proc").map_err(|e| fail(cmd, "/proc", e))?;
    let mut all: Vec<Process> = names
        .iter()
        .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        // A process may end while being read; it is then left out.
        .filter_map(|pid| {
            let read = |file: &str| read_all(&format!("/proc/{pid}/{file}")).ok();
            let mut p = parse_stat(&text(&read("stat")?))?;
            let cmdline = read("cmdline").unwrap_or_default();
            p.command = text(&cmdline).replace('\0', " ").trim_end().into();
            if p.command.is_empty() {
                p.command = format!("[{}]", p.name);
            }
            let status = text(&read("status").unwrap_or_default());
            p.uid = status
                .lines()
                .find_map(|l| {
                    l.strip_prefix("Uid:")?
                        .split_whitespace()
                        .next()?
                        .parse()
                        .ok()
                })
                .unwrap_or(0);
            Some(p)
        })
        .collect();
    if all.is_empty() {
        warn(cmd, "el kernel no muestra procesos en /proc");
        return Err(1);
    }
    all.sort_by_key(|p| p.pid);
    Ok(all)
}

fn row(p: &Process, extra: &str) -> String {
    format!(
        "{:>7} {:>7} {:>5} {} {:>8} {:>3}:{:02} {extra}{}",
        p.pid,
        p.ppid,
        p.uid,
        p.state,
        p.rss_kib,
        p.ticks / 6000,
        p.ticks / 100 % 60,
        p.command
    )
}

pub fn ps(a: &[&str]) -> i32 {
    // Every process is always listed; `-e`, `-f`, `aux` are accepted.
    let all = match processes(a[0]) {
        Ok(all) => all,
        Err(c) => return c,
    };
    let mut out = Out::new();
    out.line(b"    PID    PPID   UID S  RSS KiB   TIME COMMAND");
    for p in &all {
        out.line(row(p, "").as_bytes());
    }
    out.finish(a[0], 0)
}

pub fn killall(a: &[&str]) -> i32 {
    let mut names = &a[1..];
    let mut signal = 15;
    if let Some(spec) = names.first().and_then(|w| w.strip_prefix('-')) {
        let Some(n) = signal_number(spec) else {
            warn(a[0], &format!("señal desconocida: {spec}"));
            return 2;
        };
        (signal, names) = (n, &names[1..]);
    }
    if names.is_empty() {
        warn(a[0], "uso: killall [-señal] nombre...");
        return 2;
    }
    let all = match processes(a[0]) {
        Ok(all) => all,
        Err(c) => return c,
    };
    let own = sys::getpid();
    let mut status = 0;
    for &name in names {
        let mut found = false;
        for p in &all {
            let program = p.command.split(' ').next().unwrap_or("");
            if p.pid != own && (p.name == name || base_name(program) == name) {
                found = true;
                if let Err(e) = sys::kill(p.pid as isize, signal) {
                    status = fail(a[0], name, e);
                }
            }
        }
        if !found {
            warn(a[0], &format!("{name}: no hay ningún proceso"));
            status = 1;
        }
    }
    status
}

pub fn top(a: &[&str]) -> i32 {
    let o = opts!(a, "bn:d:");
    let Some(interval) = duration_ms(o.get(b'd').unwrap_or("2")).map(|ms| ms.max(100)) else {
        warn(a[0], "intervalo no válido");
        return 2;
    };
    let rounds = match o.get(b'n').map(|n| number(a[0], n)) {
        Some(Ok(n)) => n,
        Some(Err(c)) => return c,
        None if o.has(b'b') => 1,
        None => u64::MAX,
    };
    let keys = (!o.has(b'b') && sys::is_tty(0)).then(Keys::open);
    let mut before: Vec<(usize, u64)> = Vec::new();
    for round in 0..rounds {
        let mut all = match processes(a[0]) {
            Ok(all) => all,
            Err(c) => return c,
        };
        let now: Vec<(usize, u64)> = all.iter().map(|p| (p.pid, p.ticks)).collect();
        let used = |p: &Process| {
            let old = before
                .iter()
                .find(|b| b.0 == p.pid)
                .map_or(p.ticks, |b| b.1);
            p.ticks.saturating_sub(old)
        };
        all.sort_by_key(|p| (core::cmp::Reverse(used(p)), p.pid));
        let mut out = Out::new();
        let limit = if o.has(b'b') {
            usize::MAX
        } else {
            out.put(b"\x1b[H\x1b[2J");
            window(1).0.saturating_sub(3)
        };
        out.line(format!("{} procesos, q sale", all.len()).as_bytes());
        out.line(b"    PID    PPID   UID S  RSS KiB   TIME  %CPU COMMAND");
        for p in all.iter().take(limit) {
            // Ticks are 10 ms, so ticks * 1000 / interval is a percentage.
            let share = used(p) * 1000 / interval;
            let line = row(p, &format!("{share:>4}% "));
            out.line(screen_line(line.as_bytes(), window(1).1).as_bytes());
        }
        out.flush();
        if out.failed() {
            return out.finish(a[0], 1);
        }
        before = now;
        if round + 1 == rounds {
            break;
        }
        match &keys {
            Some(keys) => {
                if matches!(keys.read(Some(interval)).as_deref(), Some(b"q" | [3])) {
                    break;
                }
            }
            None => {
                let _ = pause(interval);
            }
        }
    }
    0
}

pub fn df(a: &[&str]) -> i32 {
    let o = opts!(a, "hk");
    let mounts: Vec<(String, String)> = if o.args.is_empty() {
        let table = read_all("/proc/mounts")
            .map(|d| text(&d))
            .unwrap_or_default();
        let listed: Vec<_> = table
            .lines()
            .filter_map(|l| {
                let mut f = l.split(' ');
                Some((String::from(f.next()?), String::from(f.next()?)))
            })
            .collect();
        if listed.is_empty() {
            [(String::from("root"), String::from("/"))].into()
        } else {
            listed
        }
    } else {
        o.args
            .iter()
            .map(|&p| (String::from(p), String::from(p)))
            .collect()
    };
    let mut out = Out::new();
    out.line(b"Filesystem         Size      Used     Avail Use% Mounted on");
    let mut status = 0;
    for (device, path) in mounts {
        let s = match sys::statfs(&path) {
            Ok(s) => s,
            Err(e) => {
                status = fail(a[0], &path, e);
                continue;
            }
        };
        // Pseudo file systems report no blocks.
        if s.blocks == 0 && o.args.is_empty() {
            continue;
        }
        let used = s.blocks.saturating_sub(s.free);
        let show = |blocks: u64| {
            let bytes = blocks.saturating_mul(s.block_size);
            if o.has(b'h') {
                human(bytes)
            } else {
                format!("{}", bytes / 1024)
            }
        };
        let percent = (used * 100).div_ceil((used + s.available).max(1));
        let line = format!(
            "{device:<14} {:>9} {:>9} {:>9} {percent:>3}% {path}",
            show(s.blocks),
            show(used),
            show(s.available)
        );
        out.line(line.as_bytes());
    }
    out.finish(a[0], status)
}

/// `mount [-t type] [device] [place]`, or the table with no operands.
pub fn mount(a: &[&str]) -> i32 {
    let o = opts!(a, "arwvt:o:");
    if o.args.is_empty() && !o.has(b'a') {
        let mut out = Out::new();
        let table = read_all("/proc/mounts")
            .map(|d| text(&d))
            .unwrap_or_default();
        for line in table.lines() {
            let f: Vec<&str> = line.split(' ').collect();
            if let [device, place, kind, options, ..] = f[..] {
                out.line(format!("{device} on {place} type {kind} ({options})").as_bytes());
            }
        }
        return out.finish(a[0], 0);
    }
    let (device, place) = match o.args[..] {
        [] => ("/dev/disk", "/mnt"),
        [one] if one.starts_with("/dev/") => (one, "/mnt"),
        [one] => ("/dev/disk", one),
        [device, place, ..] => (device, place),
    };
    let kind = o.get(b't').unwrap_or("");
    sys::mount(device, place, kind).map_or_else(|e| fail(a[0], device, e), |()| 0)
}

pub fn umount(a: &[&str]) -> i32 {
    let o = opts!(a, "flv");
    let places = if o.args.is_empty() {
        &["/mnt"][..]
    } else {
        &o.args[..]
    };
    let mut status = 0;
    for place in places {
        if let Err(e) = sys::sync().and_then(|()| sys::unmount(place)) {
            status = fail(a[0], place, e);
        }
    }
    status
}

pub fn sync(a: &[&str]) -> i32 {
    sys::sync().map_or_else(|e| fail(a[0], "sync", e), |()| 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_line_and_screen_line() {
        let fields = "1 (a) b) S 7 0 0 0 0 0 0 0 0 0 30 12 0 0 0 0 0 0 0 0 5 0";
        let p = parse_stat(&fields.replacen("1 ", "42 ", 1)).unwrap();
        assert_eq!((p.pid, p.name.as_str(), p.ppid), (42, "a) b", 7));
        assert_eq!((p.ticks, p.rss_kib), (42, 20));
        assert_eq!(screen_line(b"a\tb\x1b", 10), "a       b?");
    }
}
