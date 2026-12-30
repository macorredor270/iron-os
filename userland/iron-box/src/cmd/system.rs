//! System tools.

use super::files;
use super::text::opts;
use super::*;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

pub fn environment() -> Vec<&'static str> {
    iron_rt::envs().filter(|e| !e.is_empty()).collect()
}

pub fn lookup_env<'a>(env: &[&'a str], name: &str) -> Option<&'a str> {
    env.iter()
        .find_map(|e| e.strip_prefix(name)?.strip_prefix('='))
}

/// The program `name` means: itself with a `/`, else the first in `PATH`.
pub fn program(name: &str, env: &[&str]) -> Option<String> {
    if name.contains('/') {
        return Some(String::from(name));
    }
    let path = lookup_env(env, "PATH").unwrap_or("/bin:/usr/local/bin");
    path.split(':')
        .map(|d| files::join(if d.is_empty() { "." } else { d }, name))
        .find(|p| {
            files::stat(p).is_ok_and(|s| files::kind(&s) != sys::S_IFDIR && s.mode & 0o111 != 0)
        })
}

/// Replaces this process; only returns (with 126 or 127) on failure.
pub fn exec(cmd: &str, argv: &[&str], env: &[&str]) -> i32 {
    let Some(path) = program(argv[0], env) else {
        warn(cmd, &format!("{}: no encontrado", argv[0]));
        return 127;
    };
    let e = sys::execve_all(&path, argv, env);
    fail(cmd, &path, e);
    if e == sys::ENOENT { 127 } else { 126 }
}

/// Exit status of a finished child, as a shell reports it.
pub fn exit_code(status: i32) -> i32 {
    if status & 0x7f == 0 {
        status >> 8 & 0xff
    } else {
        128 + (status & 0x7f)
    }
}

/// Runs a program and returns its exit status.
pub fn spawn(cmd: &str, argv: &[&str]) -> i32 {
    match sys::fork() {
        Ok(0) => sys::exit_group(exec(cmd, argv, &environment())),
        Ok(pid) => match sys::waitpid(pid, 0) {
            Ok((_, status)) => exit_code(status),
            Err(e) => fail(cmd, "waitpid", e),
        },
        Err(e) => fail(cmd, "fork", e),
    }
}

pub fn which(a: &[&str]) -> i32 {
    let o = opts!(a, "");
    let env = environment();
    let mut out = Out::new();
    let mut status = i32::from(o.args.is_empty());
    for name in &o.args {
        match program(name, &env).filter(|p| files::stat(p).is_ok()) {
            Some(p) => out.line(p.as_bytes()),
            None => status = 1,
        }
    }
    out.finish(a[0], status)
}

/// `test` expressions: `-o` over `-a` over `!`, parentheses, unary and binary.
pub fn condition(w: &[&str], at: &mut usize, level: u8) -> Option<bool> {
    if level < 2 {
        let joiner = ["-o", "-a"][usize::from(level)];
        let mut value = condition(w, at, level + 1)?;
        while w.get(*at) == Some(&joiner) {
            *at += 1;
            let right = condition(w, at, level + 1)?;
            value = if level == 0 {
                value || right
            } else {
                value && right
            };
        }
        return Some(value);
    }
    let first = *w.get(*at)?;
    *at += 1;
    // A binary operator wins, so `test "$x" = !` works.
    if let (Some(&op), Some(&right)) = (w.get(*at), w.get(*at + 1)) {
        let numbers = || {
            Some((
                first.trim().parse::<i64>().ok()?,
                right.trim().parse::<i64>().ok()?,
            ))
        };
        let value = match op {
            "=" | "==" => Some(first == right),
            "!=" => Some(first != right),
            "-eq" => Some(numbers().map(|(l, r)| l == r)?),
            "-ne" => Some(numbers().map(|(l, r)| l != r)?),
            "-lt" => Some(numbers().map(|(l, r)| l < r)?),
            "-le" => Some(numbers().map(|(l, r)| l <= r)?),
            "-gt" => Some(numbers().map(|(l, r)| l > r)?),
            "-ge" => Some(numbers().map(|(l, r)| l >= r)?),
            _ => None,
        };
        if value.is_some() {
            *at += 2;
            return value;
        }
    }
    match first {
        "!" if *at < w.len() => condition(w, at, 2).map(|v| !v),
        "(" if *at < w.len() => {
            let value = condition(w, at, 0)?;
            (w.get(*at) == Some(&")")).then(|| {
                *at += 1;
                value
            })
        }
        "-n" | "-z" | "-e" | "-f" | "-d" | "-L" | "-h" | "-s" | "-r" | "-w" | "-x" | "-c"
            if *at < w.len() =>
        {
            let operand = w[*at];
            *at += 1;
            let st = if matches!(first, "-L" | "-h") {
                files::lstat(operand)
            } else {
                files::stat(operand)
            };
            Some(match (first, st) {
                ("-n", _) => !operand.is_empty(),
                ("-z", _) => operand.is_empty(),
                (_, Err(_)) => false,
                ("-f", Ok(s)) => files::kind(&s) == sys::S_IFREG,
                ("-d", Ok(s)) => files::kind(&s) == sys::S_IFDIR,
                ("-c", Ok(s)) => files::kind(&s) == sys::S_IFCHR,
                ("-L" | "-h", Ok(s)) => files::kind(&s) == sys::S_IFLNK,
                ("-s", Ok(s)) => s.size > 0,
                ("-x", Ok(s)) => s.mode & 0o111 != 0,
                _ => true,
            })
        }
        _ => Some(!first.is_empty()),
    }
}

