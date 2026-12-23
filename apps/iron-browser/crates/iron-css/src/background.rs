//! `url()` background layers. The style keeps a hash of each URL so that it
//! stays `Copy`; [`crate::StyleMap::image_urls`] maps the hashes back.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::{ComputedStyle, Length, area_hash, parse_gradient, parse_position, split_outside};

/// Image layers kept per box; further ones are dropped.
pub const MAX_LAYERS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundSize {
    /// Width and height; `auto` keeps the image's ratio.
    Lengths([Length; 2]),
    Cover,
    Contain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundLayer {
    /// Key into [`crate::StyleMap::image_urls`]; 0 for no image.
    pub image: u32,
    pub size: BackgroundSize,
    pub position: [Length; 2],
    pub repeat: [bool; 2],
}

impl BackgroundLayer {
    pub const NONE: BackgroundLayer = BackgroundLayer {
        image: 0,
        size: BackgroundSize::Lengths([Length::Auto; 2]),
        position: [Length::Percent(0); 2],
        repeat: [true; 2],
    };
}

/// The address inside the first `url(…)` of `text`.
fn url_in(text: &str) -> Option<&str> {
    let start = text.to_ascii_lowercase().find("url(")? + 4;
    let rest = text[start..].trim_start();
    let inner = match rest.chars().next()? {
        quote @ ('"' | '\'') => rest[1..].split(quote).next()?,
        _ => rest.split(')').next()?.trim(),
    };
    (!inner.is_empty()).then_some(inner)
}

pub(crate) fn collect_urls(value: &str, urls: &mut BTreeMap<u32, String>) {
    for layer in split_outside(value, |c| c == ',') {
        if let Some(url) = url_in(layer) {
            urls.entry(area_hash(url))
                .or_insert_with(|| String::from(url));
        }
    }
}

fn parse_size(text: &str, em: i32) -> BackgroundSize {
    let mut words = text.split_ascii_whitespace();
    let first = words.next().unwrap_or("auto");
    match first {
        "cover" => BackgroundSize::Cover,
        "contain" => BackgroundSize::Contain,
        _ => {
            let length = |w: &str| crate::parse_length(w, em, true).unwrap_or(Length::Auto);
            BackgroundSize::Lengths([length(first), words.next().map_or(Length::Auto, length)])
        }
    }
}

fn parse_repeat(word: &str) -> Option<[bool; 2]> {
    Some(match word {
        "repeat" => [true, true],
        "no-repeat" => [false, false],
        "repeat-x" => [true, false],
        "repeat-y" => [false, true],
        _ => return None,
    })
}

/// Applies `background`, `background-image`, `-size`, `-position` or
/// `-repeat` to the image layers and to where the gradient sits.
pub(crate) fn apply_layers(style: &mut ComputedStyle, name: &str, value: &str, em: i32) {
    let items: Vec<&str> = split_outside(value, |c| c == ',');
    if items.is_empty() {
        return;
    }
    if name == "background" || name == "background-image" {
        let mut layers = [BackgroundLayer::NONE; MAX_LAYERS];
        let mut used = 0;
        let mut gradient_at = None;
        for (at, item) in items.iter().enumerate() {
            if item.to_ascii_lowercase().contains("linear-gradient(") {
                gradient_at.get_or_insert((at, used));
                if let Some(g) = parse_gradient(item) {
                    style.gradient = Some(g);
                }
                continue;
            }
            let Some(url) = url_in(item).filter(|_| used < MAX_LAYERS) else {
                continue;
            };
            let layer = &mut layers[used];
            layer.image = area_hash(url);
            used += 1;
            if name == "background" {
                // `<position> / <size> <repeat>` among the other words.
                let lower = item.to_ascii_lowercase();
                let words = split_outside(&lower, |c| c.is_ascii_whitespace() || c == '/');
                let mut position = String::new();
                for word in &words {
                    if let Some(repeat) = parse_repeat(word) {
                        layer.repeat = repeat;
                    } else if matches!(*word, "left" | "right" | "top" | "bottom" | "center")
                        || crate::parse_length(word, em, false).is_some()
                    {
                        position.push_str(word);
                        position.push(' ');
                    }
                }
                if let Some((before, size)) =
                    lower.rsplit_once('/').filter(|_| !position.is_empty())
                    && !before.ends_with([':', '/'])
                    && !size.contains(')')
                {
                    layer.size = parse_size(size.trim(), em);
                }
                if !position.is_empty() {
                    layer.position = parse_position(&position, em);
                }
            }
        }
        if gradient_at.is_none() && name == "background-image" {
            style.gradient = None;
        }
        style.gradient_on_top = gradient_at.is_some_and(|(_, urls_before)| urls_before == 0);
        style.layers = layers;
        return;
    }
    // Longer image lists repeat the values given.
    for (layer, item) in style.layers.iter_mut().zip(items.iter().cycle()) {
        let item = item.to_ascii_lowercase();
        match name {
            "background-size" => layer.size = parse_size(&item, em),
            "background-position" => layer.position = parse_position(&item, em),
            "background-repeat" => {
                if let Some(repeat) = parse_repeat(&item) {
                    layer.repeat = repeat;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_from_shorthand_and_longhands() {
        let mut style = ComputedStyle::INITIAL;
        apply_layers(
            &mut style,
            "background",
            "linear-gradient(red, blue), url('A.png') center / cover no-repeat",
            16,
        );
        assert!(style.gradient_on_top);
        assert_eq!(style.layers[0].image, area_hash("A.png"));
        assert_eq!(style.layers[0].size, BackgroundSize::Cover);
        assert_eq!(style.layers[0].repeat, [false, false]);
        apply_layers(&mut style, "background-repeat", "repeat-x", 16);
        assert_eq!(style.layers[0].repeat, [true, false]);
    }
}
