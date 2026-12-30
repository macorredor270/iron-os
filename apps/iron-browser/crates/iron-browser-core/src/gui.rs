//! Graphical browser (B2/B7), shared by the Linux X11 window and the IRON OS
//! framebuffer: the bar (buttons and address field), the laid-out page painted
//! by `iron-paint`, a status bubble, a mouse pointer, clickable links and form controls, wheel and keyboard scrolling.
//!
//! Front ends only translate their events into [`Event`]s and copy the
//! [`Canvas`] returned by [`Gui::frame`] to the screen.

use crate::scrollers;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use iron_dom::NodeId;
use iron_layout::LayoutBox;
use iron_layout::{Color, Layout, Rect};
use iron_paint::{Canvas, DisplayItem};

use crate::View;
use crate::browser::{Browser, HOME, Key, Loader, Tick, classify_input};
use crate::chrome::{self, Bar, CHROME_HEIGHT, TABS_HEIGHT, Zones, chrome_items};
use crate::motion::{MOTION_MS, Motions};
use crate::tabs::{SharedPlaces, Shortcut, Tab};

const WHEEL_STEP: i32 = 60;
/// While the page glides after the wheel: a frame, and the time in which half
/// of what is left is covered.
const GLIDE_MS: u64 = 16;
const GLIDE_HALF_MS: u64 = 35;
/// Text size of the status bubble, in pixels.
const STATUS_PX: i32 = 14;

const BLACK: Color = Color::rgb(0, 0, 0);
const WHITE: Color = Color::rgb(255, 255, 255);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Key(Key),
    /// Pointer moved to (x, y) in window pixels.
    Move(i32, i32),
    /// Primary button pressed at (x, y).
    Click(i32, i32),
    /// Primary button released. Front ends that send it set [`Gui::releases`].
    Release,
    /// Middle button pressed at (x, y).
    Middle(i32, i32),
    /// Secondary button pressed at (x, y).
    Context(i32, i32),
    /// Wheel: positive scrolls down, in notches.
    Wheel(i32),
    /// The wheel turned sideways, or with Shift held: positive goes right.
    Sideways(i32),
    Resize(i32, i32),
    Shortcut(Shortcut),
}

/// What the pointer is over (front ends may pick a cursor shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hover {
    Nothing,
    Link,
    Address,
    Back,
    Forward,
    Reload,
    Home,
    Tab(usize),
    Close(usize),
    NewTab,
    PrevTab,
    NextTab,
    Star,
    Menu,
    /// The padlock: what the connection is.
    Lock,
    /// A row of the menu or of the suggestions.
    Item(usize),
    /// The rest of a floating panel.
    Panel,
    FindPrev,
    FindNext,
    FindClose,
    Scroll,
}

struct LinkArea {
    rect: Rect,
    href: String,
    node: NodeId,
}

/// An open menu: at a point, on a link or not.
struct Popup {
    at: (i32, i32),
    rows: Vec<(&'static str, &'static str, Shortcut)>,
    chosen: Option<usize>,
    link: Option<String>,
}

#[derive(Default)]
struct Find {
    query: String,
    at: usize,
}

#[derive(Clone, Copy)]
enum Drag {
    Tab(usize),
    Scroll,
}

const MENU_WIDTH: i32 = 304;
const ZOOMS: [i32; 10] = [50, 67, 80, 90, 100, 110, 125, 150, 175, 200];
/// Tab ids are unique across windows, which may share a loader.
/// One step of what moves, and the steps a menu takes to come in.
const FRAME_MS: u64 = 60;
const SLIDE: i32 = 3;

static TABS: AtomicU32 = AtomicU32::new(0);
/// The tab strip and the bar.
const TOP: i32 = TABS_HEIGHT + CHROME_HEIGHT;

pub struct Gui {
    /// The browser of the active tab.
    pub browser: Browser,
    tabs: Vec<Tab>,
    active: usize,
    /// Page zoom of the active tab, per cent.
    zoom: i32,
    menu: Option<Popup>,
    /// The step of the loading mark, and what is left of a menu's way in.
    phase: u32,
    slide: i32,
    /// What the wheel still has to scroll, and when it last moved.
    glide: (i32, u64),
    find: Option<Find>,
    /// The suggestion chosen with the keyboard.
    chosen: Option<usize>,
    select_all: bool,
    info: bool,
    /// The link that has the keyboard focus.
    focus: Option<usize>,
    drag: Option<Drag>,
    /// The front end sends [`Event::Release`], so things can be dragged.
    pub releases: bool,
    width: i32,
    height: i32,
    scroll: i32,
    mouse: (i32, i32),
    /// Generation, page and edited text the layout was made for.
    laid_out: Option<(u64, u64, Option<String>)>,
    /// The canvas changes already on screen.
    painted: u64,
    layout: Option<Layout>,
    /// The presented document the layout was made from.
    dom: iron_dom::Document,
    /// `layout` with fixed and sticky boxes moved to `viewed`, if it has any.
    view: Option<Layout>,
    viewed: Option<i32>,
    /// The styles of `layout`, for the addresses of its backgrounds.
    styles: Option<iron_css::StyleMap>,
    /// Sizes of the boxes that `@container` asks for.
    containers: BTreeMap<usize, (i32, i32)>,
    /// The user agent sheet and the page's, kept so that only new ones are parsed.
    sheets: Option<(iron_css::Stylesheet, iron_css::PageSheets)>,
    /// CSS animations and transitions of `layout`.
    motions: Motions,
    /// Measurements that the next layout can use.
    kept: iron_layout::Kept,
    /// When what moves may lay the page out again: see [`Gui::resize`].
    resize_at: u64,
    /// Selected page text: start and end points in document coordinates.
    selection: Option<((i32, i32), (i32, i32))>,
    items: Rc<Vec<DisplayItem>>,
    /// The page as it was painted last.
    page: Option<crate::repaint::Painted>,
    background: Color,
    links: Vec<LinkArea>,
    /// Draw the pointer into the frame (framebuffers have no cursor).
    pub draw_pointer: bool,
}

/// Turns the pixel size of a window into a text grid for the text renderer
/// that the browser keeps (status, link list, history).
fn grid(width: i32, height: i32) -> (usize, usize) {
    ((width / 12).max(20) as usize, (height / 20).max(5) as usize)
}

/// Pixels of page in a window `height` high.
fn view_height(height: i32) -> i32 {
    (height - TOP).max(1)
}

impl Gui {
    pub fn new(width: i32, height: i32, start: &str, loader: &mut dyn Loader) -> Self {
        let (cols, rows) = grid(width, height);
        let (width, height) = (width.clamp(200, 4096), height.clamp(150, 4096));
        let view = View {
            width,
            height: view_height(height),
            scroll: 0,
        };
        let places = SharedPlaces::default();
        if let Some(text) = loader.stored() {
            crate::settings::load(&mut places.borrow_mut(), &text);
        }
        let (zoom, home) = {
            let s = &places.borrow().settings;
            (s.zoom, s.start_home.then(|| s.home.clone()))
        };
        let start = match &home {
            Some(home) if start == HOME => home,
            _ => start,
        };
        let view = View {
            width: width * 100 / zoom,
            height: view.height * 100 / zoom,
            ..view
        };
        let mut browser = Browser::with_places((cols, rows), view, start, loader, true, places);
        browser.tabbed = true;
        browser.tab = TABS.fetch_add(1, Ordering::Relaxed);
        let id = browser.tab;
        let first = Tab {
            browser: None,
            scroll: 0,
            zoom,
            id,
        };
        let mut gui = Gui {
            browser,
            tabs: Vec::from([first]),
            active: 0,
            zoom,
            menu: None,
            phase: 0,
            slide: 0,
            glide: (0, 0),
            find: None,
            chosen: None,
            select_all: false,
            info: false,
            focus: None,
            drag: None,
            releases: false,
            width,
            height,
            scroll: 0,
            mouse: (-100, -100),
            laid_out: None,
            painted: 0,
            layout: None,
            dom: iron_dom::Document::default(),
            view: None,
            viewed: None,
            styles: None,
            containers: BTreeMap::new(),
            sheets: None,
            motions: Motions::default(),
            kept: Default::default(),
            resize_at: 0,
            selection: None,
            items: Rc::default(),
            page: None,
            background: WHITE,
            links: Vec::new(),
            draw_pointer: false,
        };
        gui.relayout();
        gui
    }