pub fn test(a: &[&str]) -> i32 {
    let mut words = &a[1..];
    if a[0].ends_with('[') {
        let Some(rest) = words.strip_suffix(&["]"]) else {
            warn(a[0], "falta ]");
            return 2;
        };
        words = rest;
    }
    if words.is_empty() {
        return 1;
    }
    let mut at = 0;
    match condition(words, &mut at, 0) {
        Some(value) if at == words.len() => i32::from(!value),
        _ => {
            warn(a[0], "expresión no válida");
            2
        }
    }
}

pub fn ayuda(a: &[&str]) -> i32 {
    let mut out = Out::new();
    for (own, std, _, help) in TOOLS {
        out.line(format!("{own:<14}{std:<10}{help}").as_bytes());
    }
    out.finish(a[0], 0)
}

const SIGNALS: [(&str, usize); 11] = [
    ("HUP", 1),
    ("INT", 2),
    ("QUIT", 3),
    ("KILL", 9),
    ("USR1", 10),
    ("SEGV", 11),
    ("USR2", 12),
    ("PIPE", 13),
    ("TERM", 15),
    ("CONT", 18),
    ("STOP", 19),
];

/// `9`, `KILL` or `SIGKILL`.
pub fn signal_number(name: &str) -> Option<usize> {
    if let Ok(n) = name.parse() {
        return (n <= 64).then_some(n);
    }
    let name = name.strip_prefix("SIG").unwrap_or(name);
    SIGNALS.iter().find(|s| s.0 == name).map(|s| s.1)
}

pub fn kill(a: &[&str]) -> i32 {
    let mut args = &a[1..];
    let mut signal = 15;
    let spec = match args {
        ["-l", ..] => {
            let mut out = Out::new();
            for (name, n) in SIGNALS {
                out.line(format!("{n:>2} {name}").as_bytes());
            }
            return out.finish(a[0], 0);
        }
        ["-s", name, rest @ ..] => {
            args = rest;
            Some(*name)
        }
        [first, rest @ ..] if first.starts_with('-') && *first != "--" => {
            args = rest;
            Some(&first[1..])
        }
        _ => None,
    };
    if let Some(name) = spec {
        let Some(n) = signal_number(name) else {
            warn(a[0], &format!("señal desconocida: {name}"));
            return 2;
        };
        signal = n;
    }
    let args = args.strip_prefix(&["--"]).unwrap_or(args);
    if args.is_empty() {
        warn(a[0], "uso: kill [-señal] pid...");
        return 2;
    }
    let mut status = 0;
    for pid in args {
        match pid.parse::<isize>() {
            Ok(n) => {
                if let Err(e) = sys::kill(n, signal) {
                    status = fail(a[0], pid, e);
                }
            }
            Err(_) => {
                warn(a[0], &format!("pid no válido: {pid}"));
                status = 2;
            }
        }
    }
    status
}

fn proc_text(cmd: &str, path: &str) -> Result<String, i32> {
    read_all(path)
        .map(|d| text(&d))
        .map_err(|e| fail(cmd, path, e))
}

/// The number after `Name:` in `/proc/meminfo`, in KiB.
pub fn meminfo(data: &str, name: &str) -> u64 {
    data.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

pub fn free(a: &[&str]) -> i32 {
    let o = opts!(a, "hmk");
    let data = match proc_text(a[0], "/proc/meminfo") {
        Ok(d) => d,
        Err(c) => return c,
    };
    let show = |kib: u64| {
        if o.has(b'h') {
            files::human(kib * 1024)
        } else if o.has(b'm') {
            format!("{}", kib / 1024)
        } else {
            format!("{kib}")
        }
    };
    let mut out = Out::new();
    out.line(b"              total        used        free   available");
    for (label, total, free, available) in [
        ("Mem:", "MemTotal", "MemFree", "MemAvailable"),
        ("Swap:", "SwapTotal", "SwapFree", "SwapFree"),
    ] {
        let (t, f) = (meminfo(&data, total), meminfo(&data, free));
        let line = format!(
            "{label:<8}{:>11} {:>11} {:>11} {:>11}",
            show(t),
            show(t.saturating_sub(f)),
            show(f),
            show(meminfo(&data, available))
        );
        out.line(line.as_bytes());
    }
    out.finish(a[0], 0)
}

pub fn uptime_seconds(cmd: &str) -> Result<u64, i32> {
    let data = proc_text(cmd, "/proc/uptime")?;
    let whole = data.split(['.', ' ']).next().unwrap_or("");
    whole.parse().map_err(|_| {
        warn(cmd, "/proc/uptime ilegible");
        1
    })
}

pub fn uptime(a: &[&str]) -> i32 {
    let seconds = match uptime_seconds(a[0]) {
        Ok(s) => s,
        Err(c) => return c,
    };
    let (days, hours, minutes) = (seconds / 86400, seconds / 3600 % 24, seconds / 60 % 60);
    let mut out = Out::new();
    let line = format!("encendido {days} días, {hours:02}:{minutes:02}");
    out.line(line.as_bytes());
    out.finish(a[0], 0)
}

/// (year, month 1-12, day) of a day number counted from 1970-01-01.
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

const MONTHS: [&str; 12] = [
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
];
const DAYS: [&str; 7] = [
    "lunes",
    "martes",
    "miércoles",
    "jueves",
    "viernes",
    "sábado",
    "domingo",
];
const MONTHS_C: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS_C: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// Spanish is the system's language; the `C` and `en` locales get GNU's.
pub fn english() -> bool {
    let env = environment();
    ["LC_ALL", "LC_TIME", "LANG"]
        .iter()
        .find_map(|name| lookup_env(&env, name).filter(|v| !v.is_empty()))
        .is_some_and(|v| v == "C" || v == "POSIX" || v.starts_with("C.") || v.starts_with("en"))
}

pub fn month_name(month: u32) -> &'static str {
    let names = if english() { &MONTHS_C } else { &MONTHS };
    names[(month as usize + 11) % 12]
}

