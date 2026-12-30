use crate::apply::*;
use crate::background::*;
use crate::cascade::*;
use crate::color::*;
use crate::grid::*;
use crate::selector::*;
use crate::sheet::*;
use crate::style::*;
use crate::values::*;
use crate::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_dom::{Document, NodeId};

fn doc(html: &[(&str, &str, &str)]) -> (Document, Vec<NodeId>) {
    // Builds html > body > nested chain of (tag, id, class).
    let mut d = Document::new();
    let mut parent = Document::ROOT;
    let mut ids = Vec::new();
    for (tag, id, class) in html {
        let mut attrs = Vec::new();
        if !id.is_empty() {
            attrs.push(iron_dom::Attribute {
                name: "id".into(),
                value: (*id).into(),
            });
        }
        if !class.is_empty() {
            attrs.push(iron_dom::Attribute {
                name: "class".into(),
                value: (*class).into(),
            });
        }
        parent = d.append_element(parent, tag, attrs);
        ids.push(parent);
    }
    (d, ids)
}

#[test]
fn parses_numbers_colors_and_lengths() {
    assert_eq!(parse_number("-1.25em"), Some((-1250, "em")));
    assert_eq!(parse_number(".5"), Some((500, "")));
    assert_eq!(parse_number("px"), None);
    assert_eq!(parse_color("#0af"), Some(Color::rgb(0, 0xaa, 0xff)));
    assert_eq!(parse_color("#102030"), Some(Color::rgb(0x10, 0x20, 0x30)));
    assert_eq!(parse_color("rgb(1, 2, 300)"), Some(Color::rgb(1, 2, 255)));
    assert_eq!(parse_color("rgba(1,2,3,0)"), Some(Color::TRANSPARENT));
    assert_eq!(parse_color("rgba(1,2,3,0.5)").map(|c| c.a), Some(128));
    assert_eq!(parse_color("rgb(1 2 3 / 25%)").map(|c| c.a), Some(64));
    assert_eq!(parse_color("Navy"), Some(Color::rgb(0, 0, 128)));
    assert_eq!(parse_color("#12"), None);
    assert_eq!(parse_length("1.5em", 20, false), Some(Length::Px(30)));
    assert_eq!(
        parse_length("50%", 16, false),
        Some(Length::Percent(50_000))
    );
    assert_eq!(Length::Percent(50_000).resolve(300), Some(150));
    assert_eq!(parse_length("auto", 16, false), None);
    assert_eq!(parse_length("12", 16, false), None);
}

#[test]
fn calc_mixes_units() {
    assert_eq!(
        expand_calc("calc(10px + 2px * 3)", 16).as_deref(),
        Some("16px")
    );
    let mixed = expand_calc("calc(100% - (1em + 4px))", 16).unwrap();
    assert_eq!(
        parse_length(&mixed, 16, false),
        Some(Length::Calc(-20, 100_000, i32::MIN, i32::MAX))
    );
    assert_eq!(
        parse_length(&mixed, 16, false).unwrap().resolve(300),
        Some(280)
    );
    let capped = expand_calc("min(100%, 600px)", 16).unwrap();
    let capped = parse_length(&capped, 16, false).unwrap();
    assert_eq!(capped.resolve(800), Some(600));
    assert_eq!(capped.resolve(300), Some(300));
    assert_eq!(
        expand_calc("clamp(1px, 9px, 5px)", 16).as_deref(),
        Some("5px")
    );
    assert_eq!(expand_calc("calc(1px / 0)", 16), None);
    let deep = "calc(".repeat(100_000);
    assert_eq!(expand_calc(&deep, 16), None);
}

#[test]
fn hostile_var_and_media_are_bounded() {
    // Each variable doubles the one before.
    let mut css = format!("p {{ --v0: {};", "x".repeat(100));
    for i in 1..40 {
        css += &format!("--v{i}: var(--v{0})var(--v{0});", i - 1);
    }
    let (d, ids) = doc(&[("p", "", "")]);
    let map = cascade(&d, &parse_stylesheet(&(css + "}")), &[]);
    let long = (0..40).filter_map(|i| map.custom_property(ids[0], &format!("--v{i}")));
    assert!(long.map(str::len).max().unwrap() < 1 << 20);
    let sheet = "@media screen,print {".repeat(20_000) + "p { color: red }";
    assert!(parse_stylesheet(&sheet).rules.is_empty());
}

