use iron_js::regex::Regex;

/// The match and its captures as text, `-` for a group that did not match.
fn exec(source: &str, flags: &str, text: &str) -> Option<Vec<String>> {
    let found = Regex::new(source, flags).unwrap().find(text, 0)?;
    let slice = |(start, end): (usize, usize)| text.chars().skip(start).take(end - start).collect();
    Some(
        (0..=found.groups.len())
            .map(|i| found.group(i).map_or_else(|| "-".into(), slice))
            .collect(),
    )
}

#[test]
fn order_and_laziness() {
    assert_eq!(exec("a|ab", "", "abc").unwrap(), ["a"]);
    assert_eq!(exec("<.*?>", "", "<a><b>").unwrap(), ["<a>"]);
    assert_eq!(
        exec(r"(z)((a+)?(b+)?(c))*", "", "zaacbbbcac").unwrap(),
        ["zaacbbbcac", "z", "ac", "a", "-", "c"]
    );
}

#[test]
fn lookaround_and_names() {
    assert_eq!(
        exec(r"(?<=(\d+)(\d+))$", "", "1053").unwrap(),
        ["", "1", "053"]
    );
    assert_eq!(
        exec(r"(?:(?<n>a)|(?<n>b))\k<n>", "", "bb").unwrap(),
        ["bb", "-", "b"]
    );
    assert!(exec(r"a(?!b)", "", "ab").is_none());
}

#[test]
fn classes_case_and_modifiers() {
    assert_eq!(exec(r"[\p{L}--[a-z]]+", "v", "abΩД").unwrap(), ["ΩД"]);
    assert_eq!(exec("(?i:σ)+", "", "ΣςσX").unwrap(), ["Σςσ"]);
}

#[test]
fn errors_and_runaway_patterns() {
    assert_eq!(
        Regex::new("(a", "g").unwrap_err(),
        "SyntaxError: Invalid regular expression: /(a/g: Unterminated group"
    );
    assert!(Regex::new(&"(".repeat(100_000), "").is_err());
    assert!(Regex::new("a", "gg").is_err());
    assert!(exec("(a+)+b", "", &"a".repeat(40)).is_none());
}
