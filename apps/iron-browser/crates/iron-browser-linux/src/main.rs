//! IRON Browser for Linux: thin host adapter. `std` is used only for the
//! command line, reading the document and writing output files; the whole
//! engine is `iron-browser-core`, shared with the IRON OS executable.

use core::websocket::{CLOSED, Event, JsSocket};
use iron_browser_core::browser::{self, Browser, KeyDecoder, Loader};
use iron_browser_core::{self as core, Options};
use std::io::{IsTerminal, Read, Write};
use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::process::{Command, ExitCode, Stdio};

#[global_allocator]
static HEAP: iron_alloc::SizeClasses<std::alloc::System, { 256 << 10 }> =
    iron_alloc::SizeClasses::new(std::alloc::System);

const USAGE: &str = "\
usage: iron-browser [file.html | iron://page]      interactive text-mode browser
       iron-browser --window [address]             graphical window (X11, also `ssh -X`)
       iron-browser --screenshot <address> <out.png>  graphical view saved as PNG
       iron-browser <file.html> [options]
       iron-browser --self-test
options:
  --text             print the page as the text-mode browser shows it
  --dump-layout      print DOM size, layout tree and render summary
                     (default when stdin is not a terminal)
  --dump-dom         print the DOM tree
  --dump-display     print the display list
  --dump-scripts     print what the page scripts did (ran, errors, logs)
  --png <out.png>    write the rendering as PNG
  --ppm <out.ppm>    write the rendering as PPM (P6)
  --width <px>       viewport width (default 800)
  --height <px>      viewport height (default 600)
  --no-chrome        render the page without the IRON bar
  --tape <dir>       with --screenshot: record the network answers in <dir>, or
                     play them back when it exists, with a clock that repeats";

fn fail(message: &str) -> ExitCode {
    eprintln!("iron-browser: {message}");
    ExitCode::from(2)
}

mod net;
mod tape;
mod x11;

/// Three quarters of the main thread's stack, which is where scripts run.
fn stack_budget() -> Option<usize> {
    let limits = std::fs::read_to_string("/proc/self/limits").ok()?;
    let line = limits
        .lines()
        .find_map(|l| l.strip_prefix("Max stack size"))?;
    // "unlimited" leaves the engine's default.
    let bytes: usize = line.split_whitespace().next()?.parse().ok()?;
    Some((bytes / 4 * 3).min(32 << 20))
}

/// The zone in `TZ`, or the one `/etc/localtime` links to.
fn set_time_zone() {
    let link = || {
        let path = std::fs::read_link("/etc/localtime").ok()?;
        let path = path.to_str()?;
        path.split_once("zoneinfo/")
            .map(|(_, name)| name.to_string())
    };
    let name = std::env::var("TZ")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(link);
    if let Some(name) = name {
        core::zone::set_local(name.trim_start_matches(':'));
    }
}

