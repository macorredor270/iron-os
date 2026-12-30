//! A browser window whose page runs in a process of its own, so that no
//! script or layout can stop the pointer: the messages between the desktop
//! and that process, and the process's end of them.
//!
//! Every message is its length (`u32`, little endian) and that many bytes.
//! The pixels do not travel in them: the page writes the changed rectangles
//! into a buffer both can read, and does not touch it again until the desktop
//! answers [`Request::Ack`].

use crate::damage;
use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::{Key, Loader, Tick};
use iron_browser_core::gui::{Event, Gui, Hover};
use iron_browser_core::tabs::Shortcut;
use iron_layout::Rect;
use iron_paint::Canvas;

/// Longer messages are a broken peer.
const MAX_MESSAGE: usize = 1 << 16;
/// Longest title and address the desktop is told.
const MAX_TEXT: usize = 2048;
/// Bytes per pixel of the shared buffer (that of [`Canvas`]).
pub const PIXEL: usize = 3;

const KEYS: [Key; 11] = [
    Key::Enter,
    Key::Tab,
    Key::BackTab,
    Key::Up,
    Key::Down,
    Key::PageUp,
    Key::PageDown,
    Key::Home,
    Key::End,
    Key::Backspace,
    Key::Escape,
];

const SHORTCUTS: [Shortcut; 21] = [
    Shortcut::NewTab,
    Shortcut::CloseTab,
    Shortcut::ReopenTab,
    Shortcut::NextTab,
    Shortcut::PrevTab,
    Shortcut::Address,
    Shortcut::Find,
    Shortcut::ZoomIn,
    Shortcut::ZoomOut,
    Shortcut::ZoomReset,
    Shortcut::Bookmark,
    Shortcut::Bookmarks,
    Shortcut::History,
    Shortcut::Help,
    Shortcut::Back,
    Shortcut::Reload,
    Shortcut::Home,
    Shortcut::Menu,
    Shortcut::Forward,
    Shortcut::Settings,
    Shortcut::OpenLink,
];

/// Desktop to page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Always the first one.
    Open {
        width: i32,
        height: i32,
        light: bool,
        address: String,
    },
    Event(Event),
    Light(bool),
    /// The pixels of the last update were copied.
    Ack,
}

/// What changed in a page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Update {
    /// Size of the page's picture.
    pub width: i32,
    pub height: i32,
    /// Where it changed; these pixels are in the shared buffer.
    pub rects: Vec<Rect>,
    pub title: String,
    pub url: String,
    /// The pointer is on a link.
    pub link: bool,
    /// A text field has the keyboard.
    pub typing: bool,
}

/// Page to desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Update(Update),
    /// The browser quit: close the window.
    Closed,
}

/// The other end sent something that is not a message.
#[derive(Debug, PartialEq, Eq)]
pub struct Broken;

/// Splits a byte stream back into messages.
#[derive(Default)]
pub struct Inbox(Vec<u8>);

impl Inbox {
    pub fn push(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    /// The next whole message.
    pub fn take(&mut self) -> Result<Option<Vec<u8>>, Broken> {
        let Some(head) = self.0.first_chunk::<4>() else {
            return Ok(None);
        };
        let len = u32::from_le_bytes(*head) as usize;
        if len > MAX_MESSAGE {
            return Err(Broken);
        }
        if self.0.len() < 4 + len {
            return Ok(None);
        }
        let message = self.0[4..4 + len].to_vec();
        self.0.drain(..4 + len);
        Ok(Some(message))
    }
}

struct Writer(Vec<u8>);

impl Writer {
    fn new(tag: u8) -> Writer {
        Writer(alloc::vec![0, 0, 0, 0, tag])
    }

