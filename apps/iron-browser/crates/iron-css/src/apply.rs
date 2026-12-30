//! What each declaration does to a computed style.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use crate::animation;
use crate::background::{apply_layers, parse_position};
use crate::color::{Color, parse_color};
use crate::effects::{
    parse_angle, parse_blend, parse_clip_path, parse_filters, parse_matrix, parse_rotate,
};
use crate::grid::{
    MAX_TRACKS, area_name, line_names, parse_grid_area, parse_grid_areas, parse_grid_placement,
    parse_grid_tracks, parse_named_placement,
};
use crate::style::{
    Align, BorderSide, BoxShadow, ComputedStyle, Container, Display, GridTrack, Justify, LineStyle,
    ListStyle, MAX_TEXT_SHADOWS, ObjectFit, Position, SvgPaint, TextAlign, TextShadow,
    TextTransform, VerticalAlign, WhiteSpace,
};
use crate::syntax::{bracketed, call, find_top, split_outside, string, words};
use crate::values::{Length, parse_length, parse_number, parse_size, round_milli};

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];
const CORNERS: [&str; 4] = ["top-left", "top-right", "bottom-right", "bottom-left"];

/// `padding-inline` → (`padding`, right and left, ``); `border-top-color` →
/// (`border`, top, `color`).
fn box_sides(name: &str) -> Option<(&'static str, &'static [usize], &str)> {
    let (group, rest) = ["margin", "padding", "inset", "border"]
        .into_iter()
        .find_map(|group| Some((group, name.strip_prefix(group)?)))?;
    let (sides, part): (&[usize], &str) = if let Some(rest) = rest.strip_prefix("-inline") {
        (&[3, 1], rest)
    } else if let Some(rest) = rest.strip_prefix("-block") {
        (&[0, 2], rest)
    } else {
        let found = SIDES.iter().enumerate().find_map(|(i, side)| {
            let rest = rest.strip_prefix('-')?.strip_prefix(side)?;
            Some((&[[0], [1], [2], [3]][i][..], rest))
        });
        found.unwrap_or((&[0, 1, 2, 3], rest))
    };
    let known = match (group, part) {
        (_, "") => true,
        ("border", part) => matches!(part, "-width" | "-style" | "-color"),
        _ => false,
    };
    known.then(|| (group, sides, part.trim_start_matches('-')))
}

/// Gives each side its value: `a`, `a b`, `a b c` or `a b c d`.
fn spread<T: Copy>(values: Option<Vec<T>>, sides: &[usize]) -> Option<Vec<T>> {
    Some(match (values?.as_slice(), sides.len()) {
        (&[a], n) => alloc::vec![a; n],
        (&[a, b], 2) => alloc::vec![a, b],
        (&[a, b], 4) => alloc::vec![a, b, a, b],
        (&[a, b, c], 4) => alloc::vec![a, b, c, b],
        (&[a, b, c, d], 4) => alloc::vec![a, b, c, d],
        _ => return None,
    })
}

fn border_width(word: &str, em: i32) -> Option<i32> {
    match word.to_ascii_lowercase().as_str() {
        "thin" => Some(1),
        "medium" => Some(3),
        "thick" => Some(5),
        _ => match parse_length(word, em, false)? {
            Length::Px(px) => Some(px.max(0)),
            _ => None,
        },
    }
}

fn border_style(word: &str) -> Option<bool> {
    match word.to_ascii_lowercase().as_str() {
        "none" | "hidden" => Some(false),
        "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset" => {
            Some(true)
        }
        _ => None,
    }
}

fn border_dash(word: &str) -> u8 {
    match word.to_ascii_lowercase().as_str() {
        "dashed" => 3,
        "dotted" => 1,
        _ => 0,
    }
}

fn apply_sides(style: &mut ComputedStyle, name: &str, value: &str, em: i32) -> Option<()> {
    let (group, sides, part) = box_sides(name)?;
    let words = words(value);
    if group != "border" {
        let auto = group != "padding";
        let lengths = words.iter().map(|w| parse_length(w, em, auto)).collect();
        let field = match group {
            "margin" => &mut style.margin,
            "padding" => &mut style.padding,
            _ => &mut style.offsets,
        };
        for (&side, length) in sides.iter().zip(spread(lengths, sides)?) {
            field[side] = length;
        }
        return Some(());
    }
    match part {
        "width" => {
            let widths = words.iter().map(|w| border_width(w, em)).collect();
            for (&side, width) in sides.iter().zip(spread(widths, sides)?) {
                style.border[side].width = width;
            }
        }
        "style" => {
            let styles = words
                .iter()
                .map(|w| border_style(w).map(|v| (v, border_dash(w))))
                .collect();
            for (&side, (visible, dash)) in sides.iter().zip(spread(styles, sides)?) {
                style.border[side].visible = visible;
                style.border[side].dash = dash;
            }
        }
        "color" => {
            let colors = words.iter().map(|w| border_color(w)).collect();
            for (&side, color) in sides.iter().zip(spread(colors, sides)?) {
                style.border[side].color = color;
            }
        }
        _ => {
            let mut own = BorderSide {
                width: 3,
                visible: false,
                color: None,
                dash: 0,
            };
            for w in words {
                if let Some(visible) = border_style(w) {
                    own.visible = visible;
                    own.dash = border_dash(w);
                } else if let Some(width) = border_width(w, em) {
                    own.width = width;
                } else {
                    own.color = border_color(w)?;
                }
            }
            for &side in sides {
                style.border[side] = own;
            }
        }
    }
    Some(())
}

fn outline_style(word: &str) -> Option<bool> {
    match word.eq_ignore_ascii_case("auto") {
        true => Some(true),
        false => border_style(word),
    }
}

fn border_color(word: &str) -> Option<Option<Color>> {
    if word.eq_ignore_ascii_case("currentcolor") {
        return Some(None);
    }
    parse_color(word).map(Some)
}

/// The box a `display` value makes, and whether it is a flex or grid container.
pub(crate) fn parse_display(lower: &str) -> Option<(Display, bool, bool)> {
    let words = words(lower);
    let inline = words.contains(&"inline");
    let outer = if inline {
        Display::InlineBlock
    } else {
        Display::Block
    };
    Some(match words[..] {
        ["none"] => (Display::None, false, false),
        ["contents"] => (Display::Contents, false, false),
        ["inline" | "ruby" | "ruby-text" | "math"] | ["inline", "flow"] => {
            (Display::Inline, false, false)
        }
        ["block" | "flow-root" | "table-caption" | "-webkit-box" | "flow"] => {
            (Display::Block, false, false)
        }
        ["inline-block" | "-webkit-inline-box"] => (Display::InlineBlock, false, false),
        ["flex" | "-webkit-flex" | "-ms-flexbox"] => (Display::Block, true, false),
        ["inline-flex" | "-webkit-inline-flex"] => (Display::InlineBlock, true, false),
        ["grid"] => (Display::Block, false, true),
        ["inline-grid"] => (Display::InlineBlock, false, true),
        ["list-item"] => (Display::ListItem, false, false),
        ["table" | "inline-table"] => (Display::Table, false, false),
        ["table-row-group" | "table-header-group" | "table-footer-group"] => {
            (Display::TableRowGroup, false, false)
        }
        ["table-row"] => (Display::TableRow, false, false),
        ["table-cell"] => (Display::TableCell, false, false),
        ["block" | "inline", inside] => match inside {
            "flow-root" | "flow" => (outer, false, false),
            "flex" => (outer, true, false),
            "grid" => (outer, false, true),
            _ => return None,
        },
        _ => return None,
    })
}

