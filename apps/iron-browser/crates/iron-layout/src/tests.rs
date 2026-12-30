//! Unit tests of the layout engine.

use super::*;
use iron_css::{USER_AGENT_CSS, cascade, collect_author_css, parse_stylesheet};

fn run(html: &str, width: i32) -> Layout {
    let doc = iron_html_like(html);
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet(&collect_author_css(&doc));
    let styles = cascade(&doc, &ua, &[author]);
    layout(&doc, &styles, width, 100)
}

/// The page's own HTML parser: the tests are written as pages are.
fn iron_html_like(html: &str) -> Document {
    iron_html::parse(html).unwrap()
}

fn table_of(l: &Layout) -> &LayoutBox {
    &body(l).children[0]
}

fn run_images(html: &str, width: i32) -> Layout {
    let doc = iron_html_like(html);
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet(&collect_author_css(&doc));
    let styles = cascade(&doc, &ua, &[author]);
    // Every <img> is a loaded 100x50 picture.
    layout_with_images(&doc, &styles, width, 100, &|_| Some((100, 50)))
}

fn images_of(b: &LayoutBox, out: &mut Vec<Rect>) {
    for line in &b.lines {
        out.extend(
            line.fragments
                .iter()
                .filter(|f| f.image.is_some())
                .map(|f| f.rect),
        );
    }
    for c in &b.children {
        images_of(c, out);
    }
}

#[test]
fn images_are_sized_and_sit_on_the_baseline() {
    let l = run_images(
        "<html><body><p>ab<img></img>cd<img width=\"40\"></img></p></body></html>",
        800,
    );
    let mut rects = Vec::new();
    images_of(l.root.as_ref().unwrap(), &mut rects);
    assert_eq!(rects.len(), 2);
    // Natural size, then 40 wide keeping the 2:1 ratio.
    assert_eq!((rects[0].w, rects[0].h), (100, 50));
    assert_eq!((rects[1].w, rects[1].h), (40, 20));
    // Bottoms on the same baseline; the line is as tall as the image
    // plus the text descent.
    assert_eq!(rects[0].y + 50, rects[1].y + 20);
    // A width that is too wide stays; `max-width` is what shrinks it.
    let l = run_images(
        "<html><body><p><img width=\"2000\" style=\"max-width: 100%\"></img></p></body></html>",
        600,
    );
    let mut rects = Vec::new();
    images_of(l.root.as_ref().unwrap(), &mut rects);
    assert_eq!(rects[0].w, 600 - 16);
    assert_eq!(rects[0].h, (600 - 16) / 2);
}

#[test]
fn table_shrinks_to_its_columns() {
    let l = run(
        "<html><body><table><tr><td>aa</td><td>bbbb</td></tr></table></body></html>",
        800,
    );
    let t = table_of(&l);
    // Columns 2+24 and 2+48 (padding 1px), border-spacing 2px.
    assert_eq!(t.content.w, 26 + 50 + 3 * 2);
    assert_eq!(t.content.h, 2 + 22 + 2);
    let row = &t.children[0];
    assert_eq!(row.children.len(), 2);
    assert_eq!(
        row.children[0].border_box(),
        Rect {
            x: 10,
            y: 10,
            w: 26,
            h: 22
        }
    );
    assert_eq!(row.children[1].border_box().x, 10 + 26 + 2);
    assert_eq!(row.children[1].lines[0].fragments[0].text, "bbbb");
}

#[test]
fn narrow_table_wraps_and_centres_cells_vertically() {
    let l = run(
        "<html><body><table><tr><td>aa bb</td><td>cccc</td></tr></table></body></html>",
        116,
    );
    let t = table_of(&l);
    let row = &t.children[0];
    // min 26/50, max 62/50: the 18px left over go to the first column.
    assert_eq!(row.children[0].border_box().w, 44);
    assert_eq!(row.children[1].border_box().w, 50);
    assert_eq!(row.children[0].lines.len(), 2);
    assert_eq!(row.content.h, 42);
    // The one-line cell is stretched and its text moved to the middle.
    let c = &row.children[1];
    assert_eq!(c.border_box().h, 42);
    assert_eq!(c.lines[0].rect.y, row.content.y + 1 + 10);
}

#[test]
fn colspan_widens_the_spanned_columns() {
    let l = run(
        "<html><body><table><tr><td colspan=\"2\">wide wide wide</td></tr>\
         <tr><td>a</td><td>b</td></tr></table></body></html>",
        800,
    );
    let t = table_of(&l);
    assert_eq!(t.children[0].children[0].border_box().w, 170);
    assert_eq!(t.children[1].children[0].border_box().w, 84);
    assert_eq!(t.children[1].children[1].border_box().x, 10 + 84 + 2);
    assert_eq!(t.content.w, 84 + 84 + 3 * 2);
}

#[test]
fn explicit_width_table_in_centred_parent_is_centred() {
    let l = run(
        "<html><body><center><table style=\"width: 50%\"><tr><td>x</td></tr></table></center></body></html>",
        216,
    );
    let t = &body(&l).children[0].children[0];
    assert_eq!(t.content.w, 100);
    assert_eq!(t.content.x, 8 + 50);
}

#[test]
fn positioned_boxes_are_placed_and_hidden_overflow_keeps_its_content() {
    let l = run(
        "<html><body><div style=\"position: absolute\">menu</div>\
         <p style=\"margin: 0\">a<span style=\"position: fixed\">X</span>b</p>\
         <div style=\"height: 20px; overflow: hidden\"><p style=\"margin: 0\">uno</p>\
         <p style=\"margin: 0\">dos</p></div></body></html>",
        400,
    );
    let b = body(&l);
    assert_eq!(b.children.len(), 2);
    assert_eq!(b.children[0].lines[0].fragments[0].text, "ab");
    let clipped = &b.children[1];
    assert_eq!(clipped.content.h, 20);
    // The overflowing box keeps its layout; painting clips it to the box.
    assert_eq!(clipped.children.len(), 2);
}

fn bb(b: &LayoutBox) -> (i32, i32, i32, i32) {
    let r = b.border_box();
    (r.x, r.y, r.w, r.h)
}

#[test]
fn flex_row_grows_and_keeps_fixed_items() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: flex\">\
         <div style=\"width: 100px\">a</div><div style=\"flex: 1\">b</div>\
         <span style=\"flex: 2\">c</span></div></body></html>",
        400,
    );
    let row = &body(&l).children[0];
    assert_eq!(row.children.len(), 3);
    assert_eq!(bb(&row.children[0]).0..bb(&row.children[0]).2, 0..100);
    // 300 px free: 100 to the `flex: 1`, 200 to the `flex: 2`.
    assert_eq!((bb(&row.children[1]).0, bb(&row.children[1]).2), (100, 100));
    assert_eq!((bb(&row.children[2]).0, bb(&row.children[2]).2), (200, 200));
    // Stretched to the line: all three as tall as one text line.
    assert!(row.children.iter().all(|c| c.border_box().h == LINE * 2));
}

#[test]
fn flex_justify_align_and_auto_margins() {
    let l = run(
        "<html><body style=\"margin: 0\">\
         <div style=\"display: flex; justify-content: space-between; align-items: center; height: 100px\">\
         <div style=\"width: 50px; height: 20px\"></div><div style=\"width: 50px; height: 40px\"></div>\
         <div style=\"width: 50px; height: 20px\"></div></div>\
         <div style=\"display: flex\"><div style=\"width: 30px\">x</div>\
         <div style=\"width: 30px; margin-left: auto\">y</div></div></body></html>",
        300,
    );
    let b = body(&l);
    let row = &b.children[0];
    let xs: Vec<i32> = row.children.iter().map(|c| c.border_box().x).collect();
    assert_eq!(xs, [0, 125, 250]);
    assert_eq!(bb(&row.children[0]).1, 40);
    assert_eq!(bb(&row.children[1]).1, 30);
    let nav = &b.children[1];
    assert_eq!(bb(&nav.children[1]).0, 270);
}

#[test]
fn flex_wrap_and_column_with_gap() {
    let l = run(
        "<html><body style=\"margin: 0\">\
         <div style=\"display: flex; flex-wrap: wrap; gap: 10px\">\
         <div style=\"width: 120px; height: 10px\"></div><div style=\"width: 120px; height: 10px\"></div>\
         <div style=\"width: 120px; height: 10px\"></div></div>\
         <div style=\"display: flex; flex-direction: column; gap: 4px; align-items: flex-start\">\
         <div>uno</div><div>dos</div></div></body></html>",
        300,
    );
    let b = body(&l);
    let wrap = &b.children[0];
    let pos: Vec<(i32, i32)> = wrap.children.iter().map(|c| (bb(c).0, bb(c).1)).collect();
    assert_eq!(pos, [(0, 0), (130, 0), (0, 20)]);
    assert_eq!(wrap.content.h, 30);
    let col = &b.children[1];
    assert_eq!(bb(&col.children[0]).2, text_width("uno", 2));
    assert_eq!(
        bb(&col.children[1]).1 - bb(&col.children[0]).1,
        LINE * 2 + 4
    );
}

