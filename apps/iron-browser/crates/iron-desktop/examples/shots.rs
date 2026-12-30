//! Host-only pictures of the desktop, for looking at it:
//! `cargo run --example shots -p iron-desktop` writes `build/desktop-shots/`.
//! Clock, meters, files and pages here are made up.

use iron_browser_core::browser::{DirEntry, Key, Loader};
use iron_desktop::{Desktop, Input, config, keys::SUPER};

const SHIPPED: &str = include_str!("../../../../../userland/rootfs/etc/iron/desktop.conf");

const PAGE: &str = "<title>IRON OS</title><h1>IRON OS</h1><p>Un sistema propio, escrito en \
    Rust sin código de terceros. Esta página es un ejemplo con texto suficiente para ver \
    cómo se parten las líneas.</p><h2>Novedades</h2><ul><li>Escritorio en mosaico</li>\
    <li>Ajustes en vivo</li><li><a href=\"/a\">Guía de atajos</a></li></ul>";

struct Fake;

impl Loader for Fake {
    fn load(&mut self, url: &str) -> Result<Vec<u8>, String> {
        if url.contains("largo") {
            let title = "Un título larguísimo que no cabe en ninguna pestaña ni ventana ".repeat(3);
            return Ok(format!("<title>{title}</title><p>x").into_bytes());
        }
        Ok(PAGE.into())
    }
    fn list(&mut self, _: &str) -> Option<Vec<DirEntry>> {
        Some(entries(
            &[
                "cat",
                "cp",
                "grep",
                "iron-browser",
                "ls",
                "mkdir",
                "sh",
                "uname",
            ],
            false,
        ))
    }
}

fn entries(names: &[&str], dir: bool) -> Vec<DirEntry> {
    names
        .iter()
        .map(|n| DirEntry {
            name: n.to_string(),
            dir,
        })
        .collect()
}

fn desktop(w: i32, h: i32, bar: &str) -> Desktop {
    let mut d = Desktop::new(w, h);
    d.load_config(config::set_value(SHIPPED, "escritorio", "barra", bar));
    d.set_clock("10:24 UTC");
    d.set_stats(Some(23), Some(41));
    d.set_power(true);
    d
}

fn terminal(d: &mut Desktop) {
    let id = d.open_terminal();
    d.terminal_output(
        id,
        b"iron:/# uname -a\r\nIRON 0.1 x86_64\r\niron:/# ls /\r\nbin  dev  etc  proc  tmp  usr\r\niron:/# ",
    );
}

fn files(d: &mut Desktop) {
    d.open_files("/home/");
    for action in d.take_actions() {
        if let iron_desktop::Action::Files(id, iron_desktop::files::Request::List(path)) = action {
            let mut list = entries(&["documentos", "imagenes", "proyectos"], true);
            list.extend(entries(&["notas.txt", "lista.md", "foto.png"], false));
            d.files_chunk(id, &path, Some(list), true);
        }
    }
}

fn chord(d: &mut Desktop, c: char) {
    d.handle(Input::Chord(SUPER, c), &mut Fake);
}

fn save(d: &mut Desktop, name: &str) {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../../build/desktop-shots"
    );
    std::fs::create_dir_all(dir).unwrap();
    let (w, _) = d.size();
    // Past any opening motion.
    d.tick(1000);
    d.tick(2000);
    let png = d.frame().0.to_png();
    std::fs::write(format!("{dir}/{name}-{w}.png"), png).unwrap();
}