fn flex_direction(style: &mut ComputedStyle, word: &str) {
    if matches!(word, "row" | "row-reverse" | "column" | "column-reverse") {
        style.flex.column = word.starts_with("column");
        style.flex.reverse = word.ends_with("reverse");
    }
}

fn align(word: &str) -> Option<Align> {
    Some(match word {
        "stretch" | "normal" | "legacy" => Align::Stretch,
        "flex-start" | "start" | "self-start" | "baseline" | "left" => Align::Start,
        "flex-end" | "end" | "self-end" | "right" => Align::End,
        "center" | "anchor-center" => Align::Center,
        _ => return None,
    })
}

/// Small, so that every text fragment stays small.
fn px16(px: i32) -> i16 {
    px.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

fn line_style(word: &str) -> Option<LineStyle> {
    Some(match word {
        "solid" => LineStyle::Solid,
        "double" => LineStyle::Double,
        "dotted" => LineStyle::Dotted,
        "dashed" => LineStyle::Dashed,
        "wavy" => LineStyle::Wavy,
        _ => return None,
    })
}

/// `text-shadow`: `x y [blur] [color]`, comma separated, each in any order of
/// color and lengths. `None` for `none` and what is not understood.
fn text_shadows(value: &str, em: i32, text: Color) -> Option<Rc<[TextShadow]>> {
    let one = |item: &str| {
        let (mut at, mut color) = (Vec::new(), text);
        for word in words(item) {
            match parse_color(word) {
                Some(c) => color = c,
                None => at.push(parse_length(word, em, false)?.resolve(0)?),
            }
        }
        Some(TextShadow {
            x: *at.first()?,
            y: *at.get(1)?,
            blur: at.get(2).copied().unwrap_or(0).max(0),
            color,
        })
    };
    let list = split_outside(value, |c| c == ',').into_iter();
    let list: Option<Vec<TextShadow>> = list.take(MAX_TEXT_SHADOWS).map(one).collect();
    list.map(Into::into)
}

/// `None` for `auto`, the container's choice.
fn align_self(word: &str) -> Option<Option<Align>> {
    if word == "auto" {
        Some(None)
    } else {
        align(word).map(Some)
    }
}

/// `None` for `normal` and `stretch`.
fn justify(word: &str) -> Option<Option<Justify>> {
    Some(Some(match word {
        "normal" | "stretch" => return Some(None),
        "flex-start" | "start" | "left" | "baseline" => Justify::Start,
        "flex-end" | "end" | "right" => Justify::End,
        "center" => Justify::Center,
        "space-between" => Justify::SpaceBetween,
        "space-around" => Justify::SpaceAround,
        "space-evenly" => Justify::SpaceEvenly,
        _ => return None,
    }))
}

/// The parts of a `font` shorthand.
#[derive(Default)]
pub(crate) struct FontParts<'a> {
    pub weight: Option<&'a str>,
    pub italic: bool,
    pub size: &'a str,
    pub line: Option<&'a str>,
    pub families: &'a str,
}

pub(crate) fn font_parts(value: &str) -> Option<FontParts<'_>> {
    let mut parts = FontParts::default();
    let list = words(value);
    for (at, &word) in list.iter().enumerate() {
        let (size, line) = match find_top(word, 0, b"/") {
            Some(i) => (&word[..i], Some(&word[i + 1..])),
            None => (word, None),
        };
        let lower = size.to_ascii_lowercase();
        if matches!(lower.as_str(), "italic" | "oblique") {
            parts.italic = true;
        } else if matches!(lower.as_str(), "bold" | "bolder" | "lighter")
            || matches!(parse_number(size), Some((_, "")))
        {
            parts.weight = Some(size);
        } else if font_size(size, 16).is_some() {
            let next = |at: usize| list.get(at).copied();
            // `16px / 1.5` and `16px/ 1.5` too.
            let (line, used) = match line {
                Some("") => (next(at + 1), 2),
                None if next(at + 1) == Some("/") => (next(at + 2), 3),
                None => match next(at + 1).and_then(|w| w.strip_prefix('/')) {
                    Some(line) => (Some(line), 2),
                    None => (None, 1),
                },
                line => (line, 1),
            };
            let families = next(at + used)?;
            let from = families.as_ptr() as usize - value.as_ptr() as usize;
            return Some(FontParts {
                size,
                line,
                families: &value[from..],
                ..parts
            });
        }
    }
    None
}

/// `"Open Sans", Arial` → `open sans`, `arial`.
fn families(value: &str) -> Option<Rc<[String]>> {
    let list = split_outside(value, |c| c == ',').into_iter();
    let list = list.filter_map(|name| {
        let name = name.trim();
        let name = string(name).map_or_else(|| words(name).join(" "), |(name, _)| name);
        (!name.is_empty()).then(|| name.to_lowercase())
    });
    let list: Vec<String> = list.collect();
    (!list.is_empty()).then(|| list.into())
}

pub(crate) fn font_weight(value: &str, parent: u16) -> Option<u16> {
    Some(match value.to_ascii_lowercase().as_str() {
        "normal" => 400,
        "bold" => 700,
        "bolder" => match parent {
            0..350 => 400,
            350..600 => 700,
            _ => 900,
        },
        "lighter" => match parent {
            0..600 => 100,
            600..800 => 400,
            _ => 700,
        },
        _ => {
            let (weight, unit) = parse_number(value)?;
            let valid = unit.is_empty() && (1000..=1_000_000).contains(&weight);
            valid.then_some((weight / 1000) as u16)?
        }
    })
}

fn font_size(value: &str, parent: i32) -> Option<i32> {
    Some(match value.to_ascii_lowercase().as_str() {
        "xx-small" => 9,
        "x-small" => 10,
        "small" => 13,
        "medium" => 16,
        "large" => 18,
        "x-large" => 24,
        "xx-large" => 32,
        "xxx-large" => 48,
        "smaller" => parent * 5 / 6,
        "larger" => parent * 6 / 5,
        _ => match parse_length(value, parent, false)? {
            Length::Percent(p) => round_milli(i64::from(parent) * i64::from(p) / 100),
            length => length.resolve(parent)?,
        },
    })
}

fn line_height(style: &mut ComputedStyle, value: &str, em: i32) {
    if value.eq_ignore_ascii_case("normal") {
        (style.line_height, style.line_factor) = (Length::Auto, None);
    } else if let Some((n, "")) = parse_number(value) {
        style.line_factor = Some(n.max(0));
        style.line_height = Length::Px(scaled(em, n.max(0)));
    } else if let Some(px) = parse_length(value, em, false).and_then(|l| l.resolve(em)) {
        (style.line_height, style.line_factor) = (Length::Px(px.max(0)), None);
    }
}

/// `size` times a factor in thousandths.
pub(crate) fn scaled(size: i32, factor: i32) -> i32 {
    round_milli(i64::from(size) * i64::from(factor))
}