    /// The theme of the desktop around the window, for the bars and pages of
    /// the browser. `iron://ajustes` can still change it afterwards.
    pub fn set_light(&mut self, light: bool) {
        use crate::tabs::Theme;
        let theme = if light { Theme::Light } else { Theme::Dark };
        self.browser.places.borrow_mut().settings.theme = theme;
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    /// The window in page pixels, which zoom makes larger or smaller.
    fn page_size(&self) -> (i32, i32) {
        let scale = |v: i32| (v * 100 / self.zoom).max(1);
        (scale(self.width), scale(view_height(self.height)))
    }

    /// The point of the document under a point of the window.
    fn to_page(&self, x: i32, y: i32) -> (i32, i32) {
        (
            x * 100 / self.zoom,
            (y - TOP) * 100 / self.zoom + self.scroll,
        )
    }

    /// Where a box of the document is in the window.
    fn to_window(&self, r: Rect) -> Rect {
        let z = |v: i32| v * self.zoom / 100;
        Rect {
            x: z(r.x),
            y: TOP + z(r.y - self.scroll),
            w: z(r.w),
            h: z(r.h),
        }
    }

    fn view_height(&self) -> i32 {
        self.page_size().1
    }

    fn doc_height(&self) -> i32 {
        self.layout.as_ref().map_or(0, |l| l.height)
    }

    fn max_scroll(&self) -> i32 {
        (self.doc_height() - self.view_height()).max(0)
    }

    /// Lays the document out again when it or the width changed.
    fn relayout(&mut self) {
        let editing = self.browser.editing.as_ref().map(|e| e.value.clone());
        let key = (self.browser.generation, self.browser.loads, editing);
        if core::mem::replace(&mut self.painted, self.browser.paints) != self.browser.paints {
            self.viewed = None;
        }
        if self.laid_out.as_ref() == Some(&key)
            && self
                .layout
                .as_ref()
                .is_some_and(|l| l.viewport.0 == self.page_size().0)
        {
            self.obey_scroll();
            self.sync_view();
            return;
        }
        let turned = self
            .laid_out
            .as_ref()
            .is_some_and(|(_, page, _)| *page != key.1);
        if turned {
            self.scroll = 0;
            self.glide.0 = 0;
        }
        let dom = self.browser.presented_graphical();
        let view = self.page_size();
        let (ua, author) = self.sheets.get_or_insert_with(|| {
            // The logo in block characters is for text mode.
            let ua = String::from(iron_css::USER_AGENT_CSS) + "#iron-text-logo { display: none }";
            (iron_css::parse_stylesheet(&ua), Default::default())
        });
        let css = iron_css::collect_author_css(&dom);
        let new_rules = author.update_from(&css, self.browser.script_sheets());
        let browser = &self.browser;
        let sizes = |id| {
            browser
                .image(id)
                .map(|i| i.natural())
                .map(|(w, h)| (w as i32, h as i32))
        };
        let same_rules =
            !new_rules && !turned && self.layout.as_ref().is_some_and(|l| l.viewport == view);
        let before = self.styles.as_ref().map(|styles| crate::Before {
            dom: &self.dom,
            styles,
            same_rules,
        });
        let (styles, layout) = crate::lay_out(
            &dom,
            ua,
            author.sheets(),
            view,
            &sizes,
            &browser.fonts(),
            (before, &mut self.kept),
            &mut self.containers,
            None,
        );
        self.background = iron_paint::canvas_background(&layout);
        self.motions.keep(!turned && self.layout.is_some(), &layout);
        self.layout = Some(layout);
        self.styles = Some(styles);
        self.selection = None;
        self.focus = None;
        self.dom = dom;
        self.laid_out = Some(key);
        self.scroll = self.scroll.min(self.max_scroll());
        self.obey_scroll();
        self.viewed = None;
        self.sync_view();
    }

    /// Lays the same page out again with the sizes its animations and
    /// transitions give now.
    fn resize(&mut self) {
        let view = self.page_size();
        let Some(styles) = &mut self.styles else {
            return;
        };
        let changed = self.motions.styles();
        let rest: Vec<_> = changed
            .into_iter()
            .filter_map(|(node, style)| Some((node, styles.replace(node, style)?)))
            .collect();
        let browser = &self.browser;
        let sizes = |id| {
            let (w, h) = browser.image(id)?.natural();
            Some((w as i32, h as i32))
        };
        let layout = iron_layout::layout_fonts(
            &self.dom,
            styles,
            view,
            &sizes,
            iron_layout::Face::Sans,
            &browser.fonts(),
        );
        for (node, style) in rest {
            styles.replace(node, style);
        }
        self.background = iron_paint::canvas_background(&layout);
        self.motions.moved(&layout);
        self.layout = Some(layout);
        self.scroll = self.scroll.min(self.max_scroll());
    }

    /// Scrolls to where the page asked for.
    fn obey_scroll(&mut self) {
        if let Some(top) = self.browser.scroll_to.take() {
            self.scroll = top.clamp(0, self.max_scroll());
        }
        let (Some(node), Some(layout)) = (self.browser.scroll_node, &self.layout) else {
            return;
        };
        self.browser.scroll_node = None;
        // An inline element has no box of its own: its block stands for it.
        fn find(b: &LayoutBox, node: NodeId) -> Option<Rect> {
            if b.node == Some(node) {
                return Some(b.border_box());
            }
            b.children.iter().find_map(|c| find(c, node))
        }
        let mut at = Some(node);
        while let Some(id) = at {
            if let Some(rect) = layout.root.as_ref().and_then(|root| find(root, id)) {
                self.viewed = None;
                self.sync_view();
                let rect = self.reveal(&|b| (b.node == Some(id), false), rect);
                self.scroll = rect.y.clamp(0, self.max_scroll());
                break;
            }
            at = self.browser.parent_of(id);
        }
    }

    /// The layout as it looks at the current scroll.
    fn view(&self) -> Option<&Layout> {
        self.view.as_ref().or(self.layout.as_ref())
    }

    /// Rebuilds what is painted and hit-tested: after a layout, and on every
    /// scroll change when boxes follow the scroll.
    fn sync_view(&mut self) {
        let follows = self.layout.as_ref().is_some_and(Layout::follows_scroll);
        if self.viewed.is_some_and(|at| !follows || at == self.scroll) {
            return;
        }
        self.viewed = Some(self.scroll);
        self.view = None;
        if let Some(layout) = &self.layout {
            if !self.browser.boxes.is_empty() {
                let mut moved = layout.clone();
                scrollers::apply(&mut moved, &mut self.browser.boxes);
                self.view = Some(moved);
            }
            if follows {
                let from = self.view.as_ref().unwrap_or(layout);
                self.view = Some(from.scrolled(self.scroll));
            }
        }
        let Some(view) = self.view.as_ref().or(self.layout.as_ref()) else {
            return;
        };
        let browser = &self.browser;
        let styles = &self.styles;
        let mut items = iron_paint::build_display_list_with_backgrounds(
            view,
            &|id| browser.image(id),
            &|key| {
                let (_, url) = styles.as_ref()?.image_urls().find(|(own, _)| *own == key)?;
                browser.background(url)
            },
        );
        let dom = &self.dom;
        // A control answers over its whole box, not only over its text.
        let controls = view.box_areas().into_iter().filter(|&(node, _)| {
            dom.element(node)
                .and_then(|e| e.attr("href"))
                .is_some_and(|href| href.starts_with(crate::forms::SCHEME))
        });
        self.links = view
            .link_areas()
            .into_iter()
            .chain(controls)
            .filter_map(|(node, rect)| {
                let href = String::from(dom.element(node)?.attr("href")?);
                Some(LinkArea { rect, href, node })
            })
            .collect();
        // A thin thumb on each box that holds more than it shows.
        // shortcut: it cannot be dragged, only the wheel moves a box.
        let thumb = |len: i32, max: i32, at: i32| {
            let size = (len as i64 * len as i64 / (len + max) as i64).max(16) as i32;
            let size = size.min(len);
            (((len - size) as i64 * at as i64 / max as i64) as i32, size)
        };
        for b in scrollers::all(view, &self.browser.boxes) {
            let Rect { x, y, w, h } = b.shown;
            if w < 8 || h < 8 {
                continue;
            }
            let color = Color {
                a: 160,
                ..Color::rgb(0x80, 0x80, 0x88)
            };
            let mut bar = |rect| items.push(DisplayItem::Rect { rect, color });
            if b.max.1 > 0 {
                let (from, size) = thumb(h, b.max.1, b.at.1);
                bar(Rect {
                    x: x + w - 4,
                    y: y + from,
                    w: 3,
                    h: size,
                });
            }
            if b.max.0 > 0 {
                let (from, size) = thumb(w, b.max.0, b.at.0);
                bar(Rect {
                    x: x + from,
                    y: y + h - 4,
                    w: size,
                    h: 3,
                });
            }
        }
        self.items = Rc::new(items);
    }

    /// Moves the innermost box under the pointer that can still go that way;
    /// `false` leaves the step to the page.
    fn wheel_box(&mut self, dx: i32, dy: i32, loader: &mut dyn Loader) -> bool {
        let (x, y) = self.mouse;
        if y < TOP {
            return false;
        }
        let (x, y) = self.to_page(x, y);
        let Some(view) = self.view() else {
            return false;
        };
        let room = |at: i32, max: i32, step: i32| step > 0 && at < max || step < 0 && at > 0;
        let found = scrollers::all(view, &self.browser.boxes)
            .into_iter()
            .find(|b| {
                contains(b.shown, x, y) && (room(b.at.0, b.max.0, dx) || room(b.at.1, b.max.1, dy))
            });
        let Some(b) = found else {
            return false;
        };
        let to = (
            (b.at.0 + dx).clamp(0, b.max.0),
            (b.at.1 + dy).clamp(0, b.max.1),
        );
        self.browser.scroll_box(b.node, to, loader);
        true
    }

    /// Scrolls the boxes around what `hit` picks until `target`, where it is
    /// now, shows, and returns where it is then.
    fn reveal(&mut self, hit: &dyn Fn(&LayoutBox) -> (bool, bool), target: Rect) -> Rect {
        let Some(view) = self.view() else {
            return target;
        };
        let mut at = target;
        for b in scrollers::around(view, &self.browser.boxes, hit).unwrap_or_default() {
            let step = |from: i32, size: i32, start: i32, len: i32, now: i32, max: i32| {
                if from >= start && from + size <= start + len {
                    0
                } else {
                    (now + from - start - len / 3).clamp(0, max) - now
                }
            };
            let dx = step(at.x, at.w, b.pad.x, b.pad.w, b.at.0, b.max.0);
            let dy = step(at.y, at.h, b.pad.y, b.pad.h, b.at.1, b.max.1);
            if (dx, dy) != (0, 0) {
                self.browser
                    .boxes
                    .insert(b.node.0, (b.at.0 + dx, b.at.1 + dy));
                self.viewed = None;
                (at.x, at.y) = (at.x - dx, at.y - dy);
            }
        }
        self.sync_view();
        at
    }

    /// `rect` cut to what the boxes around it let see.
    fn shown(&self, rect: Rect) -> Option<Rect> {
        let Some(view) = self.view() else {
            return Some(rect);
        };
        let boxes = scrollers::around(view, &self.browser.boxes, &text_at(rect));
        let Some(clip) = boxes.and_then(|b| b.first().map(|b| b.shown)) else {
            return Some(rect);
        };
        contains(clip, rect.x, rect.y + rect.h / 2).then_some(rect)
    }

    /// The topmost element under a point of the window.
    fn node_at(&self, x: i32, y: i32) -> Option<NodeId> {
        if y < TOP || y >= self.height {
            return None;
        }
        let (x, dy) = self.to_page(x, y);
        let areas = self.view()?.box_areas();
        areas
            .into_iter()
            .find(|(_, rect)| contains(*rect, x, dy))
            .map(|(node, _)| node)
    }

    fn scroll_by(&mut self, dy: i32) {
        self.scroll = (self.scroll + dy).clamp(0, self.max_scroll());
    }

    fn link_at(&self, x: i32, y: i32) -> Option<&LinkArea> {
        if y < TOP || y >= self.height {
            return None;
        }
        let (x, dy) = self.to_page(x, y);
        self.links.iter().find(|l| contains(l.rect, x, dy))
    }

    pub fn hover(&self) -> Hover {
        let (x, y) = self.mouse;
        let (_, zones) = self.interface(Hover::Nothing);
        if let Some((what, _)) = zones.iter().rev().find(|(_, r)| contains(*r, x, y)) {
            *what
        } else if y < TOP {
            Hover::Nothing
        } else if x >= self.width - 14 && self.max_scroll() > 0 {
            Hover::Scroll
        } else if self.link_at(x, y).is_some() {
            Hover::Link
        } else {
            Hover::Nothing
        }
    }

    /// The addresses offered for what is being typed.
    fn suggestions(&self) -> Vec<(String, String)> {
        match &self.browser.input {
            Some(typed) if !self.select_all => self.browser.places.borrow().suggest(typed, 6),
            _ => Vec::new(),
        }
    }

    /// The strip, the bar and what floats over the page, and where each thing
    /// that answers to the pointer is.
    fn interface(&self, hover: Hover) -> (Vec<DisplayItem>, Zones) {
        let width = self.width;
        let places = self.browser.places.borrow();
        let light = places.light();
        let mut zones = Zones::new();
        let browsers = || (self.tabs.iter()).map(|t| t.browser.as_deref().unwrap_or(&self.browser));
        // From the document: the text page would be laid out for it.
        let titles: Vec<String> = browsers()
            .map(|b| crate::text::document_title(b.dom()))
            .collect();
        let names: Vec<chrome::Label<'_>> = browsers()
            .zip(&titles)
            .map(|(b, title)| {
                let url = b.loading().unwrap_or(&b.url);
                let site = crate::browser::origin(url);
                chrome::Label {
                    title,
                    url,
                    icon: site.and_then(|site| places.icon_of(&site)?.clone()),
                    loading: b.loading().map(|_| self.phase),
                }
            })
            .collect();
        let mut items = chrome::tab_strip(width, &names, self.active, hover, light, &mut zones);
        let url = &self.browser.url;
        let typing = self.browser.input.is_some();
        let bar = Bar {
            address: match &self.browser.input {
                Some(typed) => typed,
                None => self.browser.loading().unwrap_or(url),
            },
            typing,
            can_go_back: self.browser.can_go_back(),
            can_go_forward: self.browser.can_go_forward(),
            hover,
            light,
            selected: typing && self.select_all,
            star: Some(places.is_marked(url)),
            loading: self.browser.loading().map(|_| self.phase),
        };
        for mut item in chrome_items(width, &bar) {
            item.translate(0, TABS_HEIGHT);
            items.push(item);
        }
        let below = |r: Rect| Rect {
            y: r.y + TABS_HEIGHT,
            ..r
        };
        for (what, rect) in chrome::BUTTONS.into_iter().chain(chrome::tool_rects(width)) {
            zones.push((what, below(rect)));
        }
        let field = below(chrome::field_rect(width));
        zones.push((Hover::Address, field));
        if !typing && url != HOME {
            zones.push((Hover::Lock, Rect { w: 36, ..field }));
        }
        drop(places);
        let panel = |x: i32, y: i32, w: i32| Rect {
            x: x.min(width - w - 8).max(8),
            y,
            w: w.min(width - 16),
            h: 0,
        };
        let rows = self.suggestions();
        if !rows.is_empty() {
            let rows: Vec<_> = rows.into_iter().map(|(url, title)| (title, url)).collect();
            let at = panel(field.x, TOP, field.w);
            items.extend(chrome::popup(at, &rows, self.chosen, light, &mut zones));
        }
        if self.info && !typing {
            let kind = match url.split_once("://").map(|s| s.0) {
                Some("https") => "Conexión segura",
                Some("http") => "Conexión no segura",
                Some("iron") => "Página de IRON",
                _ => "Archivo local",
            };
            let rows = [
                (String::from(kind), String::new()),
                (self.browser.security.clone(), String::new()),
            ];
            let at = panel(field.x, TOP, 360);
            items.extend(chrome::popup(at, &rows, None, light, &mut zones));
        }
        if let Some(find) = &self.find {
            let found = (find.at, self.matches(&find.query).len());
            items.extend(chrome::find_bar(
                (width, TOP),
                &find.query,
                found,
                hover,
                light,
                &mut zones,
            ));
        }
        if let Some(menu) = &self.menu {
            let rows: Vec<_> = menu
                .rows
                .iter()
                .map(|&(name, keys, _)| (String::from(name), String::from(keys)))
                .collect();
            let height = rows.len() as i32 * 32 + 8;
            let y = menu.at.1.min(self.height - height - 8).max(0) - 3 * self.slide;
            let at = panel(menu.at.0, y, MENU_WIDTH);
            items.extend(chrome::popup(at, &rows, menu.chosen, light, &mut zones));
        }
        (items, zones)
    }

    /// Stops the scripts of the tab about to be left if the loader cannot keep
    /// its downloads apart from another's.
    fn park(&mut self, loader: &mut dyn Loader) {
        if !loader.scope(self.tabs[self.active].id) {
            self.browser.leave(loader);
        }
    }

    /// Makes the parked tab `i` the active one.
    fn swap(&mut self, i: usize) {
        let Some(next) = self.tabs[i].browser.take() else {
            return;
        };
        let old = core::mem::replace(&mut self.browser, *next);
        let tab = &mut self.tabs[self.active];
        tab.browser = Some(Box::new(old));
        (tab.scroll, tab.zoom) = (self.scroll, self.zoom);
        self.active = i;
        (self.scroll, self.zoom) = (self.tabs[i].scroll, self.tabs[i].zoom);
        self.browser.input = None;
        self.laid_out = None;
        self.painted = self.browser.paints;
        self.containers.clear();
        (self.find, self.menu, self.info) = (None, None, false);
    }

    fn switch(&mut self, i: usize, loader: &mut dyn Loader) {
        if i == self.active || i >= self.tabs.len() {
            return;
        }
        self.park(loader);
        loader.scope(self.tabs[i].id);
        self.swap(i);
        loader.top_level(self.browser.top_url());
    }

    /// Opens `address` in a new tab next to the active one.
    fn open_tab(&mut self, address: &str, front: bool, loader: &mut dyn Loader) {
        let from = self.active;
        self.park(loader);
        let id = TABS.fetch_add(1, Ordering::Relaxed);
        loader.scope(id);
        let view = View {
            width: self.width,
            height: view_height(self.height),
            scroll: 0,
        };
        let size = grid(self.width, self.height);
        let places = self.browser.places.clone();
        let zoom = places.borrow().settings.zoom;
        let mut browser = Browser::with_places(size, view, address, loader, true, places);
        browser.tabbed = true;
        browser.tab = id;
        let tab = Tab {
            browser: Some(Box::new(browser)),
            scroll: 0,
            zoom,
            id,
        };
        self.tabs.insert(from + 1, tab);
        self.swap(from + 1);
        if !front {
            self.switch(from, loader);
        }
    }

    fn close_tab(&mut self, i: usize, loader: &mut dyn Loader) {
        if i >= self.tabs.len() {
            return;
        }
        let browser = self.tabs[i].browser.as_deref().unwrap_or(&self.browser);
        let url = browser.url.clone();
        if url != HOME {
            self.browser.places.borrow_mut().close(&url);
        }
        // The last tab goes back to the start page instead.
        if self.tabs.len() == 1 {
            self.go_home(loader);
            return;
        }
        if i == self.active {
            self.browser.leave(loader);
            let next = if i + 1 < self.tabs.len() {
                i + 1
            } else {
                i - 1
            };
            loader.scope(self.tabs[next].id);
            self.swap(next);
            loader.top_level(&self.browser.url);
        } else {
            let id = self.tabs[i].id;
            if let Some(browser) = &mut self.tabs[i].browser
                && loader.scope(id)
            {
                browser.leave(loader);
                loader.scope(self.tabs[self.active].id);
            }
        }
        self.tabs.remove(i);
        self.active -= usize::from(i < self.active);
    }

    fn go_home(&mut self, loader: &mut dyn Loader) {
        let home = self.browser.places.borrow().settings.home.clone();
        self.browser.open(classify_input(&home), loader, true);
    }

    fn focus_address(&mut self) {
        self.browser.editing = None;
        let url = &self.browser.url;
        self.select_all = url != HOME;
        let text = if self.select_all {
            url.clone()
        } else {
            String::new()
        };
        self.browser.input = Some(text);
        self.chosen = None;
        self.info = false;
    }

    fn main_menu(&mut self) {
        use Shortcut::*;
        self.slide = SLIDE;
        self.menu = Some(Popup {
            at: (self.width, TOP - 4),
            rows: Vec::from([
                ("Pestaña nueva", "Ctrl+T", NewTab),
                ("Reabrir pestaña cerrada", "Ctrl+Mayús+T", ReopenTab),
                ("Marcadores", "Ctrl+Mayús+O", Bookmarks),
                ("Historial", "Ctrl+H", History),
                ("Buscar en la página", "Ctrl+F", Find),
                ("Ampliar", "Ctrl +", ZoomIn),
                ("Reducir", "Ctrl −", ZoomOut),
                ("Tamaño normal", "Ctrl 0", ZoomReset),
                ("Ajustes", "Ctrl+,", Settings),
                ("Ayuda y teclas", "", Help),
            ]),
            chosen: None,
            link: None,
        });
    }

    fn context_menu(&mut self, x: i32, y: i32) {
        use Shortcut::*;
        let href = self.link_at(x, y).map(|l| l.href.clone());
        let link = href.and_then(|href| self.browser.link_address(&href));
        let mut rows = Vec::new();
        if link.is_some() {
            rows.push(("Abrir en pestaña nueva", "", OpenLink));
        }
        if self.browser.can_go_back() {
            rows.push(("Atrás", "Alt+←", Back));
        }
        rows.extend([
            ("Recargar", "Ctrl+R", Reload),
            ("Pestaña nueva", "Ctrl+T", NewTab),
            ("Guardar o quitar marcador", "Ctrl+D", Bookmark),
            ("Buscar en la página", "Ctrl+F", Find),
        ]);
        self.slide = SLIDE;
        self.menu = Some(Popup {
            at: (x, y),
            rows,
            chosen: None,
            link,
        });
    }

    fn set_zoom(&mut self, zoom: i32) {
        if zoom != self.zoom {
            self.zoom = zoom;
            self.laid_out = None;
        }
    }

    fn command(&mut self, command: Shortcut, loader: &mut dyn Loader) {
        let link = self.menu.take().and_then(|m| m.link);
        self.info = false;
        let count = self.tabs.len();
        let at = ZOOMS.iter().position(|&z| z == self.zoom).unwrap_or(4);
        match command {
            Shortcut::NewTab => {
                self.open_tab(HOME, true, loader);
                self.focus_address();
            }
            Shortcut::CloseTab => self.close_tab(self.active, loader),
            Shortcut::ReopenTab => {
                let url = self.browser.places.borrow_mut().closed.pop();
                if let Some(url) = url {
                    self.open_tab(&url, true, loader);
                }
            }
            Shortcut::NextTab => self.switch((self.active + 1) % count, loader),
            Shortcut::PrevTab => self.switch((self.active + count - 1) % count, loader),
            Shortcut::Tab(9) => self.switch(count - 1, loader),
            Shortcut::Tab(n) => self.switch(usize::from(n.max(1)) - 1, loader),
            Shortcut::Address => self.focus_address(),
            Shortcut::Find => {
                self.browser.input = None;
                self.find = Some(Find::default());
            }
            Shortcut::ZoomIn => self.set_zoom(ZOOMS[(at + 1).min(ZOOMS.len() - 1)]),
            Shortcut::ZoomOut => self.set_zoom(ZOOMS[at.saturating_sub(1)]),
            Shortcut::ZoomReset => {
                let zoom = self.browser.places.borrow().settings.zoom;
                self.set_zoom(zoom);
            }
            Shortcut::Bookmark => {
                let (url, title) = (
                    self.browser.url.clone(),
                    crate::text::document_title(self.browser.dom()),
                );
                let mut places = self.browser.places.borrow_mut();
                places.toggle_mark(&url, &title);
                loader.store(&crate::settings::save(&places));
            }
            Shortcut::Bookmarks => self.visit("iron://marcadores", loader),
            Shortcut::History => self.visit("iron://historial", loader),
            Shortcut::Settings => self.visit("iron://ajustes", loader),
            Shortcut::Help => self.visit("iron://ayuda", loader),
            Shortcut::Back => self.browser.back(loader),
            Shortcut::Forward => self.browser.forward(loader),
            Shortcut::Reload => self.browser.reload(loader),
            Shortcut::Home => self.go_home(loader),
            Shortcut::Menu => self.main_menu(),
            Shortcut::OpenLink => {
                if let Some(link) = link {
                    self.open_tab(&link, true, loader);
                }
            }
        }
    }

    fn visit(&mut self, address: &str, loader: &mut dyn Loader) {
        self.browser.input = None;
        self.browser.editing = None;
        self.browser.open(classify_input(address), loader, true);
    }

    /// Where `query` is on the page, in document coordinates, in reading order.
    // shortcut: a match split between two runs of text (bold, a line break) is
    // not found.
    fn matches(&self, query: &str) -> Vec<Rect> {
        let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
        let query: Vec<char> = query.chars().map(lower).collect();
        let mut out = Vec::new();
        if query.is_empty() {
            return out;
        }
        for item in self.items.iter() {
            let DisplayItem::Text { x, y, text, .. } = item else {
                continue;
            };
            let text: Vec<char> = text.chars().map(lower).collect();
            if !text.windows(query.len()).any(|w| w == query) {
                continue;
            }
            let widths = widths(item);
            let sum = |w: &[i32]| w.iter().sum::<i32>();
            let found = text.windows(query.len()).enumerate();
            for (i, _) in found.filter(|(_, w)| *w == query) {
                out.push(Rect {
                    x: x + sum(&widths[..i]),
                    y: *y,
                    w: sum(&widths[i..i + query.len()]),
                    h: item_span(item).1,
                });
            }
        }
        out.sort_by_key(|r| (r.y, r.x));
        out
    }

    /// Moves to the match `step` places on and scrolls to it.
    fn find_step(&mut self, step: isize) {
        let Some(find) = &self.find else {
            return;
        };
        let matches = self.matches(&find.query);
        let count = matches.len() as isize;
        let at = if count == 0 {
            0
        } else {
            (find.at as isize + step).rem_euclid(count) as usize
        };
        if let Some(&found) = matches.get(at) {
            let found = self.reveal(&text_at(found), found);
            let seen = self.scroll..self.scroll + self.view_height() - found.h;
            if !seen.contains(&found.y) {
                self.scroll = (found.y - self.view_height() / 3).clamp(0, self.max_scroll());
            }
        }
        if let Some(find) = &mut self.find {
            find.at = at;
        }
    }

    /// Moves the keyboard focus to the next (or previous) link of the page.
    fn focus_step(&mut self, back: bool) {
        let count = self.links.len();
        if count == 0 {
            return;
        }
        let next = match self.focus {
            Some(i) if back => (i + count - 1) % count,
            Some(i) => (i + 1) % count,
            None if back => count - 1,
            None => 0,
        };
        self.focus = Some(next);
        let rect = self.links[next].rect;
        let seen = self.scroll..self.scroll + self.view_height() - rect.h;
        if !seen.contains(&rect.y) {
            self.scroll = (rect.y - self.view_height() / 3).clamp(0, self.max_scroll());
        }
    }

    fn follow(&mut self, node: NodeId, href: &str, loader: &mut dyn Loader) {
        // Clicking elsewhere ends a text edit (kept).
        if self.browser.editing.is_some() {
            self.browser.handle(Key::Tab, loader);
        }
        self.browser.click_link(Some(node), href, loader);
    }

    fn click(&mut self, x: i32, y: i32, loader: &mut dyn Loader) {
        self.mouse = (x, y);
        let what = self.hover();
        if self.menu.is_some() {
            let chosen = match what {
                Hover::Item(i) => self.menu.as_ref().and_then(|m| m.rows.get(i)),
                _ => None,
            };
            match chosen.map(|row| row.2) {
                Some(command) => self.command(command, loader),
                None if what != Hover::Panel => self.menu = None,
                None => {}
            }
            return;
        }
        if what != Hover::Panel {
            self.info = false;
        }
        match what {
            Hover::Item(i) => {
                if let Some((url, _)) = self.suggestions().into_iter().nth(i) {
                    self.visit(&url, loader);
                }
            }
            Hover::Panel => {}
            Hover::Back | Hover::Forward | Hover::Reload | Hover::Home => {
                self.browser.input = None;
                self.browser.editing = None;
                match what {
                    Hover::Back => self.browser.back(loader),
                    Hover::Forward => self.browser.forward(loader),
                    Hover::Reload if self.browser.loading().is_some() => {
                        self.browser.stop(loader);
                    }
                    Hover::Reload => self.browser.reload(loader),
                    _ => self.go_home(loader),
                }
            }
            Hover::Tab(i) => {
                self.switch(i, loader);
                if self.releases {
                    self.drag = Some(Drag::Tab(i));
                }
            }
            Hover::Close(i) => self.close_tab(i, loader),
            Hover::NewTab => self.command(Shortcut::NewTab, loader),
            Hover::PrevTab => self.command(Shortcut::PrevTab, loader),
            Hover::NextTab => self.command(Shortcut::NextTab, loader),
            Hover::Star => self.command(Shortcut::Bookmark, loader),
            Hover::Menu => self.main_menu(),
            Hover::Lock => self.info = true,
            Hover::Address => {
                if self.browser.input.is_none() {
                    self.focus_address();
                } else {
                    self.select_all = false;
                }
            }
            Hover::FindPrev => self.find_step(-1),
            Hover::FindNext => self.find_step(1),
            Hover::FindClose => self.find = None,
            Hover::Scroll => {
                if self.releases {
                    self.drag = Some(Drag::Scroll);
                }
                self.scroll_to_pointer();
            }
            Hover::Link => {
                if let Some((node, href)) = self.link_at(x, y).map(|l| (l.node, l.href.clone())) {
                    self.browser.input = None;
                    self.follow(node, &href, loader);
                }
            }
            Hover::Nothing => {
                self.browser.input = None;
                let node = self.node_at(x, y);
                if y >= TOP && self.browser.editing.is_some() {
                    self.browser.handle(Key::Tab, loader);
                }
                if let Some(node) = node {
                    self.browser.click_node(node, loader);
                }
            }
        }
    }

    /// Scrolls so that the middle of the scroll bar is at the pointer.
    fn scroll_to_pointer(&mut self) {
        let view = view_height(self.height);
        let at = (self.mouse.1 - TOP).clamp(0, view) as i64;
        let target = at * self.doc_height() as i64 / view as i64 - self.view_height() as i64 / 2;
        self.scroll = (target as i32).clamp(0, self.max_scroll());
    }

    fn moved(&mut self) {
        let what = self.hover();
        if let Some(menu) = &mut self.menu
            && let Hover::Item(i) = what
        {
            menu.chosen = Some(i);
        }
        match (self.drag, what) {
            (Some(Drag::Tab(from)), Hover::Tab(to) | Hover::Close(to)) if from != to => {
                self.tabs.swap(from, to);
                if self.active == from {
                    self.active = to;
                } else if self.active == to {
                    self.active = from;
                }
                self.drag = Some(Drag::Tab(to));
            }
            (Some(Drag::Scroll), _) => self.scroll_to_pointer(),
            _ => {}
        }
    }

    /// Returns `false` when the user quits.
    fn key(&mut self, key: Key, loader: &mut dyn Loader) -> bool {
        if let Some(menu) = &mut self.menu {
            let count = menu.rows.len();
            match key {
                Key::Down | Key::Tab => {
                    menu.chosen = Some(menu.chosen.map_or(0, |i| (i + 1) % count));
                }
                Key::Up | Key::BackTab => {
                    let last = count - 1;
                    menu.chosen = Some(menu.chosen.map_or(last, |i| (i + last) % count));
                }
                Key::Enter => {
                    if let Some(i) = menu.chosen {
                        let command = menu.rows[i].2;
                        self.command(command, loader);
                    }
                }
                Key::Escape => self.menu = None,
                _ => {}
            }
            return true;
        }
        if self.browser.input.is_some() {
            let rows = self.suggestions();
            match key {
                Key::Down | Key::Up if !rows.is_empty() => {
                    let count = rows.len();
                    let step = if key == Key::Down { 1 } else { count - 1 };
                    let first = if key == Key::Down { 0 } else { count - 1 };
                    self.chosen = Some(self.chosen.map_or(first, |i| (i + step) % count));
                    return true;
                }
                Key::Enter => {
                    if let Some((url, _)) = self.chosen.and_then(|i| rows.get(i)) {
                        self.browser.input = Some(url.clone());
                    }
                }
                Key::Char(_) | Key::Backspace if self.select_all => {
                    self.browser.input = Some(String::new());
                }
                _ => {}
            }
            self.select_all = false;
            self.chosen = None;
            self.browser.handle(key, loader);
            return true;
        }
        if let Some(find) = &mut self.find {
            match key {
                Key::Char(c) => {
                    find.query.push(c);
                    find.at = 0;
                    self.find_step(0);
                }
                Key::Backspace => {
                    find.query.pop();
                    find.at = 0;
                    self.find_step(0);
                }
                Key::Enter | Key::Tab => self.find_step(1),
                Key::BackTab => self.find_step(-1),
                Key::Escape => self.find = None,
                Key::Up => self.scroll_by(-40),
                Key::Down => self.scroll_by(40),
                Key::PageUp => self.scroll_by(40 - self.view_height()),
                Key::PageDown => self.scroll_by(self.view_height() - 40),
                _ => {}
            }
            return true;
        }
        if self.browser.editing.is_some() {
            self.browser.handle(key, loader);
            return true;
        }
        let page = self.view_height() - 40;
        match key {
            Key::Interrupt => return false,
            // Too easy a way to lose several tabs.
            Key::Char('q') if self.tabs.len() == 1 => return false,
            Key::Down | Key::Char('j') => self.scroll_by(40),
            Key::Up | Key::Char('k') => self.scroll_by(-40),
            Key::PageDown | Key::Char(' ') => self.scroll_by(page),
            Key::PageUp | Key::Char('u') => self.scroll_by(-page),
            Key::Home => self.scroll = 0,
            Key::End => self.scroll = self.max_scroll(),
            Key::Char('g') | Key::Char('/') => self.focus_address(),
            Key::Backspace | Key::Char('b') => self.browser.back(loader),
            Key::Char('r') => self.browser.reload(loader),
            Key::Char('h') => self.go_home(loader),
            Key::Tab => self.focus_step(false),
            Key::BackTab => self.focus_step(true),
            Key::Enter => {
                let link = self.focus.and_then(|i| self.links.get(i));
                if let Some((node, href)) = link.map(|l| (l.node, l.href.clone())) {
                    self.follow(node, &href, loader);
                }
            }
            Key::Escape => {
                self.browser.stop(loader);
                (self.focus, self.info) = (None, false);
            }
            _ => {}
        }
        true
    }

    /// [`Browser::tick`] for the active tab, and for those out of sight that
    /// are loading or running scripts.
    pub fn tick(&mut self, loader: &mut dyn Loader) -> Tick {
        let mut tick = Tick::default();
        let sooner = |a: Option<u64>, b: Option<u64>| a.into_iter().chain(b).min();
        for tab in &mut self.tabs {
            let Some(browser) = tab.browser.as_deref_mut().filter(|b| b.busy()) else {
                continue;
            };
            loader.scope(tab.id);
            loader.top_level(browser.top_url());
            browser.set_hidden(true);
            let waiting = browser.loading().is_some();
            let other = browser.tick(loader);
            tick.redrawn |= waiting && browser.loading().is_none();
            tick.next = sooner(tick.next, other.next);
        }
        loader.scope(self.tabs[self.active].id);
        loader.top_level(self.browser.top_url());
        self.browser.set_hidden(false);
        let own = self.browser.tick(loader);
        tick.redrawn |= own.redrawn;
        tick.next = sooner(tick.next, own.next);
        // Only something in motion asks to be woken: at rest nothing does.
        let loading = self.browser.loading().is_some()
            || self
                .tabs
                .iter()
                .filter_map(|t| t.browser.as_deref())
                .any(|b| b.loading().is_some());
        if loading && let Some(now) = loader.now_ms() {
            let phase = (now / FRAME_MS) as u32;
            tick.redrawn |= core::mem::replace(&mut self.phase, phase) != phase;
            tick.next = sooner(tick.next, Some(FRAME_MS));
        }
        if let Some(now) = loader.now_ms() {
            self.relayout();
            let seen = (self.scroll, self.scroll + self.view_height());
            if let Some(layout) = &mut self.layout {
                let frame = self.motions.frame(
                    layout,
                    self.view.as_ref(),
                    (
                        self.sheets.as_ref().map_or(&[], |s| s.1.sheets()),
                        self.styles.as_ref(),
                    ),
                    seen,
                    now,
                );
                let mut running = frame.running;
                let resized = frame.resized && (now >= self.resize_at || !running);
                if resized {
                    self.resize();
                    let after = loader.now_ms().unwrap_or(now);
                    self.resize_at = after + 2 * after.saturating_sub(now);
                }
                running |= frame.resized && !resized;
                if resized || frame.changed {
                    self.viewed = None;
                    self.sync_view();
                    tick.redrawn = true;
                }
                if running {
                    tick.next = sooner(tick.next, Some(MOTION_MS));
                }
            }
        }
        if self.glide.0 != 0
            && let Some(now) = loader.now_ms()
        {
            if now >= self.glide.1 + GLIDE_MS - 4 {
                self.glide(now, loader);
                tick.redrawn = true;
            }
            if self.glide.0 != 0 {
                tick.next = sooner(tick.next, Some(GLIDE_MS - now % GLIDE_MS));
            }
        }
        if self.slide > 0 {
            if self.menu.is_none() || loader.now_ms().is_none() {
                self.slide = 0;
            } else {
                self.slide -= 1;
                tick.next = sooner(tick.next, Some(FRAME_MS / 2));
            }
            tick.redrawn = true;
        }
        tick
    }

    /// Handles one event. Returns `false` when the user quits.
    pub fn handle(&mut self, event: Event, loader: &mut dyn Loader) -> bool {
        if !matches!(event, Event::Wheel(_) | Event::Move(..) | Event::Release) {
            self.glide.0 = 0;
        }
        // Other users of the loader may have changed it.
        loader.scope(self.tabs[self.active].id);
        match event {
            Event::Resize(w, h) => {
                self.width = w.clamp(200, 4096);
                self.height = h.clamp(150, 4096);
                self.menu = None;
                self.laid_out = None;
            }
            Event::Move(x, y) => {
                self.mouse = (x, y);
                self.moved();
            }
            Event::Release => self.drag = None,
            Event::Sideways(n) => {
                let step = n * WHEEL_STEP * 100 / self.zoom;
                self.wheel_box(step, 0, loader);
            }
            Event::Wheel(n) => {
                self.menu = None;
                if (0..TABS_HEIGHT).contains(&self.mouse.1) {
                    let last = self.tabs.len() as i32 - 1;
                    let to = (self.active as i32 + n.signum()).clamp(0, last);
                    self.switch(to as usize, loader);
                } else {
                    let step = n * WHEEL_STEP * 100 / self.zoom;
                    if !self.wheel_box(0, step, loader) {
                        match loader.now_ms() {
                            Some(now) => {
                                let (left, since) = self.glide;
                                // Turning back stops the way there at once.
                                let left = if left.signum() == -step.signum() {
                                    0
                                } else {
                                    left
                                };
                                let room = (-self.scroll, self.max_scroll() - self.scroll);
                                let since = if left == 0 { now } else { since };
                                self.glide = ((left + step).clamp(room.0, room.1), since);
                            }
                            None => self.scroll_by(step),
                        }
                    }
                }
            }
            Event::Click(x, y) => self.click(x, y, loader),
            Event::Middle(x, y) => {
                self.mouse = (x, y);
                match self.hover() {
                    Hover::Tab(i) | Hover::Close(i) => self.close_tab(i, loader),
                    Hover::Link => {
                        let href = self.link_at(x, y).map(|l| l.href.clone());
                        if let Some(url) = href.and_then(|h| self.browser.link_address(&h)) {
                            self.open_tab(&url, false, loader);
                        }
                    }
                    _ => {}
                }
            }
            Event::Context(x, y) => {
                self.mouse = (x, y);
                if y >= TOP {
                    self.context_menu(x, y);
                }
            }
            Event::Shortcut(command) => self.command(command, loader),
            Event::Key(key) => {
                if !self.key(key, loader) {
                    return false;
                }
            }
        }
        if let Some(url) = self.browser.new_tab.take() {
            self.open_tab(&url, true, loader);
        }
        self.relayout();
        self.tell_view(loader);
        true
    }

    /// The page hears where its window is, and may answer with changes.
    fn tell_view(&mut self, loader: &mut dyn Loader) {
        let (width, height) = self.page_size();
        let view = View {
            width,
            height,
            scroll: self.scroll,
        };
        self.browser.set_view(view, loader);
        self.relayout();
    }

    /// Moves the page a frame further along what the wheel asked for.
    fn glide(&mut self, now: u64, loader: &mut dyn Loader) {
        let (left, since) = self.glide;
        let spent = now.saturating_sub(since).clamp(1, 100) as i32;
        // Close to a half every `GLIDE_HALF_MS`; at least a pixel, so it ends.
        let step = left * spent / (spent + GLIDE_HALF_MS as i32);
        let step = if step == 0 { left.signum() } else { step };
        let before = self.scroll;
        self.scroll_by(step);
        // The end of the page, or of the way.
        let left = if self.scroll == before {
            0
        } else {
            left - step
        };
        self.glide = (left, now);
        self.tell_view(loader);
    }

    /// Selects page text between two window points and returns it.
    pub fn select(&mut self, from: (i32, i32), to: (i32, i32)) -> String {
        self.selection = Some((self.to_page(from.0, from.1), self.to_page(to.0, to.1)));
        let mut text = String::new();
        let mut last = None;
        for ((run, width), x, y, _) in self.selected() {
            match last {
                Some((line, _)) if line != y => text.push('\n'),
                Some((_, end)) if x > end + 2 && !text.ends_with(' ') => text.push(' '),
                _ => {}
            }
            last = Some((y, x + width));
            text.push_str(&run);
        }
        text
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// The selected part of each line of text: (text, width), x, y, height.
    fn selected(&self) -> Vec<((String, i32), i32, i32, i32)> {
        let mut out = Vec::new();
        let Some((mut start, mut end)) = self.selection else {
            return out;
        };
        if (end.1, end.0) < (start.1, start.0) {
            core::mem::swap(&mut start, &mut end);
        }
        for item in self.items.iter() {
            let DisplayItem::Text { x, y, text, .. } = item else {
                continue;
            };
            let (y, height) = (*y, item_span(item).1);
            if y + height <= start.1 || y > end.1 {
                continue;
            }
            let (mut at, mut left, mut run) = (*x, None, (String::new(), 0));
            for (c, width) in text.chars().zip(widths(item)) {
                let middle = at + width / 2;
                // Only the first and last selected lines are cut.
                if (y > start.1 || middle >= start.0) && (y + height <= end.1 || middle <= end.0) {
                    left.get_or_insert(at);
                    run.0.push(c);
                    run.1 += width;
                }
                at += width;
            }
            if let Some(left) = left {
                out.push((run, left, y, height));
            }
        }
        // Reading order; the list is in paint order.
        out.sort_by_key(|&(_, x, y, _)| (y, x));
        out
    }

    /// Text of the status bubble: where a link goes, or what went wrong.
    pub fn status(&self) -> String {
        let link = self.link_at(self.mouse.0, self.mouse.1);
        if let Some(link) = link.filter(|l| !l.href.starts_with(crate::forms::SCHEME)) {
            return link.href.clone();
        }
        // The padlock already says that the connection is safe; uncaught page
        // script errors stay in the script report instead of covering the page.
        if self.browser.message == self.browser.security
            || self.browser.message.starts_with("script: ")
        {
            return String::new();
        }
        self.browser.message.clone()
    }

    /// Forgets the page as painted: the next frame paints all of it.
    pub fn repaint(&mut self) {
        self.page = None;
    }

    /// Paints the whole window.
    pub fn frame(&mut self) -> Canvas {
        self.relayout();
        let mut canvas = Canvas::new(self.width, self.height, self.background)
            .unwrap_or_else(|_| Canvas::new(1, 1, WHITE).unwrap());
        self.frame_into(&mut canvas);
        canvas
    }

    /// Paints into a canvas of the window's size that the caller keeps, and
    /// with it the glyph cache.
    pub fn frame_into(&mut self, canvas: &mut Canvas) {
        self.relayout();
        let (w, h) = (self.width, self.height);
        let size = (w, view_height(h));
        let at = (self.scroll, self.zoom);
        let old = self.page.take();
        let page = crate::repaint::Painted::update(old, &self.items, size, at, self.background);
        if let Some(page) = &page {
            page.show(canvas, TOP as usize);
        }
        self.page = page;
        let shade = |canvas: &mut Canvas, rect: Rect, color: Color, a: u8| {
            canvas.fill_rect(self.to_window(rect), Color { a, ..color });
        };
        for ((_, width), x, y, height) in self.selected() {
            let rect = Rect {
                x,
                y,
                w: width,
                h: height,
            };
            shade(canvas, rect, Color::rgb(0x3b, 0x82, 0xf6), 90);
        }
        if let Some(find) = &self.find {
            for (i, rect) in self.matches(&find.query).into_iter().enumerate() {
                let a = if i == find.at { 150 } else { 60 };
                if let Some(rect) = self.shown(rect) {
                    shade(canvas, rect, chrome::ACCENT, a);
                }
            }
        }
        if let Some(link) = self.focus.and_then(|i| self.links.get(i)) {
            let r = self.to_window(link.rect);
            let ring = Rect {
                x: r.x - 3,
                y: r.y - 2,
                w: r.w + 6,
                h: r.h + 4,
            };
            let clear = Color { a: 0, ..WHITE };
            canvas.fill_round_rect(ring, 4, clear, 2, chrome::ACCENT);
        }
        let hover = self.hover();
        if self.max_scroll() > 0 {
            let view = view_height(h);
            let held = matches!(self.drag, Some(Drag::Scroll));
            let wide = if hover == Hover::Scroll || held {
                10
            } else {
                4
            };
            let thumb = view as i64 * view as i64 * 100
                / (self.doc_height().max(1) as i64 * self.zoom as i64);
            let thumb = (thumb as i32).clamp(32.min(view), view);
            let room = (view - thumb - 4).max(0) as i64;
            let thumb = Rect {
                x: w - wide - 3,
                y: TOP + 2 + (room * self.scroll as i64 / self.max_scroll() as i64) as i32,
                w: wide,
                h: thumb,
            };
            let color = Color {
                a: 170,
                ..Color::rgb(0x80, 0x84, 0x8e)
            };
            canvas.fill_round_rect(thumb, wide / 2, color, 0, color);
        }
        canvas.paint(&self.interface(hover).0);
        let status = self.status();
        if !status.is_empty() {
            let shown = chrome::fit(&status, w * 2 / 3);
            let line = line_height(STATUS_PX);
            let bubble = Rect {
                x: 8,
                y: h - line - 18,
                w: iron_font::text_width(&shown, STATUS_PX, false) + 20,
                h: line + 10,
            };
            let t = chrome::theme(self.browser.places.borrow().light());
            canvas.fill_round_rect(bubble, 8, t.surface, 1, t.edge);
            let (x, y) = (bubble.x + 10, bubble.y + 5);
            canvas.draw_sans(x, y, &shown, t.text, STATUS_PX, false);
        }
        if self.draw_pointer {
            draw_pointer(canvas, self.mouse.0, self.mouse.1, hover == Hover::Link);
        }
    }
}

/// How far each character of a text item advances.
pub(crate) fn widths(item: &DisplayItem) -> Vec<i32> {
    let DisplayItem::Text {
        text,
        scale,
        bold,
        px,
        font,
        spacing,
        ..
    } = item
    else {
        return Vec::new();
    };
    if *px == 0 {
        return text.chars().map(|_| 8 * scale).collect();
    }
    let set = iron_font::Run {
        font: font.as_deref(),
        px: *px,
        bold: *bold,
        spacing: *spacing,
    };
    // Where each character ends.
    let mut ends = Vec::new();
    let end = set.set(text, |_, pen| ends.push(pen as i32));
    ends.push(end as i32);
    ends.windows(2).map(|w| w[1] - w[0]).collect()
}

/// Zooms a display item `z` per cent about the origin.
pub(crate) fn scale(item: &mut DisplayItem, z: i32) {
    let f = |v: i32| v * z / 100;
    let r = |r: &mut Rect| {
        // Both edges scaled, so that boxes that touch still do.
        let (right, bottom) = (f(r.x + r.w), f(r.y + r.h));
        (r.x, r.y) = (f(r.x), f(r.y));
        (r.w, r.h) = (right - r.x, bottom - r.y);
    };
    match item {
        DisplayItem::Rect { rect, .. }
        | DisplayItem::Image { rect, .. }
        | DisplayItem::Clip { rect, .. } => r(rect),
        DisplayItem::RoundRect {
            rect,
            radius,
            border,
            ..
        } => {
            r(rect);
            radius.iter_mut().for_each(|v| *v = f(*v));
            *border = f(*border);
        }
        DisplayItem::Text {
            x, y, px, spacing, ..
        } => {
            (*x, *y, *spacing) = (f(*x), f(*y), f(*spacing));
            if *px > 0 {
                *px = f(*px).max(1);
            }
        }
        DisplayItem::Logo { x, y, .. } => (*x, *y) = (f(*x), f(*y)),
        DisplayItem::Shadow {
            rect,
            radius,
            blur,
            hole,
            ..
        } => {
            r(rect);
            r(&mut hole.0);
            (*radius, *blur) = (f(*radius), f(*blur));
        }
        DisplayItem::Mask { rect, items } => {
            r(rect);
            items.iter_mut().for_each(|i| scale(i, z));
        }
        DisplayItem::Layer {
            rect,
            source,
            origin,
            area,
            items,
            ..
        } => {
            r(rect);
            r(source);
            r(&mut area.0);
            *origin = (f(origin.0), f(origin.1));
            items.iter_mut().for_each(|i| scale(i, z));
        }
        DisplayItem::ClipEnd => {}
    }
}

fn line_height(px: i32) -> i32 {
    let m = iron_font::line_metrics(px);
    m.ascent + m.descent
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

pub(crate) fn item_span(item: &DisplayItem) -> (i32, i32) {
    match item {
        DisplayItem::Rect { rect, .. }
        | DisplayItem::RoundRect { rect, .. }
        | DisplayItem::Shadow { rect, .. }
        | DisplayItem::Layer { rect, .. } => (rect.y, rect.h),
        DisplayItem::Text { y, scale, px, .. } => (
            *y,
            if *px > 0 {
                line_height(*px)
            } else {
                iron_layout::LINE * scale
            },
        ),
        DisplayItem::Logo { y, .. } => (*y, iron_paint::logo::HEIGHT as i32),
        DisplayItem::Image { rect, .. } => (rect.y, rect.h),
        DisplayItem::Clip { rect, .. } | DisplayItem::Mask { rect, .. } => (rect.y, rect.h),
        DisplayItem::ClipEnd => (0, 0),
    }
}

/// A monochrome arrow (or hand-like arrow over links) with a black outline.
pub fn draw_pointer(canvas: &mut Canvas, x: i32, y: i32, link: bool) {
    const ARROW: [&str; 16] = [
        "X...........",
        "XX..........",
        "XWX.........",
        "XWWX........",
        "XWWWX.......",
        "XWWWWX......",
        "XWWWWWX.....",
        "XWWWWWWX....",
        "XWWWWWWWX...",
        "XWWWWWWWWX..",
        "XWWWWWXXXXX.",
        "XWWXWWX.....",
        "XWX.XWWX....",
        "XX..XWWX....",
        "X....XWWX...",
        ".....XXX....",
    ];
    for (dy, row) in ARROW.iter().enumerate() {
        for (dx, c) in row.bytes().enumerate() {
            let color = match (c, link) {
                (b'X', false) => BLACK,
                (b'W', false) => WHITE,
                (b'X', true) => WHITE,
                (b'W', true) => BLACK,
                _ => continue,
            };
            canvas.fill_rect(
                Rect {
                    x: x + dx as i32,
                    y: y + dy as i32,
                    w: 1,
                    h: 1,
                },
                color,
            );
        }
    }
}

/// Copies a canvas to a 32-bit XRGB buffer (`stride` pixels per row).
pub fn to_xrgb(canvas: &Canvas, out: &mut [u32], stride: usize) {
    for y in 0..canvas.height {
        let row = &canvas.pixels[y * canvas.width * 3..(y + 1) * canvas.width * 3];
        let Some(dst) = out.get_mut(y * stride..y * stride + canvas.width) else {
            break;
        };
        for (d, px) in dst.iter_mut().zip(row.as_chunks::<3>().0) {
            *d = (px[0] as u32) << 16 | (px[1] as u32) << 8 | px[2] as u32;
        }
    }
}

/// Picks the box with the line of text where `rect` begins.
fn text_at(rect: Rect) -> impl Fn(&LayoutBox) -> (bool, bool) {
    move |b| {
        let mut fragments = b.lines.iter().flat_map(|l| &l.fragments);
        let here = fragments.any(|f| contains(f.rect, rect.x, rect.y + rect.h / 2));
        (false, here)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::Fetched;
    use alloc::format;

    struct Pages;

    impl Loader for Pages {
        fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
            match path {
                "/a.html" => Ok(b"<h1>A</h1><p><a href=\"b.html\">ir a B</a></p>".to_vec()),
                "/b.html" => Ok(b"<h1>Pagina B</h1>".to_vec()),
                _ => Err(String::from("no existe")),
            }
        }
        fn fetch(&mut self, _: &str, _: Option<&crate::browser::Post>) -> Result<Fetched, String> {
            Err(String::from("sin red"))
        }
    }

    #[test]
    fn the_wheel_glides_to_the_same_place() {
        struct Clock(u64);
        impl Loader for Clock {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok("<p>x</p>".repeat(400).into_bytes())
            }
            fn now_ms(&mut self) -> Option<u64> {
                Some(self.0)
            }
        }
        let mut clock = Clock(1000);
        let mut gui = Gui::new(400, 300, "/www/long.html", &mut clock);
        gui.mouse = (100, 200);
        gui.handle(Event::Wheel(2), &mut clock);
        let mut seen = alloc::vec![gui.scroll];
        for _ in 0..80 {
            clock.0 += GLIDE_MS;
            gui.tick(&mut clock);
            seen.push(gui.scroll);
        }
        assert_eq!(seen[0], 0);
        assert!(
            seen.is_sorted() && seen[2] > 0 && seen[2] < 2 * WHEEL_STEP,
            "{seen:?}"
        );
        assert_eq!(gui.scroll, 2 * WHEEL_STEP);
        assert_eq!(gui.glide.0, 0);
    }

    #[test]
    fn a_box_that_scrolls_takes_the_wheel_before_the_page() {
        struct Boxed;
        impl Loader for Boxed {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                let page = "<body style='margin:0'><div style='height:100px;overflow:auto'>                     <div style='height:300px'>dentro</div><p id=fin>aguja</p></div>                     <div style='height:2000px'></div>                     <script>var d=document.querySelector('div');                     d.addEventListener('scroll',function(){document.title=                     d.scrollTop+' '+(d.scrollHeight>300)});</script>";
                Ok(page.into())
            }
        }
        let mut files = Boxed;
        let mut gui = Gui::new(800, 600, "/caja.html", &mut files);
        let at = |gui: &Gui| gui.browser.boxes.values().next().map_or(0, |b| b.1);
        gui.handle(Event::Move(50, TOP + 30), &mut files);
        gui.handle(Event::Wheel(1), &mut files);
        gui.tick(&mut files);
        assert!(at(&gui) > 0 && gui.scroll == 0);
        for _ in 0..20 {
            gui.handle(Event::Wheel(1), &mut files);
            gui.tick(&mut files);
        }
        // At its end the box lets the page go on.
        assert!(gui.scroll > 0);
        let title = gui.browser.page().title.clone();
        assert!(title.ends_with("true"), "{title}");
    }

    #[test]
    fn click_follows_link_and_back_returns() {
        let mut gui = Gui::new(640, 400, "/a.html", &mut Pages);
        assert!(gui.browser.url.ends_with("/a.html"));
        let link = gui.links.first().map(|l| l.rect).expect("one link");
        let (x, y) = (link.x + 2, link.y + TOP + 2);
        gui.handle(Event::Move(x, y), &mut Pages);
        assert_eq!(gui.hover(), Hover::Link);
        assert_eq!(gui.status(), "b.html");
        let frame = gui.frame();
        assert_eq!((frame.width, frame.height), (640, 400));
        assert_eq!(frame.pixel(0, 0), [0x0f, 0x11, 0x15]);
        // The bubble with the address of the link, over the page.
        assert_eq!(frame.pixel(14, 380), [0x18, 0x1b, 0x21]);
        gui.handle(Event::Click(x, y), &mut Pages);
        assert!(gui.browser.url.ends_with("/b.html"), "{}", gui.browser.url);
        gui.handle(Event::Click(24, 58), &mut Pages);
        assert!(gui.browser.url.ends_with("/a.html"));
        // Address field: click, type, Enter.
        gui.handle(Event::Click(300, 58), &mut Pages);
        assert!(gui.browser.input.is_some());
        for c in "/b.html".chars() {
            gui.handle(Event::Key(Key::Char(c)), &mut Pages);
        }
        gui.handle(Event::Key(Key::Enter), &mut Pages);
        assert!(gui.browser.url.ends_with("/b.html"));
        gui.handle(Event::Click(132, 58), &mut Pages);
        assert_eq!(gui.browser.url, crate::browser::HOME);
        assert!(!gui.handle(Event::Key(Key::Char('q')), &mut Pages));
    }

    #[test]
    fn wheel_scrolls_long_pages_within_bounds() {
        struct Long;
        impl Loader for Long {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                let mut s = String::new();
                for i in 0..200 {
                    s.push_str(&format!("<p>linea {i}</p>"));
                }
                Ok(s.into_bytes())
            }
        }
        let mut gui = Gui::new(400, 300, "/largo.html", &mut Long);
        gui.handle(Event::Wheel(3), &mut Long);
        assert_eq!(gui.scroll, 3 * WHEEL_STEP);
        gui.handle(Event::Key(Key::End), &mut Long);
        assert_eq!(gui.scroll, gui.max_scroll());
        gui.handle(Event::Wheel(-1000), &mut Long);
        assert_eq!(gui.scroll, 0);
        gui.draw_pointer = true;
        gui.handle(Event::Move(50, 100), &mut Long);
        let frame = gui.frame();
        assert_eq!(frame.pixel(50, 100), [0, 0, 0]);
    }

