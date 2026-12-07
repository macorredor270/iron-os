//! IRON Browser for Linux: thin host adapter. `std` is used only for the
//! command line, reading the document and writing output files; the whole
//! engine is `iron-browser-core`, shared with the IRON OS executable.

use iron_browser_core::browser::{self, Browser, KeyDecoder, Loader};
use iron_browser_core::{self as core, Options};
use std::io::{IsTerminal, Read, Write};
use std::process::{Command, ExitCode, Stdio};

const USAGE: &str = "\
usage: iron-browser [file.html | iron://page]      interactive text-mode browser
       iron-browser <file.html> [options]
       iron-browser --self-test
options:
  --text             print the page as the text-mode browser shows it
  --dump-layout      print DOM size, layout tree and render summary
                     (default when stdin is not a terminal)
  --dump-dom         print the DOM tree
  --dump-display     print the display list
  --png <out.png>    write the rendering as PNG
  --ppm <out.ppm>    write the rendering as PPM (P6)
  --width <px>       viewport width (default 800)
  --height <px>      viewport height (default 600)
  --no-chrome        render the page without the IRON bar";

fn fail(message: &str) -> ExitCode {
    eprintln!("iron-browser: {message}");
    ExitCode::from(2)
}

mod net;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--fetch") {
        let Some(url) = args.get(i + 1).and_then(|u| iron_net::url::Url::parse(u)) else {
            return fail("--fetch needs an http:// or https:// URL");
        };
        let mut client = net::client();
        let start = std::time::Instant::now();
        return match client.fetch(&url, None) {
            Ok(r) => {
                let text = r.text();
                let title = core::html::parse(&text).map(|d| core::text::document_title(&d)).unwrap_or_default();
                println!("url: {}\nstatus: {} {}\nsecurity: {}\nbody: {} bytes ({:?})\ntitle: {}\ncookies: {}\ntime: {} ms",
                    r.url, r.status, r.reason, r.security, r.body.len(), r.content_type(), title, client.cookies.len(), start.elapsed().as_millis());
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
            "--text" => Ok(text = true),
            "--dump-dom" => Ok(dump_dom = true),
            "--dump-display" => Ok(dump_display = true),
            "--no-chrome" => Ok(chrome = false),
            "--png" => value("--png").map(|v| png = Some(v)),
            "--ppm" => value("--ppm").map(|v| ppm = Some(v)),
            "--width" => number(value("--width")).map(|v| width = v),
            "--height" => number(value("--height")).map(|v| height = v),
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            a if a.starts_with('-') => Err(format!("unknown option {a}\n{USAGE}")),
            a => Ok(input = Some(a.to_string())),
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
        print!("{}", browser.page.plain());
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
    let page = match core::render(&source, &options) {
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

/// Files from the file system and web pages through `iron-net`.
struct LinuxLoader {
    client: Option<iron_net::http::Client<net::LinuxNet>>,
    /// Terminal row for progress messages (interactive mode).
    status_row: Option<usize>,
}

impl LinuxLoader {
    fn new(status_row: Option<usize>) -> Self {
        Self { client: None, status_row }
    }
}

impl Loader for LinuxLoader {
    fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if meta.len() > core::html::MAX_INPUT as u64 {
            return Err(format!("larger than {} bytes", core::html::MAX_INPUT));
        }
        std::fs::read(path).map_err(|e| e.to_string())
    }

    fn fetch(&mut self, url: &str, post: Option<&browser::Post>) -> Result<browser::Fetched, String> {
        let parsed = iron_net::url::Url::parse(url).ok_or_else(|| format!("dirección no válida: {url}"))?;
        let client = self.client.get_or_insert_with(net::client);
        if client.roots.is_empty() && parsed.is_https() {
            return Err(format!("no hay certificados raíz de confianza ({})", net::ROOTS_PATH));
        }
        let body = post.map(|p| iron_net::http::Body { content_type: &p.content_type, data: &p.body });
        let r = client.fetch(&parsed, body)?;
        let content_type = r.content_type();
        let text = if content_type.starts_with("text/") || content_type.contains("html") || content_type.contains("xml") {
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
        })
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
    let mut stdin = std::io::stdin().lock();
    let mut buf = [0u8; 64];
    'outer: while let Ok(n) = stdin.read(&mut buf) {
        if n == 0 {
            break;
        }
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