/// Seconds east of UTC at an instant, by `TZ` or `/etc/timezone`.
pub fn local_offset(seconds: i64) -> i64 {
    static READ: AtomicBool = AtomicBool::new(false);
    if !READ.swap(true, Ordering::Relaxed) {
        let env = environment();
        let name = match lookup_env(&env, "TZ").filter(|v| !v.is_empty()) {
            Some(name) => String::from(name),
            None => read_all("/etc/timezone").map_or_else(|_| String::new(), |d| text(&d)),
        };
        let name = name.trim().trim_start_matches(':');
        if !crate::zone::set_local(name) {
            // `CET-1CEST,...`: the zones that use those letters.
            let letters = name
                .find(|c: char| !c.is_ascii_alphabetic())
                .map_or(name, |end| &name[..end]);
            crate::zone::set_local(match letters {
                "CET" => "Europe/Madrid",
                "WET" => "Europe/Lisbon",
                "EET" => "Europe/Athens",
                "GMT" if name.contains("BST") => "Europe/London",
                "EST" => "America/New_York",
                "CST" => "America/Chicago",
                "MST" => "America/Denver",
                "PST" => "America/Los_Angeles",
                "JST" => "Asia/Tokyo",
                _ => "UTC",
            });
        }
    }
    crate::zone::local_offset(seconds.saturating_mul(1000)) * 60
}

/// From now on this process shows and reads dates in UTC (`date -u`).
fn use_utc() {
    local_offset(0);
    crate::zone::set_local("UTC");
}

/// `strftime` in the local zone.
pub fn format_date(seconds: i64, format: &str) -> String {
    let instant = seconds;
    let offset = local_offset(seconds);
    let seconds = seconds.saturating_add(offset);
    let days = seconds.div_euclid(86400);
    let rest = seconds.rem_euclid(86400);
    let (year, month, day) = civil(days);
    let weekday = (days + 3).rem_euclid(7) as usize;
    let (hour, minute, second) = (rest / 3600, rest / 60 % 60, rest % 60);
    let day_name = || {
        let names = if english() { &DAYS_C } else { &DAYS };
        names[weekday]
    };
    let short = |name: &str| name.chars().take(3).collect::<String>();
    let mut out = String::new();
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut spec = chars.next();
        // `%-d` and friends: no padding.
        let bare = spec == Some('-');
        if bare {
            spec = chars.next();
        }
        let mut piece = match spec {
            Some('Y') => format!("{year}"),
            Some('C') => format!("{:02}", year / 100),
            Some('y') => format!("{:02}", year % 100),
            Some('m') => format!("{month:02}"),
            Some('d') => format!("{day:02}"),
            Some('e') => format!("{day:>2}"),
            Some('H') => format!("{hour:02}"),
            Some('k') => format!("{hour:>2}"),
            Some('I') => format!("{:02}", (hour + 11) % 12 + 1),
            Some('l') => format!("{:>2}", (hour + 11) % 12 + 1),
            Some('p') => String::from(if hour < 12 { "AM" } else { "PM" }),
            Some('M') => format!("{minute:02}"),
            Some('S') => format!("{second:02}"),
            Some('N') => String::from("000000000"),
            Some('s') => format!("{instant}"),
            Some('F') => format!("{year}-{month:02}-{day:02}"),
            Some('D') => format!("{month:02}/{day:02}/{:02}", year % 100),
            Some('T') => format!("{hour:02}:{minute:02}:{second:02}"),
            Some('R') => format!("{hour:02}:{minute:02}"),
            Some('j') => format!("{:03}", days - days_from_civil(year, 1, 1) + 1),
            Some('u') => format!("{}", weekday + 1),
            Some('w') => format!("{}", (weekday + 1) % 7),
            Some('A') => String::from(day_name()),
            Some('a') => short(day_name()),
            Some('B') => String::from(month_name(month)),
            Some('b' | 'h') => short(month_name(month)),
            Some('Z') => crate::zone::abbreviation(instant.saturating_mul(1000)),
            Some('z' | ':') => {
                let colon = if spec == Some(':') {
                    chars.next();
                    ":"
                } else {
                    ""
                };
                let sign = if offset < 0 { '-' } else { '+' };
                let minutes = offset.abs() / 60;
                format!("{sign}{:02}{colon}{:02}", minutes / 60, minutes % 60)
            }
            Some('P') => String::from(if hour < 12 { "am" } else { "pm" }),
            Some('c') => format_date(instant, "%a %b %e %H:%M:%S %Y"),
            Some('x') => format!("{month:02}/{day:02}/{:02}", year % 100),
            Some('X') => format!("{hour:02}:{minute:02}:{second:02}"),
            Some('r') => format_date(instant, "%I:%M:%S %p"),
            Some('q') => format!("{}", (month + 2) / 3),
            Some('U') => format!(
                "{:02}",
                (days - days_from_civil(year, 1, 1) + 7 - (weekday as i64 + 1) % 7) / 7
            ),
            Some('W') => format!(
                "{:02}",
                (days - days_from_civil(year, 1, 1) + 7 - weekday as i64) / 7
            ),
            // The week of the year that holds this week's Thursday.
            Some(kind @ ('V' | 'G' | 'g')) => {
                let thursday = days - weekday as i64 + 3;
                let (of, ..) = civil(thursday);
                match kind {
                    'V' => format!("{:02}", (thursday - days_from_civil(of, 1, 1)) / 7 + 1),
                    'G' => format!("{of}"),
                    _ => format!("{:02}", of % 100),
                }
            }
            Some('%') => String::from("%"),
            Some('n') => String::from("\n"),
            Some('t') => String::from("\t"),
            Some(other) => format!("%{other}"),
            None => String::from("%"),
        };
        if bare {
            let trimmed = piece.trim_start_matches([' ', '0']);
            piece = String::from(if trimmed.is_empty() { "0" } else { trimmed });
        }
        out.push_str(&piece);
    }
    out
}

