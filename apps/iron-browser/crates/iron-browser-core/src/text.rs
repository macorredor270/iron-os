//! Text-mode presentation of the engine output for 80×25 consoles (IRON OS
//! VGA/serial terminal, Linux terminals).
//!
//! The page goes through the normal pipeline with one uniform font size
//! ([`TEXT_FONT`]); the resulting pixel layout is mapped onto a character
//! grid of [`CELL_W`]×[`CELL_H`] pixel cells. Text keeps bold, underline and
//! link information; visible borders become box-drawing characters where
//! they do not overlap text; list markers become `•` or `N.`. Colours and
//! backgrounds are not shown (monochrome presentation).

use alloc::string::String;
use alloc::vec::Vec;

use crate::EngineError;
use iron_dom::{Document, NodeId};
use iron_layout::{LayoutBox, Marker, TextFragment};

pub const CELL_W: i32 = 12;
pub const CELL_H: i32 = 20;
/// Every element is laid out with this font size in text mode.
pub const TEXT_FONT: i32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub bold: bool,
    pub underline: bool,
    /// Index into [`TextPage::links`].
    pub link: Option<usize>,
}

impl Cell {
    pub const BLANK: Cell = Cell {
        ch: ' ',
        bold: false,
        underline: false,
        link: None,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub node: NodeId,
    pub href: String,
    /// Grid position of the first character of the link.
    pub row: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPage {
    pub title: String,
    pub cols: usize,
    pub rows: Vec<Vec<Cell>>,
    pub links: Vec<Link>,
}

impl TextPage {
    /// Plain text of one row, without trailing spaces.
    pub fn row_text(&self, row: usize) -> String {
        let mut s: String = self
            .rows
            .get(row)
            .map_or_else(String::new, |r| r.iter().map(|c| c.ch).collect());
        while s.ends_with(' ') {
            s.pop();
        }
        s
    }

    /// The whole page as plain text, one line per row.
    pub fn plain(&self) -> String {
        let mut out = String::new();
        for row in 0..self.rows.len() {
            out.push_str(&self.row_text(row));
            out.push('\n');
        }
        out
    }
}

struct Grid {
    cols: usize,
    rows: Vec<Vec<Cell>>,
}

impl Grid {
    fn ensure(&mut self, row: usize) {
        while self.rows.len() <= row {
            self.rows.push(alloc::vec![Cell::BLANK; self.cols]);
        }
    }

    fn put(&mut self, row: usize, col: usize, cell: Cell) {
        if col < self.cols {
            self.ensure(row);
            self.rows[row][col] = cell;
        }
    }

    fn is_blank(&self, row: usize, col: usize) -> bool {
        self.rows
            .get(row)
            .and_then(|r| r.get(col))
            .is_none_or(|c| c.ch == ' ')
    }

    /// Whether `row` has no text between `c0` and `c1` (box characters do not count).
    fn row_free(&self, row: usize, c0: usize, c1: usize) -> bool {
        (c0..=c1.min(self.cols.saturating_sub(1))).all(|c| {
            self.rows
                .get(row)
                .and_then(|r| r.get(c))
                .is_none_or(|cell| matches!(cell.ch, ' ' | '─' | '│' | '┌' | '┐' | '└' | '┘'))
        })
    }
}

fn first_line_y(b: &LayoutBox) -> Option<i32> {
    match b.lines.first() {
        Some(line) => Some(line.rect.y),
        None => b.children.iter().find_map(first_line_y),
    }
}

fn cell_pos(x: i32, y: i32) -> (usize, usize) {
    ((y.max(0) / CELL_H) as usize, (x.max(0) / CELL_W) as usize)
}

struct Builder<'a> {
    dom: &'a Document,
    grid: Grid,
    links: Vec<Link>,
    link_nodes: Vec<NodeId>,
}

impl Builder<'_> {
    fn link_index(&mut self, node: NodeId, row: usize, col: usize) -> usize {
        if let Some(i) = self.link_nodes.iter().position(|&n| n == node) {
            return i;
        }
        let href = self
            .dom
            .element(node)
            .and_then(|e| e.attr("href"))
            .unwrap_or("");
        self.link_nodes.push(node);
        self.links.push(Link {
            href: String::from(href.trim()),
            node,
            row,
            col,
        });
        self.links.len() - 1
    }

