//! IRON Browser for IRON OS: static user-space ELF (`no_std`, `iron-rt`).
//!
//! It runs the same `iron-browser-core` engine as the Linux binary.
//! System calls used (all verified in the kernel dispatcher and its tests):
//! `read`, `write`, `openat`, `close`, `ioctl` (`TCGETS`, `TCSETS`,
//! `TIOCGWINSZ` on the console), `getcwd`, `brk` (allocator), `exit_group`
//! and, for the web (H10), `socket`, `connect`, `sendto`, `recvfrom`,
//! `ppoll` and `getrandom`.
//!
//!   iron-browser                         interactive browser, start page
//!   iron-browser <file.html | iron://x>  interactive browser on that page
//!   iron-browser --window [page]         graphical browser on /dev/fb0 with
//!                                        the mouse (/dev/input/mice)
//!   iron-desktop | iron-browser --desktop  the IRON OS graphical desktop
//!                                        (windows, browser, terminals)
//!   iron-browser --text [page]           print the page as text and exit
//!   iron-browser --dump-layout <file>    layout tree and render summary
//!   iron-browser --self-test             render the built-in B1 fixture

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_browser_core::browser::{self, Browser, KeyDecoder, Loader};
use iron_browser_core::websocket::{CLOSED, Event, JsSocket};
use iron_browser_core::{self as core_engine, Options};
use iron_rt::sys;

iron_rt::entry!(main);
mod stack;

/// Largest document read from a file (same limit as the HTML parser).
const MAX_FILE: usize = core_engine::html::MAX_INPUT;

const USAGE: &str = "usage: iron-browser [page] | --window [page] | --desktop | --text [page] | --dump-layout [--dump-dom] <file> | --self-test\n";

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

/// Entries of a folder (getdents64), or `None` if it is not one.
fn list_dir(path: &str) -> Option<Vec<browser::DirEntry>> {
    let fd = sys::openat(sys::AT_FDCWD, path, sys::O_RDONLY | sys::O_DIRECTORY, 0).ok()?;
    let mut out = Vec::new();
    let mut buf = [0u8; 2048];
    while let Ok(n) = sys::getdents64(fd, &mut buf) {
        if n == 0 || out.len() > 4096 {
            break;
        }
        let mut at = 0;
        while at + 19 <= n {
            let reclen = u16::from_le_bytes([buf[at + 16], buf[at + 17]]) as usize;
            if reclen < 19 || at + reclen > n {
                break;
            }
            let raw = &buf[at + 19..at + reclen];
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            if let Ok(name) = core::str::from_utf8(&raw[..end]) {
                out.push(browser::DirEntry {
                    name: String::from(name),
                    dir: buf[at + 18] == 4,
                });
            }
            at += reclen;
        }
    }
    let _ = sys::close(fd);
    Some(out)
}

mod desktop;
mod net;
mod pages;
mod window;

/// Files from the VFS and web pages over the IRON kernel network.
pub struct VfsLoader {
    client: Option<iron_net::http::Client<net::IronNet>>,
    sockets: Vec<(u32, JsSocket<net::Sock>)>,
    fetches: iron_net::http::Batch<net::Sock>,
    /// The URL the client is partitioned for.
    top: String,
    /// The bits of the active tab in every request id.
    scope: u32,
    /// Answers brought ahead: the tab (as its scope), address and answer.
    kept: Vec<(u32, String, Result<browser::Fetched, String>)>,
    /// Console row for progress messages (interactive mode).
    status_row: Option<usize>,
}