/// The shadows that can be seen, topmost first.
fn parse_shadows(value: &str, em: i32) -> Option<Rc<Vec<BoxShadow>>> {
    let shadows: Vec<BoxShadow> = split_outside(value, |c| c == ',')
        .into_iter()
        // A page cannot ask for more paint than this per box.
        .take(8)
        .filter_map(|item| {
            let mut color = Color::BLACK;
            let mut inset = false;
            let mut lengths = Vec::new();
            for word in words(item) {
                if word.eq_ignore_ascii_case("inset") {
                    inset = true;
                } else if let Some(Length::Px(px)) = parse_length(word, em, false) {
                    lengths.push(px);
                } else {
                    color = parse_color(word)?;
                }
            }
            let at = |i: usize| lengths.get(i).copied().unwrap_or(0).clamp(-10_000, 10_000);
            let shadow = BoxShadow {
                dx: at(0),
                dy: at(1),
                blur: at(2).max(0),
                spread: at(3),
                color,
                inset,
            };
            let seen = color.a > 0 && lengths.len() >= 2 && lengths.iter().any(|&l| l != 0);
            seen.then_some(shadow)
        })
        .collect();
    (!shadows.is_empty()).then(|| Rc::new(shadows))
}

/// The translation and scale of a `transform`; `None` when it is invalid.
// shortcut: rotations and skews are not painted.
fn parse_transform(value: &str, em: i32) -> Option<([Length; 2], [i32; 2])> {
    let mut translate = [Length::Px(0); 2];
    let mut scale = [1000; 2];
    if value.eq_ignore_ascii_case("none") {
        return Some((translate, scale));
    }
    for function in words(value) {
        let open = function.find('(')?;
        let args = split_outside(bracketed(&function[open..])?.0, |c| c == ',');
        let length = |i: usize| match args.get(i) {
            Some(text) => parse_length(text, em, false),
            None => Some(Length::Px(0)),
        };
        let number = |i: usize| match parse_number(args.get(i)?)? {
            (n, "") => Some(n),
            (n, "%") => Some(n / 100),
            _ => None,
        };
        match function[..open].to_ascii_lowercase().as_str() {
            "translate" | "translate3d" => translate = [length(0)?, length(1)?],
            "translatex" => translate[0] = length(0)?,
            "translatey" => translate[1] = length(0)?,
            "scale" | "scale3d" => {
                let x = number(0)?;
                scale = [x, number(1).unwrap_or(x)];
            }
            "scalex" => scale[0] = number(0)?,
            "scaley" => scale[1] = number(0)?,
            "matrix" => {
                scale = [number(0)?, number(3)?];
                translate = [
                    Length::Px(round_milli(number(4)?.into())),
                    Length::Px(round_milli(number(5)?.into())),
                ];
            }
            _ => {}
        }
    }
    Some((translate, scale))
}

fn parse_list_style(word: &str) -> Option<ListStyle> {
    Some(match word {
        "none" => ListStyle::None,
        "disc" => ListStyle::Disc,
        "circle" => ListStyle::Circle,
        "square" => ListStyle::Square,
        "decimal" => ListStyle::Decimal,
        "decimal-leading-zero" => ListStyle::LeadingZero,
        "lower-alpha" | "lower-latin" => ListStyle::Alpha { upper: false },
        "upper-alpha" | "upper-latin" => ListStyle::Alpha { upper: true },
        "lower-roman" => ListStyle::Roman { upper: false },
        "upper-roman" => ListStyle::Roman { upper: true },
        _ => return None,
    })
}

/// Whether a `clip` or `clip-path` leaves nothing of the box.
// shortcut: other shapes are not cut.
fn clips_everything(lower: &str) -> bool {
    if let Some(sides) = call(lower, "rect") {
        let sides: Vec<i32> = split_outside(sides, |c| c == ',' || c.is_ascii_whitespace())
            .iter()
            .filter_map(|s| parse_number(s))
            .map(|(n, _)| n)
            .collect();
        return matches!(sides[..], [t, r, b, l] if b - t <= 1000 && r - l <= 1000);
    }
    let first = call(lower, "inset")
        .map(words)
        .and_then(|w| parse_number(w.first()?));
    matches!(first, Some((n, "%")) if n >= 50_000)
        || matches!(call(lower, "circle"), Some("0" | "0px" | "0%"))
}

fn set_rows(style: &mut ComputedStyle, value: &str, em: i32) {
    let (tracks, _) = parse_grid_tracks(value, em);
    let count = tracks.len().min(MAX_TRACKS);
    let grid = style.grid_mut();
    grid.row_lines = line_names(value, em);
    grid.rows = [GridTrack::AUTO; MAX_TRACKS];
    grid.rows[..count].copy_from_slice(&tracks[..count]);
    grid.row_count = (count as u8).max(grid.area_rows);
}

fn set_columns(style: &mut ComputedStyle, value: &str, em: i32) {
    let (tracks, auto) = parse_grid_tracks(value, em);
    let count = tracks.len().min(MAX_TRACKS);
    let grid = style.grid_mut();
    grid.auto_repeat = auto;
    grid.column_lines = line_names(value, em);
    grid.columns = [GridTrack::AUTO; MAX_TRACKS];
    grid.columns[..count].copy_from_slice(&tracks[..count]);
    grid.column_count = (count as u8).max(grid.area_cols);
}

fn set_areas(style: &mut ComputedStyle, value: &str) {
    let grid = style.grid_mut();
    match parse_grid_areas(value) {
        Some(areas) => {
            grid.area_names = areas.names;
            grid.area_name_count = areas.count;
            grid.area_cells = areas.cells;
            (grid.area_rows, grid.area_cols) = (areas.rows, areas.cols);
            // The named rows and columns are part of the explicit grid.
            grid.row_count = grid.row_count.max(areas.rows);
            grid.column_count = grid.column_count.max(areas.cols);
        }
        None => (grid.area_name_count, grid.area_rows, grid.area_cols) = (0, 0, 0),
    }
}

/// `grid-template`: rows, with the areas among them, `/` columns.
fn set_template(style: &mut ComputedStyle, value: &str, em: i32) {
    let slash = find_top(value, 0, b"/");
    let (rows, columns) = match slash {
        Some(i) => (&value[..i], &value[i + 1..]),
        None => (value, ""),
    };
    // Each string is a row; what follows it is its size.
    let (mut areas, mut sizes) = (String::new(), String::new());
    let (mut quote, mut start, mut waiting) = (None, 0, false);
    let size = |text: &str, waiting: &mut bool, sizes: &mut String| {
        let text = text.trim();
        // Only names of lines leave the row without a size.
        if *waiting && !text.is_empty() && !text.starts_with('[') {
            *waiting = false;
        }
        if !text.is_empty() {
            sizes.push_str(text);
            sizes.push(' ');
        }
    };
    for (i, c) in rows.char_indices() {
        match quote {
            Some(open) if c == open => {
                areas.push_str(&rows[start..=i]);
                areas.push(' ');
                (quote, start, waiting) = (None, i + 1, true);
            }
            None if matches!(c, '"' | '\'') => {
                size(&rows[start..i], &mut waiting, &mut sizes);
                if waiting {
                    sizes.push_str("auto ");
                }
                (quote, start) = (Some(c), i);
            }
            _ => {}
        }
    }
    if quote.is_none() {
        size(&rows[start..], &mut waiting, &mut sizes);
    }
    if waiting {
        sizes.push_str("auto ");
    }
    set_areas(style, &areas);
    set_rows(style, sizes.trim(), em);
    set_columns(style, columns, em);
}