    fn int(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn text(&mut self, v: &str) {
        let mut end = v.len().min(MAX_TEXT);
        while !v.is_char_boundary(end) {
            end -= 1;
        }
        self.int(end as i32);
        self.0.extend_from_slice(&v.as_bytes()[..end]);
    }

    fn done(mut self) -> Vec<u8> {
        let len = (self.0.len() - 4) as u32;
        self.0[..4].copy_from_slice(&len.to_le_bytes());
        self.0
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }

    fn int(&mut self) -> Option<i32> {
        let (head, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(i32::from_le_bytes(*head))
    }

    fn text(&mut self) -> Option<String> {
        let len = usize::try_from(self.int()?).ok()?;
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        String::from_utf8(head.to_vec()).ok()
    }
}

fn put_event(w: &mut Writer, event: Event) {
    let at = |w: &mut Writer, kind: u8, x: i32, y: i32| {
        w.0.push(kind);
        w.int(x);
        w.int(y);
    };
    match event {
        Event::Key(Key::Char(c)) => at(w, 0, c as i32, 0),
        Event::Key(Key::Interrupt) => at(w, 1, KEYS.len() as i32, 0),
        Event::Key(key) => {
            let index = KEYS.iter().position(|&k| k == key).unwrap_or(0);
            at(w, 1, index as i32, 0);
        }
        Event::Move(x, y) => at(w, 2, x, y),
        Event::Click(x, y) => at(w, 3, x, y),
        Event::Release => at(w, 4, 0, 0),
        Event::Middle(x, y) => at(w, 5, x, y),
        Event::Context(x, y) => at(w, 6, x, y),
        Event::Wheel(n) => at(w, 7, n, 0),
        Event::Sideways(n) => at(w, 8, n, 0),
        Event::Resize(x, y) => at(w, 9, x, y),
        Event::Shortcut(Shortcut::Tab(n)) => at(w, 10, i32::from(n), 0),
        Event::Shortcut(s) => {
            let index = SHORTCUTS.iter().position(|&o| o == s).unwrap_or(0);
            at(w, 11, index as i32, 0);
        }
    }
}

fn get_event(r: &mut Reader<'_>) -> Option<Event> {
    let (kind, x, y) = (r.byte()?, r.int()?, r.int()?);
    let index = usize::try_from(x).ok();
    Some(match kind {
        0 => Event::Key(Key::Char(char::from_u32(x as u32)?)),
        1 => Event::Key(match index? {
            i if i == KEYS.len() => Key::Interrupt,
            i => *KEYS.get(i)?,
        }),
        2 => Event::Move(x, y),
        3 => Event::Click(x, y),
        4 => Event::Release,
        5 => Event::Middle(x, y),
        6 => Event::Context(x, y),
        7 => Event::Wheel(x),
        8 => Event::Sideways(x),
        9 => Event::Resize(x, y),
        10 => Event::Shortcut(Shortcut::Tab(u8::try_from(x).ok()?)),
        11 => Event::Shortcut(*SHORTCUTS.get(index?)?),
        _ => return None,
    })
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Request::Open {
                width,
                height,
                light,
                address,
            } => {
                let mut w = Writer::new(0);
                w.int(*width);
                w.int(*height);
                w.0.push(u8::from(*light));
                // Addresses may be long (`data:`): all of it goes.
                w.int(address.len().min(MAX_MESSAGE - 16) as i32);
                let mut end = address.len().min(MAX_MESSAGE - 16);
                while !address.is_char_boundary(end) {
                    end -= 1;
                }
                w.0.extend_from_slice(&address.as_bytes()[..end]);
                w.done()
            }
            Request::Event(event) => {
                let mut w = Writer::new(1);
                put_event(&mut w, *event);
                w.done()
            }
            Request::Light(light) => {
                let mut w = Writer::new(2);
                w.0.push(u8::from(*light));
                w.done()
            }
            Request::Ack => Writer::new(3).done(),
        }
    }