#[test]
fn before_and_after_generate_content() {
    let (d, ids) = doc(&[("p", "", "")]);
    let sheet = parse_stylesheet(
        "p::before { content: '\\201C x'; color: #ff0000 } p:after { content: none }",
    );
    let map = cascade(&d, &sheet, &[]);
    let (style, text) = map.pseudo(ids[0], false).unwrap();
    assert_eq!(text, "\u{201C}x");
    assert_eq!(style.color, Color::rgb(255, 0, 0));
    assert!(map.pseudo(ids[0], true).is_none());
}

#[test]
fn transform_and_gradient_parse() {
    let mut style = ComputedStyle::INITIAL;
    let value = "translateX(-100%) scale(1.5)";
    apply(&mut style, &ComputedStyle::INITIAL, "transform", value);
    assert_eq!(style.translate, [Length::Percent(-100_000), Length::Px(0)]);
    assert_eq!(style.scale, [1500, 1500]);
    let image = "linear-gradient(90deg, #000, rgb(1, 2, 3), #fff 80%)";
    apply(
        &mut style,
        &ComputedStyle::INITIAL,
        "background-image",
        image,
    );
    let BackgroundImage::Gradient(g) = style.layers.unwrap().iter().next().unwrap().image else {
        panic!("not a gradient");
    };
    assert_eq!((g.shape, g.len), (Shape::Linear(1000, 0), 3));
    assert_eq!(g.stops[1], (Color::rgb(1, 2, 3), 40_000));
}

#[test]
fn parses_selectors_and_specificity() {
    let s = parse_selector("div.box > p#a.b span").unwrap();
    assert_eq!(s.parts.len(), 3);
    assert_eq!(s.parts[0].1.tag.as_deref(), Some("span"));
    assert_eq!(s.parts[1].0, Combinator::Descendant);
    assert_eq!(s.parts[2].0, Combinator::Child);
    assert_eq!(s.specificity(), (1, 2, 3));
    assert!(parse_selector("a:bogus").is_none());
    assert!(parse_selector("a[href]").is_some());
    assert!(parse_selector("> a").is_none());
    assert_eq!(parse_selector("*").unwrap().specificity(), (0, 0, 0));
}

#[test]
fn matches_descendant_and_child_combinators() {
    let (d, ids) = doc(&[("div", "", "box"), ("section", "", ""), ("p", "x", "a b")]);
    let p = ids[2];
    let sel = |s: &str| parse_selector(s).unwrap().matches(&d, p);
    assert!(sel("p") && sel(".a.b") && sel("#x") && sel("div p") && sel(".box #x"));
    assert!(sel("section > p") && sel("div > section > p"));
    assert!(!sel("div > p") && !sel("p.c") && !sel("span p"));
}

#[test]
fn parses_stylesheets_skipping_at_rules_and_invalid_rules() {
    let sheet = parse_stylesheet(
        "/* c */ @import url(x.css); @media (min-width: 600px) { p { color: red } }\n\
         h1, .t { color: blue; margin: 0 auto !important }\n\
         a:hover { color: red }\n p{color:green;;bogus}",
    );
    // @import is skipped; @media is kept with its condition.
    assert_eq!(sheet.rules.len(), 4);
    assert_eq!(sheet.rules[0].selectors.len(), 1);
    assert_eq!(sheet.rules[0].conditions.len(), 1);
    assert_eq!(sheet.rules[1].selectors.len(), 2);
    assert!(sheet.rules[1].conditions.is_empty());
    assert_eq!(
        sheet.rules[1].declarations[1],
        Declaration {
            name: "margin".into(),
            value: "0 auto".into(),
            important: true
        }
    );
    assert_eq!(sheet.rules[3].declarations.len(), 1);
}

#[test]
fn cascade_orders_origin_specificity_importance_and_inherits() {
    let mut d = Document::new();
    let html = d.append_element(Document::ROOT, "html", Vec::new());
    let body = d.append_element(html, "body", Vec::new());
    let div = d.append_element(
        body,
        "div",
        alloc::vec![
            iron_dom::Attribute {
                name: "id".into(),
                value: "main".into()
            },
            iron_dom::Attribute {
                name: "style".into(),
                value: "background: #111; font-size: 2em".into()
            },
        ],
    );
    let span = d.append_element(div, "span", Vec::new());
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet(
        "#main { color: red; background: #222 !important; padding: 1em 2px }\n\
         div { color: blue; border: 2px solid } body { color: green; font-size: 10px }\n\
         span { margin-left: inherit }",
    );
    let map = cascade(&d, &ua, &[author]);
    let b = map.get(body).unwrap();
    assert_eq!(b.display, Display::Block);
    assert_eq!(b.margin, [Length::Px(8); 4]);
    let s = map.get(div).unwrap();
    assert_eq!(s.color, Color::rgb(255, 0, 0));
    assert_eq!(s.background, Color::rgb(0x22, 0x22, 0x22));
    assert_eq!(s.font_size, 20);
    assert_eq!(
        s.padding,
        [Length::Px(20), Length::Px(2), Length::Px(20), Length::Px(2)]
    );
    assert_eq!(
        s.border[0],
        BorderSide {
            width: 2,
            visible: true,
            color: Some(Color::rgb(255, 0, 0)),
            dash: 0,
        }
    );
    let sp = map.get(span).unwrap();
    assert_eq!(sp.display, Display::Inline);
    assert_eq!((sp.color, sp.font_size), (Color::rgb(255, 0, 0), 20));
    assert!(sp.background.is_transparent());
    assert_eq!(sp.margin[3], Length::Px(0));
    assert!(map.get(Document::ROOT).is_none());
}