/// Properties by their exact name, besides those [`box_sides`] knows.
pub(crate) const KNOWN: &[&str] = &[
    "-webkit-backdrop-filter",
    "-webkit-column-break-inside",
    "-webkit-line-clamp",
    "accent-color",
    "align-content",
    "align-items",
    "align-self",
    "all",
    "animation",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-timing-function",
    "appearance",
    "aspect-ratio",
    "backdrop-filter",
    "background",
    "background-clip",
    "background-color",
    "background-image",
    "background-position",
    "background-position-x",
    "background-position-y",
    "background-repeat",
    "background-size",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-collapse",
    "border-radius",
    "border-spacing",
    "border-top-left-radius",
    "border-top-right-radius",
    "bottom",
    "box-shadow",
    "box-sizing",
    "break-inside",
    "clear",
    "clip",
    "clip-path",
    "color",
    "color-scheme",
    "column-count",
    "column-gap",
    "column-rule",
    "column-rule-color",
    "column-rule-style",
    "column-rule-width",
    "column-span",
    "column-width",
    "columns",
    "container",
    "container-name",
    "container-type",
    "content",
    "counter-increment",
    "counter-reset",
    "counter-set",
    "display",
    "fill",
    "filter",
    "flex",
    "flex-basis",
    "flex-direction",
    "flex-flow",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "float",
    "font",
    "font-family",
    "font-size",
    "font-style",
    "font-variant",
    "font-variant-caps",
    "font-weight",
    "gap",
    "grid",
    "grid-area",
    "grid-auto-columns",
    "grid-auto-flow",
    "grid-auto-rows",
    "grid-column",
    "grid-column-end",
    "grid-column-gap",
    "grid-column-start",
    "grid-gap",
    "grid-row",
    "grid-row-end",
    "grid-row-gap",
    "grid-row-start",
    "grid-template",
    "grid-template-areas",
    "grid-template-columns",
    "grid-template-rows",
    "height",
    "isolation",
    "justify-content",
    "justify-items",
    "justify-self",
    "left",
    "letter-spacing",
    "line-clamp",
    "line-height",
    "list-style",
    "list-style-type",
    "mask",
    "mask-image",
    "mask-position",
    "mask-repeat",
    "mask-size",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "mix-blend-mode",
    "object-fit",
    "object-position",
    "opacity",
    "order",
    "outline",
    "outline-color",
    "outline-offset",
    "outline-style",
    "outline-width",
    "overflow",
    "overflow-wrap",
    "overflow-x",
    "overflow-y",
    "page-break-inside",
    "place-content",
    "place-items",
    "place-self",
    "position",
    "right",
    "rotate",
    "row-gap",
    "scale",
    "stroke",
    "table-layout",
    "text-align",
    "text-decoration",
    "text-decoration-color",
    "text-decoration-line",
    "text-decoration-style",
    "text-decoration-thickness",
    "text-indent",
    "text-overflow",
    "text-shadow",
    "text-transform",
    "text-underline-offset",
    "text-wrap",
    "text-wrap-style",
    "top",
    "transform",
    "transform-origin",
    "transition",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "translate",
    "vertical-align",
    "visibility",
    "white-space",
    "width",
    "will-change",
    "word-break",
    "word-wrap",
    "z-index",
];

/// Whether the cascade does something with the property.
pub(crate) fn is_known(name: &str) -> bool {
    KNOWN.binary_search(&name).is_ok() || box_sides(name).is_some()
}

/// Properties that a child takes from its parent.
pub(crate) fn is_inherited(name: &str) -> bool {
    matches!(
        name,
        "color"
            | "color-scheme"
            | "font"
            | "font-family"
            | "font-size"
            | "font-style"
            | "letter-spacing"
            | "font-weight"
            | "line-height"
            | "list-style"
            | "list-style-type"
            | "text-align"
            | "text-indent"
            | "text-transform"
            | "fill"
            | "stroke"
            | "white-space"
            | "visibility"
            | "border-collapse"
            | "border-spacing"
    )
}

/// Applies one declaration whose variables, units and `calc()` are already
/// worked out. `parent` provides `inherit` and `em` for `font-size`. An
/// invalid value changes nothing.
pub(crate) fn apply(style: &mut ComputedStyle, parent: &ComputedStyle, name: &str, value: &str) {
    let lower = value.trim().to_ascii_lowercase();
    match lower.as_str() {
        "inherit" => return copy_property(style, parent, name),
        "initial" => return copy_property(style, &ComputedStyle::INITIAL, name),
        "unset" | "revert" | "revert-layer" if is_inherited(name) => {
            return copy_property(style, parent, name);
        }
        "unset" | "revert" | "revert-layer" => {
            return copy_property(style, &ComputedStyle::INITIAL, name);
        }
        _ => {}
    }
    set(style, parent, name, value.trim(), &lower);
}