fn main() -> ExitCode {
    set_time_zone();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dump_scripts = args.iter().any(|a| a == "--dump-scripts");
    if let Some(i) = args.iter().position(|a| a == "--fetch") {
        let Some(url) = args.get(i + 1).and_then(|u| iron_net::url::Url::parse(u)) else {
            return fail("--fetch needs an http:// or https:// URL");
        };
        let mut client = net::client();
        let start = std::time::Instant::now();
        return match client.fetch(&url, None) {
            Ok(r) => {
                let text = r.text();
                let title = core::html::parse(&text)
                    .map(|d| core::text::document_title(&d))
                    .unwrap_or_default();
                println!(
                    "url: {}\nstatus: {} {}\nsecurity: {}\nbody: {} bytes ({:?})\ntitle: {}\ncookies: {}\ntime: {} ms",
                    r.url,
                    r.status,
                    r.reason,
                    r.security,
                    r.body.len(),
                    r.content_type(),
                    title,
                    client.cookies.len(),
                    start.elapsed().as_millis()
                );
                if args.iter().any(|a| a == "--body") {
                    println!("{text}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(&format!("{url}: {e}")),
        };
    }
    if args.iter().any(|a| a == "--self-test") {
        let (report, ok) = core::self_test();
        print!("{report}");
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if let Some(i) = args.iter().position(|a| a == "--desktop-screenshot") {
        // The IRON OS desktop with a browser and a terminal window, as PNG.
        let Some(out) = args.get(i + 1) else {
            return fail("usage: iron-browser --desktop-screenshot <out.png> [address]");
        };
        let address = args
            .get(i + 2)
            .map_or_else(|| String::from(browser::HOME), |a| address_of(a));
        let mut loader = LinuxLoader::new(None);
        let mut desktop = iron_desktop::Desktop::new(1024, 768);
        desktop.set_clock("12:00");
        let term = desktop.open_terminal();
        // The shell's side: what it prints and what its terminal echoes.
        desktop.terminal_output(
            term,
            b"IRON OS user shell\r\nType 'help' for commands.\r\n\x1b[1;36miron\x1b[0m / $ \
              ls\r\n\x1b[1;34mbin\x1b[0m  \x1b[32mrun.sh\x1b[0m  \x1b[4mlink\x1b[0m  \x1b[7m rev \x1b[0m\r\n\
              \x1b[38;5;208m256\x1b[0m \x1b[38;2;160;120;255mtruecolor\x1b[0m \xe6\xbc\xa2\xe5\xad\x97 e\xcc\x81\r\n\
              \x1b[1;36miron\x1b[0m / $ ",
        );
        desktop.open_browser(&address, &mut loader);
        desktop.handle(iron_desktop::Input::Move(700, 400), &mut loader);
        let (frame, _) = desktop.frame();
        if let Err(e) = std::fs::write(out, frame.to_png()) {
            return fail(&format!("{out}: {e}"));
        }
        return ExitCode::SUCCESS;
    }
    if let Some(i) = args.iter().position(|a| a == "--screenshot") {
        // The graphical interface without a window: one frame as PNG.
        let (Some(address), Some(out)) = (args.get(i + 1), args.get(i + 2)) else {
            return fail("usage: iron-browser --screenshot <address> <out.png>");
        };
        let mut loader: Box<dyn Loader> = Box::new(LinuxLoader::new(None));
        if let Some(at) = args.iter().position(|a| a == "--tape") {
            let Some(dir) = args.get(at + 1) else {
                return fail("--tape needs a folder");
            };
            loader = match tape::Tape::new(dir, LinuxLoader::new(None)) {
                Ok(tape) => Box::new(tape),
                Err(e) => return fail(&format!("{dir}: {e}")),
            };
        }
        let loader = &mut *loader;
        let start = std::time::Instant::now();
        // Then, optionally, WIDTHxHEIGHT, notches of the wheel and letters
        // pressed with Ctrl.
        let size = args.get(i + 3).and_then(|s| s.split_once('x'));
        let (w, h) = size.map_or((1024, 720), |(w, h)| {
            (w.parse().unwrap_or(1024), h.parse().unwrap_or(720))
        });
        let mut gui = core::gui::Gui::new(w, h, &address_of(address), loader);
        for key in args.iter().skip(i + 4).filter(|k| !k.starts_with('-')) {
            // `eval=…` runs JavaScript in the page and prints its value.
            if let Some(source) = key.strip_prefix("eval=") {
                println!("{}", gui.browser.evaluate(source));
                continue;
            }
            // `down=N` turns the wheel N notches, at the pace of a hand.
            if let Some(n) = key.strip_prefix("down=").and_then(|n| n.parse().ok()) {
                let from = std::time::Instant::now();
                let (mut worst, mut sum) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
                for _ in 0..n {
                    let step = std::time::Instant::now();
                    gui.handle(core::gui::Event::Wheel(1), loader);
                    let handled = step.elapsed();
                    gui.tick(loader);
                    let ticked = step.elapsed();
                    let frame = gui.frame();
                    let painted = step.elapsed() - ticked;
                    if args.iter().any(|a| a == "--check") {
                        gui.repaint();
                        let whole = gui.frame();
                        let pairs = frame.pixels.iter().zip(&whole.pixels);
                        let wrong = pairs.filter(|(a, b)| a.abs_diff(**b) > 1).count();
                        if wrong > 0 {
                            println!("{wrong} bytes of the frame are out of date");
                        }
                    }
                    if args.iter().any(|a| a == "--frames") {
                        println!(
                            "wheel {handled:?} tick {:?} paint {painted:?}",
                            ticked - handled
                        );
                    }
                    worst = worst.max(step.elapsed());
                    sum += step.elapsed();
                    std::thread::sleep(
                        std::time::Duration::from_millis(16).saturating_sub(step.elapsed()),
                    );
                }
                let settled = from.elapsed();
                while from.elapsed() < settled + std::time::Duration::from_secs(2) {
                    gui.tick(loader);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                println!("{n} notches, mean {:?}, slowest {worst:?}", sum / n.max(1));
                continue;
            }
            let command = key
                .chars()
                .next()
                .and_then(|c| core::tabs::Shortcut::with_ctrl(c, c.is_uppercase()));
            let event = match command {
                _ if key == "menu" => core::gui::Event::Shortcut(core::tabs::Shortcut::Menu),
                Some(command) => core::gui::Event::Shortcut(command),
                None => continue,
            };
            gui.handle(event, loader);
        }
        let frame = gui.frame();
        if let Err(e) = std::fs::write(out, frame.to_png()) {
            return fail(&format!("{out}: {e}"));
        }
        println!(
            "{} · {} · {} ms",
            gui.browser.url,
            gui.browser.message,
            start.elapsed().as_millis()
        );
        if args.iter().any(|a| a == "--dump-dom") {
            print!("{}", gui.browser.dom().dump());
        }
        if dump_scripts {
            let report = &gui.browser.script_report;
            eprintln!(
                "scripts: ran={} external={} errors={:?}",
                report.ran, report.external, report.errors
            );
            for log in &report.logs {
                eprintln!("log: {log}");
            }
        }
        return ExitCode::SUCCESS;
    }
    if let Some(i) = args.iter().position(|a| a == "--window") {
        let target = args
            .iter()
            .enumerate()
            .find(|(j, a)| *j != i && !a.starts_with("--"))
            .map_or_else(|| String::from(browser::HOME), |(_, a)| address_of(a));
        return run_window(&target);
    }
    let mut input = None;
    let mut png = None;
    let mut ppm = None;
    let (mut width, mut height) = (800, 600);
    let (mut dump_dom, mut dump_display, mut chrome) = (false, false, true);
    let (mut text, mut explicit) = (false, false);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        let number = |v: Result<String, String>| -> Result<i32, String> {
            v?.parse::<i32>().map_err(|e| format!("bad number: {e}"))
        };
        explicit |= arg.starts_with("--") && arg != "--no-chrome";
        let result = match arg.as_str() {
            "--dump-layout" => Ok(()),
            "--text" => {
                let _: () = text = true;
                Ok(())
            }
            "--dump-dom" => {
                let _: () = dump_dom = true;
                Ok(())
            }
            "--dump-display" => {
                let _: () = dump_display = true;
                Ok(())
            }
            "--dump-scripts" => Ok(()),
            "--no-chrome" => {
                let _: () = chrome = false;
                Ok(())
            }
            "--png" => value("--png").map(|v| png = Some(v)),
            "--ppm" => value("--ppm").map(|v| ppm = Some(v)),
            "--width" => number(value("--width")).map(|v| width = v),
            "--height" => number(value("--height")).map(|v| height = v),
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            a if a.starts_with('-') => Err(format!("unknown option {a}\n{USAGE}")),
            a => {
                let _: () = input = Some(a.to_string());
                Ok(())
            }
        };
        if let Err(e) = result {
            return fail(&e);
        }
    }
    let interactive =
        !explicit && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if text || interactive {
        let target = input
            .as_deref()
            .map_or_else(|| String::from(browser::HOME), address_of);
        if interactive {
            return run_interactive(&target);
        }
        let browser = Browser::new(80, 25, &target, &mut LinuxLoader::new(None));
        if !browser.message.is_empty() {
            eprintln!("{}", browser.message);
        }
        if dump_scripts {
            let report = &browser.script_report;
            eprintln!(
                "scripts: ran={} external={} errors={:?}",
                report.ran, report.external, report.errors
            );
            for log in &report.logs {
                eprintln!("log: {log}");
            }
        }
        print!("{}", browser.page().plain());
        return ExitCode::SUCCESS;
    }
    let Some(path) = input else {
        return fail(USAGE);
    };
    let source = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) => return fail(&format!("{path}: {e}")),
    };
    let address = match std::fs::canonicalize(&path) {
        Ok(p) => format!("file://{}", p.display()),
        Err(_) => path.clone(),
    };
    let options = Options {
        chrome,
        ..Options::new(width, height, &address)
    };
    let mut loader = LinuxLoader::new(None);
    let browser = Browser::with_images(80, 25, &address_of(&path), &mut loader, true);
    let page = match core::render_browser(&browser, &options) {
        Ok(page) => page,
        Err(e) => return fail(&e.to_string()),
    };
    let mut out = String::new();
    if dump_dom {
        out.push_str(&page.dom.dump());
    }
    out.push_str(&core::report(&path, source.len(), &page));
    if dump_display {
        out.push_str(&core::paint::dump_display_list(&page.display_list));
    }
    for (target, bytes) in [
        (png.as_ref(), png.as_ref().map(|_| page.canvas.to_png())),
        (ppm.as_ref(), ppm.as_ref().map(|_| page.canvas.to_ppm())),
    ] {
        if let (Some(target), Some(bytes)) = (target, bytes) {
            if let Err(e) = std::fs::write(target, &bytes) {
                return fail(&format!("{target}: {e}"));
            }
            out.push_str(&format!("wrote {target} ({} bytes)\n", bytes.len()));
        }
    }
    let _ = std::io::stdout().write_all(out.as_bytes());
    ExitCode::SUCCESS
}

/// Turns a command-line argument into a browser address: an existing file
/// becomes its absolute path; anything else (URL, domain, search) is kept.
fn address_of(arg: &str) -> String {
    if arg.contains("://") || arg.starts_with('/') {
        return arg.to_string();
    }
    match std::fs::canonicalize(arg) {
        Ok(p) => p.display().to_string(),
        Err(_) => arg.to_string(),
    }
}

fn settings_path() -> Option<std::path::PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    Some(config.join("iron-browser/settings"))
}

/// Files from the file system and web pages through `iron-net`.
struct LinuxLoader {
    client: Option<iron_net::http::Client<net::LinuxNet>>,
    sockets: Vec<(u32, JsSocket<net::Tcp>)>,
    fetches: iron_net::http::Batch<net::Tcp>,
    /// The URL the client is partitioned for.
    top: String,
    /// The bits of the active tab in every request id.
    scope: u32,
    /// Answers brought ahead: the tab (as its scope), address and answer.
    kept: Vec<(u32, String, Result<browser::Fetched, String>)>,
    /// Terminal row for progress messages (interactive mode).
    status_row: Option<usize>,
    /// The window draws between turns, so pages show before their scripts run.
    progressive: bool,
}

impl LinuxLoader {
    /// Sleeps until `input` or a WebSocket is readable (not at all if
    /// `busy`). True when `input` is.
    fn wait(&self, input: RawFd, busy: bool, next: Option<u64>) -> bool {
        #[repr(C)]
        struct PollFd {
            fd: i32,
            events: i16,
            revents: i16,
        }
        unsafe extern "C" {
            fn poll(fds: *mut PollFd, count: std::ffi::c_ulong, timeout: i32) -> i32;
        }
        let watch = |fd, write: bool| PollFd {
            fd,
            events: if write { 4 } else { 1 }, // POLLOUT or POLLIN
            revents: 0,
        };
        let mut fds = vec![watch(input, false)];
        // A negative `input` waits for downloads only: an unread socket
        // message would otherwise end every sleep at once.
        let sockets = self.sockets.iter().filter(|_| input >= 0);
        let sockets = sockets.filter_map(|(_, s)| s.connection());
        fds.extend(sockets.map(|c| watch(c.as_raw_fd(), false)));
        let waits = self.fetches.waits();
        fds.extend(waits.map(|(fd, write)| watch(fd, write)));
        // Not while a fetch blocks (`input` < 0): the news is for the pages.
        let news = input >= 0 && self.fetches.take_news();
        let timeout = if busy || news || self.fetches.waits().any(|w| w.0 < 0) {
            0
        } else if self.fetches.connecting() {
            50 // connect deadlines do not wait for the socket
        } else if self.fetches.waits().next().is_some() {
            1000 // fetches have deadlines
        } else {
            -1
        };
        // A page timer may be due before anything arrives.
        let next = next.map_or(-1, |ms| ms.min(60_000) as i32);
        let timeout = match (timeout, next) {
            (-1, next) => next,
            (timeout, -1) => timeout,
            (timeout, next) => timeout.min(next),
        };
        // SAFETY: `fds` is a live array of `fds.len()` `struct pollfd`.
        unsafe { poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
        fds[0].revents != 0
    }

    /// Checks that `url` can be fetched and sets up the client.
    fn prepare(&mut self, url: &str) -> Result<iron_net::url::Url, String> {
        let parsed =
            iron_net::url::Url::parse(url).ok_or_else(|| format!("dirección no válida: {url}"))?;
        let client = self.client.get_or_insert_with(net::client);
        if client.roots.is_empty() && parsed.is_https() {
            return Err(format!(
                "no hay certificados raíz de confianza ({})",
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
            progressive: false,
            sockets: Vec::new(),
            fetches: Default::default(),
            top: String::new(),
        }
    }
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
        security: r.security,
        headers: r.headers.clone(),
    })
}

impl Loader for LinuxLoader {
    fn scope(&mut self, tab: u32) -> bool {
        // Engines number their requests from 0; the tab goes above them.
        self.scope = tab << 20;
        true
    }

    fn stored(&mut self) -> Option<String> {
        std::fs::read_to_string(settings_path()?).ok()
    }

    fn store(&mut self, text: &str) {
        let Some(path) = settings_path() else {
            return;
        };
        // Written apart and renamed, so that a crash loses nothing.
        let new = path.with_extension("new");
        let saved = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                use std::io::Write;
                use std::os::unix::fs::OpenOptionsExt;
                let _ = std::fs::remove_file(&new);
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&new)?
                    .write_all(text.as_bytes())
            })
            .and_then(|()| std::fs::rename(&new, &path));
        if let Err(e) = saved {
            eprintln!("iron-browser: {}: {e}", path.display());
        }
    }

    fn has_cookies(&mut self) -> bool {
        true
    }

    fn clear_cookies(&mut self) {
        let client = self.client.get_or_insert_with(net::client);
        client.cookies = Default::default();
    }

    fn list(&mut self, path: &str) -> Option<Vec<core::browser::DirEntry>> {
        let entries = std::fs::read_dir(path).ok()?;
        Some(
            entries
                .flatten()
                .take(4096)
                .map(|e| core::browser::DirEntry {
                    name: e.file_name().to_string_lossy().into_owned(),
                    dir: e.file_type().is_ok_and(|t| t.is_dir()),
                })
                .collect(),
        )
    }

    fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if meta.len() > core::html::MAX_INPUT as u64 {
            return Err(format!("larger than {} bytes", core::html::MAX_INPUT));
        }
        std::fs::read(path).map_err(|e| e.to_string())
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
        use std::io::Read;
        std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(buffer))
            .is_ok()
    }

    fn stack_bytes(&self) -> Option<usize> {
        stack_budget()
    }

    fn wall_clock(&self) -> Option<fn() -> u64> {
        Some(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |time| time.as_millis() as u64)
        })
    }

    fn now_ms(&mut self) -> Option<u64> {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let start = START.get_or_init(std::time::Instant::now);
        Some(start.elapsed().as_millis() as u64)
    }

    fn wait_fetch(&mut self) {
        self.wait(-1, false, None);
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
        Some(
            self.fetches
                .poll(client, id ^ self.scope)?
                .and_then(fetched),
        )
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
        self.progressive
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
            let mut out = std::io::stdout();
            let _ = write!(out, "\x1b[{row};1H\x1b[0;30;47m {message}\x1b[K\x1b[0m");
            let _ = out.flush();
        }
    }
}