#[test]
fn inline_block_and_border_radius() {
    let mut d = Document::new();
    let html = d.append_element(Document::ROOT, "html", Vec::new());
    let body = d.append_element(html, "body", Vec::new());
    let a = d.append_element(body, "a", Vec::new());
    let b = d.append_element(body, "b", Vec::new());
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet(
        "a { display: inline-block; border-radius: 8px 4px }\n\
         b { display: inline-flex; border-radius: 50% / 10% }",
    );
    let map = cascade(&d, &ua, &[author]);
    let sa = map.get(a).unwrap();
    assert_eq!(sa.display, Display::InlineBlock);
    assert_eq!(sa.radius[..2], [Length::Px(8), Length::Px(4)]);
    let sb = map.get(b).unwrap();
    assert_eq!(sb.display, Display::InlineBlock);
    assert!(sb.flex_container);
    assert_eq!(sb.radius, [Length::Percent(50_000); 4]);
    // Not inherited.
    assert_eq!(map.get(body).unwrap().radius, [Length::Px(0); 4]);
}

#[test]
fn root_custom_properties_expand_through_var() {
    let mut d = Document::new();
    let html = d.append_element(Document::ROOT, "html", Vec::new());
    let body = d.append_element(html, "body", Vec::new());
    let div = d.append_element(body, "div", Vec::new());
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet(
        ":root { --base: 20px; --accent: rgb(1, 2, 3); --alias: var(--base) }\n\
         body { font-size: var(--base); color: var(--accent) }\n\
         div { font-size: var(--alias); color: var(--missing, #0a0b0c) }\n\
         p { color: var(--undefined); font-size: 9px }",
    );
    let map = cascade(&d, &ua, &[author]);
    let b = map.get(body).unwrap();
    assert_eq!(b.font_size, 20);
    assert_eq!(b.color, Color::rgb(1, 2, 3));
    let s = map.get(div).unwrap();
    assert_eq!(s.font_size, 20);
    assert_eq!(s.color, Color::rgb(0x0a, 0x0b, 0x0c));
}

#[test]
fn grid_template_columns_parses_tracks_and_repeat() {
    let (d, ids) = doc(&[("html", "", ""), ("body", "", ""), ("div", "", "")]);
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author =
        parse_stylesheet("div { display: grid; grid-template-columns: 100px 1fr 2fr; gap: 10px }");
    let map = cascade(&d, &ua, &[author]);
    let style = map.get(ids[2]).unwrap();
    assert!(style.grid_container);
    assert_eq!(style.grid().column_count, 3);
    assert_eq!(
        style.grid().columns[0],
        GridTrack {
            length: Length::Px(100),
            fr: 0,
            min: i32::MAX,
            cap: i32::MAX,
        }
    );
    assert_eq!(style.grid().columns[1].fr, 1000);
    assert_eq!(style.grid().columns[2].fr, 2000);
    let author = parse_stylesheet("div { display: grid; grid-template-columns: repeat(3, 1fr) }");
    let map = cascade(&d, &ua, &[author]);
    let style = map.get(ids[2]).unwrap();
    assert!(style.grid_container);
    assert_eq!(style.grid().column_count, 3);
    assert_eq!(style.grid().columns[2].fr, 1000);
}

#[test]
fn box_shadow_parses_offsets_blur_spread_and_color() {
    let (d, ids) = doc(&[("html", "", ""), ("body", "", ""), ("div", "", "")]);
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet("div { box-shadow: 4px 6px 2px 1px rgba(1, 2, 3, 0.5) }");
    let map = cascade(&d, &ua, &[author]);
    let shadows = map.get(ids[2]).unwrap().shadows.clone().unwrap();
    let shadow = &shadows[0];
    assert_eq!(
        (shadow.dx, shadow.dy, shadow.blur, shadow.spread),
        (4, 6, 2, 1)
    );
    assert_eq!(
        shadow.color,
        parse_color("rgba(1, 2, 3, 0.5)").unwrap(),
        "the colour function may contain spaces"
    );
    let author = parse_stylesheet("div { box-shadow: none }");
    let map = cascade(&d, &ua, &[author]);
    assert!(map.get(ids[2]).unwrap().shadows.is_none());
}