#[test]
fn absolute_relative_and_fixed_positioning() {
    let l = run(
        "<html><body style=\"margin: 0\">\
         <div style=\"position: relative; margin-left: 10px; width: 200px; height: 100px\">\
         <p style=\"margin: 0\">texto</p>\
         <div style=\"position: absolute; top: 5px; right: 10px; width: 40px; height: 20px\"></div>\
         <div style=\"position: absolute; left: 0; right: 0; bottom: 0; height: 10px\"></div></div>\
         <div style=\"position: relative; top: 7px; left: 3px\">r</div>\
         <div style=\"position: fixed; bottom: 0; left: 0; width: 50px; height: 10px\"></div>\
         </body></html>",
        300,
    );
    let b = body(&l);
    let cb = &b.children[0];
    // In-flow text plus the two absolute boxes, laid out in the padding box.
    assert_eq!(cb.children.len(), 3);
    assert_eq!(bb(&cb.children[1]), (160, 5, 40, 20));
    assert_eq!(bb(&cb.children[2]), (10, 90, 200, 10));
    assert_eq!(bb(&b.children[1]).0..bb(&b.children[1]).1, 3..107);
    // Fixed: against the 300x100 viewport, attached to the root.
    let root = l.root.as_ref().unwrap();
    assert_eq!(bb(root.children.last().unwrap()), (0, 90, 50, 10));
}

#[test]
fn floats_sit_side_by_side_and_shrink_to_fit() {
    let l = run(
        "<html><body style=\"margin: 0\">\
         <div style=\"float: left; width: 100px; height: 30px\"></div>\
         <div style=\"float: right\">menu</div>\
         <div style=\"float: left; width: 100px; height: 10px\"></div>\
         <p style=\"margin: 0\">abajo</p></body></html>",
        300,
    );
    let b = body(&l);
    assert_eq!(bb(&b.children[0]), (0, 0, 100, 30));
    let menu = bb(&b.children[1]);
    assert_eq!(
        (menu.0, menu.2),
        (300 - text_width("menu", 2), text_width("menu", 2))
    );
    assert_eq!((bb(&b.children[2]).0, bb(&b.children[2]).1), (100, 0));
    // Floats move a block's lines, not the block (CSS 2 9.5).
    assert_eq!(bb(&b.children[3]).1, 0);
    // No room beside the menu: the line drops below the short float.
    let word = b.children[3].lines[0].fragments[0].rect;
    assert_eq!((word.x, word.y), (100, 10));
}

#[test]
fn a_percentage_limit_does_not_widen_a_shrunk_box() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"float: left\">\
         <div style=\"min-width: 50%\">menu</div></div></body></html>",
        300,
    );
    assert_eq!(body(&l).children[0].border_box().w, text_width("menu", 2));
}

#[test]
fn a_flex_row_inside_a_flex_item_can_shrink_to_its_words() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: flex\"><div style=\"flex: 5\">\
         <div style=\"display: flex\"><div style=\"min-width: 45%\">uno dos tres cuatro cinco seis</div>\
         <div style=\"min-width: 45%\">siete ocho nueve diez once doce trece</div></div></div>\
         <div>x</div></div></body></html>",
        300,
    );
    assert!(body(&l).children[0].children[0].border_box().w <= 300);
}

#[test]
fn a_table_clearfix_does_not_widen_a_shrunk_box() {
    let l = run(
        "<html><head><style>div::after { content: \"\"; display: table; clear: both }</style></head>\
         <body style=\"margin: 0\"><div style=\"float: left\">menu</div></body></html>",
        300,
    );
    assert_eq!(body(&l).children[0].border_box().w, text_width("menu", 2));
}

#[test]
fn a_shrunk_box_has_room_for_text_and_the_float_after_it() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"float: left\">uno \
         <div style=\"float: right\">dos</div></div></body></html>",
        300,
    );
    let outer = &body(&l).children[0];
    assert!(outer.border_box().w >= text_width("uno", 2) + text_width("dos", 2));
}

#[test]
fn a_clear_inside_an_inline_block_ignores_floats_outside_it() {
    let l = run(
        "<html><head><style>b { display: block; clear: both }</style></head>\
         <body style=\"margin: 0\"><div style=\"float: right; width: 9px; height: 200px\"></div>\
         <div><span style=\"display: inline-block\"><b>uno</b></span></div></body></html>",
        300,
    );
    assert!(body(&l).children[1].border_box().h < 100);
}

#[test]
fn a_shrunk_box_counts_the_margin_after_a_bordered_span() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"float: left\">\
         <span style=\"border: 1px solid; margin-right: 30px\">uno</span></div></body></html>",
        300,
    );
    assert!(body(&l).children[0].border_box().w >= text_width("uno", 2) + 32);
}

#[test]
fn a_negative_text_indent_moves_the_first_line_off_the_page() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"text-indent: -999px\">uno</div></body></html>",
        300,
    );
    assert!(body(&l).children[0].lines[0].fragments[0].rect.x < -900);
}

#[test]
fn a_text_indent_counts_in_a_shrunk_box() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"float: left; text-indent: 30px\">uno</div></body></html>",
        300,
    );
    assert_eq!(
        body(&l).children[0].border_box().w,
        text_width("uno", 2) + 30
    );
}

#[test]
fn a_relative_inline_moves_without_its_siblings() {
    let l = run(
        "<html><body style=\"margin: 0\"><p style=\"margin: 0\">\
         <span style=\"position: relative; top: 9px\">uno</span> dos</p></body></html>",
        300,
    );
    let line = &body(&l).children[0].lines[0];
    assert_eq!(line.fragments[0].rect.y, line.fragments[1].rect.y + 9);
}

#[test]
fn a_reversed_row_wants_only_the_width_of_its_items() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"float: left\">\
         <div style=\"display: flex; flex-direction: row-reverse\">\
         <div style=\"width: 40px\"></div></div></div></body></html>",
        300,
    );
    assert_eq!(body(&l).children[0].border_box().w, 40);
}

#[test]
fn a_fixed_table_keeps_its_columns_whatever_they_hold() {
    let l = run(
        "<html><body style=\"margin: 0\"><table style=\"table-layout: fixed; width: 200px; \
         border-spacing: 0\"><tr><td style=\"width: 50px; padding: 0\">a</td>\
         <td style=\"padding: 0; white-space: nowrap\">one very long line that never wraps</td>\
         </tr></table></body></html>",
        300,
    );
    let table = &body(&l).children[0];
    assert_eq!(table.border_box().w, 200);
}

#[test]
fn text_of_font_size_zero_takes_no_room() {
    let l = run(
        "<body style=margin:0><p style=font-size:0;margin:0>hidden words</p>\
         <p style=margin:0><span style=font-size:0>hidden</span></p></body>",
        400,
    );
    assert_eq!(body(&l).children[0].content.h, 0);
    assert!(body(&l).children[1].content.h > 0);
}

#[test]
fn a_row_measured_for_its_height_shrinks_its_items() {
    let l = run(
        "<body style=margin:0><div style=display:flex;flex-direction:column;align-items:center>\
         <div style=display:flex><div style=display:flex;flex-wrap:wrap>\
         <i style=display:block;width:60px;height:30px></i>\
         <i style=display:block;width:60px;height:30px></i></div></div></div></body>",
        100,
    );
    assert_eq!(body(&l).children[0].content.h, 60);
}

#[test]
fn a_measured_box_holds_the_floats_of_its_children() {
    let l = run(
        "<body style=margin:0><div style=display:flex;flex-direction:column>\
         <div style=overflow:hidden><div><div style=float:left;width:10px;height:50px></div>\
         </div></div></div></body>",
        100,
    );
    assert_eq!(body(&l).children[0].content.h, 50);
}

#[test]
fn a_line_holding_an_empty_box_has_the_height_of_its_text() {
    let l = run_sans(
        "<body style=margin:0><div><i style=display:inline-block></i></div></body>",
        100,
    );
    assert!(body(&l).children[0].content.h > 0);
}

