//! Wall clock (H10): the date is read once at boot from the hardware
//! real-time clock (CMOS RTC on x86, PL031 on AArch64 `virt`) and then
//! advanced with the monotonic uptime. `CLOCK_REALTIME` reports it; while it
//! is unknown the kernel keeps refusing `CLOCK_REALTIME` instead of
//! inventing a date.

use core::sync::atomic::{AtomicU64, Ordering};

/// Unix time in nanoseconds at uptime zero; 0 = unknown.
static BOOT_EPOCH_NS: AtomicU64 = AtomicU64::new(0);

/// Records that the wall clock read `epoch_seconds` at `uptime_ns`.
pub fn set(epoch_seconds: u64, uptime_ns: u64) {
    let at = epoch_seconds
        .saturating_mul(1_000_000_000)
        .saturating_sub(uptime_ns);
    BOOT_EPOCH_NS.store(at.max(1), Ordering::Release);
}

/// Current Unix time in nanoseconds, if the wall clock is known.
pub fn now_ns(uptime_ns: u64) -> Option<u64> {
    match BOOT_EPOCH_NS.load(Ordering::Acquire) {
        0 => None,
        boot => Some(boot + uptime_ns),
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Unix seconds of a UTC date and time; None when out of range.
pub fn epoch_seconds(year: i64, month: u32, day: u32, h: u32, m: u32, s: u32) -> Option<u64> {
    if !(1970..=2199).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || h > 23
        || m > 59
        || s > 60
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days as u64 * 86_400 + h as u64 * 3600 + m as u64 * 60 + s as u64)
}

/// PL031 data register (seconds since the epoch) at the mapped `base`.
pub fn pl031_seconds(base: usize) -> Option<u64> {
    // SAFETY: the caller maps the PL031 registers at `base`.
    let v = unsafe { core::ptr::read_volatile(base as *const u32) } as u64;
    (v > 0).then_some(v)
}

/// x86 CMOS real-time clock (UTC, as QEMU and most firmware keep it).
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub fn cmos_seconds() -> Option<u64> {
    fn read(reg: u8) -> u8 {
        let v: u8;
        // SAFETY: CMOS index/data ports; NMI stays enabled (bit 7 clear).
        unsafe {
            core::arch::asm!("out 0x70, al", in("al") reg, options(nostack, preserves_flags));
            core::arch::asm!("in al, 0x71", out("al") v, options(nostack, preserves_flags));
        }
        v
    }
    let snapshot = || {
        // Wait until no update is in progress (status A bit 7).
        let mut spins = 0;
        while read(0x0a) & 0x80 != 0 && spins < 1_000_000 {
            spins += 1;
            core::hint::spin_loop();
        }
        [
            read(0x00),
            read(0x02),
            read(0x04),
            read(0x07),
            read(0x08),
            read(0x09),
            read(0x32),
        ]
    };
    // Read until two snapshots agree (no rollover in between).
    let mut a = snapshot();
    for _ in 0..5 {
        let b = snapshot();
        if a == b {
            break;
        }
        a = b;
    }
    let status_b = read(0x0b);
    let bcd = |v: u8| {
        if status_b & 0x04 == 0 {
            (v & 0x0f) + (v >> 4) * 10
        } else {
            v
        }
    };
    let [sec, min, hour_raw, day, month, year, century] = a;
    let mut hour = bcd(hour_raw & 0x7f);
    if status_b & 0x02 == 0 && hour_raw & 0x80 != 0 {
        hour = (hour % 12) + 12; // 12-hour mode, PM
    }
    let century = match bcd(century) {
        19..=21 => bcd(century) as i64,
        _ => 20,
    };
    epoch_seconds(
        century * 100 + bcd(year) as i64,
        bcd(month) as u32,
        bcd(day) as u32,
        hour as u32,
        bcd(min) as u32,
        bcd(sec) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(epoch_seconds(1970, 1, 1, 0, 0, 0), Some(0));
        assert_eq!(epoch_seconds(2000, 3, 1, 0, 0, 0), Some(951_868_800));
        assert_eq!(epoch_seconds(2026, 12, 7, 12, 30, 15), Some(1_796_646_615));
        assert_eq!(epoch_seconds(2026, 13, 1, 0, 0, 0), None);
    }
}