#[test]
fn object_fit_parses_and_is_not_inherited() {
    let (d, ids) = doc(&[("html", "", ""), ("body", "", ""), ("img", "", "")]);
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet("body { object-fit: contain } img { object-fit: cover }");
    let map = cascade(&d, &ua, &[author]);
    assert_eq!(map.get(ids[2]).unwrap().object_fit, ObjectFit::Cover);
    assert_eq!(map.get(ids[1]).unwrap().object_fit, ObjectFit::Contain);
    let (d, ids) = doc(&[("html", "", ""), ("body", "", ""), ("div", "", "")]);
    let author = parse_stylesheet("body { object-fit: scale-down }");
    let map = cascade(&d, &ua, &[author]);
    assert_eq!(map.get(ids[2]).unwrap().object_fit, ObjectFit::Fill);
}

#[test]
fn media_queries_match_the_viewport() {
    let mut d = Document::new();
    let html = d.append_element(Document::ROOT, "html", Vec::new());
    let body = d.append_element(html, "body", Vec::new());
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet(
        "body { color: #000000 }\n\
         @media (max-width: 600px) { body { color: #ff0000 } }\n\
         @media (min-width: 700px) and (prefers-color-scheme: light) \
         { body { font-size: 30px } }\n\
         @media print { body { font-size: 5px } }\n\
         @media (forced-colors: active) { body { font-size: 6px } }\n\
         @media (prefers-color-scheme: dark) { body { color: #00ff00 } }",
    );
    let narrow = cascade_with(&d, &ua, core::slice::from_ref(&author), 500, 400);
    let b = narrow.get(body).unwrap();
    assert_eq!(b.color, Color::rgb(255, 0, 0));
    assert_eq!(b.font_size, 16);
    let wide = cascade_with(&d, &ua, &[author], 800, 600);
    let b = wide.get(body).unwrap();
    assert_eq!(b.color, Color::rgb(0, 0, 0));
    assert_eq!(b.font_size, 30);
}

#[test]
fn line_height_accepts_numbers_lengths_and_percentages() {
    let mut d = Document::new();
    let html = d.append_element(Document::ROOT, "html", Vec::new());
    let body = d.append_element(html, "body", Vec::new());
    let div = d.append_element(body, "div", Vec::new());
    let span = d.append_element(body, "span", Vec::new());
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet(
        "body { font-size: 20px; line-height: 1.5 }\n\
         div { line-height: 24px }\n\
         span { line-height: 150% }\n\
         p { line-height: normal }",
    );
    let map = cascade(&d, &ua, &[author]);
    assert_eq!(map.get(body).unwrap().line_height, Length::Px(30));
    assert_eq!(map.get(div).unwrap().line_height, Length::Px(24));
    assert_eq!(map.get(span).unwrap().line_height, Length::Px(30));
}

#[test]
fn undefined_var_without_fallback_is_invalid_at_computed_value_time() {
    let mut d = Document::new();
    let html = d.append_element(Document::ROOT, "html", Vec::new());
    let body = d.append_element(html, "body", Vec::new());
    let div = d.append_element(body, "div", Vec::new());
    let ua = parse_stylesheet(USER_AGENT_CSS);
    let author = parse_stylesheet(
        "body { color: #123456; font-size: 13px }\n\
         html { color: #654321 }\n\
         div { color: var(--nope); font-size: var(--nope) }",
    );
    let map = cascade(&d, &ua, &[author]);
    assert_eq!(map.get(body).unwrap().font_size, 13);
    assert_eq!(map.get(body).unwrap().color, Color::rgb(0x12, 0x34, 0x56));
    // The declarations are dropped, so the inherited values apply.
    let s = map.get(div).unwrap();
    assert_eq!(s.font_size, 13);
    assert_eq!(s.color, Color::rgb(0x12, 0x34, 0x56));
}

