//! Tolerant readers of `/proc/stat` and `/proc/meminfo`.

/// Busy and total ticks of the `cpu` line of `/proc/stat`.
pub fn cpu_ticks(text: &str) -> Option<(u64, u64)> {
    let line = text
        .lines()
        .find(|l| l.split_whitespace().next() == Some("cpu"))?;
    let (mut idle, mut total) = (0u64, 0u64);
    // user nice system idle iowait irq softirq steal (guest is inside user).
    let fields = line.split_whitespace().skip(1).take(8);
    let mut count = 0;
    for (i, field) in fields.enumerate() {
        let n: u64 = field.parse().ok()?;
        total = total.saturating_add(n);
        if i == 3 || i == 4 {
            idle = idle.saturating_add(n);
        }
        count += 1;
    }
    (count >= 4).then(|| (total - idle, total))
}

/// Percent busy between two readings; 0 when no time passed.
pub fn cpu_percent(before: (u64, u64), now: (u64, u64)) -> u8 {
    let total = now.1.saturating_sub(before.1);
    let busy = now.0.saturating_sub(before.0).min(total);
    (busy.saturating_mul(100).checked_div(total).unwrap_or(0)) as u8
}

/// Percent of memory in use, from `/proc/meminfo`.
pub fn memory_percent(text: &str) -> Option<u8> {
    let value = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse::<u64>().ok())
    };
    let total = value("MemTotal")?;
    let free = value("MemAvailable").or_else(|| value("MemFree"))?;
    let used = total.saturating_sub(free);
    used.saturating_mul(100).checked_div(total).map(|p| p as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_files_are_read_and_junk_is_refused() {
        let a = cpu_ticks("cpu  10 0 10 80 0\ncpu0 1 2 3 4\n").unwrap();
        assert_eq!(a, (20, 100));
        assert_eq!(cpu_percent(a, (70, 200)), 50);
        assert_eq!(cpu_percent(a, a), 0);
        assert_eq!(cpu_ticks("cpu x y z w"), None);
        assert_eq!(cpu_ticks("cpu 1 2"), None);
        let mem = "MemTotal:  1000 kB\nMemFree: 100 kB\nMemAvailable: 250 kB\n";
        assert_eq!(memory_percent(mem), Some(75));
        assert_eq!(memory_percent("MemTotal: 0 kB\nMemFree: 0 kB"), None);
        assert_eq!(memory_percent(""), None);
    }
}