#[test]
fn a_float_is_measured_once_for_each_trial_width() {
    let l = run(
        "<body style=margin:0><div style=display:flex;flex-direction:column;align-items:flex-start>\
         <div><div><div style=float:left;width:10px;height:5px></div></div></div></div></body>",
        100,
    );
    assert_eq!(body(&l).children[0].children[0].content.w, 10);
}

#[test]
fn a_box_aligned_to_the_middle_straddles_the_baseline() {
    let l = run_sans(
        "<body style=margin:0><div><i style=display:inline-block;width:10px;height:40px;\
         vertical-align:middle></i></div></body>",
        100,
    );
    assert_eq!(body(&l).children[0].content.h, 40);
}

#[test]
fn absolute_before_and_after_both_get_a_box() {
    let html = "<style>.b{position:relative}\
        .b:before,.b:after{content:'';position:absolute;inset:0}</style><div class=b>x</div>";
    assert_eq!(body(&run(html, 100)).children[0].children.len(), 2);
}

#[test]
fn an_icon_font_name_is_not_shown_as_words() {
    let width = |family| {
        let html = format!("<span style=\"font-family:'{family}'\">arrow_drop_down</span>");
        body(&run_sans(&html, 400)).lines[0].fragments[0].rect.w
    };
    assert!(width("Material Icons") < width("serif"));
}

#[test]
fn a_space_has_the_width_of_its_own_font() {
    // The space before the code is the text's, so where the code starts does
    // not depend on the code's font.
    let start = |family| {
        let html = format!("<p>aaa <span style=\"font-family:{family}\">go</span></p>");
        let page = run_sans(&html, 400);
        body(&page).children[0].lines[0].fragments[1].rect.x
    };
    assert_eq!(start("monospace"), start("serif"));
}

#[test]
fn an_absolute_inline_box_without_offsets_stays_in_its_place() {
    let html = "<style>p{position:relative}b{position:absolute}a:after{content:'';position:absolute;width:5px;\
        height:5px}</style><p style=margin:0>aaaa <b>x</b></p><p style=margin:0><a>aaaa</a></p>";
    let page = run_sans(html, 400);
    let at = |p: usize| body(&page).children[p].children[0].border_box().x;
    assert!(at(0) > body(&page).children[0].content.x + 20);
    assert!(at(1) > body(&page).children[1].content.x + 20);
}

fn body(l: &Layout) -> &LayoutBox {
    &l.root.as_ref().unwrap().children[0]
}

#[test]
fn grid_columns_share_free_space_and_rows_stack() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: grid; width: 310px; \
         grid-template-columns: 1fr 2fr; gap: 10px\">\
         <div style=\"height: 10px\"></div><div style=\"height: 20px\"></div>\
         <div style=\"height: 30px\"></div></div></body></html>",
        400,
    );
    let grid = &body(&l).children[0];
    assert_eq!(grid.content.w, 310);
    assert_eq!(grid.children.len(), 3);
    // 310 - 10 gap = 300: 100 for the `1fr`, 200 for the `2fr`.
    assert_eq!(grid.children[0].border_box().w, 100);
    assert_eq!(grid.children[1].border_box().w, 200);
    assert_eq!(grid.children[2].border_box().w, 100);
    // First row is 20 tall, then the 10 px row gap.
    assert_eq!(
        grid.children[1].border_box().y,
        grid.children[0].border_box().y
    );
    assert_eq!(
        grid.children[2].border_box().y,
        grid.children[0].border_box().y + 30
    );
    assert_eq!(grid.content.h, 60);
}

#[test]
fn font_metrics() {
    assert_eq!(font_scale(16), 2);
    assert_eq!(font_scale(32), 4);
    assert_eq!(font_scale(11), 1);
    assert_eq!(font_scale(1), 1);
    assert_eq!(text_width("abc", 2), 36);
}

#[test]
fn block_box_model_and_auto_margins() {
    let l = run(
        "<html><body><div style=\"width: 100px; margin: 10px auto; padding: 5px; border: 2px solid red\">x</div></body></html>",
        400,
    );
    let b = body(&l);
    // The div's margin goes through the body's smaller one (CSS 2 8.3.1).
    assert_eq!(
        b.content,
        Rect {
            x: 8,
            y: 10,
            w: 384,
            h: 34
        }
    );
    let div = &b.children[0];
    assert_eq!(div.content.w, 100);
    // (384 - 100 - 14) / 2 = 135 on each side.
    assert_eq!(div.margin.left, 135);
    assert_eq!(
        div.border_box(),
        Rect {
            x: 143,
            y: 10,
            w: 114,
            h: 34
        }
    );
    assert_eq!(
        div.lines[0].fragments[0].rect,
        Rect {
            x: 150,
            y: 17,
            w: 12,
            h: 20
        }
    );
}

#[test]
fn sibling_margins_collapse() {
    let l = run(
        "<html><body style=\"margin: 0\"><p>a</p><p>b</p></body></html>",
        200,
    );
    let b = body(&l);
    assert_eq!(b.children[0].border_box().y, 16);
    // 16 + 20 (line) + max(16, 16) = 52.
    assert_eq!(b.children[1].border_box().y, 52);
    // The first and last margins go through the body (CSS 2 8.3.1).
    assert_eq!((b.content.y, b.content.h), (16, 56));
}

#[test]
fn inline_text_wraps_and_merges_styles() {
    let l = run(
        "<html><body style=\"margin: 0\"><div>aa bb <b>cc</b> dd   ee</div></body></html>",
        100,
    );
    let div = &body(&l).children[0];
    let lines: Vec<Vec<&str>> = div
        .lines
        .iter()
        .map(|line| line.fragments.iter().map(|f| f.text.as_str()).collect())
        .collect();
    // 100px = 8 characters at scale 2: "aa bb cc" fits exactly (96px).
    assert_eq!(lines, [alloc::vec!["aa bb", "cc"], alloc::vec!["dd ee"]]);
    assert!(div.lines[0].fragments[1].style.bold);
    assert_eq!(div.lines[0].fragments[1].rect.x, 72);
    assert_eq!(div.lines[1].rect.y, 20);
}

#[test]
fn mixed_content_gets_anonymous_blocks_and_breaks() {
    let l = run(
        "<html><body style=\"margin: 0\">top<div>mid</div>a<br>b<span style=\"display: none\">x</span></body></html>",
        300,
    );
    let b = body(&l);
    assert_eq!(b.children.len(), 3);
    assert!(b.children[0].node.is_none());
    assert_eq!(b.children[2].lines.len(), 2);
    assert_eq!(b.children[2].lines[1].fragments[0].text, "b");
}

#[test]
fn text_align_and_baselines() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"text-align: center\">ab<span style=\"font-size: 32px\">C</span></div><div style=\"text-align: right\">r</div></body></html>",
        200,
    );
    let b = body(&l);
    let line = &b.children[0].lines[0];
    assert_eq!(line.rect.h, 40);
    let (small, big) = (&line.fragments[0], &line.fragments[1]);
    assert_eq!(small.rect.y + BASELINE * 2, big.rect.y + BASELINE * 4);
    // used width 24 + 24 = 48 → shift (200 - 48) / 2 = 76.
    assert_eq!(small.rect.x, 76);
    assert_eq!(b.children[1].lines[0].fragments[0].rect.x, 188);
}

#[test]
fn pre_preserves_spaces_and_newlines() {
    let l = run(
        "<html><body style=\"margin: 0\"><pre>a  b\nc</pre></body></html>",
        50,
    );
    let pre = &body(&l).children[0];
    assert_eq!(pre.lines.len(), 2);
    assert_eq!(pre.lines[0].fragments[0].text, "a  b");
}

#[test]
fn list_markers() {
    let l = run(
        "<html><body><ol><li>a</li><li>b</li></ol><ul><li>c</li></ul></body></html>",
        300,
    );
    let b = body(&l);
    match &b.children[0].children[1].marker {
        Some(Marker::Text(f)) => assert_eq!(f.text, "2."),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        b.children[1].children[0].marker,
        Some(Marker::Bullet { .. })
    ));
}