    /// `tools/tests/test-iron-gui.sh` clicks this point in QEMU: move it with
    /// the start page.
    #[test]
    fn the_start_page_link_is_where_the_qemu_test_clicks() {
        let mut gui = Gui::new(1024, 768, "iron://inicio", &mut Pages);
        gui.handle(Event::Click(846, 354), &mut Pages);
        assert_eq!(gui.browser.url, "iron://ajustes");
    }

    #[test]
    fn a_fixed_element_is_clicked_where_it_is_after_scrolling() {
        struct Fixed;
        impl Loader for Fixed {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok(
                    b"<div style='position:fixed;top:0;left:0;width:300px;height:100px' \
                    onclick=\"location.href='/next'\">go</div>\
                    <div style='height:3000px'>tall</div>"
                        .to_vec(),
                )
            }
        }
        let mut gui = Gui::new(800, 600, "/www/fixed.html", &mut Fixed);
        gui.handle(Event::Key(Key::End), &mut Fixed);
        assert!(gui.scroll > 0);
        gui.handle(Event::Click(20, TOP + 20), &mut Fixed);
        assert_eq!(gui.browser.url, "file:///next");
    }

    #[test]
    fn tabs_open_switch_close_reopen_and_drag() {
        let mut gui = Gui::new(800, 600, "/a.html", &mut Pages);
        let run = |gui: &mut Gui, c| gui.handle(Event::Shortcut(c), &mut Pages);
        run(&mut gui, Shortcut::NewTab);
        assert_eq!((gui.tabs.len(), gui.active), (2, 1));
        assert_eq!(gui.browser.url, HOME);
        run(&mut gui, Shortcut::Tab(1));
        assert!(gui.browser.url.ends_with("/a.html"));
        run(&mut gui, Shortcut::CloseTab);
        assert_eq!((gui.tabs.len(), gui.browser.url.as_str()), (1, HOME));
        run(&mut gui, Shortcut::ReopenTab);
        assert!(gui.browser.url.ends_with("/a.html"));
        // The second tab dragged onto the first.
        gui.releases = true;
        gui.handle(Event::Click(300, 18), &mut Pages);
        gui.handle(Event::Move(60, 18), &mut Pages);
        gui.handle(Event::Release, &mut Pages);
        assert_eq!(gui.active, 0);
        assert!(gui.browser.url.ends_with("/a.html"));
        // Middle click closes.
        gui.handle(Event::Middle(60, 18), &mut Pages);
        assert_eq!(gui.tabs.len(), 1);
    }

    #[test]
    fn a_blank_target_and_a_middle_click_open_tabs() {
        struct Blank;
        impl Loader for Blank {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok(b"<a href='b.html' target=_blank>go</a>".to_vec())
            }
        }
        let mut gui = Gui::new(640, 400, "/a.html", &mut Blank);
        let link = gui.links[0].rect;
        let (x, y) = (link.x + 2, link.y + TOP + 2);
        gui.handle(Event::Middle(x, y), &mut Blank);
        assert_eq!((gui.tabs.len(), gui.active), (2, 0));
        gui.handle(Event::Click(x, y), &mut Blank);
        assert_eq!((gui.tabs.len(), gui.active), (3, 1));
        assert!(gui.browser.url.ends_with("/b.html"));
    }

    #[test]
    fn find_counts_matches_and_zoom_reflows() {
        let mut gui = Gui::new(640, 400, "/a.html", &mut Pages);
        gui.handle(Event::Shortcut(Shortcut::Find), &mut Pages);
        gui.handle(Event::Key(Key::Char('a')), &mut Pages);
        assert_eq!(gui.matches("a").len(), 2);
        gui.handle(Event::Key(Key::Escape), &mut Pages);
        gui.handle(Event::Shortcut(Shortcut::ZoomIn), &mut Pages);
        assert_eq!(gui.layout.as_ref().map(|l| l.viewport.0), Some(581));
        gui.handle(Event::Shortcut(Shortcut::ZoomReset), &mut Pages);
        assert_eq!(gui.layout.as_ref().map(|l| l.viewport.0), Some(640));
    }

    #[test]
    fn the_address_is_selected_on_focus_and_history_is_suggested() {
        let mut gui = Gui::new(640, 400, "/a.html", &mut Pages);
        gui.handle(Event::Shortcut(Shortcut::Address), &mut Pages);
        assert!(gui.select_all && gui.suggestions().is_empty());
        for key in [Key::Char('h'), Key::Char('t'), Key::Char('m')] {
            gui.handle(Event::Key(key), &mut Pages);
        }
        assert_eq!(gui.browser.input.as_deref(), Some("htm"));
        assert_eq!(gui.suggestions().len(), 1);
        gui.handle(Event::Key(Key::Down), &mut Pages);
        gui.handle(Event::Key(Key::Enter), &mut Pages);
        assert!(gui.browser.url.ends_with("/a.html") && gui.browser.input.is_none());
    }

    #[test]
    fn only_the_settings_page_changes_settings() {
        struct Evil;
        impl Loader for Evil {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok(b"<script>location.href='iron://ajustes?theme=light'</script>".to_vec())
            }
        }
        let mut gui = Gui::new(640, 400, "/evil.html", &mut Evil);
        assert!(!gui.browser.places.borrow().light());
        // Also when the user goes there from the settings.
        gui.visit("iron://ajustes", &mut Evil);
        gui.visit("/evil.html", &mut Evil);
        assert!(!gui.browser.places.borrow().light());
        gui.visit("iron://ajustes", &mut Evil);
        gui.browser.follow("iron://ajustes?theme=light", &mut Evil);
        assert!(gui.browser.places.borrow().light());
        assert_eq!(gui.browser.url, crate::settings::PAGE);
    }

    #[test]
    fn a_page_waits_for_its_sheet_and_script_without_blocking() {
        #[derive(Default)]
        struct Slow {
            asked: Vec<(u32, String)>,
            answers: bool,
            kept: Vec<(String, Result<Fetched, String>)>,
            starts: usize,
        }
        impl Loader for Slow {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Err("no".into())
            }
            fn start_fetch(&mut self, id: u32, url: &str) -> Option<Result<Fetched, String>> {
                if let Some(at) = self.kept.iter().position(|k| k.0 == url) {
                    return Some(self.kept.remove(at).1);
                }
                self.starts += 1;
                self.asked.push((id, url.into()));
                None
            }
            fn keep(&mut self, url: &str, result: Result<Fetched, String>) {
                self.kept.push((url.into(), result));
            }
            fn poll_fetch(&mut self, id: u32) -> Option<Result<Fetched, String>> {
                let at = self.asked.iter().position(|a| a.0 == id)?;
                let page = self.asked[at].1.ends_with('/');
                if !page && !self.answers {
                    return None;
                }
                let url = self.asked.remove(at).1;
                let (content_type, body) = if page {
                    (
                        "text/html",
                        "<link rel=stylesheet href=a.css><script src=b.js></script>",
                    )
                } else if url.ends_with("css") {
                    ("text/css", "p{}")
                } else {
                    ("text/javascript", "document.title='listo'")
                };
                Some(Ok(Fetched {
                    url,
                    status: 200,
                    content_type: content_type.into(),
                    body: body.into(),
                    security: "TLS".into(),
                    headers: Vec::new(),
                }))
            }
        }
        let mut net = Slow::default();
        let mut gui = Gui::new(800, 600, "iron://inicio", &mut net);
        gui.browser
            .open(classify_input("https://a.test/"), &mut net, true);
        gui.tick(&mut net);
        assert!(gui.browser.loading().is_some() && gui.browser.page().title != "listo");
        net.answers = true;
        gui.tick(&mut net);
        assert!(gui.browser.loading().is_none());
        assert_eq!(gui.browser.page().title, "listo");
        // Page, sheet, script and the site's picture: each once.
        assert!(net.starts <= 4, "{}", net.starts);
    }

    #[test]
    fn only_what_moves_asks_to_be_woken() {
        struct Clock(u64);
        impl Loader for Clock {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Err("no".into())
            }
            fn now_ms(&mut self) -> Option<u64> {
                self.0 += 100;
                Some(self.0)
            }
        }
        let mut clock = Clock(0);
        let mut gui = Gui::new(800, 600, "iron://inicio", &mut clock);
        let idle = |gui: &mut Gui, clock: &mut Clock| {
            let tick = gui.tick(clock);
            !tick.redrawn && tick.next.is_none()
        };
        for _ in 0..3 {
            gui.tick(&mut clock);
        }
        assert!(idle(&mut gui, &mut clock));
        gui.handle(Event::Context(100, 300), &mut clock);
        for _ in 0..SLIDE {
            assert!(gui.tick(&mut clock).redrawn);
        }
        assert!(idle(&mut gui, &mut clock));
    }

    #[test]
    fn a_load_waits_without_blocking_and_can_be_stopped() {
        #[derive(Default)]
        struct Slow {
            ready: bool,
        }
        impl Loader for Slow {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok(b"<title>Antes</title>".to_vec())
            }
            fn start_fetch(&mut self, _: u32, _: &str) -> Option<Result<Fetched, String>> {
                None
            }
            fn poll_fetch(&mut self, _: u32) -> Option<Result<Fetched, String>> {
                self.ready.then(|| Err(String::from("fallo")))
            }
        }
        let mut slow = Slow::default();
        let mut gui = Gui::new(640, 400, "/a.html", &mut slow);
        gui.visit("https://a.test/", &mut slow);
        assert_eq!(gui.browser.loading(), Some("https://a.test/"));
        assert!(gui.browser.url.ends_with("/a.html"));
        gui.handle(Event::Key(Key::Escape), &mut slow);
        assert!(gui.browser.loading().is_none() && !gui.browser.can_go_back());
        gui.visit("https://a.test/", &mut slow);
        assert!(!gui.tick(&mut slow).redrawn);
        slow.ready = true;
        assert!(gui.tick(&mut slow).redrawn);
        assert_eq!(gui.browser.url, "https://a.test/");
        gui.handle(Event::Shortcut(Shortcut::Back), &mut slow);
        assert_eq!(gui.browser.page().title, "Antes");
    }

    #[test]
    fn a_site_picture_is_fetched_once_also_from_an_ico() {
        const PNG: &[u8] = include_bytes!("../../iron-image/fixtures/rgb.png");
        struct Site(usize);
        impl Loader for Site {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok(Vec::new())
            }
            fn fetch(
                &mut self,
                url: &str,
                _: Option<&crate::browser::Post>,
            ) -> Result<Fetched, String> {
                // An icon file with one PNG in it.
                let mut body = if url.ends_with("/favicon.ico") {
                    self.0 += 1;
                    let mut ico = Vec::from([0, 0, 1, 0, 1, 0, 2, 2, 0, 0, 1, 0, 32, 0]);
                    ico.extend((PNG.len() as u32).to_le_bytes());
                    ico.extend(22u32.to_le_bytes());
                    ico
                } else {
                    Vec::new()
                };
                body.extend_from_slice(if body.is_empty() { b"<p>x</p>" } else { PNG });
                Ok(Fetched {
                    url: String::from(url),
                    status: 200,
                    content_type: String::from("text/html"),
                    body,
                    security: String::from("TLS"),
                    headers: Default::default(),
                })
            }
        }
        let mut site = Site(0);
        let mut gui = Gui::new(640, 400, "https://a.test/", &mut site);
        assert!(gui.tick(&mut site).redrawn);
        gui.tick(&mut site);
        assert_eq!(site.0, 1);
        let places = gui.browser.places.borrow();
        assert!(
            places
                .icon_of("https://a.test")
                .is_some_and(Option::is_some)
        );
    }
    #[test]
    fn a_page_is_drawn_before_its_scripts_run() {
        struct Eager;
        impl Loader for Eager {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok(b"<p id=a>before</p><script>document.getElementById('a').textContent='after'</script>".to_vec())
            }
            fn fetch(
                &mut self,
                _: &str,
                _: Option<&crate::browser::Post>,
            ) -> Result<Fetched, String> {
                Err(String::from("offline"))
            }
            fn progressive(&self) -> bool {
                true
            }
        }
        let mut gui = Gui::new(400, 300, "/p.html", &mut Eager);
        let text = |gui: &Gui| {
            let dom = gui.browser.dom();
            dom.text_content(iron_dom::Document::ROOT)
        };
        assert!(text(&gui).contains("before"));
        gui.tick(&mut Eager);
        assert!(text(&gui).contains("before"));
        gui.tick(&mut Eager);
        assert!(text(&gui).contains("after"));
    }

    #[test]
    fn animations_and_transitions_move_only_while_in_view() {
        struct Clock(u64);
        impl Loader for Clock {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok(b"<style>@keyframes f{from{opacity:0}to{opacity:1}}\
                    #a{animation:f 1s linear}#far{animation:f 1s infinite;margin-top:5000px}\
                    </style><div id=a>in</div><div id=far>out</div>"
                    .to_vec())
            }
            fn now_ms(&mut self) -> Option<u64> {
                Some(self.0)
            }
        }
        let mut clock = Clock(0);
        let mut gui = Gui::new(400, 300, "/p.html", &mut clock);
        let opacity = |gui: &Gui| {
            fn all(b: &LayoutBox, out: &mut Vec<u8>) {
                if b.label.starts_with("<div#a") {
                    out.push(b.style.opacity);
                }
                b.children.iter().for_each(|c| all(c, out));
            }
            let mut out = Vec::new();
            all(
                gui.layout.as_ref().unwrap().root.as_ref().unwrap(),
                &mut out,
            );
            out[0]
        };
        assert_eq!(gui.tick(&mut clock).next, Some(MOTION_MS));
        assert_eq!(opacity(&gui), 0);
        clock.0 = 500;
        assert!(gui.tick(&mut clock).redrawn);
        assert!((100..160).contains(&opacity(&gui)));
        // Done: only the one below the window is still running.
        clock.0 = 1500;
        assert_eq!(gui.tick(&mut clock).next, None);
        assert_eq!(opacity(&gui), 255);
    }

    #[test]
    fn an_animation_brings_a_box_from_outside_the_window_and_leaves_it() {
        struct Clock(u64);
        impl Loader for Clock {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok(b"<style>@keyframes up{to{transform:none;opacity:1}}\
                    #a{position:fixed;bottom:0;transform:translateY(100vh);opacity:0;\
                    animation:.3s forwards up}</style><div id=a>in</div>"
                    .to_vec())
            }
            fn now_ms(&mut self) -> Option<u64> {
                Some(self.0)
            }
        }
        let mut clock = Clock(0);
        let mut gui = Gui::new(400, 300, "/p.html", &mut clock);
        for now in [0, 100, 400, 2000] {
            clock.0 = now;
            gui.tick(&mut clock);
        }
        fn find(b: &LayoutBox) -> Option<&LayoutBox> {
            if b.label.starts_with("<div#a") {
                return Some(b);
            }
            b.children.iter().find_map(find)
        }
        let layout = gui.layout.as_ref().unwrap();
        let a = find(layout.root.as_ref().unwrap()).unwrap();
        assert_eq!(a.style.opacity, 255);
        assert!(a.border_box().y < 300);
    }

    #[test]
    fn a_box_nobody_sees_has_no_scrollbar() {
        let page = "<style>div{height:20px;overflow:auto}p{height:200px}</style>\
            <div><p></p></div><div style='opacity:0'><p></p></div>\
            <section style='visibility:hidden'><div><p></p></div></section>";
        let dom = iron_html::parse(page).unwrap();
        let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
        let author = iron_css::parse_stylesheet(&iron_css::collect_author_css(&dom));
        let (_, layout) = crate::lay_out(
            &dom,
            &ua,
            &[author],
            (400, 300),
            &|_| None,
            &Default::default(),
            (None, &mut iron_layout::Kept::default()),
            &mut BTreeMap::new(),
            None,
        );
        assert_eq!(scrollers::all(&layout, &Default::default()).len(), 1);
    }

    #[test]
    fn what_nobody_sees_does_not_blur_what_is_behind() {
        let page = "<div style='opacity:0;backdrop-filter:blur(8px)'>a</div>\
            <div style='visibility:hidden;backdrop-filter:blur(8px)'>b</div>";
        let dom = iron_html::parse(page).unwrap();
        let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
        let fonts = Default::default();
        let mut known = BTreeMap::new();
        let (_, layout) = crate::lay_out(
            &dom,
            &ua,
            &[],
            (400, 300),
            &|_| None,
            &fonts,
            (None, &mut iron_layout::Kept::default()),
            &mut known,
            None,
        );
        let blurs = iron_paint::build_display_list(&layout).iter().any(
            |item| matches!(item, DisplayItem::Layer { effect, .. } if !effect.backdrop.is_empty()),
        );
        assert!(!blurs);
    }
}
