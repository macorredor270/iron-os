//! The settings and the start page, and what is saved between sessions.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_net::url;

use crate::browser::{HOME, escape_html, internal_page};
use crate::tabs::{Places, Theme};

pub const PAGE: &str = "iron://ajustes";

/// (key, name, query prefix of [`crate::browser::search_url`]).
pub const ENGINES: [(&str, &str, &str); 5] = [
    ("brave", "Brave Search", ""),
    ("ddg", "DuckDuckGo", "!d "),
    ("google", "Google", "!g "),
    ("bing", "Bing", "!b "),
    ("wikipedia", "Wikipedia", "!w "),
];

const ZOOMS: [i32; 5] = [90, 100, 110, 125, 150];
const MAX_SHORTCUTS: usize = 12;
const TILES: [&str; 4] = ["#b45309", "#1d4ed8", "#047857", "#6d28d9"];

/// What a value may hold in one line of the saved file.
fn line(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// An address typed for a shortcut or the home page, completed if it is a site.
fn address(text: &str) -> Option<String> {
    let text = line(text.trim());
    if text.is_empty() {
        None
    } else if text.contains("://") || text.starts_with('/') {
        // Not `javascript:` and the like, nor a change of settings.
        let known = ["http://", "https://", "file://", "iron://", "/"];
        (known.iter().any(|p| text.starts_with(p)) && !text.starts_with(PAGE)).then_some(text)
    } else {
        Some(format!("https://{text}"))
    }
}

/// Applies the query of an `iron://ajustes?…` address.
pub fn apply(places: &mut Places, query: &str) {
    let (mut name, mut site) = (None, None);
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = url::percent_decode(value, true);
        let s = &mut places.settings;
        match key {
            "theme" => {
                s.theme = if value == "light" {
                    Theme::Light
                } else {
                    Theme::Dark
                };
            }
            "engine" => {
                let known = ENGINES.iter().position(|e| e.0 == value);
                s.engine = known.unwrap_or(0);
            }
            "home" => s.home = address(&value).unwrap_or_else(|| String::from(HOME)),
            "start" => s.start_home = value == "home",
            "zoom" => s.zoom = value.parse().unwrap_or(100).clamp(50, 200),
            "history" => s.keep_history = value == "on",
            "remove" => {
                if let Ok(i) = value.parse::<usize>()
                    && i < s.shortcuts.len()
                {
                    s.shortcuts.remove(i);
                }
            }
            "name" => name = Some(line(value.trim())),
            "url" => site = address(&value),
            "clear" if value == "history" => {
                places.visited.clear();
                places.closed.clear();
            }
            _ => {}
        }
    }
    if let Some(site) = site
        && places.settings.shortcuts.len() < MAX_SHORTCUTS
    {
        let name = name
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| site.clone());
        places.settings.shortcuts.push((name, site));
    }
}

/// The settings and bookmarks, one `key<TAB>value…` per line.
pub fn save(places: &Places) -> String {
    let s = &places.settings;
    let mut out = format!(
        "theme\t{}\nengine\t{}\nhome\t{}\nstart\t{}\nzoom\t{}\nhistory\t{}\nshortcuts\t\n",
        if places.light() { "light" } else { "dark" },
        ENGINES[s.engine].0,
        line(&s.home),
        if s.start_home { "home" } else { "iron" },
        s.zoom,
        if s.keep_history { "on" } else { "off" },
    );
    for (name, url) in &s.shortcuts {
        out.push_str(&format!("shortcut\t{}\t{}\n", line(name), line(url)));
    }
    for (url, title) in &places.marks {
        out.push_str(&format!("mark\t{}\t{}\n", line(url), line(title)));
    }
    out
}

/// Reads what [`save`] wrote; anything unknown or bad is left as it was.
pub fn load(places: &mut Places, text: &str) {
    for row in text.lines() {
        let mut fields = row.split('\t');
        let key = fields.next().unwrap_or("");
        let value = fields.next().unwrap_or("");
        let other = fields.next().unwrap_or("");
        match key {
            "theme" | "engine" | "start" | "zoom" | "history" => {
                let value = url::form_encode(value);
                apply(places, &format!("{key}={value}"));
            }
            "home" => {
                if let Some(home) = address(value) {
                    places.settings.home = home;
                }
            }
            // The list that follows replaces the initial one.
            "shortcuts" => places.settings.shortcuts.clear(),
            "shortcut" => {
                if let Some(url) = address(other) {
                    places.settings.shortcuts.push((String::from(value), url));
                }
            }
            "mark" if !value.is_empty() => {
                places
                    .marks
                    .push((String::from(value), String::from(other)));
            }
            _ => {}
        }
    }
}