impl VfsLoader {
    /// Descriptors to wait on, and whether for writability.
    pub(crate) fn socket_fds(&self) -> impl Iterator<Item = (usize, bool)> + '_ {
        let sockets = self.sockets.iter().filter_map(|(_, s)| s.connection());
        let sockets = sockets.map(|c| (c.fd(), false));
        let fetches = self.fetches.waits().filter(|w| w.0 >= 0);
        sockets.chain(fetches.map(|(fd, write)| (fd as usize, write)))
    }

    /// Longest the loop may sleep: fetches have deadlines.
    pub(crate) fn wait_limit(&self, busy: bool) -> Option<u64> {
        let waits = || self.fetches.waits();
        if busy {
            Some(0)
        } else if self.fetches.connecting() {
            Some(50) // staggered connects and DNS retries are timed
        } else if waits().any(|w| w.0 < 0) {
            Some(0)
        } else {
            waits().next().map(|_| 1000)
        }
    }

    /// [`Self::wait_limit`] of the front end at rest.
    pub(crate) fn rest_limit(&self, busy: bool) -> Option<u64> {
        self.wait_limit(self.fetches.take_news() || busy)
    }

    /// Checks that `url` can be fetched and sets up the client.
    fn prepare(&mut self, url: &str) -> Result<iron_net::url::Url, String> {
        let parsed =
            iron_net::url::Url::parse(url).ok_or_else(|| format!("dirección no válida: {url}"))?;
        if let Some(reason) = net::unavailable() {
            return Err(reason);
        }
        let client = self.client.get_or_insert_with(net::client);
        if parsed.is_https() && client.roots.is_empty() {
            return Err(format!(
                "no hay certificados raíz de confianza en {}",
                net::ROOTS_PATH
            ));
        }
        Ok(parsed)
    }

    fn new(status_row: Option<usize>) -> Self {
        Self {
            client: None,
            scope: 0,
            kept: Vec::new(),
            status_row,
            sockets: Vec::new(),
            fetches: Default::default(),
            top: String::new(),
        }
    }
}

const SETTINGS: &str = "/etc/iron/browser.conf";
const SETTINGS_NEW: &str = "/etc/iron/browser.conf.new";

/// Writes a private file beside the old one and renames it over it.
fn save_settings(text: &str) -> Result<(), &'static str> {
    // Both may already be as wanted.
    let _ = sys::mkdirat(sys::AT_FDCWD, "/etc/iron", 0o755);
    let _ = sys::unlinkat(sys::AT_FDCWD, SETTINGS_NEW, false);
    let flags = sys::O_WRONLY | sys::O_CREAT | sys::O_TRUNC;
    let fd = sys::openat(sys::AT_FDCWD, SETTINGS_NEW, flags, 0o600).map_err(sys::strerror)?;
    let written = sys::write_all(fd, text.as_bytes());
    let _ = sys::close(fd);
    written.map_err(sys::strerror)?;
    sys::renameat(sys::AT_FDCWD, SETTINGS_NEW, sys::AT_FDCWD, SETTINGS).map_err(sys::strerror)
}

/// What the browser gets for a response.
fn fetched(r: iron_net::http::Response) -> Result<browser::Fetched, String> {
    let content_type = r.content_type();
    let text = if content_type.starts_with("text/")
        || content_type.contains("html")
        || content_type.contains("xml")
    {
        r.text().into_bytes()
    } else {
        r.body.clone()
    };
    Ok(browser::Fetched {
        url: r.url.to_string(),
        status: r.status,
        content_type,
        body: text,
        security: net::describe_security(&r.security),
        headers: r.headers.clone(),
    })
}