pub fn now() -> i64 {
    sys::clock_gettime(0).map_or(0, |t| t.sec as i64)
}

/// `@seconds`, `[YYYY-MM-DD] [HH:MM[:SS]]`, `now`, `yesterday`, weekdays and
/// steps such as `+2 days`, `next month` or `3 hours ago`, in the local zone
/// unless the text ends in `UTC`, `Z` or `+HH:MM`.
pub fn parse_date(text: &str) -> Option<i64> {
    let text = text.trim();
    if let Some(seconds) = text.strip_prefix('@') {
        return seconds.split('.').next()?.parse().ok();
    }
    let number =
        |s: &str, low: i64, high: i64| s.parse::<i64>().ok().filter(|n| (low..=high).contains(n));
    let (year, month, day) = civil((now() + local_offset(now())).div_euclid(86400));
    let mut date = (year, i64::from(month), i64::from(day));
    let mut clock = (now() + local_offset(now())).rem_euclid(86400);
    let (mut dated, mut zone) = (false, None);
    let (mut months, mut seconds) = (0i64, 0i64);
    // `2024-01-02T03:04:05Z` has its parts joined.
    let mut spaced = String::new();
    let mut previous = ' ';
    for (i, c) in text.char_indices() {
        let next = text[i + c.len_utf8()..].chars().next().unwrap_or(' ');
        if c == 'T' && previous.is_ascii_digit() && next.is_ascii_digit() {
            spaced.push(' ');
        } else if c == 'Z' && previous.is_ascii_digit() {
            spaced.push_str(" UTC");
        } else if matches!(c, '+' | '-')
            && spaced.rsplit(' ').next().is_some_and(|w| w.contains(':'))
        {
            spaced.push_str(" zone");
            spaced.push(c);
        } else {
            spaced.push(c);
        }
        previous = c;
    }
    let words: Vec<String> = spaced
        .split([' ', ','])
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let named = |names: &[&str; 12], word: &str| {
        names
            .iter()
            .position(|n| word.len() >= 3 && n.to_lowercase().starts_with(word))
    };
    let mut at = 0;
    while let Some(word) = words.get(at).map(String::as_str) {
        at += 1;
        let next = words.get(at).map(String::as_str);
        if let Some(offset) = word.strip_prefix("zone") {
            let digits = offset[1..].replace(':', "");
            let n: i64 = digits.parse().ok()?;
            let minutes = if digits.len() <= 2 {
                n * 60
            } else {
                n / 100 * 60 + n % 100
            };
            zone = Some(
                if offset.starts_with('-') {
                    -minutes
                } else {
                    minutes
                } * 60,
            );
        } else if matches!(word, "utc" | "gmt" | "z") {
            zone = Some(0);
        } else if matches!(word, "now" | "today" | "of" | "at" | "+") {
        } else if word == "yesterday" || word == "tomorrow" {
            seconds += if word == "tomorrow" { 86400 } else { -86400 };
        } else if word == "midnight" || word == "noon" {
            (clock, dated) = (if word == "noon" { 43200 } else { 0 }, true);
        } else if word.contains(':') {
            let mut parts = word.split(':');
            clock = number(parts.next()?, 0, 24)? * 3600 + number(parts.next()?, 0, 59)? * 60;
            if let Some(s) = parts.next() {
                clock += number(s.split('.').next()?, 0, 60)?;
            }
            match next {
                Some("pm") if clock < 43200 => (clock, at) = (clock + 43200, at + 1),
                Some("am") if clock >= 43200 => (clock, at) = (clock - 43200, at + 1),
                Some("am" | "pm") => at += 1,
                _ => {}
            }
            dated = true;
        } else if word[1..].contains(['-', '/']) {
            let parts: Vec<&str> = word.split(['-', '/']).collect();
            let [a, b, c] = parts[..] else { return None };
            date = if word.contains('/') && a.len() <= 2 {
                (number(c, 1, 9999)?, number(a, 1, 12)?, number(b, 1, 31)?)
            } else {
                (number(a, 1, 9999)?, number(b, 1, 12)?, number(c, 1, 31)?)
            };
            if !dated {
                (clock, dated) = (0, true);
            }
        } else if word.len() == 8 && word.bytes().all(|b| b.is_ascii_digit()) {
            date = (
                number(&word[..4], 1, 9999)?,
                number(&word[4..6], 1, 12)?,
                number(&word[6..], 1, 31)?,
            );
            if !dated {
                (clock, dated) = (0, true);
            }
        } else if let Some(month) = named(&MONTHS_C, word) {
            // `2 Jan 2024`, `Jan 2 2024`
            date.1 = month as i64 + 1;
            date.2 = 1;
            if let Some(day) = at.checked_sub(2).and_then(|i| number(&words[i], 1, 31)) {
                date.2 = day;
            } else if let Some(day) = next.and_then(|w| number(w, 1, 31)) {
                (date.2, at) = (day, at + 1);
            }
            if let Some(year) = words.get(at).and_then(|w| number(w, 1000, 9999)) {
                (date.0, at) = (year, at + 1);
            }
            if !dated {
                (clock, dated) = (0, true);
            }
        } else if next.and_then(|w| named(&MONTHS_C, w)).is_some() && number(word, 1, 31).is_some()
        {
            // The month that follows takes this day.
        } else {
            let (count, unit) = match word {
                "next" => (1, next),
                "last" => (-1, next),
                word => match word.parse::<i64>() {
                    Ok(count) => (count, next),
                    Err(_) => (1, Some(word)),
                },
            };
            let unit = unit?;
            if unit != word {
                at += 1;
            }
            let count = if words.get(at).is_some_and(|w| w == "ago") {
                at += 1;
                -count
            } else {
                count
            };
            match unit.trim_end_matches('s') {
                "sec" | "second" => seconds += count,
                "min" | "minute" => seconds += count.checked_mul(60)?,
                "hour" => seconds += count.checked_mul(3600)?,
                "day" => seconds += count.checked_mul(86400)?,
                "week" => seconds += count.checked_mul(7 * 86400)?,
                "fortnight" => seconds += count.checked_mul(14 * 86400)?,
                "month" => months += count,
                "year" => months += count.checked_mul(12)?,
                _ => {
                    let wanted = DAYS_C
                        .iter()
                        .position(|d| unit.len() >= 3 && d.to_lowercase().starts_with(unit))?;
                    let today = days_from_civil(date.0, date.1 as u32, date.2 as u32);
                    let ahead = (wanted as i64 - (today + 3)).rem_euclid(7);
                    let ahead = match (word, ahead) {
                        ("last", ahead) => ahead - 7,
                        ("next", 0) => 7,
                        (_, ahead) => ahead,
                    };
                    seconds += ahead * 86400;
                    if !dated {
                        (clock, dated) = (0, true);
                    }
                }
            }
        }
    }
    let index = date.0 * 12 + date.1 - 1 + months;
    let (year, month) = (index.div_euclid(12), index.rem_euclid(12) as u32 + 1);
    let days = days_from_civil(year, month, 1) + date.2 - 1;
    let local = days.checked_mul(86400)?.checked_add(clock)?;
    let offset = zone.unwrap_or_else(|| local_offset(local - local_offset(local)));
    (local - offset).checked_add(seconds)
}