    fn fragment(&mut self, f: &TextFragment) {
        let (row, col) = cell_pos(f.rect.x, f.rect.y);
        let link = f.style.link.map(|n| self.link_index(n, row, col));
        for (i, ch) in f.text.chars().enumerate() {
            let ch = if ch.is_control() { ' ' } else { ch };
            self.grid.put(
                row,
                col + i,
                Cell {
                    ch,
                    bold: f.style.bold,
                    underline: f.style.underline,
                    link,
                },
            );
        }
    }

    fn text(&mut self, b: &LayoutBox) {
        match &b.marker {
            Some(Marker::Square { rect, .. }) => {
                // Same row as the item's first line of text.
                // Two cells before the text, on the row of its first line.
                let y = first_line_y(b).unwrap_or(rect.y);
                let (row, _) = cell_pos(rect.x, y);
                let col = (b.content.x / CELL_W).max(2) as usize - 2;
                self.grid.put(
                    row,
                    col,
                    Cell {
                        ch: '•',
                        ..Cell::BLANK
                    },
                );
            }
            Some(Marker::Text(f)) => self.fragment(f),
            None => {}
        }
        for line in &b.lines {
            for f in &line.fragments {
                self.fragment(f);
            }
        }
        for child in &b.children {
            self.text(child);
        }
    }

    fn borders(&mut self, b: &LayoutBox) {
        let e = b.border;
        if e.top + e.right + e.bottom + e.left > 0 {
            let bb = b.border_box();
            let (r0, c0) = cell_pos(bb.x, bb.y);
            let (r1, c1) = cell_pos(bb.x + bb.w - 1, bb.y + bb.h - 1);
            let c1 = c1.min(self.grid.cols - 1);
            let line = |s: &mut Self, row: usize| {
                if s.grid.row_free(row, c0, c1) {
                    for c in c0..=c1 {
                        if s.grid.is_blank(row, c) {
                            s.grid.put(
                                row,
                                c,
                                Cell {
                                    ch: '─',
                                    ..Cell::BLANK
                                },
                            );
                        }
                    }
                    true
                } else {
                    false
                }
            };
            if r0 == r1 {
                line(self, r0);
            } else {
                // A border row that would cover text moves one row outwards.
                let top = if e.top == 0 {
                    None
                } else if line(self, r0) {
                    Some(r0)
                } else if r0 > 0 && line(self, r0 - 1) {
                    Some(r0 - 1)
                } else {
                    None
                };
                let bottom = if e.bottom == 0 {
                    None
                } else if line(self, r1) {
                    Some(r1)
                } else if line(self, r1 + 1) {
                    Some(r1 + 1)
                } else {
                    None
                };
                let first = top.unwrap_or(r0);
                let last = bottom.unwrap_or(r1);
                for row in first..=last {
                    for (width, col) in [(e.left, c0), (e.right, c1)] {
                        if width > 0
                            && Some(row) != top
                            && Some(row) != bottom
                            && self.grid.is_blank(row, col)
                        {
                            self.grid.put(
                                row,
                                col,
                                Cell {
                                    ch: '│',
                                    ..Cell::BLANK
                                },
                            );
                        }
                    }
                }
                let corner = |s: &mut Self, row: usize, col: usize, ch: char| {
                    if s.grid
                        .rows
                        .get(row)
                        .and_then(|r| r.get(col))
                        .is_some_and(|c: &Cell| c.ch == '─')
                    {
                        s.grid.put(row, col, Cell { ch, ..Cell::BLANK });
                    }
                };
                for (row, left, right) in [(top, '┌', '┐'), (bottom, '└', '┘')] {
                    if let Some(row) = row {
                        if e.left > 0 {
                            corner(self, row, c0, left);
                        }
                        if e.right > 0 {
                            corner(self, row, c1, right);
                        }
                    }
                }
            }
        }
        for child in &b.children {
            self.borders(child);
        }
    }
}

/// Text of the first `<title>`, with whitespace collapsed.
pub fn document_title(dom: &Document) -> String {
    for node in dom.descendants(Document::ROOT) {
        if dom.element(node).is_some_and(|e| e.tag == "title") {
            let text = dom.text_content(node);
            let mut out = String::new();
            for word in text.split_whitespace() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(word);
            }
            return out;
        }
    }
    String::new()
}