#[test]
fn grid_placement_parses_lines_spans_and_auto() {
    assert_eq!(parse_grid_placement("2"), Some((2, 1)));
    assert_eq!(parse_grid_placement("1 / 3"), Some((1, 2)));
    assert_eq!(parse_grid_placement("span 2"), Some((0, 2)));
    assert_eq!(parse_grid_placement("2 / span 2"), Some((2, 2)));
    assert_eq!(parse_grid_placement("auto"), Some((0, 1)));
    assert_eq!(parse_grid_placement("auto / auto"), Some((0, 1)));
    assert_eq!(parse_grid_placement(" 3 "), Some((3, 1)));
    assert_eq!(parse_grid_placement(""), None);
    assert_eq!(parse_grid_placement("foo"), None);
    assert_eq!(parse_grid_placement("1 / bar"), None);
}

#[test]
fn grid_rows_and_placement_reach_the_computed_style() {
    let mut style = ComputedStyle::INITIAL;
    let parent = ComputedStyle::INITIAL;
    apply(&mut style, &parent, "display", "grid");
    apply(&mut style, &parent, "grid-template-rows", "40px 1fr");
    apply(&mut style, &parent, "grid-column", "2 / span 2");
    apply(&mut style, &parent, "grid-row", "3");
    assert!(style.grid_container);
    assert_eq!(style.grid().row_count, 2);
    assert_eq!(style.grid().rows[0].length, Length::Px(40));
    assert_eq!(style.grid().rows[1].fr, 1000);
    assert_eq!((style.grid_column_start, style.grid_column_span), (2, 2));
    assert_eq!((style.grid_row_start, style.grid_row_span), (3, 1));
}

#[test]
fn grid_area_and_auto_flow_are_parsed() {
    let mut style = ComputedStyle::INITIAL;
    let parent = ComputedStyle::INITIAL;
    apply(&mut style, &parent, "grid-area", "1 / 2 / 3 / 4");
    assert_eq!((style.grid_row_start, style.grid_row_span), (1, 2));
    assert_eq!((style.grid_column_start, style.grid_column_span), (2, 2));
    apply(&mut style, &parent, "grid-auto-flow", "column");
    assert!(style.grid_flow_column);
    apply(&mut style, &parent, "grid-auto-flow", "row dense");
    assert!(!style.grid_flow_column);
}

#[test]
fn grid_template_areas_map_names_to_cells() {
    let mut style = ComputedStyle::INITIAL;
    let parent = ComputedStyle::INITIAL;
    apply(
        &mut style,
        &parent,
        "grid-template-areas",
        "'head head' 'side main'",
    );
    assert_eq!((style.grid().area_rows, style.grid().area_cols), (2, 2));
    assert_eq!(style.grid().area_name_count, 3);
    assert_eq!((style.grid().row_count, style.grid().column_count), (2, 2));
    apply(&mut style, &parent, "grid-area", "main");
    assert_eq!(Some(style.grid_area_name), area_name("main"));
    assert_ne!(area_name("head"), area_name("side"));
}

#[test]
fn overflow_hidden_marks_the_box_as_clipping() {
    let mut style = ComputedStyle::INITIAL;
    let parent = ComputedStyle::INITIAL;
    apply(&mut style, &parent, "overflow", "hidden");
    assert!(style.clips);
    apply(&mut style, &parent, "overflow-y", "visible");
    assert!(!style.clips);
}

#[test]
fn z_index_parses_auto_and_integers() {
    let mut style = ComputedStyle::INITIAL;
    let parent = ComputedStyle::INITIAL;
    apply(&mut style, &parent, "z-index", "3");
    assert_eq!(style.z_index, Some(3));
    apply(&mut style, &parent, "z-index", "-2");
    assert_eq!(style.z_index, Some(-2));
    apply(&mut style, &parent, "z-index", "auto");
    assert_eq!(style.z_index, None);
    apply(&mut style, &parent, "z-index", "7");
    apply(&mut style, &parent, "z-index", "1.5");
    assert_eq!(style.z_index, Some(7), "a fractional value is ignored");
}

#[cfg(test)]
mod unterminated_tests {
    #[test]
    fn modern_selectors_supports_and_layers() {
        let weight = |s: &str| super::parse_selector(s).unwrap().specificity();
        assert_eq!(
            weight(":where(#a) :is(.b, #c) p:nth-child(2n+1)"),
            (1, 1, 1)
        );
        assert!(super::parse_selector("a[href^='http'] + li:not(.x, .y):has(> img)").is_some());
        assert!(super::parse_selector("li:nth-child(-n + 3)").is_some());
        assert!(super::supports("(display: grid) and (not (foo: bar))"));
        let sheet = super::parse_stylesheet(
            // A rule that declares nothing is dropped.
            "@layer a, b; @layer b { p { top: 0 } } @layer a { p { top: 0 } } p { top: 0 }",
        );
        let layers: alloc::vec::Vec<u32> = sheet.rules.iter().map(|r| r.layer).collect();
        assert_eq!(layers, [1, 0, u32::MAX]);
    }

