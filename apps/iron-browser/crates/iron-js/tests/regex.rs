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

#[test]
fn protocol_legacy_statics_and_string_properties() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let out = engine
        .eval(
            "class R extends RegExp { exec(s) { const m = super.exec(s); if (m) m[0] = '<' + m[0] + '>'; return m } }
             [ 'a1b2'.replace(new R('\\\\d', 'g'), '$&'), /(o)(b)/.test('foobar') && RegExp.$2 + RegExp.leftContext,
               /^\\p{RGI_Emoji_Flag_Sequence}$/v.test('\\u{1F1EA}\\u{1F1F8}'), 'x'.big() ].join()",
        )
        .unwrap();
    assert_eq!(
        out.to_js_string(engine.heap()),
        "a<1>,bfo,true,<big>x</big>"
    );
}

/// The protocol methods load on first use, after the page may have removed or
/// replaced what they would reach for.
#[test]
fn replace_ignores_patched_globals() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let out = engine
        .eval(
            "const own = /a/; own.exec = function (s) { return RegExp.prototype.exec.call(this, s) };
             delete Array.prototype[Symbol.iterator]; delete Array.prototype.push;
             delete Function.prototype.apply; delete String.prototype.slice;
             delete String.prototype.codePointAt; delete String.prototype.includes;
             Reflect.apply = Math.max = Math.min = Math.trunc = null;
             Object.defineProperty(Array.prototype, 0, { set() { throw new Error('seen') } });
             /a/[Symbol.replace]('1a2', '$`b') + own[Symbol.replace]('1a2', \"$'\")
               + own[Symbol.replace]('1a2', function () { return 'f' })",
        )
        .unwrap();
    assert_eq!(out.to_js_string(engine.heap()), "11b2122\u{31}f2");
}

#[test]
fn last_index_holds_any_value_and_can_be_read_only() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let out = engine
        .eval(
            "const r = /a/g; let asked = 0;
             r.lastIndex = { valueOf() { asked++; return 1 } };
             const found = r.exec('aaa'); const fixed = /a/g;
             Object.defineProperty(fixed, 'lastIndex', { writable: false });
             let error; try { fixed.exec('a') } catch (e) { error = e.name }
             [found.index, r.lastIndex, asked, error].join()",
        )
        .unwrap();
    assert_eq!(out.to_js_string(engine.heap()), "1,2,1,TypeError");
}

#[test]
fn raw_json_is_written_as_it_is() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let out = engine
        .eval(
            "const raw = JSON.rawJSON('1.50');
             let errors = 0; for (const bad of ['', ' 1', '{}', '1 2']) try { JSON.rawJSON(bad) } catch { errors++ }
             [JSON.stringify([raw, { a: raw }, 2]), JSON.isRawJSON(raw), JSON.isRawJSON({ $raw: 1 }),
              Object.keys(raw), Object.isFrozen(raw), errors].join(' ')",
        )
        .unwrap();
    assert_eq!(
        out.to_js_string(engine.heap()),
        "[1.50,{\"a\":1.50},2] true false rawJSON true 4"
    );
}

#[test]
fn groups_nest_as_far_as_the_stack_allows() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let nested =
        "var n = function (d) { return new RegExp('('.repeat(d) + 'a' + ')'.repeat(d)); };";
    engine.eval(nested).unwrap();
    // Debug frames are several times larger.
    let depth = if cfg!(debug_assertions) { 100 } else { 500 };
    let found = engine
        .eval(&format!("n({depth}).exec('a')[{depth}]"))
        .unwrap();
    assert_eq!(found, iron_js::Value::str("a"));
    assert!(engine.eval("n(100000)").is_err());
}
