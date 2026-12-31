//! Turns `iron-js/tests/*.rs` into modules of this program: the very same
//! tests, with their own checks, but without `std` and its test harness.

use std::fmt::Write;
use std::path::Path;

/// What needs a file system, other processes or a harness of its own.
const LEFT_OUT: &[&str] = &["bench", "test262"];

const PRELUDE: &str = "#[allow(unused_imports)] use alloc::{borrow::ToOwned, boxed::Box, format, \
     string::{String, ToString}, vec, vec::Vec};\n";

fn main() {
    let tests = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../iron-js/tests");
    println!("cargo::rerun-if-changed={}", tests.display());
    println!("cargo::rerun-if-changed=build.rs");
    let mut files: Vec<_> = std::fs::read_dir(&tests)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "rs"))
        .collect();
    files.sort();
    let (mut modules, mut table) = (String::new(), String::new());
    for path in files {
        let name = path.file_stem().unwrap().to_str().unwrap();
        if LEFT_OUT.contains(&name) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        writeln!(modules, "mod {name} {{\n{PRELUDE}").unwrap();
        let mut is_test = false;
        for line in text.lines() {
            let start = line.trim_start();
            if start.starts_with("//!") || start.starts_with("#[ignore") {
                continue;
            }
            if line == "#[test]" {
                is_test = true;
                continue;
            }
            if start.starts_with("#[cfg_attr(feature = \"gc-stress\", ignore") {
                if std::env::var_os("CARGO_FEATURE_GC_STRESS").is_some() {
                    is_test = false;
                    modules.push_str("#[allow(dead_code)]\n");
                }
                continue;
            }
            if is_test
                && let Some(rest) = line.strip_prefix("fn ")
                && let Some((test, _)) = rest.split_once('(')
            {
                is_test = false;
                writeln!(table, "    (\"{name}::{test}\", {name}::{test}),").unwrap();
                modules.push_str("pub ");
            }
            let line = line.replace("std::", "crate::std::").replace(
                "include_str!(\"",
                &format!("include_str!(\"{}/", tests.display()),
            );
            modules.push_str(&line);
            modules.push('\n');
        }
        modules.push_str("}\n");
    }
    let bench = std::fs::read_to_string(tests.join("bench.rs")).unwrap();
    let from = bench.find("const WORKLOADS").expect("the workloads");
    let to = from + bench[from..].find("\n];").expect("their end") + 3;
    let text = format!(
        "{modules}\npub const TESTS: &[(&str, fn())] = &[\n{table}];\n{}\n",
        &bench[from..to]
    );
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::write(Path::new(&out).join("suite.rs"), text).unwrap();
}