impl Loader for VfsLoader {
    fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
        read_file(path)
    }

    fn scope(&mut self, tab: u32) -> bool {
        // Engines number their requests from 0; the tab goes above them.
        self.scope = tab << 20;
        true
    }

    fn stored(&mut self) -> Option<String> {
        String::from_utf8(read_file(SETTINGS).ok()?).ok()
    }

    fn store(&mut self, text: &str) {
        if let Err(e) = save_settings(text) {
            self.progress(&format!("No se pueden guardar los ajustes: {e}"));
        }
    }

    fn has_cookies(&mut self) -> bool {
        true
    }

    fn clear_cookies(&mut self) {
        let client = self.client.get_or_insert_with(net::client);
        client.cookies = Default::default();
    }

    fn list(&mut self, path: &str) -> Option<Vec<browser::DirEntry>> {
        list_dir(path)
    }

    fn fetch(
        &mut self,
        url: &str,
        post: Option<&browser::Post>,
    ) -> Result<browser::Fetched, String> {
        let parsed = self.prepare(url)?;
        let client = self.client.get_or_insert_with(net::client);
        let body = post.map(|p| iron_net::http::Body {
            method: &p.method,
            content_type: &p.content_type,
            data: &p.body,
            headers: &p.headers,
        });
        fetched(client.fetch(&parsed, body)?)
    }

    fn random(&mut self, buffer: &mut [u8]) -> bool {
        // getrandom is in the IRON kernel's table too.
        net::random_fill(buffer)
    }

    fn stack_bytes(&self) -> Option<usize> {
        stack::budget()
    }

    fn wall_clock(&self) -> Option<fn() -> u64> {
        Some(|| {
            sys::clock_gettime(0) // CLOCK_REALTIME
                .map_or(0, |now| now.sec as u64 * 1000 + now.nsec as u64 / 1_000_000)
        })
    }

    fn now_ms(&mut self) -> Option<u64> {
        let now = sys::clock_gettime(1).ok()?; // CLOCK_MONOTONIC
        Some(now.sec as u64 * 1000 + now.nsec as u64 / 1_000_000)
    }

    fn wait_fetch(&mut self) {
        let fetches = self.fetches.waits().filter(|w| w.0 >= 0);
        let mut fds: Vec<sys::PollFd> = fetches
            .map(|(fd, write)| sys::PollFd {
                fd,
                events: if write { sys::POLLOUT } else { sys::POLLIN },
                revents: 0,
            })
            .collect();
        let _ = sys::ppoll(&mut fds, self.wait_limit(false));
    }

    fn keep(&mut self, url: &str, result: Result<browser::Fetched, String>) {
        self.kept.push((self.scope, url.into(), result));
    }

    fn forget(&mut self) {
        self.kept.retain(|k| k.0 != self.scope);
    }

    fn start_fetch(&mut self, id: u32, url: &str) -> Option<Result<browser::Fetched, String>> {
        let held = self
            .kept
            .iter()
            .position(|k| k.0 == self.scope && k.1 == url);
        if let Some(at) = held {
            return Some(self.kept.swap_remove(at).2);
        }
        let id = id ^ self.scope;
        let parsed = match self.prepare(url) {
            Ok(parsed) => parsed,
            Err(e) => return Some(Err(e)),
        };
        let client = self.client.get_or_insert_with(net::client);
        self.fetches.start(client, id, parsed, None);
        None
    }

    fn start_post(
        &mut self,
        id: u32,
        url: &str,
        post: &browser::Post,
    ) -> Option<Result<browser::Fetched, String>> {
        let id = id ^ self.scope;
        let parsed = match self.prepare(url) {
            Ok(parsed) => parsed,
            Err(e) => return Some(Err(e)),
        };
        let client = self.client.get_or_insert_with(net::client);
        let post = (
            post.method.clone(),
            post.content_type.clone(),
            post.body.clone(),
            post.headers.clone(),
        );
        self.fetches.start(client, id, parsed, Some(post));
        None
    }

    fn poll_fetch(&mut self, id: u32) -> Option<Result<browser::Fetched, String>> {
        let id = id ^ self.scope;
        let client = self.client.as_mut()?;
        Some(self.fetches.poll(client, id)?.and_then(fetched))
    }

    fn cancel(&mut self, id: u32) {
        let id = id ^ self.scope;
        self.fetches.cancel(id);
        if let Some(client) = &mut self.client {
            for (_, socket) in self.sockets.iter_mut().filter(|s| s.0 == id) {
                socket.close(&mut client.platform, 1001);
            }
        }
        self.sockets.retain(|s| s.0 != id);
    }

    fn cookies(&mut self, url: &str) -> String {
        let Some(parsed) = iron_net::url::Url::parse(url) else {
            return String::new();
        };
        let client = self.client.get_or_insert_with(net::client);
        client.cookies.header_for_js(&parsed).unwrap_or_default()
    }

    fn set_cookie(&mut self, url: &str, cookie: &str) {
        let Some(parsed) = iron_net::url::Url::parse(url) else {
            return;
        };
        let client = self.client.get_or_insert_with(net::client);
        client.cookies.store(&parsed, cookie);
    }

    fn progressive(&self) -> bool {
        true
    }

    fn top_level(&mut self, url: &str) {
        if self.top == url {
            return;
        }
        self.top = String::from(url);
        let parsed = iron_net::url::Url::parse(url);
        let client = self.client.get_or_insert_with(net::client);
        client.set_top_level(parsed.as_ref());
    }

    fn websocket(
        &mut self,
        id: u32,
        page: &str,
        url: &str,
        protocols: &[&str],
    ) -> Result<(), String> {
        let id = id ^ self.scope;
        const MAX_SOCKETS: usize = 16;
        if self.sockets.len() >= MAX_SOCKETS {
            return Err(String::from("demasiados WebSocket abiertos"));
        }
        let client = self.client.get_or_insert_with(net::client);
        let socket = JsSocket::open(client, page, url, protocols)?;
        self.sockets.push((id, socket));
        Ok(())
    }

    fn websocket_send(&mut self, id: u32, text: &str) {
        let id = id ^ self.scope;
        if let Some((_, socket)) = self.sockets.iter_mut().find(|s| s.0 == id) {
            // A full queue drops the message.
            let _ = socket.send(false, text.as_bytes());
        }
    }

    fn websocket_send_binary(&mut self, id: u32, data: &[u8]) {
        let id = id ^ self.scope;
        if let Some((_, socket)) = self.sockets.iter_mut().find(|s| s.0 == id) {
            let _ = socket.send(true, data);
        }
    }

    fn websocket_close(&mut self, id: u32, code: u16) {
        let id = id ^ self.scope;
        if let Some(client) = &mut self.client
            && let Some((_, socket)) = self.sockets.iter_mut().find(|s| s.0 == id)
        {
            socket.close(&mut client.platform, code);
        }
    }

    fn websocket_poll(&mut self, id: u32) -> (u8, String, Vec<Event>) {
        let id = id ^ self.scope;
        let found = self.sockets.iter().position(|s| s.0 == id);
        let (Some(i), Some(client)) = (found, &mut self.client) else {
            return (CLOSED, String::new(), Vec::new());
        };
        let socket = &mut self.sockets[i].1;
        let events = socket.poll(&mut client.platform, &mut client.cookies);
        let state = socket.ready_state();
        let protocol = String::from(socket.protocol());
        // A closed connection stays readable: drop it or the loop would spin.
        if state == CLOSED {
            self.sockets.remove(i);
        }
        (state, protocol, events)
    }

    fn progress(&mut self, message: &str) {
        if let Some(row) = self.status_row {
            out(&format!(
                "\x1b[{row};1H\x1b[0;30;47m {message}\x1b[K\x1b[0m"
            ));
        }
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

/// Makes a command-line argument an address: an existing relative file
/// becomes an absolute path; URLs, domains and searches are kept as typed.
fn address_of(arg: &str) -> String {
    if arg.contains("://") || arg.starts_with('/') {
        return String::from(arg);
    }
    let exists = match sys::openat(sys::AT_FDCWD, arg, sys::O_RDONLY, 0) {
        Ok(fd) => {
            let _ = sys::close(fd);
            true
        }
        Err(_) => false,
    };
    if !exists && !arg.starts_with("./") && !arg.starts_with("../") {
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
    interactive_with(start, false)
}

fn interactive_with(start: &str, graphical: bool) -> i32 {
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
    if graphical {
        let mut loader = VfsLoader::new(None);
        let status = match window::run(start, &mut loader) {
            Ok(status) => status,
            Err(e) => {
                err(&format!("iron-browser: {e}\n"));
                1
            }
        };
        let _ = sys::ioctl(0, TCSETS, (&raw const saved) as usize);
        return status;
    }
    let (rows, cols) = terminal_size();
    let mut loader = VfsLoader::new(Some(rows));
    let mut b = Browser::new(cols, rows, start, &mut loader);
    let mut screen = String::from("\x1b[0m\x1b[2J");
    screen.push_str(&b.screen());
    out(&screen);
    let mut decoder = KeyDecoder::new();
    let mut buf = [0u8; 32];
    'outer: loop {
        // Sleep until a key or socket data; no timeout unless events are left.
        let tick = b.tick(&mut loader);
        let busy = tick.redrawn;
        if busy {
            out(&b.screen());
        }
        let watch = |fd, write| sys::PollFd {
            fd,
            events: if write { sys::POLLOUT } else { sys::POLLIN },
            revents: 0,
        };
        let mut fds = Vec::from([watch(0, false)]);
        fds.extend(loader.socket_fds().map(|(fd, w)| watch(fd as i32, w)));
        let wait = match (loader.rest_limit(busy), tick.next) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if sys::ppoll(&mut fds, wait).is_err() || fds[0].revents == 0 {
            continue;
        }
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

/// `/bin/iron-desktop` (or `iron-browser --desktop`): the graphical desktop.
fn run_desktop() -> i32 {
    let mut saved = Termios {
        iflag: 0,
        oflag: 0,
        cflag: 0,
        lflag: 0,
        line: 0,
        cc: [0; 19],
    };
    let console = sys::ioctl(0, TCGETS, (&raw mut saved) as usize).is_ok();
    if console {
        let mut raw = saved;
        raw.lflag &= !(ICANON | ECHO | ECHOE | ISIG);
        let _ = sys::ioctl(0, TCSETS, (&raw const raw) as usize);
    }
    let mut loader = VfsLoader::new(None);
    let status = match desktop::run(&mut loader) {
        Ok(status) => status,
        Err(e) => {
            err(&format!("iron-desktop: {e}\n"));
            1
        }
    };
    if console {
        let _ = sys::ioctl(0, TCSETS, (&raw const saved) as usize);
    }
    status
}

fn main() -> i32 {
    stack::on_large_stack(run)
}

/// The zone in `TZ` or `/etc/timezone`; UTC when neither names one.
fn set_time_zone() {
    let name = iron_rt::envs()
        .find_map(|v| v.strip_prefix("TZ="))
        .map(|v| String::from(v.trim_start_matches(':')))
        .filter(|v| !v.is_empty())
        .or_else(|| net::read_text("/etc/timezone"));
    if let Some(name) = name {
        core_engine::zone::set_local(name.trim());
    }
}

extern "C" fn run() -> i32 {
    set_time_zone();
    let name = iron_rt::args().next().unwrap_or("");
    // One browser window of the desktop, started by it.
    if iron_rt::args().nth(1) == Some("--page")
        && let Some(path) = iron_rt::args().nth(2)
    {
        return pages::serve(&mut VfsLoader::new(None), path).unwrap_or_else(|e| {
            err(&format!("iron-browser: página: {e}\n"));
            1
        });
    }
    if name.rsplit('/').next() == Some("iron-desktop") || iron_rt::args().any(|a| a == "--desktop")
    {
        return run_desktop();
    }
    let mut page = None;
    let (mut dump, mut dump_dom, mut text, mut graphical) = (false, false, false, false);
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
            "--window" | "-g" => graphical = true,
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
    if graphical {
        return interactive_with(&start, true);
    }
    if text || !sys::is_tty(0) {
        let (_, cols) = terminal_size();
        let b = Browser::new(cols, 25, &start, &mut VfsLoader::new(None));
        if !b.message.is_empty() {
            err(&format!("{}\n", b.message));
        }
        out(&b.page().plain());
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
    let mut loader = VfsLoader::new(None);
    let browser = Browser::with_images(80, 25, path, &mut loader, true);
    match core_engine::render_browser(&browser, &Options::new(w, h, &address)) {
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