#[test]
fn list_markers_count_as_told() {
    let l = run(
        "<html><body><ol type=I start=3><li>a</li><li value=9>b</li></ol>\
         <ol reversed><li>a</li><li>b</li></ol>\
         <ul style='list-style: lower-alpha' start=26><li>a</li><li>b</li></ul></body></html>",
        300,
    );
    let found: Vec<String> = (body(&l).children.iter())
        .flat_map(|list| &list.children)
        .map(|item| match &item.marker {
            Some(Marker::Text(f)) => f.text.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(found, ["III.", "IX.", "2.", "1.", "a.", "b."]);
}

#[test]
fn positioned_boxes_do_not_widen_their_parent() {
    let l = run(
        "<html><body><div style='display: flex'><div style='position: relative'>a\
         <div style='position: absolute; width: 200px'>menu</div></div></div></body></html>",
        300,
    );
    assert!(body(&l).children[0].children[0].border_box().w < 100);
}

#[test]
fn display_none_root_and_dump() {
    let l = run("<html style=\"display: none\"></html>", 10);
    assert!(l.root.is_none());
    assert_eq!(l.dump(), "layout viewport=10x100 document-height=100\n");
}

fn run_sans(html: &str, width: i32) -> Layout {
    let doc = iron_html_like(html);
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet(&collect_author_css(&doc));
    let styles = cascade(&doc, &ua, &[author]);
    layout_with(&doc, &styles, width, 100, &no_images, Face::Sans)
}

#[test]
fn sans_face_is_proportional_and_uses_the_real_size() {
    let l = run_sans(
        "<html><body><p>iiii</p><p>mmmm</p><p style=\"font-size: 13px\">x</p><p>x</p></body></html>",
        400,
    );
    let b = body(&l);
    let first = |i: usize| &b.children[i].lines[0];
    let (narrow, wide) = (first(0).fragments[0].rect.w, first(1).fragments[0].rect.w);
    assert!(narrow * 2 < wide, "{narrow} vs {wide}");
    assert_eq!(first(0).fragments[0].style.face, Face::Sans);
    // 13px and 16px text no longer share the same integer scale.
    assert!(first(2).rect.h < first(3).rect.h);
    assert_eq!(first(3).rect.h, 19);
    // The monospace layout is unchanged.
    let mono = run("<html><body><p>iiii</p><p>mmmm</p></body></html>", 400);
    let m = body(&mono);
    assert_eq!(
        m.children[0].lines[0].fragments[0].rect.w,
        m.children[1].lines[0].fragments[0].rect.w
    );
}

#[test]
fn css_line_height_tallens_the_line_box() {
    let l = run_sans(
        "<html><body><p style=\"font-size: 16px\">hola</p>\
         <p style=\"font-size: 16px; line-height: 40px\">hola</p></body></html>",
        400,
    );
    let b = body(&l);
    let natural = b.children[0].lines[0].rect.h;
    let tall = b.children[1].lines[0].rect.h;
    assert_eq!(tall, 40);
    assert_eq!(natural, 19);
}

#[test]
fn text_mode_lines_are_whole_rows() {
    let html = "<html><body><p style=\"font-size: 16px; line-height: 24px\">hola</p>\
                <p style=\"font-size: 16px; line-height: 40px\">hola</p></body></html>";
    let l = run(html, 400);
    let heights = body(&l).children.iter().map(|p| p.lines[0].rect.h);
    assert!(heights.eq([20, 40]));
}

#[test]
fn inline_blocks_sit_in_the_line_with_their_margins() {
    let html = "<html><body><p><span style=\"display: inline-block; margin: 0 12px; \
                padding: 4px; background: #eee\">uno</span><span style=\"display: \
                inline-block; margin: 0 12px\">dos</span></p></body></html>";
    let l = run_sans(html, 400);
    let p = &body(&l).children[0];
    // Two placeholders in one line, the boxes are children of the block.
    assert_eq!(p.lines.len(), 1);
    let f = &p.lines[0].fragments;
    assert_eq!(f.len(), 2);
    assert!(
        f.iter()
            .all(|f| f.inline_box.is_some() && f.text.is_empty())
    );
    assert_eq!(p.children.len(), 2);
    let (first, second) = (&p.children[0], &p.children[1]);
    assert_eq!(first.border_box().x, p.content.x + 12);
    // Shrink-to-fit: as wide as the text plus padding.
    let word = iron_font::text_width("uno", 16, false);
    assert_eq!(first.border_box().w, word + 8);
    // The second starts after the first's right margin, a space and its own left margin.
    let space = iron_font::text_width(" ", 16, false);
    assert!(second.border_box().x >= first.border_box().x + first.border_box().w + 24);
    assert!(second.border_box().x <= first.border_box().x + first.border_box().w + 24 + space);
    // The monospace grid keeps them as inline text.
    let mono = run(html, 400);
    let p = &body(&mono).children[0];
    assert!(p.children.is_empty());
    // Its padding is a blank run before the word.
    let word = p.lines[0].fragments.iter().find(|f| !f.text.is_empty());
    assert_eq!(word.map(|f| f.text.as_str()), Some("uno"));
}

#[test]
fn grid_explicit_column_and_auto_placement_share_the_row() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: grid; width: 210px; \
         grid-template-columns: 100px 100px; gap: 10px\">\
         <div style=\"height: 10px; grid-column: 2\"></div>\
         <div style=\"height: 10px\"></div></div></body></html>",
        400,
    );
    let grid = &body(&l).children[0];
    assert_eq!(grid.children.len(), 2);
    // The explicit item sits in the second track; the automatic one goes to
    // the next row: sparse placement does not go back (CSS Grid 8.5).
    assert_eq!(grid.children[0].border_box().x, grid.content.x + 110);
    assert_eq!(grid.children[1].border_box().x, grid.content.x);
    assert_eq!(
        grid.children[1].border_box().y,
        grid.children[0].border_box().y + 20
    );
    assert_eq!(grid.content.h, 30);
}

#[test]
fn grid_column_span_covers_tracks_and_gap() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: grid; width: 210px; \
         grid-template-columns: 100px 100px; gap: 10px\">\
         <div style=\"height: 10px; grid-column: span 2\"></div>\
         </div></body></html>",
        400,
    );
    let grid = &body(&l).children[0];
    assert_eq!(grid.children.len(), 1);
    assert_eq!(grid.children[0].border_box().w, 210);
    assert_eq!(grid.content.h, 10);
}

#[test]
fn grid_template_rows_sets_the_row_height() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: grid; width: 200px; \
         grid-template-columns: 200px; grid-template-rows: 60px\">\
         <div style=\"height: 10px\"></div><div style=\"height: 10px\"></div>\
         </div></body></html>",
        400,
    );
    let grid = &body(&l).children[0];
    assert_eq!(grid.children.len(), 2);
    // The 60 px track keeps its height even though the item is 10 px tall,
    // and the second row starts right below it.
    assert_eq!(
        grid.children[1].border_box().y,
        grid.children[0].border_box().y + 60
    );
    assert_eq!(grid.content.h, 70);
}

#[test]
fn grid_row_placement_skips_empty_rows() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: grid; width: 100px; \
         grid-template-columns: 100px; grid-template-rows: 30px 30px\">\
         <div style=\"height: 10px; grid-row: 2\"></div>\
         </div></body></html>",
        400,
    );
    let grid = &body(&l).children[0];
    assert_eq!(grid.children.len(), 1);
    assert_eq!(
        grid.children[0].border_box().y,
        grid.content.y + 30,
        "the explicit row leaves the first track empty"
    );
    assert_eq!(grid.content.h, 60);
}

#[test]
fn grid_definite_cells_are_reserved_before_automatic_items() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: grid; width: 210px; \
         grid-template-columns: 100px 100px; gap: 10px\">\
         <div style=\"height: 10px\"></div>\
         <div style=\"height: 10px; grid-column: 1; grid-row: 1\"></div>\
         </div></body></html>",
        400,
    );
    let grid = &body(&l).children[0];
    assert_eq!(grid.children.len(), 2);
    assert_eq!(grid.children[1].border_box().x, grid.content.x);
    assert_eq!(grid.children[0].border_box().x, grid.content.x + 110);
}

#[test]
fn grid_auto_flow_column_fills_one_column_before_the_next() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: grid; width: 210px; \
         grid-template-columns: 100px 100px; gap: 10px; grid-auto-flow: column\">\
         <div style=\"height: 10px\"></div><div style=\"height: 10px\"></div>\
         <div style=\"height: 10px\"></div></div></body></html>",
        400,
    );
    let grid = &body(&l).children[0];
    assert_eq!(grid.children.len(), 3);
    // No row tracks: one row, so each item takes the next column, and the
    // third gets one of its own (CSS Grid 8.5).
    assert_eq!(grid.children[0].border_box().x, grid.content.x);
    assert_eq!(grid.children[1].border_box().x, grid.content.x + 110);
    assert_eq!(
        grid.children[1].border_box().y,
        grid.children[0].border_box().y
    );
    assert_eq!(grid.children[2].border_box().x, grid.content.x + 220);
    assert_eq!(
        grid.children[2].border_box().y,
        grid.children[0].border_box().y
    );
}