    #[test]
    fn grid_tracks_repeat_minmax_and_auto_fill() {
        let (tracks, auto) = super::parse_grid_tracks("80px repeat(2, minmax(0, 1fr))", 16);
        assert_eq!((tracks.len(), tracks[2].fr, auto), (3, 1000, None));
        let (_, auto) = super::parse_grid_tracks("repeat(auto-fit, minmax(200px, 1fr))", 16);
        assert_eq!(auto, Some((200, true)));
        assert_eq!(
            super::parse_grid_tracks("repeat(999999, 1fr)", 16).0.len(),
            crate::MAX_TRACKS
        );
    }

    #[test]
    fn unterminated_block_ending_in_a_multibyte_character() {
        for sheet in ["a { content: 'é", "@media screen { a { b: ñ", "p{}a{€"] {
            let _ = super::parse_stylesheet(sheet);
        }
    }
    #[test]
    fn viewport_units_and_percent_folding() {
        use crate::values::{Units, expand_calc, expand_units, parse_length};
        let units = Units {
            viewport: (800, 600),
            root: 16,
            container: (800, 600),
        };
        assert_eq!(
            expand_units("calc(50vw - 1dvh) #1vh", &units),
            "calc(400.000px - 6.000px) #1vh"
        );
        let both = expand_calc("min(50%, 80%, 300px)", 16).unwrap();
        let both = parse_length(&both, 16, false).unwrap();
        assert_eq!(both.resolve(1000), Some(300));
        assert_eq!(both.resolve(400), Some(200));
    }
}

#[cfg(test)]
mod math_tests {
    use super::*;

    #[test]
    fn clamp_takes_percentages_in_every_argument() {
        let token = expand_calc("clamp(10%, 300px, 50%)", 16).unwrap();
        let length = parse_length(&token, 16, false).unwrap();
        assert_eq!(length.resolve(1000), Some(300));
        assert_eq!(length.resolve(400), Some(200));
        assert_eq!(length.resolve(4000), Some(400));
    }
}

#[test]
fn known_properties_are_sorted() {
    assert!(KNOWN.is_sorted());
}

#[test]
fn fonts_are_read_whole() {
    let mut style = ComputedStyle::INITIAL;
    let mut set = |name: &str, value: &str| {
        apply(&mut style, &ComputedStyle::INITIAL, name, value);
        style.clone()
    };
    let s = set(
        "font",
        "italic 500 20px/1.5 'Open Sans', Arial Black, serif",
    );
    assert_eq!((s.weight, s.bold, s.italic), (500, false, true));
    let families = s.families.unwrap();
    assert_eq!(
        families[..],
        ["open sans", "arial black", "serif"].map(String::from)
    );
    assert_eq!(set("font-weight", "bolder").weight, 700);
    assert_eq!(set("letter-spacing", "-0.5px").letter_spacing, -500);
    let sheet = parse_stylesheet(
        "@font-face { font-family: 'Inter'; font-weight: 100 900; unicode-range: U+4??, U+20-7E;
         src: local(Inter), url(a.svg) format('svg'), url('a.woff2') format('woff2') }",
    );
    let face = &sheet.fonts[0];
    assert_eq!((&*face.family, face.weights), ("inter", (100, 900)));
    assert_eq!(face.sources, ["a.woff2"]);
    assert_eq!(face.ranges, [(0x400, 0x4ff), (0x20, 0x7e)]);
}

#[test]
fn elements_that_no_rule_can_match_have_a_style() {
    let (d, ids) = doc(&[("p", "", "")]);
    let map = cascade(&d, &parse_stylesheet("b { color: red }"), &[]);
    assert!(map.get(ids[0]).is_some());
}

#[test]
fn color_scheme_applies_before_color() {
    let (mut d, ids) = doc(&[("html", "", ""), ("p", "", "")]);
    let style = iron_dom::Attribute {
        name: "style".into(),
        value: "color: light-dark(#000, #fff); color-scheme: dark".into(),
    };
    d.add_attributes(ids[1], alloc::vec![style]);
    let styles = cascade(&d, &Stylesheet::default(), &[]);
    assert_eq!(styles.get(ids[1]).unwrap().color.r, 255);
}