/// [`apply`] for anything but the keywords every property has. `None` when
/// the value is invalid, which nothing needs to know.
fn set(
    style: &mut ComputedStyle,
    parent: &ComputedStyle,
    name: &str,
    value: &str,
    lower: &str,
) -> Option<()> {
    let em = style.font_size;
    let list = words(lower);
    let first = *list.first()?;
    // `first baseline`, `safe center`: the last word decides.
    let last = *list.last()?;
    match name {
        "display" => {
            (style.display, style.flex_container, style.grid_container) = parse_display(lower)?;
            style.flow_root = lower.split_whitespace().any(|w| w == "flow-root");
        }
        "grid-template-columns" => set_columns(style, value, em),
        "grid-template-rows" => set_rows(style, value, em),
        "grid-template-areas" => set_areas(style, value),
        "grid-template" | "grid" => set_template(style, value, em),
        "grid-column" => {
            let ((start, span), names) = parse_named_placement(lower)?;
            (style.grid_column_start, style.grid_column_span) = (start, span);
            style.grid_named[2..].copy_from_slice(&names);
        }
        "grid-row" => {
            let ((start, span), names) = parse_named_placement(lower)?;
            (style.grid_row_start, style.grid_row_span) = (start, span);
            style.grid_named[..2].copy_from_slice(&names);
        }
        "grid-column-start" | "grid-column-end" | "grid-row-start" | "grid-row-end"
            if area_name(lower).is_some() =>
        {
            let axis = if name.starts_with("grid-row") { 0 } else { 2 };
            let side = usize::from(name.ends_with("-end"));
            style.grid_named[axis + side] = area_name(lower)?;
        }
        "grid-column-start" | "grid-row-start" => {
            let (start, span) = parse_grid_placement(lower)?;
            let (at, length) = if name == "grid-row-start" {
                (&mut style.grid_row_start, &mut style.grid_row_span)
            } else {
                (&mut style.grid_column_start, &mut style.grid_column_span)
            };
            *at = start;
            if start == 0 {
                *length = span;
            }
        }
        "grid-column-end" | "grid-row-end" => {
            let (at, length) = if name == "grid-row-end" {
                (&mut style.grid_row_start, &mut style.grid_row_span)
            } else {
                (&mut style.grid_column_start, &mut style.grid_column_span)
            };
            *length = match (lower, parse_grid_placement(lower)) {
                ("-1", _) => MAX_TRACKS as u8,
                (_, Some((0, span))) => span,
                // Without a start, one track before that line.
                (_, Some((end, _))) if *at == 0 => {
                    *at = end.saturating_sub(1);
                    1
                }
                (_, Some((end, _))) => end.saturating_sub(*at).max(1),
                (_, None) => return None,
            };
        }
        "grid-auto-flow" => {
            style.grid_flow_column = list.contains(&"column");
            style.grid_flow_dense = list.contains(&"dense");
        }
        "grid-auto-columns" => style.grid_mut().auto_columns = parse_grid_tracks(value, em).0,
        "grid-auto-rows" => style.grid_mut().auto_rows = parse_grid_tracks(value, em).0,
        "grid-area" => {
            if let Some(hash) = area_name(value) {
                style.grid_area_name = hash;
                style.grid_named = [hash; 4];
            } else {
                let (row, column) = parse_grid_area(lower)?;
                (style.grid_row_start, style.grid_row_span) = row;
                (style.grid_column_start, style.grid_column_span) = column;
                style.grid_area_name = 0;
                style.grid_named = [0; 4];
            }
        }
        "color" => style.color = parse_color(value)?,
        "color-scheme" => {
            // The page is light unless it only offers the dark one.
            style.dark = list.contains(&"dark") && !list.contains(&"light");
        }
        "transform" => {
            style.stacks = lower != "none";
            let (translate, scale) = parse_transform(value, em)?;
            let (matrix, angle) = (parse_matrix(value), parse_angle(value));
            (style.translate, style.scale) = (translate, scale);
            if matrix.is_some() {
                // The matrix already holds the scale.
                style.scale = [1000; 2];
            }
            if matrix.is_some() || angle != 0 || style.effects.is_some() {
                let effects = style.effects_mut();
                (effects.matrix, effects.angle) = (matrix, angle);
            }
        }
        "rotate" => {
            style.stacks |= lower != "none";
            let effects = style.effects_mut();
            (effects.rotate, effects.turned) = parse_rotate(value);
        }
        "isolation" => style.stacks |= lower == "isolate",
        "will-change" => {
            style.stacks |= list.iter().any(|w| {
                let w = w.trim_end_matches(',');
                matches!(
                    w,
                    "transform" | "opacity" | "filter" | "translate" | "perspective"
                )
            });
        }
        "transform-origin" => style.effects_mut().origin = parse_position(lower, em)?,
        "filter" => style.effects_mut().filter = parse_filters(value, em)?,
        "backdrop-filter" | "-webkit-backdrop-filter" => {
            style.effects_mut().backdrop = parse_filters(value, em)?
        }
        "mix-blend-mode" => style.effects_mut().blend = parse_blend(lower),
        // shortcut: these share their fields with `transform`, which matters
        // only to a box that sets both.
        "translate" => {
            style.stacks |= lower != "none";
            let length = |i: usize| match list.get(i) {
                Some(&"none") | None => Some(Length::Px(0)),
                Some(word) => parse_length(word, em, false),
            };
            style.translate = [length(0)?, length(1)?];
        }
        "scale" => {
            style.stacks |= lower != "none";
            let factor = |word: &str| match parse_number(word) {
                Some((n, "")) => Some(n),
                Some((n, "%")) => Some(n / 100),
                _ => (word == "none").then_some(1000),
            };
            let x = factor(first)?;
            style.scale = [x, list.get(1).map_or(Some(x), |w| factor(w))?];
        }
        "background-color" => style.background = parse_color(value)?,
        "background-clip" => style.clip_text = lower == "text",
        _ if name.starts_with("background") || name.starts_with("mask") => {
            apply_layers(style, name, value, em);
        }
        "font-size" => {
            style.font_size = font_size(value, parent.font_size)?.clamp(0, 512);
            if let Some(factor) = style.line_factor {
                style.line_height = Length::Px(scaled(style.font_size, factor));
            }
        }
        "font" => {
            let parts = font_parts(value)?;
            style.weight = font_weight(parts.weight.unwrap_or("normal"), parent.weight)?;
            style.bold = style.weight >= 600;
            style.italic = parts.italic;
            style.families = families(parts.families);
            line_height(style, parts.line.unwrap_or("normal"), em);
        }
        "font-family" => style.families = families(value),
        "font-style" => style.italic = lower.starts_with("italic") || lower.starts_with("oblique"),
        "letter-spacing" => {
            style.letter_spacing = match parse_number(lower) {
                None if lower == "normal" => 0,
                Some((n, "em")) => n.clamp(-10_000, 10_000) * em,
                Some((n, "" | "px")) => n,
                _ => parse_length(value, em, false)?.resolve(em)? * 1000,
            }
            .clamp(-100_000, 1_000_000);
        }
        "line-height" => line_height(style, value, em),
        "font-weight" => {
            style.weight = font_weight(value, parent.weight)?;
            style.bold = style.weight >= 600;
        }
        "box-shadow" => style.shadows = parse_shadows(value, em),
        "outline" => {
            let mut side = ComputedStyle::INITIAL.outline;
            for word in words(value) {
                if let Some(width) = border_width(word, em) {
                    side.width = width;
                } else if let Some(visible) = outline_style(word) {
                    side.visible = visible;
                } else {
                    side.color = border_color(word)?;
                }
            }
            style.outline = side;
        }
        "outline-width" => style.outline.width = border_width(first, em)?,
        "outline-style" => style.outline.visible = outline_style(first)?,
        "outline-color" => style.outline.color = border_color(first)?,
        "outline-offset" => style.outline_offset = parse_length(first, em, false)?.resolve(0)?,
        "object-fit" => {
            style.object_fit = match lower {
                "fill" => ObjectFit::Fill,
                "contain" => ObjectFit::Contain,
                "cover" => ObjectFit::Cover,
                "none" => ObjectFit::None,
                "scale-down" => ObjectFit::ScaleDown,
                _ => return None,
            }
        }
        "object-position" => style.object_position = parse_position(lower, em)?,
        "aspect-ratio" => {
            let ratio = lower.replace("auto", " ").replace('/', " ");
            let mut numbers = ratio.split_ascii_whitespace().map(parse_number);
            style.aspect_ratio = match (numbers.next(), numbers.next()) {
                (None, _) => None,
                (Some(Some((w, ""))), None) => Some(w).filter(|&r| r > 0),
                (Some(Some((w, ""))), Some(Some((h, "")))) if h > 0 => {
                    i32::try_from(i64::from(w) * 1000 / i64::from(h))
                        .ok()
                        .filter(|&r| r > 0)
                }
                _ => return None,
            };
        }
        "text-indent" => style.text_indent = parse_length(value, em, true)?,
        "text-align" => {
            style.text_align = match lower {
                "left" | "start" | "justify" | "-webkit-auto" => TextAlign::Left,
                "center" | "-webkit-center" => TextAlign::Center,
                "right" | "end" | "-webkit-right" => TextAlign::Right,
                _ => return None,
            }
        }
        "text-decoration" | "text-decoration-line" => {
            style.underline = list.contains(&"underline");
            style.strike = list.contains(&"line-through");
            if name == "text-decoration" {
                let extras = &mut style.text_extras;
                extras.line_color = list.iter().find_map(|w| parse_color(w));
                extras.line_style = list
                    .iter()
                    .find_map(|w| line_style(w))
                    .unwrap_or(LineStyle::Solid);
                let length = |w: &&str| parse_length(w, em, false)?.resolve(0);
                extras.thickness = list.iter().find_map(length).map_or(0, px16);
            }
        }
        "text-decoration-color" => style.text_extras.line_color = parse_color(value),
        "text-decoration-style" => style.text_extras.line_style = line_style(first)?,
        "text-decoration-thickness" | "text-underline-offset" => {
            let px = match first {
                "auto" | "from-font" => 0,
                _ => parse_length(value, em, false)?.resolve(em)?,
            };
            match name {
                "text-underline-offset" => style.text_extras.offset = px16(px),
                _ => style.text_extras.thickness = px16(px),
            }
        }
        "text-shadow" => style.text_extras.shadows = text_shadows(lower, em, style.color),
        "overflow-wrap" | "word-wrap" => {
            style.text_extras.wrap = match first {
                "normal" => 0,
                "break-word" => 1,
                "anywhere" => 2,
                _ => return None,
            }
        }
        "word-break" => {
            style.text_extras.word_break = match first {
                "normal" | "keep-all" => 0,
                "break-word" => 1,
                "break-all" => 2,
                _ => return None,
            }
        }
        "font-variant" | "font-variant-caps" => {
            style.text_extras.small_caps = list.contains(&"small-caps")
        }
        "text-wrap" | "text-wrap-style" => style.text_extras.balance = list.contains(&"balance"),
        "column-count" | "column-width" | "columns" => {
            let mut found = if name == "columns" {
                (0, 0)
            } else {
                style.columns
            };
            for &word in &list {
                if word == "auto" {
                    match name {
                        "column-count" => found.0 = 0,
                        "column-width" => found.1 = 0,
                        _ => {}
                    }
                } else if let (Ok(count), false) = (word.parse(), name == "column-width") {
                    found.0 = count;
                } else {
                    found.1 = parse_length(word, em, false)?.resolve(0)?.max(1);
                }
            }
            style.columns = found;
        }
        "column-span" => style.column_span = first == "all",
        "break-inside" | "page-break-inside" | "-webkit-column-break-inside" => {
            style.avoid_break = first.starts_with("avoid")
        }
        "column-rule" => {
            let mut rule = BorderSide {
                visible: false,
                width: 3,
                color: None,
                dash: 0,
            };
            for &word in &list {
                if line_style(word).is_some() {
                    rule.visible = true;
                    rule.dash = border_dash(word);
                } else if let Some(color) = parse_color(word) {
                    rule.color = Some(color);
                } else if let Some(px) = parse_length(word, em, false).and_then(|l| l.resolve(0)) {
                    rule.width = px.clamp(0, 100);
                }
            }
            style.column_rule = rule;
        }
        "column-rule-width" => style.column_rule.width = border_width(first, em)?,
        "column-rule-style" => {
            style.column_rule.visible = outline_style(first)?;
            style.column_rule.dash = border_dash(first);
        }
        "column-rule-color" => style.column_rule.color = border_color(first)?,
        "line-clamp" | "-webkit-line-clamp" => {
            style.line_clamp = match first {
                "none" => 0,
                _ => first.parse().ok()?,
            }
        }
        "fill" | "stroke" => {
            let paint = match lower {
                "none" | "transparent" => SvgPaint::None,
                _ => parse_color(value).map_or(SvgPaint::Unset, SvgPaint::Color),
            };
            if name == "fill" {
                style.fill = paint;
            } else {
                style.stroke = paint;
            }
        }
        "text-transform" => {
            style.text_transform = match lower {
                "none" => TextTransform::None,
                "uppercase" => TextTransform::Uppercase,
                "lowercase" => TextTransform::Lowercase,
                "capitalize" => TextTransform::Capitalize,
                _ => return None,
            }
        }
        "vertical-align" => {
            style.vertical_align = match lower {
                "top" | "text-top" => VerticalAlign::Top,
                "middle" => VerticalAlign::Middle,
                "bottom" | "text-bottom" => VerticalAlign::Bottom,
                _ => VerticalAlign::Baseline,
            }
        }
        "position" => {
            style.position = match lower {
                "static" => Position::Static,
                "relative" => Position::Relative,
                "sticky" | "-webkit-sticky" => Position::Sticky,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                _ => return None,
            }
        }
        "z-index" => {
            style.z_index = match parse_number(lower) {
                None if lower == "auto" => None,
                Some((n, "")) if n % 1000 == 0 => Some((n / 1000).clamp(-10_000, 10_000)),
                _ => return None,
            }
        }
        "top" | "right" | "bottom" | "left" => {
            let side = SIDES.iter().position(|s| *s == name)?;
            style.offsets[side] = parse_length(value, em, true)?;
        }
        "visibility" => {
            style.visible = match lower {
                "visible" => true,
                "hidden" | "collapse" => false,
                _ => return None,
            }
        }
        "opacity" => {
            let (n, unit) = match parse_number(lower)? {
                (n, "") => (n, 1000),
                (n, "%") => (n, 100_000),
                _ => return None,
            };
            style.opacity = (i64::from(n.clamp(0, unit)) * 255 / i64::from(unit)) as u8;
        }
        "float" => {
            style.float = match lower {
                "left" | "inline-start" => Some(TextAlign::Left),
                "right" | "inline-end" => Some(TextAlign::Right),
                "none" => None,
                _ => return None,
            }
        }
        "flex-direction" => flex_direction(style, lower),
        "flex-wrap" => {
            style.flex.wrap = lower.starts_with("wrap");
            style.flex.wrap_reverse = lower == "wrap-reverse";
        }
        "flex-flow" => {
            for w in list {
                if w.starts_with("wrap") || w == "nowrap" {
                    style.flex.wrap = w != "nowrap";
                    style.flex.wrap_reverse = w == "wrap-reverse";
                } else {
                    flex_direction(style, w);
                }
            }
        }
        "justify-content" => style.flex.justify = justify(last)?.unwrap_or(Justify::Start),
        "align-content" => style.flex.lines = justify(last)?,
        "place-content" => {
            style.flex.lines = justify(first)?;
            style.flex.justify = justify(last)?.unwrap_or(Justify::Start);
        }
        "align-items" => {
            style.flex.align = align(last)?;
            style.flex.baseline = last == "baseline";
        }
        "justify-items" => style.flex.justify_items = align(last)?,
        "place-items" => {
            (style.flex.align, style.flex.justify_items) = (align(first)?, align(last)?)
        }
        "align-self" => {
            style.align_self = align_self(last)?;
            style.self_baseline = last == "baseline";
        }
        "justify-self" => style.justify_self = align_self(last)?,
        "place-self" => {
            (style.align_self, style.justify_self) = (align_self(first)?, align_self(last)?);
            style.self_baseline = first == "baseline";
        }
        "gap" | "grid-gap" | "row-gap" | "column-gap" | "grid-row-gap" | "grid-column-gap" => {
            let gap = |word: &str| {
                if word == "normal" {
                    Some(Length::Px(0))
                } else {
                    parse_length(word, em, false)
                }
            };
            if !name.contains("row") {
                style.flex.gap[1] = gap(last)?;
            }
            if !name.contains("column") {
                style.flex.gap[0] = gap(first)?;
            }
        }
        "flex-grow" => style.grow = parse_number(lower)?.0.max(0),
        "flex-shrink" => style.shrink = parse_number(lower)?.0.max(0),
        "flex-basis" => {
            style.basis = if lower == "content" {
                Length::Auto
            } else {
                parse_size(lower, em)?
            }
        }
        "flex" => {
            let (mut numbers, mut basis) = (Vec::new(), None);
            match lower {
                "none" => numbers.extend([0, 0]),
                "auto" => numbers.push(1000),
                _ => {
                    basis = Some(Length::Px(0));
                    for w in list {
                        match parse_number(w) {
                            Some((n, "")) if numbers.len() < 2 => numbers.push(n.max(0)),
                            _ => basis = Some(parse_size(w, em)?),
                        }
                    }
                }
            }
            style.grow = numbers.first().copied().unwrap_or(1000);
            style.shrink = numbers.get(1).copied().unwrap_or(1000);
            style.basis = basis.unwrap_or(Length::Auto);
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            // shortcut: what scrolls inside a box is laid out in full, so a
            // box that scrolls downwards is not cut.
            if name != "overflow-x" {
                style.clips = matches!(last, "hidden" | "clip");
                style.scrolls = matches!(last, "auto" | "scroll" | "overlay");
            }
            if name != "overflow-y" {
                style.clips_x = first != "visible";
            }
        }
        "clip" | "clip-path" => {
            style.clipped_away = clips_everything(lower);
            let shape = parse_clip_path(lower, em).filter(|_| name == "clip-path");
            if shape.is_some() || style.effects.is_some() {
                style.effects_mut().clip = shape;
            }
        }
        "list-style" | "list-style-type" => {
            let found = list.iter().find_map(|word| parse_list_style(word));
            if let Some(found) = found.or((name == "list-style").then_some(ListStyle::Disc)) {
                style.list_style = found;
            }
        }
        "border-collapse" => style.border_collapse = lower == "collapse",
        "table-layout" => style.table_fixed = lower == "fixed",
        "counter-reset" => style.counters[0] = Some(value.into()),
        "counter-increment" => style.counters[1] = Some(value.into()),
        "counter-set" => style.counters[2] = Some(value.into()),
        "accent-color" => style.accent = parse_color(lower),
        "appearance" => style.no_appearance = lower == "none",
        "clear" => {
            style.clear = match lower {
                "left" | "inline-start" => 1,
                "right" | "inline-end" => 2,
                "both" => 3,
                _ => 0,
            }
        }
        "border-spacing" => {
            if let Length::Px(px) = parse_length(first, em, false)? {
                style.border_spacing = px.clamp(0, 100);
            }
        }
        "white-space" => {
            style.white_space = match lower {
                "normal" => WhiteSpace::Normal,
                "nowrap" => WhiteSpace::NoWrap,
                "pre" => WhiteSpace::Pre,
                "pre-wrap" | "break-spaces" => WhiteSpace::PreWrap,
                "pre-line" => WhiteSpace::PreLine,
                _ => return None,
            }
        }
        "border-radius" => {
            let across = find_top(lower, 0, b"/").map_or(lower, |i| &lower[..i]);
            let values = words(across).iter().map(|w| corner(w, em)).collect();
            style.radius = spread(values, &[0, 1, 2, 3])?.try_into().ok()?;
        }
        "min-width" | "min-height" | "max-width" | "max-height" | "width" | "height" => {
            let length = match lower {
                "none" if name.starts_with("max") => Length::Auto,
                _ => parse_size(lower, em)?,
            };
            if matches!(length, Length::Px(px) if px < 0) {
                return None;
            }
            let axis = usize::from(name.ends_with("height"));
            if axis == 0 {
                let bit = match &name[..3] {
                    "min" => 2,
                    "max" => 4,
                    _ => 1,
                };
                style.ch = style.ch & !bit | if lower.ends_with("ch") { bit } else { 0 };
            }
            match (&name[..3], axis) {
                ("min", _) => style.min_size[axis] = length,
                ("max", _) => style.max_size[axis] = length,
                (_, 0) => style.width = length,
                _ => style.height = length,
            }
        }
        "box-sizing" => style.border_box = lower == "border-box",
        _ if name.starts_with("animation") => {
            let [b, c] = style.more_animations;
            let mut list = [style.animation, b, c];
            animation::parse_timing(&mut list, name, value);
            let [a, b, c] = list;
            (style.animation, style.more_animations) = (a, [b, c]);
        }
        _ if name.starts_with("transition") => {
            let [b, c] = style.more_transitions;
            let mut list = [style.transition, b, c];
            animation::parse_timing(&mut list, name, value);
            let [a, b, c] = list;
            (style.transition, style.more_transitions) = (a, [b, c]);
        }
        "text-overflow" => style.ellipsis = lower.contains("ellipsis"),
        "order" => style.order = lower.parse().ok()?,
        "container-type" => style.container = container_type(lower)?,
        "container-name" => style.container_names = container_names(value),
        "container" => {
            let slash = find_top(value, 0, b"/");
            style.container_names = container_names(&value[..slash.unwrap_or(value.len())]);
            style.container = match slash {
                Some(i) => container_type(lower[i + 1..].trim())?,
                None => Container::None,
            };
        }
        _ => {
            if let Some(at) = name
                .strip_prefix("border-")
                .and_then(|n| n.strip_suffix("-radius"))
                .and_then(|n| CORNERS.iter().position(|c| *c == n))
            {
                style.radius[at] = corner(first, em)?;
            } else {
                apply_sides(style, name, value, em)?;
            }
        }
    }
    Some(())
}