#[test]
fn grid_auto_flow_column_fills_rows_before_the_next_column() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: grid; width: 210px; \
         grid-template-columns: 100px 100px; grid-template-rows: 30px 30px; \
         gap: 10px; grid-auto-flow: column\">\
         <div style=\"height: 10px\"></div><div style=\"height: 10px\"></div>\
         <div style=\"height: 10px\"></div></div></body></html>",
        400,
    );
    let grid = &body(&l).children[0];
    assert!(
        grid.style.grid_flow_column,
        "grid-auto-flow: column is parsed"
    );
    assert_eq!(grid.children.len(), 3);
    assert_eq!(grid.children[0].border_box().x, grid.content.x);
    assert_eq!(grid.children[1].border_box().x, grid.content.x);
    assert_eq!(
        grid.children[1].border_box().y,
        grid.children[0].border_box().y + 40
    );
    assert_eq!(grid.children[2].border_box().x, grid.content.x + 110);
    assert_eq!(
        grid.children[2].border_box().y,
        grid.children[0].border_box().y
    );
}

#[test]
fn named_areas_place_and_span_items() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: grid; width: 310px; \
         grid-template-columns: 100px 200px; gap: 10px; \
         grid-template-areas: 'head head' 'side main'\">\
         <div style=\"height: 10px; grid-area: main\"></div>\
         <div style=\"height: 10px; grid-area: head\"></div>\
         <div style=\"height: 10px\"></div></div></body></html>",
        400,
    );
    let grid = &body(&l).children[0];
    assert_eq!(grid.children.len(), 3);
    // `main` is the second cell of the second row, `head` spans both
    // columns, and the automatic item takes the free cell next to `main`.
    assert_eq!(grid.children[0].border_box().x, grid.content.x + 110);
    assert_eq!(grid.children[0].border_box().y, grid.content.y + 20);
    assert_eq!(grid.children[1].border_box().x, grid.content.x);
    assert_eq!(grid.children[1].border_box().w, 310);
    assert_eq!(grid.children[1].border_box().y, grid.content.y);
    assert_eq!(grid.children[2].border_box().x, grid.content.x);
    assert_eq!(grid.children[2].border_box().y, grid.content.y + 20);
    assert_eq!(grid.content.h, 30);
}

#[test]
fn grid_area_shorthand_places_row_and_column() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"display: grid; width: 210px; \
         grid-template-columns: 100px 100px; gap: 10px\">\
         <div style=\"height: 10px; grid-area: 1 / 2 / 2 / 3\"></div>\
         <div style=\"height: 10px\"></div></div></body></html>",
        400,
    );
    let grid = &body(&l).children[0];
    assert_eq!(grid.children.len(), 2);
    assert_eq!(grid.children[0].border_box().x, grid.content.x + 110);
    assert_eq!(grid.children[1].border_box().x, grid.content.x);
    assert_eq!(
        grid.children[1].border_box().y,
        grid.children[0].border_box().y
    );
}

#[test]
fn z_index_orders_positioned_boxes_around_the_flow() {
    let l = run(
        "<html><body style=\"margin: 0\"><div style=\"position: relative; width: 100px; height: 100px\">\
         <div style=\"height: 10px\"></div>\
         <div style=\"position: absolute; z-index: 2; width: 5px; height: 5px\"></div>\
         <div style=\"position: absolute; z-index: -1; width: 5px; height: 5px\"></div>\
         <div style=\"position: absolute; z-index: 1; width: 5px; height: 5px\"></div>\
         <div style=\"position: absolute; width: 5px; height: 5px\"></div>\
         </div></body></html>",
        400,
    );
    let parent = &body(&l).children[0];
    let order: Vec<Option<i32>> = parent
        .paint_order()
        .iter()
        .map(|c| c.style.z_index)
        .collect();
    // The negative box paints behind the flow; the automatic one and the
    // positive values follow it in ascending order.
    assert_eq!(order, [Some(-1), None, None, Some(1), Some(2)]);
}

#[test]
fn rowspan_cells_cover_their_rows_and_share_the_height() {
    let l = run(
        "<html><body><table><tr><td rowspan=\"2\" style=\"height: 40px\">a</td></tr>\
         <tr><td style=\"height: 10px\">b</td></tr></table></body></html>",
        800,
    );
    let t = table_of(&l);
    assert_eq!(t.children.len(), 2);
    let span = &t.children[0].children[0];
    let rows = t.children[0].content.h + t.children[1].content.h;
    // The two rows plus their spacing are exactly as tall as the cell.
    assert_eq!(span.border_box().h, rows + 2);
    assert_eq!(
        t.children[1].children[0].border_box().y,
        t.children[1].content.y
    );
}

#[test]
fn rowspan_keeps_later_cells_in_their_columns() {
    let l = run(
        "<html><body><table><tr><td rowspan=\"2\">a</td><td>b</td></tr>\
         <tr><td>c</td></tr></table></body></html>",
        800,
    );
    let t = table_of(&l);
    let first = &t.children[0];
    let second = &t.children[1];
    assert_eq!(second.children.len(), 1);
    assert_eq!(
        second.children[0].border_box().x,
        first.children[1].border_box().x,
        "the second row continues after the spanned cell"
    );
}

#[test]
fn generated_content_and_translate_reach_layout() {
    let doc = iron_html_like("<div class=\"a\">mid</div><div class=\"b\">side</div>");
    let sheet = parse_stylesheet(
        "div { display: block; width: 100px } .a::before { content: 'pre ' } \
         .b { transform: translateX(-100%) }",
    );
    let styles = cascade(&doc, &sheet, &[]);
    let dump = layout(&doc, &styles, 800, 600).dump();
    assert!(dump.contains("pre"), "{dump}");
    assert!(dump.contains("-100"), "{dump}");
}

#[test]
fn generated_boxes_have_size_without_content() {
    let doc = iron_html_like("<div class=\"a\">x</div>");
    let sheet = parse_stylesheet(
        "div { display: block } .a::after { content: ''; display: block; height: 37px }",
    );
    let styles = cascade(&doc, &sheet, &[]);
    let dump = layout(&doc, &styles, 800, 600).dump();
    assert!(dump.contains("37"), "{dump}");
}

#[test]
fn transform_moves_and_scales_positioned_boxes() {
    let doc = iron_html_like("<div class=\"a\">x</div>");
    let sheet = parse_stylesheet(
        ".a { position: absolute; left: 0; top: 0; width: 100px; height: 40px; \
         transform: translateX(-100%) scale(0.5) }",
    );
    let styles = cascade(&doc, &sheet, &[]);
    let dump = layout(&doc, &styles, 800, 600).dump();
    assert!(dump.contains("-75") && dump.contains("50"), "{dump}");
}

#[test]
fn max_width_order_and_flex_limits() {
    let doc =
        iron_html_like("<div class=\"f\"><div class=\"a\">a</div><div class=\"b\">b</div></div>");
    let sheet = parse_stylesheet(
        "div { display: block } .f { display: flex; max-width: 300px } \
         .a { flex: 1; max-width: 73px; order: 2 } .b { flex: 1 }",
    );
    let styles = cascade(&doc, &sheet, &[]);
    let dump = layout(&doc, &styles, 800, 600).dump();
    assert!(dump.contains("300") && dump.contains("73"), "{dump}");
    assert!(dump.find(".b>") < dump.find(".a>"), "{dump}");
}

#[test]
fn border_box_sizes_include_padding_and_border() {
    let doc = iron_html_like("<div class=\"a\">x</div>");
    let sheet = parse_stylesheet(
        "div { display: block; box-sizing: border-box; width: 200px; padding: 13px; \
         border: 2px solid red; height: 70px }",
    );
    let styles = cascade(&doc, &sheet, &[]);
    let dump = layout(&doc, &styles, 800, 600).dump();
    assert!(dump.contains("200") && !dump.contains("230"), "{dump}");
}

#[test]
fn sticky_and_fixed_follow_the_scroll() {
    let doc =
        iron_html_like("<div class=\"p\"><div class=\"s\">s</div><div class=\"t\">t</div></div>");
    let sheet = parse_stylesheet(
        "div { display: block } .t { height: 500px } .s { position: sticky; top: 0 }",
    );
    let styles = cascade(&doc, &sheet, &[]);
    let page = layout(&doc, &styles, 800, 100);
    assert!(page.follows_scroll());
    let top = |l: &Layout| l.box_areas().iter().map(|a| a.1.y).max();
    assert!(top(&page.scrolled(200)) >= Some(200));
}