/// Copies only the damaged rectangles, then checks them against a full
/// repaint.
fn step(d: &mut Desktop, shadow: &mut [u8], name: &str) -> bool {
    let (frame, damage) = d.frame();
    let width = frame.width;
    for r in damage {
        for y in r.y..r.y + r.h {
            let a = (y as usize * width + r.x as usize) * 3;
            let b = a + r.w as usize * 3;
            shadow[a..b].copy_from_slice(&frame.pixels[a..b]);
        }
    }
    d.invalidate();
    let full = &d.frame().0.pixels;
    let (mut x0, mut y0, mut x1, mut y1) = (width, usize::MAX, 0, 0);
    for (i, (a, b)) in shadow.chunks(3).zip(full.chunks(3)).enumerate() {
        if a != b {
            let (x, y) = (i % width, i / width);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
    }
    if y0 == usize::MAX {
        return true;
    }
    println!("{name}: differs in x {x0}..={x1}, y {y0}..={y1}");
    shadow.copy_from_slice(full);
    false
}

/// A session of small changes repainted by damage only.
fn partial_repaints(w: i32, h: i32) {
    let mut d = desktop(w, h, "ambas");
    let mut shadow = vec![0; (w * h) as usize * 3];
    let (mut ok, mut steps) = (0, 0);
    let mut check = |d: &mut Desktop, name: &str| {
        steps += 1;
        ok += usize::from(step(d, &mut shadow, name));
    };
    d.invalidate();
    check(&mut d, "empty desktop");
    terminal(&mut d);
    check(&mut d, "first window");
    d.open_browser("/inicio.html", &mut Fake);
    check(&mut d, "second window");
    for x in (10..w).step_by(61) {
        d.handle(Input::Move(x, 16), &mut Fake);
        check(&mut d, "hover top bar");
        d.handle(Input::Move(x, h - 18), &mut Fake);
        check(&mut d, "hover taskbar");
    }
    for c in ['j', 'j', 'j'] {
        chord(&mut d, c);
        check(&mut d, "focus change");
    }
    chord(&mut d, ' ');
    check(&mut d, "float");
    d.handle(Input::Super(true), &mut Fake);
    d.handle(Input::Press(200, 200), &mut Fake);
    for i in 0..12 {
        d.handle(Input::Move(200 + i * 37, 200 + i * 19), &mut Fake);
        d.tick(i as u64 * 200);
        check(&mut d, "move window");
    }
    d.handle(Input::Release(600, 400), &mut Fake);
    d.handle(Input::Super(false), &mut Fake);
    check(&mut d, "drop window");
    chord(&mut d, 'd');
    check(&mut d, "open launcher");
    for c in ['t', 'e'] {
        d.handle(Input::Key(Key::Char(c)), &mut Fake);
        check(&mut d, "filter launcher");
    }
    d.handle(Input::Key(Key::Escape), &mut Fake);
    check(&mut d, "close launcher");
    d.handle(Input::Press(20, 16), &mut Fake);
    d.handle(Input::Release(20, 16), &mut Fake);
    check(&mut d, "open menu");
    for y in (40..180).step_by(17) {
        d.handle(Input::Move(60, y), &mut Fake);
        check(&mut d, "hover menu");
    }
    d.handle(Input::Key(Key::Escape), &mut Fake);
    check(&mut d, "close menu");
    d.notify("aviso de prueba");
    check(&mut d, "notice");
    d.tick(60_000);
    check(&mut d, "notice expires");
    chord(&mut d, ',');
    check(&mut d, "settings");
    for _ in 0..20 {
        d.handle(Input::Key(Key::Down), &mut Fake);
        check(&mut d, "settings selection");
    }
    for _ in 0..4 {
        chord(&mut d, 'q');
        check(&mut d, "close window");
    }
    println!("partial repaint {w}x{h}: {ok} of {steps} steps match");
}

/// Mean microseconds and damaged pixels of `n` rounds of `what` and a frame.
fn cost(d: &mut Desktop, name: &str, n: u32, mut what: impl FnMut(&mut Desktop, u32)) {
    let (mut pixels, mut best) = (0u64, f64::MAX);
    // The minimum of several batches: other work on the machine only adds.
    for batch in 0..5 {
        let start = std::time::Instant::now();
        pixels = 0;
        for i in 0..n {
            what(d, batch * n + i);
            pixels += d.frame().1.iter().map(|r| (r.w * r.h) as u64).sum::<u64>();
        }
        best = best.min(start.elapsed().as_secs_f64() * 1e6 / f64::from(n));
    }
    println!("  {name}: {best:.1} us, {} px", pixels / u64::from(n));
}

fn timings(w: i32, h: i32) {
    println!("frame cost {w}x{h}");
    let mut d = desktop(w, h, "ambas");
    d.open_browser("/inicio.html", &mut Fake);
    terminal(&mut d);
    let id = 2;
    // Past the opening motion, so the desktop is at rest.
    d.tick(1000);
    d.tick(2000);
    d.frame();
    cost(&mut d, "full redraw", 100, |d, _| d.invalidate());
    cost(&mut d, "pointer move", 2000, |d, i| {
        let i = i as i32;
        d.handle(Input::Move(100 + i % 500, 200 + i % 300), &mut Fake);
    });
    cost(&mut d, "terminal typing", 1000, |d, i| {
        d.terminal_output(id, if i % 40 == 39 { b"\r\n" } else { b"a" });
    });
    cost(&mut d, "idle", 2000, |d, i| {
        d.tick(u64::from(i) * 16);
    });
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines().filter(|l| l.starts_with("VmRSS")) {
        println!("  {line}");
    }
    // Shadow: a floating window dragged around. Background: rendered anew.
    chord(&mut d, ' ');
    d.handle(Input::Super(true), &mut Fake);
    d.handle(Input::Press(w / 2, h / 2), &mut Fake);
    cost(&mut d, "drag with shadow", 500, |d, i| {
        let i = i as i32;
        d.handle(Input::Move(w / 2 + i % 90, h / 2 + i % 70), &mut Fake);
        d.tick(i as u64 * 200);
    });
    cost(&mut d, "background and full redraw", 20, |d, _| {
        d.load_config(SHIPPED.into())
    });
}

fn main() {
    if std::env::args().any(|a| a == "bench") {
        timings(1024, 768);
        timings(1920, 1080);
        return;
    }
    for (w, h) in [(1920, 1080), (1024, 768)] {
        partial_repaints(w, h);
        let mut d = desktop(w, h, "tareas");
        terminal(&mut d);
        d.open_browser("/inicio.html", &mut Fake);
        d.handle(Input::Move(w / 2 + 300, h / 2), &mut Fake);
        save(&mut d, "a-tareas");

        save(&mut desktop(w, h, "tareas"), "i-vacio");

        let mut d = desktop(w, h, "waybar");
        d.open_browser("/inicio.html", &mut Fake);
        terminal(&mut d);
        files(&mut d);
        save(&mut d, "b-waybar");

        chord(&mut d, 'd');
        save(&mut d, "c-lanzador");

        let mut d = desktop(w, h, "tareas");
        terminal(&mut d);
        files(&mut d);
        chord(&mut d, ' ');
        d.handle(Input::Move(130, h - 18), &mut Fake);
        save(&mut d, "d-archivos");

        for theme in ["dark", "light"] {
            let mut d = desktop(w, h, "tareas");
            let conf = config::set_value(SHIPPED, "tema", "theme", theme);
            d.load_config(conf);
            d.open_browser("/inicio.html", &mut Fake);
            terminal(&mut d);
            save(&mut d, &format!("t-{theme}-ventanas"));
            chord(&mut d, 'd');
            save(&mut d, &format!("t-{theme}-lanzador"));
            // Quick settings and overview, past their opening motion.
            chord(&mut d, 'd');
            for (name, x) in [("panel", w - 36), ("escritorios", w - 440)] {
                d.handle(Input::Press(x, h - 36), &mut Fake);
                d.handle(Input::Release(8, 8), &mut Fake);
                d.tick(1000);
                d.tick(2000);
                save(&mut d, &format!("t-{theme}-{name}"));
                d.handle(Input::Press(8, 8), &mut Fake);
                d.handle(Input::Release(8, 8), &mut Fake);
            }
            chord(&mut d, ',');
            save(&mut d, &format!("t-{theme}-ajustes"));
        }

        let mut d = desktop(w, h, "ambas");
        terminal(&mut d);
        chord(&mut d, ',');
        save(&mut d, "e-ajustes");

        let mut d = desktop(w, h, "waybar");
        terminal(&mut d);
        d.notify("No se pudo: permiso denegado al borrar notas.txt");
        d.notify("Copiado solo el principio: texto demasiado largo");
        d.handle(Input::Press(w - 20, 16), &mut Fake);
        d.handle(Input::Release(w - 20, 16), &mut Fake);
        save(&mut d, "f-apagar");

        // Worst case for the browser chrome: a long title and many tabs.
        let mut d = desktop(w, h, "tareas");
        terminal(&mut d);
        d.open_browser("/largo.html", &mut Fake);
        for tabs in [2, 12] {
            let open = if tabs == 2 { 1 } else { 10 };
            for _ in 0..open {
                d.handle(Input::Ctrl(b't' - b'a' + 1), &mut Fake);
            }
            save(&mut d, &format!("j-pestanas-{tabs}"));
        }

        // Main menu with the pointer on a row, over a terminal selection.
        let mut d = desktop(w, h, "tareas");
        terminal(&mut d);
        d.handle(Input::Press(20, 44), &mut Fake);
        d.handle(Input::Move(240, 64), &mut Fake);
        d.handle(Input::Release(240, 64), &mut Fake);
        save(&mut d, "h-seleccion");
        d.handle(Input::Press(20, h - 18), &mut Fake);
        d.handle(Input::Release(20, h - 18), &mut Fake);
        d.handle(Input::Move(60, h - 100), &mut Fake);
        save(&mut d, "g-menu");
    }
}