fn stty(args: &[&str]) -> Option<String> {
    let out = Command::new("stty")
        .args(args)
        .stdin(Stdio::inherit())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Full-screen browser on the controlling terminal (raw mode through `stty`).
fn run_interactive(target: &str) -> ExitCode {
    let (rows, cols) = stty(&["size"])
        .and_then(|s| {
            let mut it = s.split_whitespace().map(|v| v.parse::<usize>().ok());
            Some((it.next()??, it.next()??))
        })
        .unwrap_or((25, 80));
    let Some(saved) = stty(&["-g"]) else {
        return fail("cannot read terminal settings (stty)");
    };
    if stty(&["-icanon", "-echo", "-isig", "min", "1", "time", "0"]).is_none() {
        return fail("cannot switch the terminal to raw mode (stty)");
    }
    let mut stdout = std::io::stdout();
    let mut loader = LinuxLoader::new(Some(rows));
    let mut b = Browser::new(cols, rows, target, &mut loader);
    let _ = write!(stdout, "\x1b[?1049h\x1b[?25l\x1b[2J{}", b.screen());
    let _ = stdout.flush();
    let mut decoder = KeyDecoder::new();
    // Unbuffered, so that `poll` sees every byte not yet read.
    let Ok(stdin) = std::io::stdin().as_fd().try_clone_to_owned() else {
        return fail("cannot read the terminal");
    };
    let mut stdin = std::fs::File::from(stdin);
    let mut buf = [0u8; 64];
    'outer: loop {
        // Sleep until a key or socket data; no timeout unless events are left.
        let tick = b.tick(&mut loader);
        let busy = tick.redrawn;
        if busy {
            let _ = write!(stdout, "{}", b.screen());
            let _ = stdout.flush();
        }
        if !loader.wait(stdin.as_raw_fd(), busy, tick.next) {
            continue;
        }
        let n = match stdin.read(&mut buf) {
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
        let _ = write!(stdout, "{}", b.screen());
        let _ = stdout.flush();
    }
    let _ = write!(stdout, "\x1b[0m\x1b[?25h\x1b[?1049l");
    let _ = stdout.flush();
    let _ = stty(&[saved.as_str()]);
    ExitCode::SUCCESS
}

/// Browser key for an X11 keysym (Latin-1, Unicode and function keys).
fn key_of(keysym: u32, state: u16) -> Option<browser::Key> {
    use browser::Key;
    let ctrl = state & 4 != 0;
    Some(match keysym {
        0xff0d | 0xff8d => Key::Enter,
        0xff09 => Key::Tab,
        0xfe20 => Key::BackTab,
        0xff08 => Key::Backspace,
        0xff1b => Key::Escape,
        0xff52 => Key::Up,
        0xff54 => Key::Down,
        0xff55 => Key::PageUp,
        0xff56 => Key::PageDown,
        0xff50 => Key::Home,
        0xff57 => Key::End,
        0x63 | 0x43 if ctrl => Key::Interrupt,
        0x20..=0x7e | 0xa0..=0xff => Key::Char(char::from_u32(keysym)?),
        0x0100_0100..=0x0110_ffff => Key::Char(char::from_u32(keysym - 0x0100_0000)?),
        _ => return None,
    })
}

/// The command of a key with Ctrl or Alt, and F5 and F10.
fn shortcut_of(sym: u32, state: u16) -> Option<core::tabs::Shortcut> {
    use core::tabs::Shortcut;
    let (shift, ctrl, alt) = (state & 1 != 0, state & 4 != 0, state & 8 != 0);
    match sym {
        0xff09 | 0xfe20 if ctrl => Some(if shift || sym == 0xfe20 {
            Shortcut::PrevTab
        } else {
            Shortcut::NextTab
        }),
        0xff51 if alt => Some(Shortcut::Back),
        0xff53 if alt => Some(Shortcut::Forward),
        0xff50 if alt => Some(Shortcut::Home),
        0xffc2 => Some(Shortcut::Reload),
        0xffc7 => Some(Shortcut::Menu),
        _ if ctrl => Shortcut::with_ctrl(char::from_u32(sym)?, shift),
        _ => None,
    }
}

/// Runs of rows that differ between `old` (empty: nothing shown) and `new`.
fn changed_rows(old: &[u32], new: &[u32], w: usize, h: usize) -> Vec<(usize, usize)> {
    let differs = |y: usize| old.is_empty() || old[y * w..(y + 1) * w] != new[y * w..(y + 1) * w];
    let mut runs = Vec::new();
    let mut y = 0;
    while y < h {
        if !differs(y) {
            y += 1;
            continue;
        }
        let start = y;
        while y < h && differs(y) {
            y += 1;
        }
        runs.push((start, y));
    }
    runs
}

/// Graphical browser in an X11 window (B2).
fn run_window(target: &str) -> ExitCode {
    use core::gui::{Event, Gui};
    let mut display = match x11::Display::open() {
        Ok(d) => d,
        Err(e) => return fail(&e),
    };
    let (w, h) = (1024, 720);
    if let Err(e) = display.create_window("IRON Browser", w as u16, h as u16) {
        return fail(&e);
    }
    let mut loader = LinuxLoader::new(None);
    loader.progressive = true;
    let mut gui = Gui::new(w, h, target, &mut loader);
    gui.releases = true;
    let mut pixels: Vec<u32> = Vec::new();
    // What the window shows (to send only the rows that change).
    let mut on_screen: Vec<u32> = Vec::new();
    let mut shown = None;
    'events: loop {
        // Wait for one event, then take every event already queued (mouse
        // motion comes in bursts) before drawing once.
        let tick = gui.tick(&mut loader);
        let busy = tick.redrawn;
        let mut force = busy;
        let input =
            display.pending() || loader.wait(display.fd(), busy || shown.is_none(), tick.next);
        let mut first = input;
        while first || display.pending() {
            first = false;
            let event = match display.next_event() {
                Ok(e) => e,
                Err(e) => return fail(&e),
            };
            let ev = match event {
                x11::XEvent::Close => break 'events,
                x11::XEvent::Expose => {
                    force = true;
                    on_screen.clear();
                    None
                }
                x11::XEvent::Configure(cw, ch) => {
                    if (cw, ch) == gui.size() {
                        None
                    } else {
                        force = true;
                        Some(Event::Resize(cw, ch))
                    }
                }
                x11::XEvent::Motion(x, y) => Some(Event::Move(x, y)),
                x11::XEvent::Button(1, x, y) => Some(Event::Click(x, y)),
                x11::XEvent::Button(2, x, y) => Some(Event::Middle(x, y)),
                x11::XEvent::Button(3, x, y) => Some(Event::Context(x, y)),
                x11::XEvent::Release(1) => Some(Event::Release),
                x11::XEvent::Release(_) => None,
                x11::XEvent::Button(4, _, _) => Some(Event::Wheel(-1)),
                x11::XEvent::Button(5, _, _) => Some(Event::Wheel(1)),
                x11::XEvent::Button(6, _, _) => Some(Event::Sideways(-1)),
                x11::XEvent::Button(7, _, _) => Some(Event::Sideways(1)),
                x11::XEvent::Button(8, _, _) => Some(Event::Key(browser::Key::Backspace)),
                x11::XEvent::Button(..) => None,
                x11::XEvent::Key(sym, state) => shortcut_of(sym, state)
                    .map(Event::Shortcut)
                    .or_else(|| key_of(sym, state).map(Event::Key)),
            };
            if let Some(ev) = ev {
                let generation = gui.browser.generation;
                if !gui.handle(ev, &mut loader) {
                    break 'events;
                }
                force |= gui.browser.generation != generation || !matches!(ev, Event::Move(..));
            }
        }
        // Pointer moves repaint only when what they point at changes.
        let state = (gui.hover(), gui.status());
        if force || shown.as_ref() != Some(&state) {
            let frame = gui.frame();
            let (w, h) = (frame.width, frame.height);
            pixels.resize(w * h, 0);
            core::gui::to_xrgb(&frame, &mut pixels, w);
            if on_screen.len() != pixels.len() {
                on_screen.clear();
            }
            for (y0, y1) in changed_rows(&on_screen, &pixels, w, h) {
                if let Err(e) = display.put_rows(&pixels, w, y0, y1) {
                    return fail(&e);
                }
            }
            on_screen.clone_from(&pixels);
            shown = Some(state);
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::changed_rows;

    #[test]
    fn only_changed_rows_are_sent() {
        let old = vec![0u32; 4 * 5];
        let mut new = old.clone();
        new[4 + 1] = 7; // row 1
        new[2 * 4] = 7; // row 2
        new[4 * 4 + 3] = 7; // row 4
        assert_eq!(changed_rows(&old, &new, 4, 5), [(1, 3), (4, 5)]);
        assert_eq!(changed_rows(&[], &new, 4, 5), [(0, 5)]);
        assert!(changed_rows(&new, &new, 4, 5).is_empty());
    }
}