#[test]
fn flex_shares_again_after_clamping() {
    let doc =
        iron_html_like("<div class=\"f\"><div class=\"a\">a</div><div class=\"b\">b</div></div>");
    let sheet = parse_stylesheet(
        "div { display: block } .f { display: flex; width: 400px; height: 90% } \
         .a { flex: 1 1 0; max-width: 53px } .b { flex: 1 1 0 }",
    );
    let styles = cascade(&doc, &sheet, &[]);
    let dump = layout(&doc, &styles, 800, 600).dump();
    assert!(dump.contains("347"), "{dump}");
}

#[test]
fn inline_block_pseudo_has_a_box() {
    let doc = iron_html_like("<div class=\"a\">x</div>");
    let sheet = parse_stylesheet(
        "div { display: block } \
         .a::before { content: ''; display: inline-block; width: 43px; height: 29px }",
    );
    let styles = cascade(&doc, &sheet, &[]);
    let dump = layout_with(&doc, &styles, 800, 600, &no_images, Face::Sans).dump();
    assert!(dump.contains("43") && dump.contains("29"), "{dump}");
}

#[test]
fn overflowing_text_ends_in_an_ellipsis() {
    let doc = iron_html_like("<div>abcdefghijklmnopqrstuvwxyz</div>");
    let sheet = parse_stylesheet(
        "div { display: block; width: 80px; overflow: hidden; white-space: nowrap; \
         text-overflow: ellipsis }",
    );
    let styles = cascade(&doc, &sheet, &[]);
    let dump = layout(&doc, &styles, 800, 600).dump();
    assert!(dump.contains("...") && !dump.contains("xyz"), "{dump}");
}

#[test]
fn deeply_nested_tables_and_lists_finish() {
    let mut html = String::new();
    for _ in 0..16 {
        html.push_str("<table><tr><td>");
    }
    html.push_str("<ol><li>a</li><li>b</li></ol>");
    for _ in 0..16 {
        html.push_str("</td></tr></table>");
    }
    let doc = iron_html_like(&html);
    let styles = cascade(&doc, &parse_stylesheet(USER_AGENT_CSS), &[]);
    let _ = layout(&doc, &styles, 800, 600);
}

#[test]
fn thirty_nested_flex_boxes_finish() {
    for direction in ["column", "row"] {
        let mut html = String::new();
        for _ in 0..30 {
            html.push_str("<div class=\"f\">");
        }
        html.push('a');
        html.push_str(&"</div>".repeat(30));
        let doc = iron_html_like(&html);
        let css = format!(".f {{ display: flex; flex-direction: {direction} }}");
        let sheets = [parse_stylesheet(&css)];
        let styles = cascade(&doc, &parse_stylesheet(USER_AGENT_CSS), &sheets);
        let _ = layout(&doc, &styles, 800, 600);
    }
}

fn laid(html: &str, css: &str) -> Layout {
    let doc = iron_html_like(html);
    let sheets = [parse_stylesheet(css)];
    let styles = cascade(&doc, &parse_stylesheet(USER_AGENT_CSS), &sheets);
    layout(&doc, &styles, 200, 600)
}

#[test]
fn inline_margins_separate_words() {
    let css = "span { margin-left: 24px }";
    let plain = laid("<div><span>a</span><span>b</span></div>", "").dump();
    let spaced = laid("<div><span>a</span><span>b</span></div>", css).dump();
    assert_ne!(plain, spaced);
}

#[test]
fn text_wraps_beside_a_float_and_clear_goes_below() {
    let css = ".f { float: left; width: 80px; height: 80px } .c { clear: both }";
    let page = laid(
        "<div><div class=\"f\"></div><p>beside</p><p class=\"c\">below</p></div>",
        css,
    );
    assert!(page.height >= 80);
}

/// The widths and left edges of the boxes of `class`, in tree order.
fn areas(html: &str, css: &str, class: &str) -> Vec<Rect> {
    fn walk(b: &LayoutBox, class: &str, out: &mut Vec<Rect>) {
        if b.label.trim_end_matches('>').ends_with(class) {
            out.push(b.content);
        }
        b.children.iter().for_each(|c| walk(c, class, out));
    }
    let doc = iron_html_like(html);
    let styles = cascade(&doc, &parse_stylesheet(css), &[]);
    let page = layout(&doc, &styles, 800, 600);
    let mut out = Vec::new();
    walk(page.root.as_ref().unwrap(), class, &mut out);
    out
}

#[test]
fn percent_width_counts_as_auto_while_shrinking_to_fit() {
    let html = "<div class=\"f\"><div class=\"c\">abcdefgh</div></div>";
    let css = "div { display: block } .f { float: left } .c { width: 50% }";
    let outer = areas(html, css, ".f")[0];
    let inner = areas(html, css, ".c")[0];
    assert!(outer.w > 0 && outer.w < 800);
    assert!((outer.w - 2 * inner.w).abs() <= 1, "{outer:?} {inner:?}");
}

#[test]
fn blank_text_between_flex_and_grid_items_is_no_item() {
    let html = "<div class=\"f\"> <div class=\"a\">a</div> <div class=\"b\">b</div> </div>";
    for display in ["flex", "grid; grid-template-columns: 50px 50px"] {
        let css = alloc::format!(
            "div {{ display: block }} .f {{ display: {display} }} .a, .b {{ width: 50px }}"
        );
        assert_eq!(areas(html, &css, ".a")[0].x, 0, "{display}");
        assert_eq!(areas(html, &css, ".b")[0].x, 50, "{display}");
    }
}

#[test]
fn spare_table_width_goes_to_columns_without_a_length() {
    let html = "<div class=\"t\"><div class=\"r\"><div class=\"a\">a</div>\
                <div class=\"b\">b</div></div></div>";
    let css = ".t { display: table; width: 400px; border-spacing: 0 } .r { display: table-row } \
               .a, .b { display: table-cell } .a { width: 100px }";
    assert_eq!(areas(html, css, ".a")[0].w, 100);
    assert_eq!(areas(html, css, ".b")[0].w, 300);
}

#[test]
fn line_height_is_split_above_and_below_the_text() {
    let html = "<div class=\"a\">x</div>";
    let half = |height: i32| {
        let doc = iron_html_like(html);
        let css = alloc::format!("div {{ display: block; line-height: {height}px }}");
        let styles = cascade(&doc, &parse_stylesheet(&css), &[]);
        let page = layout(&doc, &styles, 800, 600);
        let mut b = page.root.as_ref().unwrap();
        while let Some(child) = b.children.first() {
            b = child;
        }
        b.lines[0].fragments[0].style.half_leading()
    };
    assert_eq!(half(60) - half(40), 10);
}

const FLOATS: &str = "div { display: block } .l { float: left; width: 100px; height: 50px } \
     .r { float: right; width: 100px; height: 50px } .c { clear: right } \
     .n { height: 10px } .o { overflow: hidden; height: 10px } .w { width: 300px }";

#[test]
fn a_later_float_goes_beside_an_earlier_one_at_its_height() {
    let html = "<div class=\"w\"><div class=\"l\">a</div><div class=\"n\">x</div>\
                <div class=\"r\">b</div></div>";
    let r = areas(html, FLOATS, ".r")[0];
    assert_eq!((r.x, r.y), (200, 10));
}

#[test]
fn clear_stacks_floats_and_own_contexts_sit_beside_them() {
    let html = "<div class=\"w\"><div class=\"r\">a</div><div class=\"r c\">b</div>\
                <div class=\"o\">x</div></div>";
    assert_eq!(areas(html, FLOATS, ".c")[0].y, 50);
    let o = areas(html, FLOATS, ".o")[0];
    assert_eq!((o.x, o.y, o.w), (0, 0, 200));
}

#[test]
fn a_nested_float_goes_beside_an_outer_one() {
    let html = "<div class=\"w\"><div class=\"l\">a</div><div class=\"n\">\
                <div class=\"l\">b</div></div></div>";
    let floats = areas(html, FLOATS, ".l");
    assert_eq!((floats[1].x, floats[1].y), (100, 0));
}

#[test]
fn the_edges_of_an_inline_box_are_not_underlined() {
    fn walk(b: &LayoutBox) {
        for f in b.lines.iter().flat_map(|l| &l.fragments) {
            assert!(!f.text.is_empty() || !f.style.underline, "{f:?}");
        }
        b.children.iter().for_each(walk);
    }
    let doc = iron_html_like("<div><a href=\"x\"><div>t</div> </a></div>");
    let sheet =
        parse_stylesheet("div { display: block } a { padding: 0 6px; text-decoration: underline }");
    let styles = cascade(&doc, &sheet, &[]);
    walk(layout(&doc, &styles, 800, 600).root.as_ref().unwrap());
}