    /// `message` without its length.
    pub fn decode(message: &[u8]) -> Option<Request> {
        let mut r = Reader(message);
        Some(match r.byte()? {
            0 => Request::Open {
                width: r.int()?,
                height: r.int()?,
                light: r.byte()? != 0,
                address: r.text()?,
            },
            1 => Request::Event(get_event(&mut r)?),
            2 => Request::Light(r.byte()? != 0),
            3 => Request::Ack,
            _ => return None,
        })
    }
}

impl Reply {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Reply::Update(u) => {
                let mut w = Writer::new(0);
                w.int(u.width);
                w.int(u.height);
                w.text(&u.title);
                w.text(&u.url);
                w.0.push(u8::from(u.link));
                w.0.push(u8::from(u.typing));
                w.int(u.rects.len() as i32);
                for r in &u.rects {
                    for v in [r.x, r.y, r.w, r.h] {
                        w.int(v);
                    }
                }
                w.done()
            }
            Reply::Closed => Writer::new(1).done(),
        }
    }

    /// `message` without its length.
    pub fn decode(message: &[u8]) -> Option<Reply> {
        let mut r = Reader(message);
        Some(match r.byte()? {
            0 => {
                let mut u = Update {
                    width: r.int()?,
                    height: r.int()?,
                    title: r.text()?,
                    url: r.text()?,
                    link: r.byte()? != 0,
                    typing: r.byte()? != 0,
                    rects: Vec::new(),
                };
                for _ in 0..r.int()? {
                    u.rects.push(Rect {
                        x: r.int()?,
                        y: r.int()?,
                        w: r.int()?,
                        h: r.int()?,
                    });
                }
                Reply::Update(u)
            }
            1 => Reply::Closed,
            _ => return None,
        })
    }
}

/// The page's end: the browser of one window.
pub struct Page {
    gui: Gui,
    canvas: Option<Canvas>,
    old: Vec<u8>,
    /// Something may look different.
    dirty: bool,
    /// The desktop is still copying the last update.
    waiting: bool,
    /// Hover and status line last drawn.
    shown: Option<(Hover, String)>,
}

impl Page {
    pub fn new(
        width: i32,
        height: i32,
        light: bool,
        address: &str,
        loader: &mut dyn Loader,
    ) -> Page {
        let mut gui = Gui::new(width, height, address, loader);
        gui.releases = true;
        gui.set_light(light);
        Page {
            gui,
            canvas: None,
            old: Vec::new(),
            dirty: true,
            waiting: false,
            shown: None,
        }
    }

    /// Takes one request; `false` when the browser quit.
    pub fn request(&mut self, request: Request, loader: &mut dyn Loader) -> bool {
        match request {
            Request::Open { .. } => {}
            Request::Ack => self.waiting = false,
            Request::Light(light) => {
                self.gui.set_light(light);
                self.dirty = true;
            }
            Request::Event(event) => {
                let generation = self.gui.browser.generation;
                if !self.gui.handle(event, loader) {
                    return false;
                }
                let state = (self.gui.hover(), self.gui.status());
                if self.gui.browser.generation != generation
                    || !matches!(event, Event::Move(..))
                    || self.shown.as_ref() != Some(&state)
                {
                    self.shown = Some(state);
                    self.dirty = true;
                }
            }
        }
        true
    }

    /// Page timers and sockets.
    pub fn tick(&mut self, loader: &mut dyn Loader) -> Tick {
        let tick = self.gui.tick(loader);
        self.dirty |= tick.redrawn;
        tick
    }

    /// Draws what changed, when the desktop is ready to take it.
    pub fn update(&mut self) -> Option<Update> {
        if !self.dirty || self.waiting {
            return None;
        }
        self.dirty = false;
        let (width, height) = self.gui.size();
        let rects = match &mut self.canvas {
            Some(c) if (c.width, c.height) == (width as usize, height as usize) => {
                self.old.clear();
                self.old.extend_from_slice(&c.pixels);
                self.gui.frame_into(c);
                let mut rects = damage::changes(c.width, &self.old, &c.pixels);
                // Whole rows travel in one piece; parts of them, one by one.
                for r in rects.iter_mut().filter(|r| r.w * 2 > width) {
                    (r.x, r.w) = (0, width);
                }
                rects
            }
            slot => {
                *slot = Some(self.gui.frame());
                alloc::vec![Rect {
                    x: 0,
                    y: 0,
                    w: width,
                    h: height
                }]
            }
        };
        let title = iron_browser_core::text::document_title(self.gui.browser.dom());
        let url = self.gui.browser.url.clone();
        let hover = self.shown.as_ref().map(|s| s.0);
        self.waiting = true;
        Some(Update {
            width,
            height,
            rects,
            title: if title.is_empty() { url.clone() } else { title },
            url,
            link: hover == Some(Hover::Link),
            typing: self.gui.browser.input.is_some() || self.gui.browser.editing.is_some(),
        })
    }