#[test]
fn shadow_trees_keep_their_rules() {
    // div hosts the tree 7: p and slot; i is the page's, in the slot.
    let (mut d, ids) = doc(&[("html", "", ""), ("div", "", ""), ("p", "", "")]);
    let slot = d.append_element(ids[1], "slot", Vec::new());
    let i = d.append_element(slot, "i", Vec::new());
    let page = d.append_element(ids[0], "p", Vec::new());
    d.set_hosted(ids[1], 7);
    d.set_tree(ids[2], 7);
    d.set_tree(slot, 7);
    let css = "p{color:#111} i{color:#777}\u{1}\u{2}7,\u{2}p{color:#222} :host{color:#333} \
               ::slotted(i){color:#444;margin:5px}";
    let styles = cascade(&d, &Stylesheet::default(), &[parse_stylesheet(css)]);
    let red = |n| styles.get(n).unwrap().color.r;
    assert_eq!([red(page), red(ids[2]), red(ids[1])], [0x11, 0x22, 0x33]);
    // The page's own rules win over `::slotted()`.
    assert_eq!(red(i), 0x77);
    assert_eq!(styles.get(i).unwrap().margin[0], Length::Px(5));
}

fn attr(name: &str, value: &str) -> iron_dom::Attribute {
    iron_dom::Attribute {
        name: name.into(),
        value: value.into(),
    }
}

fn styled(d: &Document, css: &str) -> crate::StyleMap {
    cascade(d, &Stylesheet::default(), &[parse_stylesheet(css)])
}

#[test]
fn ancestor_filter_never_rejects_a_match() {
    let (d, ids) = doc(&[("html", "", ""), ("div", "a", "x y"), ("p", "", "z")]);
    for selector in [
        "#a p",
        ".x > p",
        "html .y .z",
        "div:is(.x, .none) p",
        ":is(#none, div) > p",
        "div:not(.none) p",
        "div:has(p) p",
        ":where(.y) .z",
        "p:is(:where(.x) *)",
        "p:where(:is(#a, .none) > .z)",
        ":is(.x) > p:not(:hover)",
        "p:is(:hover, .z)",
    ] {
        let styles = styled(&d, &alloc::format!("{selector}{{color:#111}}"));
        assert_eq!(styles.get(ids[2]).unwrap().color.r, 0x11, "{selector}");
    }
}

#[test]
fn a_new_class_or_id_above_is_seen_by_the_next_cascade() {
    let (mut d, ids) = doc(&[("html", "", ""), ("div", "", "xy"), ("p", "", "z")]);
    let css = [parse_stylesheet("p:is(:where(.x) *){color:#111}")];
    let color = |d: &Document| {
        let styles = cascade(d, &Stylesheet::default(), &css);
        styles.get(ids[2]).unwrap().color.r
    };
    // `xy` holds the letters of `x` and is another class.
    assert_eq!(color(&d), 0);
    if let iron_dom::NodeKind::Element(e) = &mut d.node_mut(ids[1]).kind {
        e.attributes[0].value = "xy x".into();
    }
    assert_eq!(color(&d), 0x11);
}

#[test]
fn root_matches_the_root_of_an_xml_document() {
    let (mut d, mut ids) = (Document::new(), Vec::new());
    for tag in ["feed", "entry"] {
        let element = iron_dom::ElementData {
            tag: tag.into(),
            namespace: iron_dom::Namespace::Xml,
            ..Default::default()
        };
        let parent = ids.last().copied().unwrap_or(Document::ROOT);
        ids.push(d.append(parent, iron_dom::NodeKind::Element(element)));
    }
    let styles = styled(&d, ":root{color:#111} :root > entry{margin:5px}");
    assert_eq!(styles.get(ids[0]).unwrap().color.r, 0x11);
    assert_eq!(styles.get(ids[1]).unwrap().margin[0], Length::Px(5));
}

#[test]
fn one_element_is_styled_like_the_whole_page() {
    let (mut d, ids) = doc(&[("html", "", ""), ("div", "a", ""), ("p", "", "")]);
    let template = d.append_element(ids[1], "template", Vec::new());
    let content = d.append_element(template, iron_dom::TEMPLATE_CONTENT, Vec::new());
    let inside = d.append_element(content, "p", Vec::new());
    let sheets = [parse_stylesheet(
        ":root{--c:#123456} #a{font-size:20px;color:var(--c)} \
         @media (max-width:500px){p{margin:3px}}",
    )];
    let ua = Stylesheet::default();
    let env = crate::Environment {
        width: 400,
        height: 300,
        reduced_motion: false,
    };
    let sizes = alloc::collections::BTreeMap::new();
    let all = crate::cascade_sized(&d, &ua, &sheets, &env, &sizes);
    let cache = &mut crate::RuleCache::default();
    let one = crate::cascade_of(&d, &ua, &sheets, &env, &sizes, ids[2], cache);
    assert_eq!(all.get(ids[2]), one.get(ids[2]));
    assert_eq!(one.get(ids[2]).unwrap().color.r, 0x12);
    assert_eq!(one.get(ids[2]).unwrap().margin[0], Length::Px(3));
    let none = crate::cascade_of(&d, &ua, &sheets, &env, &sizes, inside, cache);
    assert!(none.get(inside).is_none());
}