/// Every text fragment of a layout, in tree order, with its place.
fn pieces(html: &str, width: i32) -> Vec<(i32, i32, String)> {
    fn walk(b: &LayoutBox, out: &mut Vec<(i32, i32, String)>) {
        for f in b.lines.iter().flat_map(|l| &l.fragments) {
            out.push((f.rect.x, f.rect.y, f.text.clone()));
        }
        b.children.iter().for_each(|c| walk(c, out));
    }
    let mut out = Vec::new();
    walk(run(html, width).root.as_ref().unwrap(), &mut out);
    out
}

#[test]
fn overflow_wrap_cuts_a_word_wider_than_the_line() {
    let long = "abcdefghijklmnopqrstuvwxyz";
    let css = "<style>div { overflow-wrap: break-word }</style>";
    let cut = pieces(&format!("{css}<div>{long}</div>"), 80);
    assert!(cut.len() > 1, "{cut:?}");
    assert_eq!(cut.iter().map(|p| p.2.as_str()).collect::<String>(), long);
    assert_eq!(pieces(&format!("<div>{long}</div>"), 80).len(), 1);
}

#[test]
fn line_clamp_keeps_the_first_lines() {
    let html = "<style>div { -webkit-line-clamp: 2 }</style>\
                <div>one two three four five six seven eight nine</div>";
    let lines = pieces(html, 80);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[1].2.ends_with("..."), "{lines:?}");
}

#[test]
fn a_flex_row_lines_up_first_baselines() {
    let html = "<style>.r { display: flex; align-items: baseline } .b { font-size: 48px }</style>\
                <div class=\"r\"><span class=\"b\">A</span><span>a</span></div>";
    let text = pieces(html, 400);
    assert!(text[1].1 > text[0].1, "{text:?}");
}

#[test]
fn columns_put_lines_side_by_side() {
    let html = "<style>div { column-count: 2; column-gap: 20px }</style>\
                <div>one two three four five six seven eight nine ten</div>";
    let lines = pieces(html, 200);
    let right: Vec<_> = lines.iter().filter(|p| p.0 >= 110).collect();
    assert!(!right.is_empty(), "{lines:?}");
    assert_eq!(right[0].1, lines[0].1, "{lines:?}");
}

#[test]
fn a_closed_details_shows_only_its_summary() {
    let closed = pieces("<details>x<summary>s</summary><div>y</div></details>", 200);
    // The marker and the summary.
    assert_eq!(closed.len(), 2, "{closed:?}");
    assert!(
        closed[0].2 == "\u{25b8}" && closed[1].2 == "s",
        "{closed:?}"
    );
    let open = pieces(
        "<details open><summary>s</summary><div>y</div></details>",
        200,
    );
    assert_eq!(open.len(), 3, "{open:?}");
    assert_eq!(open[0].2, "\u{25be}");
}

#[test]
fn text_decoration_details_and_shadow_reach_the_text() {
    let html = "<style>div { text-decoration: underline wavy red 3px; \
                text-shadow: 1px 2px 4px blue, 0 0 red }</style><div>a</div>";
    let layout = run(html, 200);
    fn first(b: &LayoutBox) -> Option<TextExtras> {
        let own = b.lines.iter().flat_map(|l| &l.fragments).next();
        own.map(|f| f.style.extras.clone())
            .or_else(|| b.children.iter().find_map(first))
    }
    let extras = first(layout.root.as_ref().unwrap()).unwrap();
    assert_eq!(extras.line_style, LineStyle::Wavy);
    assert_eq!(extras.thickness, 3);
    assert!(extras.line_color.is_some());
    let shadows = extras.shadows.unwrap();
    assert_eq!(shadows.len(), 2);
    assert_eq!((shadows[0].x, shadows[0].y, shadows[0].blur), (1, 2, 4));
}

#[test]
fn balanced_text_evens_out_its_lines() {
    let text = "<div>aaaa bbbb cccc dddd eeee</div>";
    let second = |css: &str| {
        pieces(&format!("<style>{css}</style>{text}"), 260)[1]
            .2
            .clone()
    };
    assert_eq!(second(""), "eeee");
    assert_eq!(second("div { text-wrap: balance }"), "dddd eeee");
}

#[test]
fn word_break_normal_does_not_undo_overflow_wrap() {
    let long = "abcdefghijklmnopqrstuvwxyz";
    for css in [
        "overflow-wrap: break-word; word-break: normal",
        "word-break: normal; overflow-wrap: break-word",
    ] {
        let html = format!("<style>div {{ {css} }}</style><div>{long}</div>");
        assert!(pieces(&html, 80).len() > 1, "{css}");
    }
}

#[test]
fn a_gradient_takes_stops_in_pixels() {
    let html = "<style>div { background: repeating-linear-gradient(45deg, \
                black 0 0.3125em, white 0.3125em calc(0% + 10px)) }</style><div>a</div>";
    fn first(b: &LayoutBox) -> Option<Gradient> {
        let layers = b.style.layers.as_ref().and_then(|l| l.iter().next());
        match layers.map(|l| l.image) {
            Some(BackgroundImage::Gradient(g)) => Some(g),
            _ => b.children.iter().find_map(first),
        }
    }
    let layout = run(html, 200);
    let gradient = first(layout.root.as_ref().unwrap()).unwrap();
    let stops = gradient.stops_along(100);
    assert_eq!([0, 1, 2, 3].map(|i| stops[i].1), [0, 5000, 5000, 10000]);
}

#[test]
fn a_small_scrolling_box_is_cut_and_can_be_scrolled() {
    let html = "<style>.s { height: 40px; overflow-y: auto }</style>\
                <div class=\"s\"><div>a</div><div>b</div><div>c</div><div>d</div></div>";
    fn scroller(b: &mut LayoutBox) -> Option<&mut LayoutBox> {
        if b.style.scrolls {
            return Some(b);
        }
        b.children.iter_mut().find_map(scroller)
    }
    let mut layout = run(html, 200);
    let b = scroller(layout.root.as_mut().unwrap()).unwrap();
    assert!(b.style.clips);
    let (_, tall) = b.scroll_size();
    assert!(tall > 40, "{tall}");
    assert_eq!(b.scroll_content(0, 1000), (0, tall - 40));
}

#[test]
fn a_soft_hyphen_shows_only_where_the_line_breaks() {
    let html = "<div>abcdef\u{ad}ghijkl</div>";
    let cut = pieces(html, 120);
    assert_eq!(cut[0].2, "abcdef-", "{cut:?}");
    assert_eq!(cut[1].2, "ghijkl", "{cut:?}");
    assert_eq!(pieces(html, 400)[0].2, "abcdefghijkl");
}

#[test]
fn baselines_line_up_in_grid_rows_and_for_one_flex_item() {
    for css in [
        ".r { display: grid; grid-template-columns: 100px 100px; align-items: baseline }",
        ".r { display: flex } .r span { align-self: baseline }",
    ] {
        let html = format!(
            "<style>{css} .b {{ font-size: 48px }}</style>\
             <div class=\"r\"><span class=\"b\">A</span><span>a</span></div>"
        );
        let text = pieces(&html, 400);
        assert!(text[1].1 > text[0].1, "{css}: {text:?}");
    }
}

#[test]
fn small_caps_are_smaller_capitals() {
    let html = "<div style=\"font-variant: small-caps\">Ab cd</div>";
    let text = pieces(html, 400);
    let shown: Vec<_> = text.iter().map(|p| p.2.as_str()).collect();
    assert_eq!(shown, ["A", "B CD"]);
}

#[test]
fn a_spanning_child_takes_all_columns() {
    let html = "<style>.c { column-count: 2 } h1 { column-span: all }</style><div class=\"c\">\
                <p>a</p><p>b</p><h1>title that is long</h1><p>c</p><p>d</p></div>";
    let text = pieces(html, 300);
    let at = |t: &str| text.iter().find(|p| p.2.starts_with(t)).unwrap().clone();
    assert_eq!(at("a").1, at("b").1, "{text:?}");
    assert!(at("title").1 > at("a").1, "{text:?}");
    assert_eq!(at("c").1, at("d").1, "{text:?}");
    assert!(at("c").1 > at("title").1, "{text:?}");
}

#[test]
fn nested_spanning_children_are_laid_out_once_each() {
    // Twice per level would not end in any reasonable time at 40 levels.
    let deep = "<div><p>a</p><section>".repeat(40) + "x" + &"</section></div>".repeat(40);
    let html = format!("<style>div {{ columns: 2 }} section {{ column-span: all }}</style>{deep}");
    assert!(pieces(&html, 800).iter().any(|p| p.2 == "x"));
}