pub fn date(a: &[&str]) -> i32 {
    let long = [
        ("utc", 'u'),
        ("universal", 'u'),
        ("date", 'd'),
        ("reference", 'r'),
        ("rfc-email", 'R'),
    ];
    let o = match Opts::parse_long(a, "ud:r:RI", &long) {
        Ok(o) => o,
        Err(code) => return code,
    };
    if o.has(b'u') {
        use_utc();
    }
    let format = match o.args.as_slice() {
        [] if o.has(b'R') => "%a, %d %b %Y %T %z",
        [] if o.has(b'I') => "%F",
        [] if english() => "%a %b %e %T %Z %Y",
        [] => "%a %e %b %Y %T %Z",
        [f] if f.starts_with('+') => &f[1..],
        _ => {
            warn(
                a[0],
                "no se puede cambiar la hora: date [-u] [-d fecha | -r archivo] [+formato]",
            );
            return 1;
        }
    };
    let when = if let Some(text) = o.get(b'd') {
        let Some(when) = parse_date(text) else {
            warn(a[0], &format!("fecha no válida '{text}'"));
            return 1;
        };
        when
    } else if let Some(path) = o.get(b'r') {
        match files::stat(path) {
            Ok(st) => st.mtime_sec as i64,
            Err(e) => return fail(a[0], path, e),
        }
    } else {
        now()
    };
    let mut out = Out::new();
    out.line(format_date(when, format).as_bytes());
    out.finish(a[0], 0)
}

