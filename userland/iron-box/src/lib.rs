#![no_std]

extern crate alloc;

pub mod applets;
pub mod sh;

include!("names.rs");

pub mod cmd;

/// Calendar arithmetic for `zone`, as the JavaScript engine has it.
mod date {
    pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
        let (year, month, day) = crate::cmd::system::civil(days);
        (year, i64::from(month), i64::from(day))
    }
    pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
        crate::cmd::system::days_from_civil(year, month as u32, day as u32)
    }
}

/// Time zones: the browser's table, so that both agree.
#[path = "../../../apps/iron-browser/crates/iron-js/src/zone.rs"]
#[allow(dead_code)]
mod zone;