fn corner(word: &str, em: i32) -> Option<Length> {
    match parse_length(word, em, false)? {
        Length::Px(px) => Some(Length::Px(px.max(0))),
        length => Some(length),
    }
}

fn container_type(lower: &str) -> Option<Container> {
    Some(match words(lower).first()? {
        &"size" => Container::Size,
        &"inline-size" => Container::InlineSize,
        &"normal" | &"scroll-state" => Container::None,
        _ => return None,
    })
}

fn container_names(value: &str) -> Option<Rc<Vec<String>>> {
    let names: Vec<String> = words(value).into_iter().map(String::from).collect();
    (!names.is_empty() && names[0] != "none").then(|| Rc::new(names))
}

/// Copies what `name` sets from `source`: `inherit`, `initial` and the rest.
pub(crate) fn copy_property(style: &mut ComputedStyle, source: &ComputedStyle, name: &str) {
    macro_rules! copy {
        ($($field:ident),+) => {{ $(style.$field = source.$field.clone();)+ }};
    }
    match name {
        "all" => *style = source.clone(),
        "display" => copy!(display, flex_container, grid_container, flow_root),
        "color" => copy!(color),
        "color-scheme" => copy!(dark),
        "background" => copy!(background, layers, clip_text),
        "background-color" => copy!(background),
        "background-clip" => copy!(clip_text),
        "transform" => copy!(translate, scale, stacks, effects),
        "translate" => copy!(translate),
        "scale" => copy!(scale),
        "font-size" => copy!(font_size),
        "font" => copy!(bold, weight, italic, families, line_height, line_factor),
        "font-family" => copy!(families),
        "font-style" => copy!(italic),
        "letter-spacing" => copy!(letter_spacing),
        "line-height" => copy!(line_height, line_factor),
        "font-weight" => copy!(bold, weight),
        "text-align" => copy!(text_align),
        "text-decoration" | "text-decoration-line" => {
            copy!(underline, strike);
            style.text_extras = source.text_extras.clone();
        }
        // shortcut: one struct, so these keywords reset all of them.
        "text-decoration-color"
        | "text-decoration-style"
        | "text-decoration-thickness"
        | "text-underline-offset"
        | "text-shadow"
        | "text-wrap"
        | "text-wrap-style" => style.text_extras = source.text_extras.clone(),
        "font-variant" | "font-variant-caps" => {
            style.text_extras.small_caps = source.text_extras.small_caps
        }
        "overflow-wrap" | "word-wrap" => style.text_extras.wrap = source.text_extras.wrap,
        "word-break" => style.text_extras.word_break = source.text_extras.word_break,
        "line-clamp" | "-webkit-line-clamp" => copy!(line_clamp),
        "column-count" | "column-width" | "columns" => copy!(columns),
        "column-span" => copy!(column_span),
        "break-inside" | "page-break-inside" | "-webkit-column-break-inside" => copy!(avoid_break),
        "column-rule" | "column-rule-width" | "column-rule-style" | "column-rule-color" => {
            copy!(column_rule)
        }
        "text-transform" => copy!(text_transform),
        "fill" => copy!(fill),
        "stroke" => copy!(stroke),
        "white-space" => copy!(white_space),
        "vertical-align" => copy!(vertical_align),
        "border-spacing" => copy!(border_spacing),
        "border-collapse" => copy!(border_collapse),
        "table-layout" => copy!(table_fixed),
        "counter-reset" => style.counters[0].clone_from(&source.counters[0]),
        "counter-increment" => style.counters[1].clone_from(&source.counters[1]),
        "counter-set" => style.counters[2].clone_from(&source.counters[2]),
        "list-style" | "list-style-type" => copy!(list_style),
        "position" => copy!(position),
        "top" => style.offsets[0] = source.offsets[0],
        "right" => style.offsets[1] = source.offsets[1],
        "bottom" => style.offsets[2] = source.offsets[2],
        "left" => style.offsets[3] = source.offsets[3],
        "z-index" => copy!(z_index),
        "grid-auto-flow" => copy!(grid_flow_column, grid_flow_dense),
        "grid-auto-columns" => {
            let tracks = source.grid().auto_columns.clone();
            style.grid_mut().auto_columns = tracks;
        }
        "grid-auto-rows" => {
            let tracks = source.grid().auto_rows.clone();
            style.grid_mut().auto_rows = tracks;
        }
        "grid-area" => copy!(
            grid_row_start,
            grid_row_span,
            grid_column_start,
            grid_column_span,
            grid_area_name,
            grid_named
        ),
        "grid-row" | "grid-row-start" | "grid-row-end" => {
            copy!(grid_row_start, grid_row_span, grid_named)
        }
        "grid-column" | "grid-column-start" | "grid-column-end" => {
            copy!(grid_column_start, grid_column_span, grid_named)
        }
        "grid-template" | "grid" => copy!(grid_template),
        "grid-template-columns" => {
            let from = source.grid();
            let grid = style.grid_mut();
            grid.columns = from.columns;
            grid.column_count = from.column_count;
            grid.auto_repeat = from.auto_repeat;
        }
        "grid-template-rows" => {
            let from = source.grid();
            let grid = style.grid_mut();
            (grid.rows, grid.row_count) = (from.rows, from.row_count);
        }
        "grid-template-areas" => {
            let from = source.grid();
            let grid = style.grid_mut();
            grid.area_names = from.area_names;
            grid.area_name_count = from.area_name_count;
            grid.area_cells = from.area_cells;
            (grid.area_rows, grid.area_cols) = (from.area_rows, from.area_cols);
        }
        "float" => copy!(float),
        "clear" => copy!(clear),
        "appearance" => copy!(no_appearance),
        "accent-color" => copy!(accent),
        "visibility" => copy!(visible),
        "opacity" => copy!(opacity),
        "flex-direction" => {
            style.flex.column = source.flex.column;
            style.flex.reverse = source.flex.reverse;
        }
        "flex-wrap" => {
            style.flex.wrap = source.flex.wrap;
            style.flex.wrap_reverse = source.flex.wrap_reverse;
        }
        "flex-flow" => {
            style.flex.column = source.flex.column;
            style.flex.reverse = source.flex.reverse;
            style.flex.wrap = source.flex.wrap;
        }
        "justify-content" => style.flex.justify = source.flex.justify,
        "align-content" => style.flex.lines = source.flex.lines,
        "place-content" => {
            style.flex.lines = source.flex.lines;
            style.flex.justify = source.flex.justify;
        }
        "align-items" => {
            style.flex.align = source.flex.align;
            style.flex.baseline = source.flex.baseline;
        }
        "justify-items" => style.flex.justify_items = source.flex.justify_items,
        "place-items" => {
            style.flex.align = source.flex.align;
            style.flex.justify_items = source.flex.justify_items;
        }
        "gap" | "grid-gap" => style.flex.gap = source.flex.gap,
        "row-gap" | "grid-row-gap" => style.flex.gap[0] = source.flex.gap[0],
        "text-indent" => copy!(text_indent),
        "column-gap" | "grid-column-gap" => style.flex.gap[1] = source.flex.gap[1],
        "flex" => copy!(grow, shrink, basis),
        "flex-grow" => copy!(grow),
        "flex-shrink" => copy!(shrink),
        "flex-basis" => copy!(basis),
        "align-self" => copy!(align_self, self_baseline),
        "justify-self" => copy!(justify_self),
        "place-self" => copy!(align_self, self_baseline, justify_self),
        "overflow" => copy!(clips, clips_x, scrolls),
        "overflow-x" => copy!(clips_x),
        "overflow-y" => copy!(clips, scrolls),
        "clip" | "clip-path" => copy!(clipped_away, effects),
        "rotate"
        | "transform-origin"
        | "filter"
        | "backdrop-filter"
        | "-webkit-backdrop-filter"
        | "mix-blend-mode" => copy!(effects),
        "width" => copy!(width),
        "height" => copy!(height),
        "min-width" => style.min_size[0] = source.min_size[0],
        "min-height" => style.min_size[1] = source.min_size[1],
        "max-width" => style.max_size[0] = source.max_size[0],
        "max-height" => style.max_size[1] = source.max_size[1],
        "aspect-ratio" => copy!(aspect_ratio),
        "border-radius" => copy!(radius),
        "object-fit" => copy!(object_fit),
        "object-position" => copy!(object_position),
        "order" => copy!(order),
        "box-sizing" => copy!(border_box),
        "box-shadow" => style.shadows = source.shadows.clone(),
        "outline" => copy!(outline),
        "isolation" | "will-change" => copy!(stacks),
        "outline-width" => style.outline.width = source.outline.width,
        "outline-style" => style.outline.visible = source.outline.visible,
        "outline-color" => style.outline.color = source.outline.color,
        "outline-offset" => copy!(outline_offset),
        "text-overflow" => copy!(ellipsis),
        "container" => copy!(container, container_names),
        "container-type" => copy!(container),
        "container-name" => copy!(container_names),
        // shortcut: one part of these taken from elsewhere takes them all.
        _ if name.starts_with("background") => copy!(layers),
        _ if name.starts_with("mask") => copy!(mask),
        _ if name.starts_with("animation") => copy!(animation, more_animations),
        _ if name.starts_with("transition") => copy!(transition, more_transitions),
        _ => {
            if let Some(at) = name
                .strip_prefix("border-")
                .and_then(|n| n.strip_suffix("-radius"))
                .and_then(|n| CORNERS.iter().position(|c| *c == n))
            {
                style.radius[at] = source.radius[at];
            } else if let Some((group, sides, part)) = box_sides(name) {
                for &i in sides {
                    let (own, from) = (&mut style.border[i], source.border[i]);
                    match (group, part) {
                        ("margin", _) => style.margin[i] = source.margin[i],
                        ("padding", _) => style.padding[i] = source.padding[i],
                        ("inset", _) => style.offsets[i] = source.offsets[i],
                        (_, "width") => own.width = from.width,
                        (_, "style") => own.visible = from.visible,
                        (_, "color") => own.color = from.color,
                        _ => *own = from,
                    }
                }
            }
        }
    }
}