/// `2`, `0.5`, `3m`, `1h`, `1d` in milliseconds.
pub fn duration_ms(text: &str) -> Option<u64> {
    let (digits, unit) = match text.bytes().last()? {
        b's' => (&text[..text.len() - 1], 1),
        b'm' => (&text[..text.len() - 1], 60),
        b'h' => (&text[..text.len() - 1], 3600),
        b'd' => (&text[..text.len() - 1], 86400),
        _ => (text, 1),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let mut ms = if whole.is_empty() {
        0
    } else {
        whole.parse::<u64>().ok()?.checked_mul(1000)?
    };
    let mut place = 100;
    for c in fraction.chars() {
        ms += u64::from(c.to_digit(10)?) * place;
        place /= 10;
    }
    ms.checked_mul(unit)
}

pub fn pause(ms: u64) -> Result<(), i64> {
    let now = sys::clock_gettime(1)?;
    let nanos = now.nsec as i64 + (ms % 1000) as i64 * 1_000_000;
    let seconds = now.sec as i64 + (ms / 1000) as i64 + nanos / 1_000_000_000;
    // Stopping and resuming the command (Ctrl-Z, `fg`) ends the call early.
    loop {
        match sys::clock_nanosleep(1, sys::TIMER_ABSTIME, seconds, nanos % 1_000_000_000) {
            Err(sys::EINTR) => {}
            done => return done,
        }
    }
}

pub fn sleep(a: &[&str]) -> i32 {
    let total: Option<u64> = a[1..]
        .iter()
        .try_fold(0u64, |sum, s| sum.checked_add(duration_ms(s)?));
    let Some(ms) = total.filter(|_| a.len() > 1) else {
        if a[1..] == ["infinity"] {
            loop {
                let _ = pause(86_400_000);
            }
        }
        warn(a[0], "uso: sleep segundos[smhd]...");
        return 1;
    };
    pause(ms).map_or_else(|e| fail(a[0], "nanosleep", e), |()| 0)
}

pub fn monotonic_ms() -> u64 {
    sys::clock_gettime(1).map_or(0, |t| t.sec as u64 * 1000 + t.nsec as u64 / 1_000_000)
}

pub fn time(a: &[&str]) -> i32 {
    if a.len() < 2 {
        warn(a[0], "uso: time orden [argumentos]");
        return 2;
    }
    let start = monotonic_ms();
    let status = spawn(a[0], &a[1..]);
    let ms = monotonic_ms().saturating_sub(start);
    let line = format!("\nreal {}.{:03}s\n", ms / 1000, ms % 1000);
    let _ = sys::write_all(2, line.as_bytes());
    status
}

pub fn timeout(a: &[&str]) -> i32 {
    let o = opts!(a, "+s:");
    let signal = signal_number(o.get(b's').unwrap_or("TERM"));
    let (Some((limit, command)), Some(signal)) = (o.args.split_first(), signal) else {
        warn(a[0], "uso: timeout [-s señal] tiempo orden");
        return 125;
    };
    let Some(limit) = duration_ms(limit).filter(|_| !command.is_empty()) else {
        warn(a[0], "uso: timeout [-s señal] tiempo orden");
        return 125;
    };
    let child = match sys::fork() {
        Ok(0) => sys::exit_group(exec(a[0], command, &environment())),
        Ok(pid) => pid,
        Err(e) => return fail(a[0], "fork", e),
    };
    let deadline = monotonic_ms().saturating_add(limit);
    let mut expired = false;
    loop {
        match sys::waitpid(child, sys::WNOHANG) {
            Ok((0, _)) => {}
            Ok(_) if expired => return 124,
            Ok((_, status)) => return exit_code(status),
            Err(e) => return fail(a[0], "waitpid", e),
        }
        if !expired && limit != 0 && monotonic_ms() >= deadline {
            expired = true;
            if let Err(e) = sys::kill(child, signal) {
                return fail(a[0], "kill", e);
            }
        }
        let _ = pause(10);
    }
}

pub fn nohup(a: &[&str]) -> i32 {
    if a.len() < 2 {
        warn(a[0], "uso: nohup orden [argumentos]");
        return 125;
    }
    // SIGHUP ignored (SIG_IGN) stays ignored across execve.
    if let Err(e) = sys::sigaction(1, 1, 0) {
        return fail(a[0], "sigaction", e);
    }
    if sys::is_tty(1) {
        let flags = sys::O_WRONLY | sys::O_CREAT | sys::O_APPEND;
        let opened = sys::openat(AT_FDCWD, "nohup.out", flags, 0o600)
            .and_then(|fd| sys::dup2(fd, 1).map(|_| ()));
        if let Err(e) = opened {
            return fail(a[0], "nohup.out", e);
        }
        warn(a[0], "la salida va a nohup.out");
    }
    exec(a[0], &a[1..], &environment())
}

pub fn env(a: &[&str]) -> i32 {
    let mut env = environment();
    let mut out = Out::new();
    // printenv NAME...
    if a[0].ends_with("printenv") || a[0].ends_with("verentorno") {
        if a.len() > 1 {
            let mut status = 0;
            for name in &a[1..] {
                match lookup_env(&env, name) {
                    Some(value) => out.line(value.as_bytes()),
                    None => status = 1,
                }
            }
            return out.finish(a[0], status);
        }
    } else {
        let mut i = 1;
        while let Some(&word) = a.get(i) {
            let name = if word == "-i" {
                env.clear();
                None
            } else if word == "-u" {
                i += 1;
                a.get(i).copied()
            } else if let Some((name, _)) = word.split_once('=') {
                Some(name)
            } else {
                break;
            };
            if let Some(name) = name {
                env.retain(|e| e.split('=').next() != Some(name));
                if word.contains('=') {
                    env.push(word);
                }
            }
            i += 1;
        }
        if i < a.len() {
            return exec(a[0], &a[i..], &env);
        }
    }
    for entry in env {
        out.line(entry.as_bytes());
    }
    out.finish(a[0], 0)
}

/// Name for `id` in `/etc/passwd` or `/etc/group`, else the number.
pub fn name_of(database: &str, id: u32) -> String {
    let data = read_all(database).map(|d| text(&d)).unwrap_or_default();
    data.lines()
        .find_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            (fields.nth(1)?.parse() == Ok(id)).then(|| String::from(name))
        })
        .unwrap_or_else(|| match id {
            0 => String::from("root"),
            _ => format!("{id}"),
        })
}

