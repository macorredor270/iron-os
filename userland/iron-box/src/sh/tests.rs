//! Runs the real shell on the host (it only makes Linux system calls): a table
//! of script and expected standard output. A unit test, because an integration
//! test would make cargo link the freestanding binaries against the host libc.

extern crate std;

use std::{
    format,
    io::Write,
    process::{Command, Stdio},
    string::String,
    vec::Vec,
};

const CASES: &[(&str, &str)] = &[
    ("echo a  'b  c' \"d$((1+2))\"", "a b  c d3\n"),
    (
        "f() { local x=in; echo $1 $x $#; return 3; }; x=out; f p q; echo $? $x",
        "p in 2\n3 out\n",
    ),
    (
        "for i in 1 2 3 4; do [ $i = 2 ] && continue; [ $i = 4 ] && break; echo $i; done",
        "1\n3\n",
    ),
    (
        "set -- a b c; shift; echo $# \"$@\"; for x; do echo $x; done",
        "2 b c\nb\nc\n",
    ),
    (
        "set -e; false || echo ok; if false; then :; fi; false; echo no",
        "ok\n",
    ),
    ("echo a; set -u; echo $nope; echo no", "a\n"),
    ("set -o pipefail; false | true; echo $?", "1\n"),
    (
        "echo \"$(echo $(echo in) `echo tick`)\" \"$(printf 'x\\n\\n')\"",
        "in tick x\n",
    ),
    ("echo $(case a in a) echo yes;; esac)", "yes\n"),
    ("echo ${u:-d} ${u:=e} $u ${u:+f} ${#u}", "d e e f 1\n"),
    ("echo ${x:?boom}; echo no", ""),
    (
        "p=/a/b/c.tar.gz; echo ${p#*/} ${p##*/} ${p%.*} ${p%%.*} ${p/a/z} ${p//\\//:} ${p:1:3} ${p: -2}",
        "a/b/c.tar.gz c.tar.gz /a/b/c.tar /a/b/c /z/b/c.tar.gz :a:b:c.tar.gz a/b gz\n",
    ),
    (
        "i=5; (( i += 2, i++ )); echo $i $((i>7?1:2)) $((2**10)) $((0x1f % 5)) $((0 && (i=0))) $i",
        "8 1 1024 1 0 8\n",
    ),
    (
        "x='a[$(echo bad)]'; (echo $((x+1))); echo \"$x\"",
        "a[$(echo bad)]\n",
    ),
    (
        "v='$(echo bad); echo no'; echo $v; eval 'echo \"$v\"'",
        "$(echo bad); echo no\n$(echo bad); echo no\n",
    ),
    (
        "[ 2 -lt 10 -a -d / ] && echo t; test -z '' && echo e; [ ! -f /nope ] && echo n",
        "t\ne\nn\n",
    ),
    (
        "s='hello world'; [[ $s == hel* && $s != \"hel*\" && -n $s ]] && echo m; [[ $s < z ]] && echo lt",
        "m\nlt\n",
    ),
    (
        "echo {a,b}{1..3} {05..07} '{x,y}' {c..a}",
        "a1 a2 a3 b1 b2 b3 05 06 07 {x,y} c b a\n",
    ),
    (
        "cd /; echo et[c] us? '*' /nonexistent*",
        "etc usr * /nonexistent*\n",
    ),
    (
        "x=v; cat <<A; cat <<'B'; cat <<-C\n$x $((1+1))\nA\n$x\nB\n\ttab\n\tC",
        "v 2\n$x\ntab\n",
    ),
    ("cat <<<\"here $((2+3))\"", "here 5\n"),
    (
        "(x=sub; echo $x); echo ${x:-gone}; { y=grp; }; echo $y",
        "sub\ngone\ngrp\n",
    ),
    (
        "ls /nonexistent 2>&1 | wc -l; { echo o; echo e >&2; } &>/dev/null; echo done",
        "1\ndone\n",
    ),
    (
        "a=(one 'two words' three); a+=(four); echo ${#a[@]} \"${a[1]}\" ${a[-1]} ${!a[@]}; for e in \"${a[@]}\"; do echo \"<$e>\"; done",
        "4 two words four 0 1 2 3\n<one>\n<two words>\n<three>\n<four>\n",
    ),
    (
        "echo 'a b  c d' | { read x y z; echo \"$y|$z\"; }; IFS=: read -ra p <<<a:b::c; echo ${#p[@]}",
        "b|c d\n4\n",
    ),
    (
        "printf '%s=%03d;' a 7 b 9; printf '\\n%-3s|%x %.2s\\n' z 255 abc",
        "a=007;b=009;\nz  |ff ab\n",
    ),
    ("trap 'echo bye' EXIT; echo hi; exit 0", "hi\nbye\n"),
    (
        "trap 'echo got' INT; kill -INT $$; echo after",
        "got\nafter\n",
    ),
    ("alias ll='echo L'\nll x", "L x\n"),
    (
        "type cd; command -v echo; f(){ :; }; type f",
        "cd is a shell builtin\necho\nf is a function\n",
    ),
    (
        "v=1; eval 'v=2'; echo $v; unset v; echo ${v-unset}",
        "2\nunset\n",
    ),
    ("exec echo replaced; echo no", "replaced\n"),
    (
        "(exit 3) & wait $!; echo $?; true & wait; echo $?",
        "3\n0\n",
    ),
    (
        "case b.txt in *.rs|*.txt) echo text;; *) echo other;; esac",
        "text\n",
    ),
    (
        "case a in a) echo 1;& b) echo 2;; c) echo 3;; esac",
        "1\n2\n",
    ),
    ("for ((i=0;i<3;i++)); do printf $i; done; echo", "012\n"),
    (
        "n=0; while true; do n=$((n+1)); ((n>3)) && break; done; until ((n==0)); do ((n--)); done; echo $n",
        "0\n",
    ),
    ("! false && echo yes; false | true && echo p", "yes\np\n"),
    (
        "e=; set -- $e \"$e\" \"$@\"; echo $#; set --; set -- \"$@\"; echo $#",
        "1\n0\n",
    ),
    (
        "down() { (($1 > 0)) && down $(($1 - 1)); }; down 300; echo $?",
        "1\n",
    ),
    ("r() { r; }; r; echo no", ""),
    ("echo 'ñandú €' ${#HOME}", "ñandú € 4\n"),
    ("echo ~ ~/x", "/tmp /tmp/x\n"),
    (
        "/bin/sh -c 'kill -9 $$'; echo $?; /nonexistent; echo $?; /etc/passwd; echo $?",
        "137\n127\n126\n",
    ),
];

