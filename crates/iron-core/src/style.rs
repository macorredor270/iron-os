//! Visual style of IRON OS consoles: coloured log tags, headers and the
//! shell prompt. Plain ANSI SGR sequences, understood by serial terminals
//! and by the VGA text screen driver (`pc::TextScreen`).

pub const RESET: &str = "\x1b[0m";
pub const BOLD_WHITE: &str = "\x1b[1;97m";
pub const CYAN: &str = "\x1b[1;96m";
pub const YELLOW: &str = "\x1b[1;93m";
pub const GREEN: &str = "\x1b[1;92m";
pub const GREY: &str = "\x1b[90m";

/// IRON Shell prompt: "iron ❯ ".
pub const PROMPT: &str = "\x1b[1;96miron\x1b[0m \x1b[1;93m❯\x1b[0m ";

/// Log tags and their colours. A message starting with one of them (after
/// optional newlines) gets the tag coloured.
const TAGS: &[(&str, &str)] = &[
    ("[OK]", "1;92"),
    ("[PASS]", "1;92"),
    ("[READY]", "1;96"),
    ("[INFO]", "1;94"),
    ("[WARN]", "1;93"),
    ("[FAIL]", "1;91"),
    ("[PANIC]", "1;91"),
    ("[EXCEPTION]", "1;91"),
    ("[HALTED]", "1;91"),
    ("[guardian]", "1;96"),
    ("[process]", "1;95"),
    ("[syscall]", "33"),
];

/// Writes a log message, colouring its leading tag.
pub fn write_log(text: &str, mut out: impl FnMut(&str)) {
    let rest = text.trim_start_matches('\n');
    let lead = &text[..text.len() - rest.len()];
    for (tag, colour) in TAGS {
        if let Some(message) = rest.strip_prefix(tag) {
            out(lead);
            out("\x1b[");
            out(colour);
            out("m");
            out(tag);
            out(RESET);
            out(message);
            return;
        }
    }
    out(text);
}

/// Boot header: "IRON OS · IRON Core <version> · <architecture>".
pub fn write_header(version: &str, architecture: &str, mut out: impl FnMut(&str)) {
    out("\n");
    out(BOLD_WHITE);
    out("IRON OS");
    out(RESET);
    out(GREY);
    out(" · ");
    out(RESET);
    out("IRON Core ");
    out(version);
    out(GREY);
    out(" · ");
    out(RESET);
    out(CYAN);
    out(architecture);
    out(RESET);
    out("\n");
    out(GREY);
    out("────────────────────────────────────────────────────────────");
    out(RESET);
    out("\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::string::String;

    fn styled(text: &str) -> String {
        let mut output = String::new();
        write_log(text, |part| output.push_str(part));
        output
    }

    #[test]
    fn tags_are_coloured_and_text_is_kept() {
        assert_eq!(
            styled("[OK] Memory ready\n"),
            "\x1b[1;92m[OK]\x1b[0m Memory ready\n"
        );
        assert_eq!(
            styled("\n[EXCEPTION] #PF"),
            "\n\x1b[1;91m[EXCEPTION]\x1b[0m #PF"
        );
        assert_eq!(styled("plain text"), "plain text");
        assert_eq!(styled("[UNKNOWN] x"), "[UNKNOWN] x");
    }
}
