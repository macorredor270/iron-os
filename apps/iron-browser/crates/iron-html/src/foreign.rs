//! What is different in SVG and MathML: names in mixed case, and which
//! elements hold HTML again.

use alloc::string::String;
use iron_dom::Namespace as Ns;

/// HTML start tags that end the SVG or MathML they come in.
pub(crate) const BREAKOUT: &[&str] = &[
    "b",
    "big",
    "blockquote",
    "body",
    "br",
    "center",
    "code",
    "dd",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "hr",
    "i",
    "img",
    "li",
    "listing",
    "menu",
    "meta",
    "nobr",
    "ol",
    "p",
    "pre",
    "ruby",
    "s",
    "small",
    "span",
    "strike",
    "strong",
    "sub",
    "sup",
    "table",
    "tt",
    "u",
    "ul",
    "var",
];

/// SVG elements whose names have capitals.
const SVG_TAGS: &[&str] = &[
    "altGlyph",
    "altGlyphDef",
    "altGlyphItem",
    "animateColor",
    "animateMotion",
    "animateTransform",
    "clipPath",
    "feBlend",
    "feColorMatrix",
    "feComponentTransfer",
    "feComposite",
    "feConvolveMatrix",
    "feDiffuseLighting",
    "feDisplacementMap",
    "feDistantLight",
    "feDropShadow",
    "feFlood",
    "feFuncA",
    "feFuncB",
    "feFuncG",
    "feFuncR",
    "feGaussianBlur",
    "feImage",
    "feMerge",
    "feMergeNode",
    "feMorphology",
    "feOffset",
    "fePointLight",
    "feSpecularLighting",
    "feSpotLight",
    "feTile",
    "feTurbulence",
    "foreignObject",
    "glyphRef",
    "linearGradient",
    "radialGradient",
    "textPath",
];

/// SVG attributes whose names have capitals.
const SVG_ATTRIBUTES: &[&str] = &[
    "attributeName",
    "attributeType",
    "baseFrequency",
    "baseProfile",
    "calcMode",
    "clipPathUnits",
    "diffuseConstant",
    "edgeMode",
    "filterUnits",
    "glyphRef",
    "gradientTransform",
    "gradientUnits",
    "kernelMatrix",
    "kernelUnitLength",
    "keyPoints",
    "keySplines",
    "keyTimes",
    "lengthAdjust",
    "limitingConeAngle",
    "markerHeight",
    "markerUnits",
    "markerWidth",
    "maskContentUnits",
    "maskUnits",
    "numOctaves",
    "pathLength",
    "patternContentUnits",
    "patternTransform",
    "patternUnits",
    "pointsAtX",
    "pointsAtY",
    "pointsAtZ",
    "preserveAlpha",
    "preserveAspectRatio",
    "primitiveUnits",
    "refX",
    "refY",
    "repeatCount",
    "repeatDur",
    "requiredExtensions",
    "requiredFeatures",
    "specularConstant",
    "specularExponent",
    "spreadMethod",
    "startOffset",
    "stdDeviation",
    "stitchTiles",
    "surfaceScale",
    "systemLanguage",
    "tableValues",
    "targetX",
    "targetY",
    "textLength",
    "viewBox",
    "viewTarget",
    "xChannelSelector",
    "yChannelSelector",
    "zoomAndPan",
];

pub(crate) fn svg_tag(name: &str) -> &str {
    SVG_TAGS
        .iter()
        .find(|tag| tag.eq_ignore_ascii_case(name))
        .copied()
        .unwrap_or(name)
}

pub(crate) fn fix_attribute(name: &mut String, ns: Ns) {
    let names: &[&str] = match ns {
        Ns::Svg => SVG_ATTRIBUTES,
        Ns::MathMl => &["definitionURL"],
        Ns::Html | Ns::Xml => &[],
    };
    if let Some(right) = names.iter().find(|n| n.eq_ignore_ascii_case(name)) {
        *name = String::from(*right);
    }
}

/// Elements whose content is HTML again.
pub(crate) fn holds_html(ns: Ns, name: &str) -> bool {
    ns == Ns::Svg && matches!(name, "foreignObject" | "desc" | "title")
}

/// Foreign elements that count as "special" and end every scope.
pub(crate) fn ends_scope((ns, name): (Ns, &str)) -> bool {
    holds_html(ns, name)
        || (ns == Ns::MathMl
            && matches!(name, "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml"))
}
