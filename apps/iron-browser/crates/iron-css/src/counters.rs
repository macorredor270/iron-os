//! CSS counters: numbers what `content: counter()` shows, in tree order.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use iron_dom::{Document, NodeId};

use crate::cascade::StyleMap;
use crate::style::{ComputedStyle, Display};

/// Surrounds a counter call left in a generated text.
pub(crate) const CALL: char = '\u{1}';
/// Separates its name, list style and the separator of `counters()`.
pub(crate) const PART: char = '\u{2}';

/// The counters in scope, outermost first.
type Stack = Vec<(String, i32)>;

/// Replaces every counter call in the generated texts of `map`.
pub(crate) fn number(doc: &Document, map: &mut StyleMap) {
    if !map.pseudo_texts().any(|t| t.contains(CALL)) {
        return;
    }
    let mut stack = Stack::new();
    // A node to enter, or what was in scope before one's children.
    enum Step {
        Enter(NodeId, usize),
        Leave(NodeId, usize),
    }
    let mut todo: Vec<Step> = alloc::vec![Step::Leave(Document::ROOT, 0)];
    let children = |id| doc.children(id).iter().rev();
    todo.extend(children(Document::ROOT).map(|&c| Step::Enter(c, 0)));
    while let Some(step) = todo.pop() {
        match step {
            Step::Enter(node, siblings) => {
                let Some(style) = map.get(node) else { continue };
                if style.display == Display::None {
                    continue;
                }
                count(style, &mut stack, siblings);
                let mark = stack.len();
                generate(map, node, false, &mut stack, mark);
                todo.push(Step::Leave(node, mark));
                todo.extend(children(node).map(|&c| Step::Enter(c, mark)));
            }
            Step::Leave(node, mark) => {
                generate(map, node, true, &mut stack, mark);
                stack.truncate(mark);
            }
        }
    }
}

fn generate(map: &mut StyleMap, node: NodeId, after: bool, stack: &mut Stack, siblings: usize) {
    let Some((style, text)) = map.pseudo_mut(node, after) else {
        return;
    };
    if style.display == Display::None {
        return;
    }
    count(style, stack, siblings);
    if !text.contains(CALL) {
        return;
    }
    let mut out = String::new();
    for (i, piece) in text.split(CALL).enumerate() {
        if i % 2 == 0 {
            out.push_str(piece);
            continue;
        }
        let mut parts = piece.split(PART);
        let name = parts.next().unwrap_or("");
        let list = parts.next().unwrap_or("");
        let mut values = stack.iter().filter(|c| c.0 == name).map(|c| c.1);
        match parts.next() {
            Some(separator) => {
                let all: Vec<_> = values.map(|v| shown(v, list)).collect();
                if all.is_empty() {
                    out.push_str(&shown(0, list));
                }
                out.push_str(&all.join(separator));
            }
            None => out.push_str(&shown(values.next_back().unwrap_or(0), list)),
        }
    }
    *text = out;
}

/// Applies `counter-reset`, `-increment` and `-set`. `siblings` is where the
/// instances made by earlier siblings start.
fn count(style: &ComputedStyle, stack: &mut Stack, siblings: usize) {
    for (kind, value) in style.counters.iter().enumerate() {
        let Some(value) = value else { continue };
        let mut words = value.split_ascii_whitespace().peekable();
        while let Some(name) = words.next() {
            if name == "none" {
                continue;
            }
            let number = words.peek().and_then(|w| w.parse::<i32>().ok());
            if number.is_some() {
                words.next();
            }
            let number = number.unwrap_or(i32::from(kind == 1));
            let found = stack.iter().rposition(|c| c.0 == name);
            match found {
                // A sibling's reset is replaced, an ancestor's is nested in.
                Some(i) if kind == 0 && i >= siblings => stack[i].1 = number,
                Some(i) if kind == 1 => stack[i].1 = stack[i].1.saturating_add(number),
                Some(i) if kind == 2 => stack[i].1 = number,
                _ => stack.push((name.to_string(), number)),
            }
        }
    }
}

/// `n` in the list style `list`; decimal for unknown ones and out of range.
fn shown(n: i32, list: &str) -> String {
    match list {
        "none" => String::new(),
        "disc" => "\u{2022}".to_string(),
        "circle" => "\u{25e6}".to_string(),
        "square" => "\u{25aa}".to_string(),
        "decimal-leading-zero" if (-9..10).contains(&n) => {
            let sign = if n < 0 { "-" } else { "" };
            alloc::format!("{sign}0{}", n.unsigned_abs())
        }
        "lower-alpha" | "lower-latin" if n > 0 => letters(n),
        "upper-alpha" | "upper-latin" if n > 0 => letters(n).to_ascii_uppercase(),
        "lower-roman" if (1..4000).contains(&n) => roman(n),
        "upper-roman" if (1..4000).contains(&n) => roman(n).to_ascii_uppercase(),
        _ => n.to_string(),
    }
}

fn letters(mut n: i32) -> String {
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(char::from(b'a' + (n % 26) as u8));
        n /= 26;
    }
    out.into_iter().rev().collect()
}

fn roman(mut n: i32) -> String {
    let steps = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for (value, digits) in steps {
        while n >= value {
            out.push_str(digits);
            n -= value;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn list_styles() {
        assert_eq!(super::shown(28, "upper-alpha"), "AB");
        assert_eq!(super::shown(1994, "lower-roman"), "mcmxciv");
        assert_eq!(super::shown(7, "decimal-leading-zero"), "07");
    }

    #[test]
    fn nested_counters_follow_the_tree() {
        let mut d = iron_dom::Document::new();
        let add = |d: &mut iron_dom::Document, p, tag| d.append_element(p, tag, Default::default());
        let ol = add(&mut d, iron_dom::Document::ROOT, "ol");
        add(&mut d, ol, "li");
        add(&mut d, ol, "s");
        let second = add(&mut d, ol, "li");
        let inner = add(&mut d, second, "ol");
        let deep = add(&mut d, inner, "li");
        let sheet = crate::parse_stylesheet(
            "ol{counter-reset:n}li,s{counter-increment:n}s{display:none}\
             li::before{content:counters(n,'.')}",
        );
        let map = crate::cascade(&d, &sheet, &[]);
        assert_eq!(map.pseudo(deep, false).unwrap().1, "2.1");
    }
}