fn attribute(text: &str) -> String {
    escape_html(text).replace('\'', "&#39;")
}

pub fn home_page(places: &Places) -> String {
    let mut logo = String::new();
    for row in crate::text::logo_text() {
        logo.push_str(&row);
        logo.push('\n');
    }
    let mut tiles = String::new();
    for (i, (name, href)) in places.settings.shortcuts.iter().enumerate() {
        let letter: String = name.chars().take(1).collect();
        tiles.push_str(&format!(
            "<a href='{}'><span style='background:{}'>{}</span>{}</a> ",
            attribute(href),
            TILES[i % TILES.len()],
            escape_html(&letter.to_uppercase()),
            escape_html(name)
        ));
    }
    if places.settings.shortcuts.len() < MAX_SHORTCUTS {
        tiles.push_str(&format!(
            "<a class=add href='{PAGE}#accesos'><span>+</span>Añadir</a>"
        ));
    }
    let mut recent = String::new();
    for (url, title) in places.visited.iter().rev().take(5) {
        let title = if title.is_empty() { url } else { title };
        recent.push_str(&format!(
            "<a href='{}'>{} <small>{}</small></a>",
            attribute(url),
            escape_html(title),
            escape_html(url)
        ));
    }
    if !recent.is_empty() {
        recent = format!("<div class=head><b>Recientes</b></div><div class=recent>{recent}</div>");
    }
    internal_page(
        "Inicio",
        &format!(
            "<body class=home><pre id=iron-text-logo>{logo}</pre>\
             <div class=brand><svg width=36 height=44 viewBox='0 0 36 44'>\
             <path d='M22 0 L2 25 H15 L11 44 L34 17 H20 Z' fill='#ff7a1a'/></svg>\
             <h1>IRON Browser</h1></div>\
             <form class=search action='iron://buscar'><svg width=22 height=22 viewBox='0 0 24 24'>\
             <circle cx=10 cy=10 r=7 fill=none stroke='#8b909a' stroke-width=2.5/>\
             <path d='M15 15 L22 22' stroke='#8b909a' stroke-width=3/></svg>\
             <input name=q size=40 placeholder='Busca en la web'> <input type=submit value=Buscar></form>\
             <div class=head><b>Accesos</b><a href='{PAGE}#accesos'>Editar</a></div>\
             <div class=sites>{tiles}</div>{recent}</body>"
        ),
    )
}

/// One row of choices, the current one marked.
fn choices(key: &str, options: &[(String, String)], current: &str) -> String {
    let mut out = String::from("<span class=seg>");
    for (value, name) in options {
        let class = if value == current { " class=on" } else { "" };
        out.push_str(&format!(
            "<a{class} href='{PAGE}?{key}={value}'>{name}</a> "
        ));
    }
    out.push_str("</span>");
    out
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|&(a, b)| (String::from(a), String::from(b)))
        .collect()
}

/// A label and what it does at the left, its control at the right.
fn row(name: &str, about: &str, control: &str) -> String {
    format!("<div class=row><div><b>{name}</b><small>{about}</small></div>{control}</div>")
}

/// A yes-or-no setting.
fn switch(key: &str, on: bool) -> String {
    let (class, next) = if on {
        ("switch on", "off")
    } else {
        ("switch", "on")
    };
    format!("<a class='{class}' href='{PAGE}?{key}={next}'><i></i></a>")
}

