//! Differential tests: each line runs with the host's GNU tools and with
//! iron-box in a fresh directory; standard output and exit status must match.
//! Lines starting with `sh:` are run by the IRON shell (against bash).

extern crate std;

use crate::sh::tests::{build, shell};
use std::{format, path::Path, process::Command, string::String, vec::Vec};

const CASES: &str = include_str!("compare.txt");

const FIXTURE: &str = r#"
mkdir -p d/sub empty
printf 'banana\napple\ncherry\napple\n' >f
printf 'one two three\nfour five six\nseven eight nine\n' >words
seq 1 30 >nums
printf 'a:1:x\nb:2:y\nc:3:z\n' >csv
printf 'Hello World\nhello there\nfoo.bar\nfoobar\n' >d/g
printf 'needle in sub\n' >d/sub/h
: >d/.hidden
printf 'bin\0ary\n' >binf
ln -s f link
printf 'no newline' >nonl
printf '10\n9\n100\n2\n' >n
touch -d '2020-01-02 03:04:05 UTC' f words csv n
chmod 755 words
"#;

fn run(dir: &Path, path: &str, shell: &Path, line: &str) -> (i32, Vec<u8>, String) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let ok = Command::new("bash")
        .args(["-c", FIXTURE])
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(ok.success());
    let out = Command::new("timeout")
        .arg("5")
        .arg(shell)
        .args(["-c", line])
        .current_dir(dir)
        .env_clear()
        .env("PATH", path)
        .env("HOME", dir)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        out.stdout,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn like_gnu() {
    let ironbox = build("ironbox");
    let iron_shell = shell();
    let top = std::env::temp_dir().join(format!("iron-compare-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&top);
    let bin = top.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (own, standard, ..) in super::TOOLS {
        for name in [own, standard] {
            let _ = std::os::unix::fs::symlink(&ironbox, bin.join(name));
        }
    }
    let work = top.join("w");
    let gnu_path = "/usr/bin:/bin";
    let iron_path = format!("{}:{gnu_path}", bin.display());
    let bash = Path::new("/bin/bash");
    let mut failed = Vec::new();
    let mut total = 0;
    for line in CASES.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        total += 1;
        let (line, sh) = match line.strip_prefix("sh:") {
            Some(rest) => (rest, iron_shell.as_path()),
            None => (line, bash),
        };
        let gnu = run(&work, gnu_path, bash, line);
        let iron = run(&work, &iron_path, sh, line);
        if (gnu.0, &gnu.1) != (iron.0, &iron.1) {
            let short = |b: &[u8]| {
                let s: String = String::from_utf8_lossy(b).chars().take(160).collect();
                s
            };
            failed.push(format!(
                "### {line}  [gnu {} {:?}]\n    [iron {} {:?}] {}",
                gnu.0,
                short(&gnu.1),
                iron.0,
                short(&iron.1),
                short(iron.2.as_bytes()).trim_end()
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&top);
    std::fs::write(
        concat!(env!("CARGO_MANIFEST_DIR"), "/src/cmd/compare.out"),
        failed.join("\n"),
    )
    .unwrap();
    // A ratchet: lower it with every fix, never raise it.
    const KNOWN: usize = 111;
    assert!(
        failed.len() <= KNOWN,
        "{} of {total} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