pub fn id(a: &[&str]) -> i32 {
    let o = opts!(a, "ugGn");
    let (uid, gid) = (sys::getuid(), sys::getgid());
    let mut groups = [0u32; 64];
    let count = sys::getgroups(&mut groups).unwrap_or(0);
    let mut all: Vec<u32> = [gid].to_vec();
    all.extend(groups[..count].iter().filter(|&&g| g != gid));
    let show = |database: &str, n: u32| {
        if o.has(b'n') {
            name_of(database, n)
        } else {
            format!("{n}")
        }
    };
    let line = if o.has(b'u') {
        show("/etc/passwd", uid)
    } else if o.has(b'g') {
        show("/etc/group", gid)
    } else if o.has(b'G') {
        let names: Vec<String> = all.iter().map(|&g| show("/etc/group", g)).collect();
        names.join(" ")
    } else {
        let full = |database: &str, n| format!("{n}({})", name_of(database, n));
        let groups: Vec<String> = all.iter().map(|&g| full("/etc/group", g)).collect();
        format!(
            "uid={} gid={} groups={}",
            full("/etc/passwd", uid),
            full("/etc/group", gid),
            groups.join(",")
        )
    };
    let mut out = Out::new();
    out.line(line.as_bytes());
    out.finish(a[0], 0)
}

pub fn user_name() -> String {
    name_of("/etc/passwd", sys::geteuid())
}

pub fn whoami(a: &[&str]) -> i32 {
    let mut out = Out::new();
    out.line(user_name().as_bytes());
    out.finish(a[0], 0)
}

pub fn hostname(a: &[&str]) -> i32 {
    if a.len() > 1 {
        warn(a[0], "solo muestra el nombre");
        return 2;
    }
    match sys::uname() {
        Ok(u) => {
            let mut out = Out::new();
            out.line(sys::UtsName::field_str(&u.nodename).as_bytes());
            out.finish(a[0], 0)
        }
        Err(e) => fail(a[0], "uname", e),
    }
}

pub fn processors() -> Result<u32, i64> {
    let mut mask = [0u8; 128];
    let n = sys::sched_getaffinity(&mut mask)?;
    Ok(mask.iter().take(n).map(|b| b.count_ones()).sum())
}

pub fn nproc(a: &[&str]) -> i32 {
    match processors() {
        Ok(n) => {
            let mut out = Out::new();
            out.line(format!("{n}").as_bytes());
            out.finish(a[0], 0)
        }
        Err(e) => fail(a[0], "sched_getaffinity", e),
    }
}

pub fn clear(a: &[&str]) -> i32 {
    let mut out = Out::new();
    out.put(b"\x1b[H\x1b[2J\x1b[3J");
    out.finish(a[0], 0)
}

const ISIG: u32 = 0o1;
const ICANON: u32 = 0o2;
const ECHO: u32 = 0o10;
const ICRNL: u32 = 0o400;
const OPOST: u32 = 0o1;

/// Applies one `stty` word; `false` when unknown.
pub fn stty_word(word: &str, t: &mut sys::Termios) -> bool {
    let (on, name) = match word.strip_prefix('-') {
        Some(rest) => (false, rest),
        None => (true, word),
    };
    let set = |flags: &mut u32, bit: u32, on: bool| {
        *flags = if on { *flags | bit } else { *flags & !bit };
    };
    match name {
        "echo" => set(&mut t.lflag, ECHO, on),
        "icanon" => set(&mut t.lflag, ICANON, on),
        "isig" => set(&mut t.lflag, ISIG, on),
        "icrnl" => set(&mut t.iflag, ICRNL, on),
        "opost" => set(&mut t.oflag, OPOST, on),
        "raw" | "cooked" | "sane" => {
            let cooked = (name != "raw") == on;
            set(&mut t.lflag, ICANON | ISIG, cooked);
            set(&mut t.iflag, ICRNL, cooked);
            set(&mut t.oflag, OPOST, cooked);
            if name == "sane" {
                set(&mut t.lflag, ECHO, true);
            }
        }
        _ => return false,
    }
    true
}

pub fn stty(a: &[&str]) -> i32 {
    let mut t = match sys::tcgetattr(0) {
        Ok(t) => t,
        Err(e) => return fail(a[0], "stdin", e),
    };
    let words = &a[1..];
    if words.is_empty() || words == ["-a"] {
        let flag = |on: bool, name: &str| format!("{}{name}", if on { "" } else { "-" });
        let line = [
            flag(t.lflag & ECHO != 0, "echo"),
            flag(t.lflag & ICANON != 0, "icanon"),
            flag(t.lflag & ISIG != 0, "isig"),
            flag(t.iflag & ICRNL != 0, "icrnl"),
            flag(t.oflag & OPOST != 0, "opost"),
        ]
        .join(" ");
        let mut out = Out::new();
        out.line(line.as_bytes());
        return out.finish(a[0], 0);
    }
    for word in words {
        if !stty_word(word, &mut t) {
            warn(a[0], &format!("ajuste no válido: {word}"));
            return 2;
        }
    }
    sys::tcsetattr(0, &t).map_or_else(|e| fail(a[0], "stdin", e), |()| 0)
}

pub fn reset(a: &[&str]) -> i32 {
    if let Ok(mut t) = sys::tcgetattr(0) {
        stty_word("sane", &mut t);
        if let Err(e) = sys::tcsetattr(0, &t) {
            return fail(a[0], "stdin", e);
        }
    }
    let mut out = Out::new();
    out.put(b"\x1bc\x1b[0m\x1b[?25h");
    out.finish(a[0], 0)
}

pub fn tty(a: &[&str]) -> i32 {
    let mut out = Out::new();
    if !sys::is_tty(0) {
        out.line(b"not a tty");
        return out.finish(a[0], 1);
    }
    let name = files::read_link("/proc/self/fd/0").unwrap_or_else(|_| String::from("/dev/tty"));
    out.line(name.as_bytes());
    out.finish(a[0], 0)
}