/// Renders a document onto a `cols`-wide character grid.
pub fn render_text(source: &[u8], cols: usize) -> Result<TextPage, EngineError> {
    let text = String::from_utf8_lossy(source);
    let dom = iron_html::parse(&text).map_err(EngineError::Html)?;
    Ok(render_dom(&dom, cols))
}

/// Text presentation of an already parsed (and possibly rewritten) DOM.
pub fn render_dom(dom: &Document, cols: usize) -> TextPage {
    let cols = cols.clamp(20, 400);
    let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
    let author = iron_css::parse_stylesheet(&iron_css::collect_author_css(dom));
    let mut styles = iron_css::cascade(dom, &ua, &[author]);
    for style in styles.iter_mut() {
        style.font_size = TEXT_FONT;
    }
    let layout = iron_layout::layout(dom, &styles, cols as i32 * CELL_W, CELL_H);
    let mut b = Builder {
        dom,
        grid: Grid {
            cols,
            rows: Vec::new(),
        },
        links: Vec::new(),
        link_nodes: Vec::new(),
    };
    if let Some(root) = &layout.root {
        b.text(root);
        b.borders(root);
    }
    let mut rows = b.grid.rows;
    while rows.last().is_some_and(|r| r.iter().all(|c| c.ch == ' ')) {
        rows.pop();
    }
    // Leading blank rows (body margins) are kept: they belong to the page.
    let title = document_title(dom);
    TextPage {
        title,
        cols,
        rows,
        links: b.links,
    }
}

/// The IRON logo as text: half-block characters, 2×2 pixels per half cell.
pub fn logo_text() -> Vec<String> {
    use iron_paint::logo::{HEIGHT, WIDTH, pixel};
    let on = |x: usize, y: usize| {
        let lit = [(0, 0), (1, 0), (0, 1), (1, 1)]
            .iter()
            .filter(|(dx, dy)| pixel(x + dx, y + dy))
            .count();
        lit >= 2
    };
    let mut rows = Vec::new();
    for y in (0..HEIGHT).step_by(4) {
        let mut row = String::new();
        for x in (0..WIDTH).step_by(2) {
            row.push(match (on(x, y), on(x, y + 2)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        while row.ends_with(' ') {
            row.pop();
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_text_bold_links_and_markers_to_cells() {
        let page = render_text(
            b"<title> Hola\n mundo </title><body style='margin:0'><h1>Titulo</h1><p>ver <a href=\"dos.html\">otra</a> pagina</p><ul><li>uno</li></ul></body>",
            40,
        )
        .unwrap();
        assert_eq!(page.title, "Hola mundo");
        let text = page.plain();
        assert!(text.contains("Titulo"), "{text}");
        assert!(text.contains("ver otra pagina"), "{text}");
        assert!(
            text.contains("•   uno") || text.contains("• uno") || text.contains("•  uno"),
            "{text}"
        );
        let title_row = (0..page.rows.len())
            .find(|&r| page.row_text(r).contains("Titulo"))
            .unwrap();
        assert!(page.rows[title_row][0].bold);
        assert_eq!(page.links.len(), 1);
        let link = &page.links[0];
        assert_eq!(link.href, "dos.html");
        assert_eq!(page.rows[link.row][link.col].ch, 'o');
        assert_eq!(page.rows[link.row][link.col].link, Some(0));
        assert!(page.rows[link.row][link.col].underline);
    }

    #[test]
    fn borders_become_box_drawing_without_covering_text() {
        let page = render_text(
            b"<body style='margin:0'><div style='border:2px solid; padding:20px'>dentro</div><hr></body>",
            30,
        )
        .unwrap();
        let text = page.plain();
        assert!(text.starts_with("┌"), "{text}");
        assert!(text.contains("dentro"), "{text}");
        assert!(text.contains("└"), "{text}");
        assert!(text.lines().last().unwrap().contains("───"), "{text}");
    }

    #[test]
    fn logo_text_is_half_blocks() {
        let logo = logo_text();
        assert_eq!(logo.len(), 6);
        assert!(logo.iter().all(|r| r.chars().count() <= 49));
        assert!(
            logo.iter()
                .all(|r| r.chars().all(|c| matches!(c, ' ' | '█' | '▀' | '▄')))
        );
        assert!(logo.concat().contains('█'));
    }
}