pub(crate) fn shell() -> std::path::PathBuf {
    build("iron-shell")
}

/// Builds one of the freestanding binaries so that it can run on the host.
pub(crate) fn build(bin: &str) -> std::path::PathBuf {
    // Cargo locks the target directory, so both tests may call this.
    let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/sh-test");
    let status = Command::new(env!("CARGO"))
        .args(["build", "--release", "--bin", bin])
        .args(["--target", "x86_64-unknown-none", "--target-dir"])
        .arg(&target)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env(
            "RUSTFLAGS",
            "-C linker=rust-lld -C relocation-model=static -C link-arg=-static \
             -C link-arg=--image-base=0x400000",
        )
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .status()
        .unwrap();
    assert!(status.success());
    target.join("x86_64-unknown-none/release").join(bin)
}

#[test]
fn scripts() {
    let shell = shell();
    let mut failed = Vec::new();
    for (script, expected) in CASES {
        let output = Command::new("timeout")
            .arg("10")
            .arg(&shell)
            .args(["-c", script])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/tmp")
            .output()
            .unwrap();
        let got = String::from_utf8_lossy(&output.stdout);
        if got != *expected {
            failed.push(format!(
                "{script:?}\n  got {got:?} ({}) {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Arguments, standard input, expected output and exit status.
#[test]
fn invocation() {
    let shell = shell();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/sh-test/args.sh");
    std::fs::write(&script, "echo ${0##*/} \"$@\"; exit 4\n").unwrap();
    let script = script.to_str().unwrap();
    for (args, input, expected, code) in [
        (
            &["-c", "echo $0 $# $2", "name", "a", "b"][..],
            "",
            "name 2 b\n",
            0,
        ),
        (&["-ec", "false; echo no"], "", "", 1),
        (&["-o", "pipefail", "-c", "false | true"], "", "", 1),
        (&["-c", "nonexistent-command"], "", "", 127),
        (&["-c", "/etc/passwd"], "", "", 126),
        (&["-c", "kill -TERM $$"], "", "", -1),
        (&[script, "x y", "z"], "", "args.sh x y z\n", 4),
        (&["/nonexistent"], "", "", 127),
        (&["-s", "p", "q"], "echo $2 $1\nexit 5\n", "q p\n", 5),
    ] {
        let mut child = Command::new(&shell)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A shell that reads no input may be gone already.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let output = child.wait_with_output().unwrap();
        let got = String::from_utf8_lossy(&output.stdout);
        // Piped input still prints the prompt, as it always has.
        let got: String = got
            .split_inclusive('\n')
            .map(|line| line.rsplit("$ ").next().unwrap())
            .filter(|line| !line.contains('\x1b'))
            .collect();
        assert_eq!(
            (got.as_str(), output.status.code().unwrap_or(-1)),
            (expected, code),
            "{args:?}"
        );
    }
}
