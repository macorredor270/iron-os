//! `ficha` (`fastfetch`): the bolt of the logo beside a summary of the machine.
//! The shell shows it when a terminal opens.

use super::files::list;
use super::live::window;
use super::system::{meminfo, processors, uptime_seconds, user_name};
use super::{Out, TOOLS, read_all, text};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_rt::sys;

// The first code is for the 16-colour console, which ignores the rest.
const BOLT: [(&str, &str); 8] = [
    ("93;38;5;220", "    ██████  "),
    ("93;38;5;220", "   ██████   "),
    ("93;38;5;214", "  ██████    "),
    ("93;38;5;214", " █████████  "),
    ("93;38;5;208", "▀████████▀  "),
    ("93;38;5;208", "   █████    "),
    ("93;38;5;202", "   ███▀     "),
    ("93;38;5;202", "  ███▀      "),
];
const BAR: usize = 16;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn cpu() -> Option<String> {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::__cpuid;
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::__cpuid;
    if __cpuid(0x8000_0000).eax < 0x8000_0004 {
        return None;
    }
    let mut name = Vec::new();
    for leaf in 0x8000_0002..=0x8000_0004u32 {
        let r = __cpuid(leaf);
        for word in [r.eax, r.ebx, r.ecx, r.edx] {
            name.extend(word.to_le_bytes());
        }
    }
    let name = text(name.split(|&b| b == 0).next()?);
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

/// The kernel does not publish the processor's name on ARM.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
fn cpu() -> Option<String> {
    None
}

fn duration(seconds: u64) -> String {
    let (days, hours, minutes) = (seconds / 86400, seconds / 3600 % 24, seconds / 60 % 60);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{seconds} s"),
        (0, 0, _) => format!("{minutes} min"),
        (0, _, _) => format!("{hours} h {minutes} min"),
        _ => format!("{days} d {hours} h"),
    }
}

/// Used and total memory in KiB as a bar with its figures.
fn memory(total: u64, free: u64) -> Option<String> {
    let used = total.saturating_sub(free);
    let percent = (used * 100).checked_div(total)?;
    let full = (percent as usize * BAR).div_ceil(100).min(BAR);
    Some(format!(
        "\x1b[93;38;5;208m{}\x1b[0;90m{}\x1b[0m {} / {} MB ({percent} %)",
        "━".repeat(full),
        "━".repeat(BAR - full),
        used.div_ceil(1024),
        total / 1024
    ))
}

/// Puts the bolt beside the facts; `columns` is the width of the terminal.
fn card(title: &str, facts: &[(&str, String)], columns: usize) -> String {
    let mut right = Vec::from([format!("\x1b[1;93;38;5;208m{title}\x1b[0m")]);
    right.extend(
        facts
            .iter()
            .map(|(label, value)| format!("\x1b[90m{label:<11}\x1b[0m{value}")),
    );
    let mut out = String::from("\n");
    for row in 0..right.len().max(BOLT.len()) {
        // A narrow terminal has no room for the drawing.
        if columns >= 60 {
            let (colour, art) = BOLT.get(row).copied().unwrap_or(("0", "            "));
            out.push_str(&format!("  \x1b[{colour}m{art}\x1b[0m  "));
        }
        out.push_str(right.get(row).map_or("", String::as_str));
        out.push('\n');
    }
    out
}

/// The whole card. Facts the kernel does not give are left out.
pub fn summary(columns: usize) -> String {
    let mut facts = Vec::new();
    let mut title = user_name();
    let release = read_all("/etc/os-release").map_or_else(|_| String::new(), |d| text(&d));
    let system = release
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map_or("IRON OS", |v| v.trim_matches('"'));
    if let Ok(name) = sys::uname() {
        title.push('@');
        title.push_str(sys::UtsName::field_str(&name.nodename));
        let field = sys::UtsName::field_str;
        facts.push(("Sistema", format!("{system} · {}", field(&name.machine))));
        facts.push(("Kernel", format!("IRON Core {}", field(&name.release))));
    }
    if let Some(name) = cpu() {
        let cores = processors().unwrap_or(1);
        // Long names must not wrap onto the drawing.
        let room = columns.saturating_sub(16 + 11 + 6).max(16);
        let name: String = name.chars().take(room).collect();
        facts.push(("Procesador", format!("{name} ×{cores}")));
    }
    if let Ok(data) = read_all("/proc/meminfo") {
        let data = text(&data);
        let bar = memory(meminfo(&data, "MemTotal"), meminfo(&data, "MemAvailable"));
        facts.extend(bar.map(|bar| ("Memoria", bar)));
    }
    if let Ok(seconds) = uptime_seconds("ficha") {
        facts.push(("Encendido", duration(seconds)));
    }
    let packages = ["/var/lib/iron/paquetes", "/mnt/iron/paquetes"]
        .iter()
        .filter_map(|path| list(path).ok())
        .map(|names| names.len())
        .sum::<usize>();
    let mut programs = format!("{} propios", TOOLS.len());
    if packages > 0 {
        programs.push_str(&format!(" · {packages} instalados"));
    }
    facts.push(("Programas", programs));
    facts.push((
        "Ayuda",
        String::from("escribe \x1b[1mayuda\x1b[0m para ver los comandos"),
    ));
    card(&title, &facts, columns)
}

pub fn ficha(a: &[&str]) -> i32 {
    let mut out = Out::new();
    out.put(summary(window(1).1).as_bytes());
    out.finish(a[0], 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_memory_and_narrow_terminals() {
        assert_eq!(duration(59), "59 s");
        assert_eq!(duration(3_660), "1 h 1 min");
        assert_eq!(duration(90_000), "1 d 1 h");
        assert!(memory(0, 0).is_none());
        assert!(memory(1024, 2048).unwrap().contains("0 / 1 MB (0 %)"));
        assert!(memory(4096, 0).unwrap().contains("(100 %)"));
        let facts = [("Uno", String::from("1"))];
        assert_eq!(card("t", &facts, 80).lines().count(), BOLT.len() + 1);
        assert_eq!(card("t", &facts, 40).matches('█').count(), 0);
    }
}