    /// The pixels the last update's rectangles are of.
    pub fn pixels(&self) -> &[u8] {
        self.canvas.as_ref().map_or(&[], |c| &c.pixels)
    }

    /// Ends the page: unload handlers and pending requests.
    pub fn leave(mut self, loader: &mut dyn Loader) {
        self.gui.browser.leave(loader);
    }
}

/// The byte ranges of rectangle `r` in a buffer `width` pixels wide: one for
/// all of it when it spans the width, else one per row.
pub fn rows(width: usize, r: Rect) -> impl Iterator<Item = core::ops::Range<usize>> {
    let (x, y, w, h) = (r.x as usize, r.y as usize, r.w as usize, r.h as usize);
    let (step, count) = if w == width { (h, 1) } else { (1, h) };
    (0..count).map(move |i| {
        let at = ((y + i) * width + x) * PIXEL;
        at..at + w * step * PIXEL
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(message: &[u8]) -> Vec<u8> {
        let mut inbox = Inbox::default();
        // Arrives in pieces.
        for piece in message.chunks(3) {
            inbox.push(piece);
        }
        let body = inbox.take().unwrap().unwrap();
        assert_eq!(inbox.take(), Ok(None));
        body
    }

    #[test]
    fn messages_survive_the_trip() {
        let mut requests = alloc::vec![
            Request::Open {
                width: 500,
                height: 700,
                light: true,
                address: "data:text/html,ñ".repeat(400),
            },
            Request::Light(false),
            Request::Ack,
        ];
        let events = KEYS
            .iter()
            .map(|&k| Event::Key(k))
            .chain(SHORTCUTS.iter().map(|&s| Event::Shortcut(s)))
            .chain([
                Event::Key(Key::Char('ñ')),
                Event::Key(Key::Interrupt),
                Event::Shortcut(Shortcut::Tab(9)),
                Event::Move(-1, 7),
                Event::Click(1, 2),
                Event::Release,
                Event::Middle(3, 4),
                Event::Context(5, 6),
                Event::Wheel(-3),
                Event::Sideways(2),
                Event::Resize(800, 600),
            ]);
        requests.extend(events.map(Request::Event));
        for request in requests {
            assert_eq!(Request::decode(&body(&request.encode())), Some(request));
        }
        let update = Reply::Update(Update {
            width: 10,
            height: 20,
            rects: alloc::vec![Rect {
                x: 1,
                y: 2,
                w: 3,
                h: 4
            }],
            title: String::from("t"),
            url: String::from("iron://inicio"),
            link: true,
            typing: false,
        });
        for reply in [update, Reply::Closed] {
            assert_eq!(Reply::decode(&body(&reply.encode())), Some(reply));
        }
    }

    #[test]
    fn broken_messages_are_refused() {
        let mut inbox = Inbox::default();
        inbox.push(&u32::MAX.to_le_bytes());
        assert_eq!(inbox.take(), Err(Broken));
        assert_eq!(Reply::decode(&[0, 1, 2]), None);
        // A count of rectangles with no rectangles behind it.
        let mut w = Writer::new(0);
        for v in [1, 1, 0, 0] {
            w.int(v);
        }
        w.0.extend_from_slice(&[0, 0]);
        w.int(i32::MAX);
        assert_eq!(Reply::decode(&body(&w.done())), None);
        assert_eq!(Request::decode(&[1, 99, 0, 0, 0, 0, 0, 0, 0, 0]), None);
    }
}