/// `expr` evaluator: `|`, `&`, comparisons, `+ -`, `* / %`, `:`, parentheses.
pub fn expression(w: &[&str], at: &mut usize, level: usize) -> Result<String, &'static str> {
    const LEVELS: [&[&str]; 6] = [
        &["|"],
        &["&"],
        &["=", "!=", "<", "<=", ">", ">="],
        &["+", "-"],
        &["*", "/", "%"],
        &[":"],
    ];
    if level == LEVELS.len() {
        let word = *w.get(*at).ok_or("falta un operando")?;
        *at += 1;
        let mut operand = || {
            *at += 1;
            w.get(*at - 1).copied()
        };
        match word {
            "length" => {
                if let Some(s) = operand() {
                    return Ok(s.chars().count().to_string());
                }
                *at -= 1;
            }
            "substr" => {
                if let (Some(s), Some(from), Some(count)) = (operand(), operand(), operand()) {
                    let from = from.parse().unwrap_or(0usize);
                    let count = count.parse().unwrap_or(0usize);
                    let part = s.chars().skip(from.wrapping_sub(1)).take(count);
                    return Ok(if from == 0 {
                        String::new()
                    } else {
                        part.collect()
                    });
                }
                return Err("substr necesita cadena, inicio y longitud");
            }
            "index" => {
                if let (Some(s), Some(set)) = (operand(), operand()) {
                    let found = s.chars().position(|c| set.contains(c));
                    return Ok(found.map_or(0, |i| i + 1).to_string());
                }
                return Err("index necesita cadena y caracteres");
            }
            "match" => {
                if let (Some(s), Some(pattern)) = (operand(), operand()) {
                    return expression(&[s, ":", pattern], &mut 0, 5);
                }
                return Err("match necesita cadena y patrón");
            }
            "+" => {
                return operand().map(String::from).ok_or("falta un operando");
            }
            _ => {}
        }
        if word != "(" {
            return Ok(String::from(word));
        }
        let value = expression(w, at, 0)?;
        if w.get(*at) != Some(&")") {
            return Err("falta )");
        }
        *at += 1;
        return Ok(value);
    }
    let mut left = expression(w, at, level + 1)?;
    while let Some(&op) = w.get(*at).filter(|op| LEVELS[level].contains(op)) {
        *at += 1;
        let right = expression(w, at, level + 1)?;
        let numbers = || Some((left.parse::<i64>().ok()?, right.parse::<i64>().ok()?));
        let truth = |v: &str| !v.is_empty() && v != "0";
        left = match level {
            0 if truth(&left) => left,
            0 => right,
            1 if truth(&left) && truth(&right) => left,
            1 => String::from("0"),
            2 => {
                let order = match numbers() {
                    Some((l, r)) => l.cmp(&r),
                    None => left.cmp(&right),
                };
                let yes = match op {
                    "=" => order.is_eq(),
                    "!=" => order.is_ne(),
                    "<" => order.is_lt(),
                    "<=" => order.is_le(),
                    ">" => order.is_gt(),
                    _ => order.is_ge(),
                };
                format!("{}", u8::from(yes))
            }
            5 => {
                let anchored = format!("^{right}");
                let re = super::regex::Regex::new(anchored.as_bytes(), false, false)
                    .ok_or("patrón no válido")?;
                let caps = re.find(left.as_bytes(), 0);
                if right.contains("\\(") {
                    caps.and_then(|c| c[1])
                        .map_or_else(String::new, |(s, e)| text(&left.as_bytes()[s..e]))
                } else {
                    format!("{}", caps.and_then(|c| c[0]).map_or(0, |m| m.1))
                }
            }
            _ => {
                let (l, r) = numbers().ok_or("no es un número entero")?;
                let value = match op {
                    "+" => l.checked_add(r),
                    "-" => l.checked_sub(r),
                    "*" => l.checked_mul(r),
                    "/" => l.checked_div(r),
                    _ => l.checked_rem(r),
                };
                format!("{}", value.ok_or("división por cero o desbordamiento")?)
            }
        };
    }
    Ok(left)
}

pub fn expr(a: &[&str]) -> i32 {
    let words = &a[1..];
    let mut at = 0;
    let result = expression(words, &mut at, 0).and_then(|v| {
        if at == words.len() {
            Ok(v)
        } else {
            Err("expresión no válida")
        }
    });
    match result {
        Ok(value) => {
            let mut out = Out::new();
            out.line(value.as_bytes());
            out.finish(a[0], i32::from(value.is_empty() || value == "0"))
        }
        Err(message) => {
            warn(a[0], message);
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsers() {
        assert_eq!(
            format_date(1_735_689_599, "%F %T %a"),
            "2024-12-31 23:59:59 mar"
        );
        assert_eq!(days_from_civil(2024, 12, 31), 20088);
        assert_eq!(parse_date("2024-12-31T10:00:00+02:00"), Some(1_735_632_000));
        assert_eq!(parse_date("31 Dec 2024 08:00 UTC"), Some(1_735_632_000));
        assert_eq!(
            parse_date("2024-12-31 08:00 UTC 1 month ago"),
            Some(1_735_632_000 - 30 * 86400)
        );
        assert_eq!(duration_ms("1.5m"), Some(90_000));
        assert_eq!(duration_ms("."), None);
        let mut at = 0;
        let words = ["(", "2", "+", "3", ")", "*", "4"];
        assert_eq!(expression(&words, &mut at, 0).as_deref(), Ok("20"));
        let mut at = 0;
        assert_eq!(super::condition(&["!", "-z", "x"], &mut at, 0), Some(true));
    }
}