#[test]
fn alike_siblings_do_not_share_what_differs() {
    let (mut d, ids) = doc(&[("html", "", "")]);
    let p: Vec<NodeId> = [
        Vec::new(),
        alloc::vec![attr("style", "color:#222")],
        alloc::vec![attr("data-k", "1")],
        Vec::new(),
    ]
    .into_iter()
    .map(|attrs| d.append_element(ids[0], "p", attrs))
    .collect();
    let styles = styled(
        &d,
        "p{color:#111} p[data-k]{color:#333} p:nth-child(4){color:#444}",
    );
    let red: Vec<u8> = p.iter().map(|&n| styles.get(n).unwrap().color.r).collect();
    assert_eq!(red, [0x11, 0x22, 0x33, 0x44]);
}

#[test]
fn controls_alike_do_not_share_their_accent() {
    let (mut d, ids) = doc(&[("html", "", "")]);
    let boxes: Vec<NodeId> = ["accent-color:#010203", "", "accent-color:#040506"]
        .into_iter()
        .map(|style| {
            let attrs = alloc::vec![attr("type", "checkbox"), attr("style", style)];
            d.append_element(ids[0], "input", attrs)
        })
        .collect();
    let styles = styled(&d, "");
    let accent = |n| styles.get(n).unwrap().accent;
    assert_eq!(accent(boxes[0]), Some(Color::rgb(1, 2, 3)));
    assert_eq!(accent(boxes[1]), None);
    assert_eq!(accent(boxes[2]), Some(Color::rgb(4, 5, 6)));
}

#[test]
fn page_sheets_match_a_parse_from_scratch() {
    let first = "p{color:red}\u{1}@layer b{p{margin:1px}}\u{1}";
    // A sheet that puts another layer first, and one more at the end.
    let second = "@layer a,b;@layer a{p{margin:2px}}\u{1}p{color:red}\u{1}\
                  @layer b{p{margin:1px}}\u{1}p{top:0}\u{1}";
    let mut page = crate::PageSheets::default();
    for css in [first, second, first] {
        assert!(page.update(css));
        assert!(!page.update(css));
        let kept = page.sheets().iter().flat_map(|s| s.rules.iter());
        let whole = parse_stylesheet(css);
        assert!(
            kept.clone()
                .map(|r| r.layer)
                .eq(whole.rules.iter().map(|r| r.layer))
        );
        assert!(
            kept.map(|r| r.declarations.len())
                .eq(whole.rules.iter().map(|r| r.declarations.len()))
        );
    }
}

#[test]
fn grid_template_gives_each_row_its_own_size() {
    let of = |value: &str| {
        let mut style = ComputedStyle::default();
        let parent = style.clone();
        crate::apply::apply(&mut style, &parent, "grid-template", value);
        let grid = style.grid();
        let rows: Vec<_> = grid.rows[..usize::from(grid.row_count)]
            .iter()
            .map(|t| (t.fr, t.length))
            .collect();
        (rows, grid.column_count)
    };
    let fr = GridTrack::AUTO.fr;
    let (rows, columns) = of(r#""a a""b b""c d"1fr"e e"/auto 1fr"#);
    assert_eq!((rows.len(), columns), (4, 2));
    assert_eq!([rows[0].0, rows[1].0, rows[3].0], [fr; 3]);
    assert!(rows[2].0 > 0);
    let (rows, _) = of(r#""a" 10px "b" 20px"#);
    assert_eq!([rows[0].1, rows[1].1], [Length::Px(10), Length::Px(20)]);
    assert_eq!(of("30px 40px / 1fr").0[1].1, Length::Px(40));
}

/// `:has()` looks at everything under a big element, not only at some of it.
#[test]
fn has_sees_a_whole_page() {
    let (mut dom, ids) = doc(&[("body", "", ""), ("p", "", "mark")]);
    for _ in 0..3000 {
        let row = dom.append_element(ids[0], "div", Vec::new());
        dom.append_element(row, "span", Vec::new());
    }
    let sheet = "body:has(.mark) { color: #010203 } body:has(.none) { opacity: 0 }";
    let styles = cascade(&dom, &parse_stylesheet(""), &[parse_stylesheet(sheet)]);
    let style = styles.get(ids[0]).unwrap();
    assert_eq!((style.color, style.opacity), (Color::rgb(1, 2, 3), 255));
}