/// `cookies`: the loader has a cookie jar it can empty.
pub fn page(places: &Places, cookies: bool) -> String {
    let s = &places.settings;
    let theme = if places.light() { "light" } else { "dark" };
    let engines: Vec<(&str, &str)> = ENGINES.iter().map(|e| (e.0, e.1)).collect();
    let zooms: Vec<(String, String)> = ZOOMS
        .iter()
        .map(|z| (format!("{z}"), format!("{z} %")))
        .collect();
    let mut shortcuts = String::new();
    for (i, (name, url)) in s.shortcuts.iter().enumerate() {
        let remove = format!(
            "<a class=remove title=Quitar href='{PAGE}?remove={i}'>\
             <svg width=14 height=14 viewBox='0 0 24 24'><path d='M5 5 L19 19 M19 5 L5 19' \
             fill='none' stroke='#8b909a' stroke-width=2.5/></svg></a>"
        );
        shortcuts.push_str(&row(&escape_html(name), &escape_html(url), &remove));
    }
    let home = if s.home == HOME { "" } else { &s.home };
    let home = format!(
        "<form class=field action='{PAGE}'><input name=home size=22 value='{}' \
         placeholder='Inicio de IRON'> <input type=submit value=Guardar></form>",
        attribute(home)
    );
    let button =
        |query: &str, name: &str| format!("<a class=button href='{PAGE}?clear={query}'>{name}</a>");
    let mut privacy = row(
        "Guardar historial",
        "Las páginas visitadas, mientras el navegador está abierto.",
        &switch("history", s.keep_history),
    );
    privacy.push_str(&row(
        "Historial",
        "Olvida las páginas visitadas y las pestañas cerradas.",
        &button("history", "Borrar"),
    ));
    if cookies {
        privacy.push_str(&row(
            "Cookies",
            "Cierra las sesiones abiertas en los sitios.",
            &button("cookies", "Borrar"),
        ));
    }
    let look = row(
        "Tema",
        "Colores del navegador y de sus páginas.",
        &choices(
            "theme",
            &pairs(&[("dark", "Oscuro"), ("light", "Claro")]),
            theme,
        ),
    ) + &row(
        "Tamaño de página",
        "Para las pestañas nuevas.",
        &choices("zoom", &zooms, &format!("{}", s.zoom)),
    );
    let search = row(
        "Buscador",
        "Para lo que se escribe en la barra de direcciones.",
        &choices("engine", &pairs(&engines), ENGINES[s.engine].0),
    );
    let start = row("Página principal", "La del botón de inicio.", &home)
        + &row(
            "Al abrir el navegador",
            "Qué se muestra primero.",
            &choices(
                "start",
                &pairs(&[("iron", "Inicio de IRON"), ("home", "Mi página")]),
                if s.start_home { "home" } else { "iron" },
            ),
        );
    let add = format!(
        "<form class='field add' action='{PAGE}'><input name=name size=14 placeholder=Nombre> \
         <input name=url size=24 placeholder='Dirección'> <input type=submit value=Añadir></form>"
    );
    let sections = [
        ("aspecto", "Aspecto", look),
        ("busqueda", "Búsqueda", search),
        ("inicio", "Inicio", start),
        ("accesos", "Accesos", shortcuts + &add),
        ("privacidad", "Privacidad", privacy),
    ];
    let mut nav = String::new();
    let mut cards = String::new();
    for (id, name, rows) in sections {
        nav.push_str(&format!("<a href='#{id}'>{name}</a> "));
        cards.push_str(&format!(
            "<h2 id={id}>{name}</h2><div class=card>{rows}</div>"
        ));
    }
    let body = format!(
        "<body class=settings><h1>Ajustes</h1><div class=layout><nav>{nav}</nav>\
         <main>{cards}<p class=version>IRON Browser {}</p></main></div></body>",
        crate::VERSION
    );
    internal_page("Ajustes", &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_apply_and_survive_a_save() {
        let mut places = Places::default();
        apply(
            &mut places,
            "theme=light&engine=ddg&zoom=900&home=example.test",
        );
        apply(&mut places, "remove=0");
        apply(&mut places, "name=Uno&url=javascript%3A%2F%2Fx");
        apply(&mut places, "name=Dos&url=dos.test");
        places.toggle_mark("https://a.test/", "A\tB");
        let mut again = Places::default();
        load(&mut again, &save(&places));
        assert_eq!(again.settings, places.settings);
        assert_eq!(again.settings.zoom, 200);
        assert_eq!(again.settings.home, "https://example.test");
        assert_eq!(again.settings.shortcuts.len(), 4);
        assert_eq!(again.marks[0].1, "AB");
    }
}
