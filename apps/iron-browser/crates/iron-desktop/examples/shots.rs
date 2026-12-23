//! Host-only pictures of the desktop, for looking at it:
//! `cargo run --example shots -p iron-desktop` writes `build/desktop-shots/`.
//! Clock, meters, files and pages here are made up.

use iron_browser_core::browser::{DirEntry, Loader};
use iron_desktop::{Desktop, Input, config, keys::SUPER};

const SHIPPED: &str = include_str!("../../../../../userland/rootfs/etc/iron/desktop.conf");

const PAGE: &str = "<title>IRON OS</title><h1>IRON OS</h1><p>Un sistema propio, escrito en \
    Rust sin código de terceros. Esta página es un ejemplo con texto suficiente para ver \
    cómo se parten las líneas.</p><h2>Novedades</h2><ul><li>Escritorio en mosaico</li>\
    <li>Ajustes en vivo</li><li><a href=\"/a\">Guía de atajos</a></li></ul>";

struct Fake;

impl Loader for Fake {
    fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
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
    let png = d.frame().0.to_png();
    std::fs::write(format!("{dir}/{name}-{w}.png"), png).unwrap();
}

fn main() {
    for (w, h) in [(1920, 1080), (1024, 768)] {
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