#[test]
fn nested_flex_boxes_stay_quick_past_the_cache_limit() {
    let nest: String = (0..30)
        .map(|i| if i % 3 == 0 { "<div class=r>" } else { "<div>" })
        .collect::<String>()
        + "x"
        + &"</div>".repeat(30);
    let css =
        "<style>div { display: flex; flex-direction: column } .r { flex-direction: row }</style>";
    // Far more containers than the cache holds: without it, exponential.
    let found = pieces(&format!("{css}{}", nest.repeat(64)), 800);
    assert_eq!(found.len(), 64);
    let step = found[1].1 - found[0].1;
    assert!(
        found
            .windows(2)
            .all(|w| w[1].1 - w[0].1 == step && w[1].0 == w[0].0)
    );
}

#[test]
fn a_positioned_child_of_a_spanning_box_is_placed_once() {
    let html = "<style>.c { column-count: 2 } .s { column-span: all; position: relative } \
                .a { position: absolute; top: 0; left: 5px }</style><div class=\"c\"><p>one</p>\
                <div class=\"s\">span<div class=\"a\">abs</div></div><p>two</p></div>";
    let text = pieces(html, 300);
    let abs: Vec<_> = text.iter().filter(|p| p.2 == "abs").collect();
    assert_eq!(abs.len(), 1, "{text:?}");
    let span = text.iter().find(|p| p.2 == "span").unwrap();
    assert_eq!((abs[0].0, abs[0].1), (span.0 + 5, span.1), "{text:?}");
}

#[test]
fn a_paragraph_is_split_between_columns_unless_it_must_not() {
    let css = "div { column-count: 2 } p { margin: 0 }";
    let text = "<div><p>aaaa bbbb cccc dddd eeee ffff gggg hhhh</p></div>";
    let split = pieces(&format!("<style>{css}</style>{text}"), 200);
    assert!(split.iter().any(|p| p.0 > 100), "{split:?}");
    let kept = format!("<style>{css} p {{ break-inside: avoid }}</style>{text}");
    let kept = pieces(&kept, 200);
    assert!(kept.iter().all(|p| p.0 < 100), "{kept:?}");
}

#[test]
fn the_column_rule_has_longhands() {
    use iron_css::BorderSide;
    let html = "<div style=\"column-count: 2; column-rule-width: 2px; \
                column-rule-style: dashed; column-rule-color: red\">a</div>";
    fn first(b: &LayoutBox) -> Option<BorderSide> {
        let own = (b.style.columns.0 == 2).then_some(b.style.column_rule);
        own.or_else(|| b.children.iter().find_map(first))
    }
    let layout = run(html, 200);
    let rule = first(layout.root.as_ref().unwrap()).unwrap();
    assert_eq!((rule.width, rule.visible, rule.dash), (2, true, 3));
}

#[test]
fn split_paragraphs_add_no_height_to_the_columns() {
    let html = "<style>.c { column-count: 3 } p { margin: 15px 0 }</style><div class=\"c\">\
                <p>aaaa bbbb cccc dddd</p></div><div>after</div>";
    let text = pieces(html, 240);
    let lowest = text
        .iter()
        .filter(|p| p.2 != "after")
        .map(|p| p.1)
        .max()
        .unwrap();
    let after = text.iter().find(|p| p.2 == "after").unwrap();
    // One line, about 20px, and no margin of the paragraph below the lowest.
    assert!(after.1 - lowest < 30, "{text:?}");
}

#[test]
fn a_box_without_offsets_stays_where_it_was_written() {
    let s = "<style>body{margin:0}div{height:20px}i{position:absolute;width:5px;height:5px;background:red;display:block}\
             b{position:absolute;width:5px;height:5px;background:red}</style>";
    // (markup around the box, where it belongs)
    let cases: [(&str, (i32, i32)); 11] = [
        ("<p style='margin:0;line-height:30px'>x<i></i></p>", (0, 30)),
        ("<div></div><span><i></i></span>", (0, 20)),
        (
            "<div style='margin-left:30px'><span><i></i></span></div>",
            (30, 0),
        ),
        ("<div></div><i></i>", (0, 20)),
        (
            "<div style='margin-left:30px'><div></div><i></i></div>",
            (30, 20),
        ),
        (
            "<div style='display:flex'><div style='width:50px'></div><div><i></i></div></div>",
            (50, 0),
        ),
        (
            "<div style='display:grid;grid-template-columns:50px 50px'><div></div><div><i></i></div></div>",
            (50, 0),
        ),
        (
            "<div></div><div style='line-height:0;font-size:0'><span style='display:inline-block;margin-left:40px'><i></i></span></div>",
            (40, 20),
        ),
        (
            "<table cellspacing=0 cellpadding=0><tr><td style='width:60px'></td><td><i></i></td></tr></table>",
            (60, 0),
        ),
        (
            "<div style='float:right;width:100px'><i></i></div>",
            (300, 0),
        ),
        ("<div></div><p style='margin:0'><b></b>x</p>", (0, 20)),
    ];
    let mut bad = Vec::new();
    for (html, want) in cases {
        let l = run_sans(&alloc::format!("{s}{html}"), 400);
        let mut found = Vec::new();
        reds(l.root.as_ref().unwrap(), &mut found);
        let got = found.first().map(|r| (r.x, r.y));
        if got != Some(want) {
            bad.push(alloc::format!("{got:?} not {want:?}: {html}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

fn reds(b: &LayoutBox, out: &mut Vec<Rect>) {
    if b.style.position == Position::Absolute {
        out.push(b.margin_box());
    }
    for c in &b.children {
        reds(c, out);
    }
}

#[test]
fn a_block_item_is_no_narrower_than_the_scroller_inside_it() {
    let base = "display:flex;flex-direction:column;overflow:auto";
    let list = "<ul style='padding:0;margin:0;display:flex;flex-direction:column'>\
                <li style='width:110px;height:20px'></li></ul>";
    let plain = "<div style='width:110px;height:20px'></div>";
    let mut bad = Vec::new();
    for extra in [
        "",
        "height:300px",
        "max-height:100px",
        "justify-content:space-between",
        "position:relative;z-index:250",
        "height:100vh;box-sizing:border-box",
    ] {
        for inner in [plain, list] {
            let html = alloc::format!(
                "<style>body{{margin:0}}</style><div style='display:flex;width:0;height:0'><div>\
                 <nav style='{base};{extra}'>{inner}</nav></div></div>"
            );
            let l = run_sans(&html, 400);
            let item = &body(&l).children[0].children[0];
            let got = (item.margin_box().w, item.children[0].margin_box().w);
            if got != (110, 110) {
                bad.push(alloc::format!("{got:?} {extra} {}", inner.len()));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn a_generated_flex_box_centres_its_words() {
    let html = "<style>body{margin:0}p{position:relative;width:200px;height:100px;margin:0}\
                p::before{content:'ab';position:absolute;inset:0;display:flex;\
                align-items:center;justify-content:center}</style><p></p>";
    let l = run_sans(html, 400);
    let label = &body(&l).children[0].children[0];
    let line = &label.lines[0];
    let text = &line.fragments[0].rect;
    assert!(
        (line.rect.y - (100 - line.rect.h) / 2).abs() <= 1,
        "{line:?}"
    );
    assert!((text.x - (200 - text.w) / 2).abs() <= 1, "{text:?}");
}

#[test]
fn a_grid_track_is_not_widened_by_a_box_that_scrolls_or_may_shrink() {
    let wide =
        "<pre style='margin:0;overflow:auto'><div style='width:900px;height:9px'></div></pre>";
    let cases = [
        "<PRE>",
        "<div style='overflow:hidden'><PRE></div>",
        "<div style='min-width:0'><PRE></div>",
        "<div style='display:flex'><PRE></div>",
        "<div style='display:flex'><div style='min-width:0'><PRE></div></div>",
        "<div style='display:flex'><div style='overflow:hidden'><PRE></div></div>",
        "<div style='display:grid'><PRE></div>",
        "<div><div style='container-type:inline-size;overflow:hidden'><PRE></div></div>",
        "<div style='min-width:0;display:flex'><PRE></div>",
    ];
    let mut bad = Vec::new();
    for case in cases {
        let html = alloc::format!(
            "<style>body{{margin:0}}</style><div style='display:grid'><div id=a>x</div>{}</div>",
            case.replace("<PRE>", wide)
        );
        let l = run_sans(&html, 400);
        let got = body(&l).children[0].children[0].margin_box().w;
        if got != 400 {
            bad.push(alloc::format!("{got} {case}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}
