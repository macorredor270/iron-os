//! IRON Browser for IRON OS: static user-space ELF (`no_std`, `iron-rt`).
//!
//! It runs the same `iron-browser-core` engine as the Linux binary.
//! System calls used (all verified in the kernel dispatcher and its tests):
//! `read`, `write`, `openat`, `close`, `ioctl` (`TCGETS`, `TCSETS`,
//! `TIOCGWINSZ` on the console), `brk` (allocator) and `exit_group`.
//!
//!   iron-browser                         interactive browser, start page
//!   iron-browser <file.html | iron://x>  interactive browser on that page
//!   iron-browser --text [page]           print the page as text and exit
//!   iron-browser --dump-layout <file>    layout tree and render summary
//!   iron-browser --self-test             render the built-in B1 fixture

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::{self, Browser, KeyDecoder, Loader};
use iron_browser_core::{self as core_engine, Options};
use iron_rt::sys;

iron_rt::entry!(main);

/// Largest document read from a file (same limit as the HTML parser).
const MAX_FILE: usize = core_engine::html::MAX_INPUT;

const USAGE: &str = "usage: iron-browser [page] | --text [page] | --dump-layout [--dump-dom] <file> | --self-test\n";

fn out(text: &str) {
    let _ = sys::write_all(1, text.as_bytes());
}

fn err(text: &str) {
    let _ = sys::write_all(2, text.as_bytes());
}

fn read_file(path: &str) -> Result<Vec<u8>, String> {
    let fd = sys::openat(sys::AT_FDCWD, path, sys::O_RDONLY, 0)
        .map_err(|e| String::from(sys::strerror(e)))?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let result = loop {
        match sys::read(fd, &mut chunk) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                if data.len() + n > MAX_FILE {
                    break Err(format!("larger than {MAX_FILE} bytes"));
                }
                data.extend_from_slice(&chunk[..n]);
            }
            Err(e) => break Err(String::from(sys::strerror(e))),
        }
    };
    let _ = sys::close(fd);
    result.map(|()| data)
}

struct VfsLoader;

impl Loader for VfsLoader {
    fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
        read_file(path)
    }
}

/// Console settings as exchanged by `TCGETS`/`TCSETS` (Linux `struct termios`).
#[repr(C)]
#[derive(Clone, Copy)]
struct Termios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; 19],
}

const TCGETS: usize = 0x5401;
const TCSETS: usize = 0x5402;
const TIOCGWINSZ: usize = 0x5413;
const ISIG: u32 = 0x0001;
const ICANON: u32 = 0x0002;
const ECHO: u32 = 0x0008;
const ECHOE: u32 = 0x0010;

fn terminal_size() -> (usize, usize) {
    let mut size = [0u16; 4];
    match sys::ioctl(0, TIOCGWINSZ, size.as_mut_ptr() as usize) {
        Ok(_) if size[0] >= 5 && size[1] >= 20 => (size[0] as usize, size[1] as usize),
        _ => (25, 80),
    }
}

/// Makes a command-line argument an address; relative paths use the cwd.
fn address_of(arg: &str) -> String {
    if arg.contains("://") || arg.starts_with('/') {
        return String::from(arg);
    }
    let mut buf = [0u8; 256];
    let cwd = match sys::getcwd(&mut buf) {
        Ok(n) => core::str::from_utf8(&buf[..n.saturating_sub(1)]).unwrap_or("/"),
        Err(_) => "/",
    };
    let cwd = cwd.trim_end_matches('\0');
    format!("{}/{arg}", cwd.trim_end_matches('/'))
}

/// Full-screen text browser on the console (noncanonical, no echo, no
/// signal keys; the original settings are restored on exit).
fn interactive(start: &str) -> i32 {
    let mut saved = Termios {
        iflag: 0,
        oflag: 0,
        cflag: 0,
        lflag: 0,
        line: 0,
        cc: [0; 19],
    };
    if sys::ioctl(0, TCGETS, (&raw mut saved) as usize).is_err() {
        err("iron-browser: stdin is not a console\n");
        return 1;
    }
    let mut raw = saved;
    raw.lflag &= !(ICANON | ECHO | ECHOE | ISIG);
    if sys::ioctl(0, TCSETS, (&raw const raw) as usize).is_err() {
        err("iron-browser: cannot switch the console to raw mode\n");
        return 1;
    }
    let (rows, cols) = terminal_size();
    let mut loader = VfsLoader;
    let mut b = Browser::new(cols, rows, start, &mut loader);
    let mut screen = String::from("\x1b[0m\x1b[2J");
    screen.push_str(&b.screen());
    out(&screen);
    let mut decoder = KeyDecoder::new();
    let mut buf = [0u8; 32];
    'outer: loop {
        let n = match sys::read(0, &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &byte in &buf[..n] {
            if let Some(key) = decoder.feed(byte)
                && !b.handle(key, &mut loader)
            {
                break 'outer;
            }
        }
        out(&b.screen());
    }
    out("\x1b[0m\x1b[2J\x1b[1;1H");
    let _ = sys::ioctl(0, TCSETS, (&raw const saved) as usize);
    out("IRON Browser: hasta pronto.\n");
    0
}

fn main() -> i32 {
    let mut page = None;
    let (mut dump, mut dump_dom, mut text) = (false, false, false);
    for arg in iron_rt::args().skip(1) {
        match arg {
            "--self-test" => {
                let (report, ok) = core_engine::self_test();
                out(&report);
                return if ok { 0 } else { 1 };
            }
            "--dump-layout" => dump = true,
            "--dump-dom" => (dump, dump_dom) = (true, true),
            "--text" => text = true,
            "-h" | "--help" => {
                out(USAGE);
                return 0;
            }
            a if a.starts_with('-') => {
                err(&format!("iron-browser: unknown option {a}\n{USAGE}"));
                return 2;
            }
            a => page = Some(a),
        }
    }
    if dump {
        return dump_layout(page, dump_dom);
    }
    let start = page.map_or_else(|| String::from(browser::HOME), address_of);
    if text || !sys::is_tty(0) {
        let (_, cols) = terminal_size();
        let b = Browser::new(cols, 25, &start, &mut VfsLoader);
        out(&b.page.plain());
        return 0;
    }
    interactive(&start)
}

fn dump_layout(path: Option<&str>, dump_dom: bool) -> i32 {
    let Some(path) = path else {
        err(USAGE);
        return 2;
    };
    let source = match read_file(path) {
        Ok(data) => data,
        Err(e) => {
            err(&format!("iron-browser: {path}: {e}\n"));
            return 1;
        }
    };
    let (w, h) = core_engine::SELF_TEST_VIEWPORT;
    let address = format!("file://{path}");
    match core_engine::render(&source, &Options::new(w, h, &address)) {
        Ok(page) => {
            let mut text = String::new();
            if dump_dom {
                text.push_str(&page.dom.dump());
            }
            text.push_str(&core_engine::report(path, source.len(), &page));
            out(&text);
            0
        }
        Err(e) => {
            err(&format!("iron-browser: {e}\n"));
            1
        }
    }
}
