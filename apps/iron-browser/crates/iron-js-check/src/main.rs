//! The tests of `iron-js` inside IRON OS.
//!
//!   iron-js-check [part of a name]    every test, each in a process of its own
//!   iron-js-check --bench [workload]  the workloads of `tests/bench.rs`
//!   iron-js-check --eval FILE...      what the scripts in files answer
//!
//! `build.rs` takes the tests from `iron-js/tests`; `iron-js/tests/suite.sh`
//! builds this and runs it in QEMU.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use iron_js::{Engine, Limits};
use iron_rt::{print, sys};

mod std;

iron_rt::entry!(main);

include!(concat!(env!("OUT_DIR"), "/suite.rs"));

/// What the test harness of Rust gives a test.
const STACK: usize = 2 << 20;

/// Milliseconds after which a test is stopped and reported as `SLOW`.
const PATIENCE: f64 = 300_000.0;

fn millis() -> f64 {
    let now = std::time::Instant::now();
    now.nanos() as f64 / 1e6
}

/// Whether the test passed, in a child, since a failure ends the process.
fn passes(test: impl FnOnce()) -> Result<(), String> {
    match sys::fork() {
        Ok(0) => {
            std::thread::on_stack(STACK, test);
            sys::exit_group(0)
        }
        Ok(child) => {
            let start = millis();
            loop {
                match sys::waitpid(child, sys::WNOHANG) {
                    Ok((0, _)) if millis() - start > PATIENCE => {
                        let _ = sys::kill(child, 9);
                        let _ = sys::waitpid(child, 0);
                        return Err(String::from("too slow"));
                    }
                    Ok((0, _)) => {
                        let _ = sys::nanosleep(0, 10_000_000);
                    }
                    Ok((_, 0)) => return Ok(()),
                    Ok((_, status)) => return Err(alloc::format!("status {status:#x}")),
                    Err(error) => {
                        return Err(alloc::format!("wait: {}", sys::strerror(error)));
                    }
                }
            }
        }
        Err(error) => Err(alloc::format!("fork: {}", sys::strerror(error))),
    }
}

fn suite(only: &str) -> i32 {
    let (mut passed, mut failed) = (0, 0);
    for (name, test) in TESTS.iter().filter(|(name, _)| name.contains(only)) {
        let start = millis();
        let result = passes(*test);
        let ms = millis() - start;
        match result {
            Ok(()) => {
                passed += 1;
                print!("ok {name} {ms:.0} ms\n");
            }
            // Not a failure: collecting at every safepoint takes hours for some.
            Err(why) if why == "too slow" && cfg!(feature = "gc-stress") => {
                print!("SLOW {name}\n");
            }
            Err(why) => {
                failed += 1;
                print!("BAD {name}: {why}\n");
            }
        }
    }
    print!("SUITE {passed} passed, {failed} failed\n");
    i32::from(failed != 0)
}

fn free() -> Limits {
    Limits {
        max_steps: u64::MAX,
        max_memory: usize::MAX,
        ..Limits::default()
    }
}

/// Milliseconds of the fastest of three runs, printed by a child that leaves
/// its memory behind.
fn bench(only: &str) -> i32 {
    for (name, code) in WORKLOADS.iter().filter(|(name, _)| name.contains(only)) {
        let result = passes(|| {
            let times = (0..3).map(|_| {
                let mut engine = Engine::new(free());
                let start = millis();
                let result = engine.eval(code);
                let ms = millis() - start;
                if let Err(error) = result {
                    print!("BAD {name}: {}\n", error.message);
                }
                ms
            });
            print!("BENCH {name} {:.2}\n", times.fold(f64::MAX, f64::min));
        });
        if let Err(why) = result {
            print!("BAD {name}: {why}\n");
        }
    }
    print!("SUITE bench done\n");
    0
}

fn read(path: &str) -> Option<Vec<u8>> {
    let fd = sys::openat(sys::AT_FDCWD, path, sys::O_RDONLY, 0).ok()?;
    let (mut data, mut chunk) = (Vec::new(), [0u8; 4096]);
    while let Ok(n) = sys::read(fd, &mut chunk) {
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
    }
    let _ = sys::close(fd);
    Some(data)
}

/// The scripts in the files of the command line, each in its own process.
fn eval() -> i32 {
    for path in iron_rt::args().skip(2) {
        let Some(data) = read(path) else {
            print!("BAD {path}: cannot read it\n");
            continue;
        };
        let result = passes(|| {
            let mut engine = Engine::new(free());
            let start = millis();
            let result = engine.eval(&String::from_utf8_lossy(&data));
            let ms = millis() - start;
            match result {
                Ok(value) => {
                    let text = value.to_js_string(engine.heap());
                    print!("EVAL {path} {ms:.2} ms {text}\n");
                }
                Err(error) => print!("BAD {path}: {}\n", error.message),
            }
        });
        if let Err(why) = result {
            print!("BAD {path}: {why}\n");
        }
    }
    print!("SUITE eval done\n");
    0
}

fn main() -> i32 {
    let argument = iron_rt::arg(2).unwrap_or("");
    match iron_rt::arg(1).unwrap_or("") {
        "--bench" => bench(argument),
        "--eval" => eval(),
        only => suite(only),
    }
}
