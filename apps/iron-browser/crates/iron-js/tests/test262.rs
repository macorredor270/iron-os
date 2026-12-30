//! ECMAScript conformance run over a local test262 checkout (never vendored).
//!
//! `cargo test --release -p iron-js --test test262 -- --ignored --nocapture`
//!
//! `TEST262_DIR` defaults to `~/.cache/iron-test262`; without it the test
//! does nothing. `TEST262_FILTER` keeps only paths containing that text.
//! Only the `.js` files are read and fed to `iron-js`. Each shard runs in a
//! child process so that a stack overflow, abort or hang costs one test.
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = path.to_string_lossy().into_owned();
        if path.is_dir() {
            collect(&path, out);
        } else if name.ends_with(".js") && !name.ends_with("_FIXTURE.js") {
            out.push(path);
        }
    }
}

/// The items of `key: [a, b]` or of a `key:` block list in the frontmatter.
fn list(meta: &str, key: &str) -> Vec<String> {
    let mut lines = meta.lines().skip_while(|line| !line.starts_with(key));
    let Some(first) = lines.next() else {
        return Vec::new();
    };
    let rest = first[key.len()..].trim();
    if let Some(inline) = rest.strip_prefix('[') {
        return inline
            .trim_end_matches(']')
            .split(',')
            .map(|item| item.trim().to_string())
            .collect();
    }
    lines
        .map_while(|line| line.trim().strip_prefix("- "))
        .map(str::to_string)
        .collect()
}

/// A thrown object says what it is through `name` and `message`.
fn describe(engine: &mut iron_js::Engine, error: iron_js::JsError) -> String {
    let Some(iron_js::Value::Object(thrown)) = error.thrown else {
        return error.message;
    };
    if error.message != "[object Object]" {
        return error.message;
    }
    let message = engine.heap().get_property(thrown, "message");
    message.to_js_string(engine.heap()).to_string()
}

/// The name of the constructor of what was thrown.
fn class_of(engine: &mut iron_js::Engine, error: &iron_js::JsError) -> String {
    let Some(thrown) = &error.thrown else {
        return String::new();
    };
    let Ok(constructor) = engine.read(thrown, "constructor") else {
        return String::new();
    };
    engine
        .read(&constructor, "name")
        .map_or(String::new(), |n| n.to_js_string(engine.heap()))
}

/// A module's key is its path; `specifier` is relative to the importer.
fn load(_: &mut iron_js::Engine, specifier: &str, from: &str) -> Result<(String, String), String> {
    let joined = Path::new(from)
        .parent()
        .unwrap_or(Path::new("/"))
        .join(specifier);
    let path: PathBuf = joined.components().collect();
    let source = std::fs::read_to_string(&path).map_err(|_| format!("no module {specifier}"))?;
    Ok((path.to_string_lossy().into_owned(), source))
}

struct Test<'a> {
    root: &'a Path,
    path: &'a Path,
    source: String,
    meta: String,
    flags: Vec<String>,
}

impl Test<'_> {
    fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }

    fn field(&self, key: &str) -> &str {
        self.meta
            .lines()
            .find_map(|line| line.trim().strip_prefix(key))
            .map_or("", str::trim)
    }

    /// One run in one mode. `exact` also checks when a negative test fails.
    fn run(&self, strict: bool, exact: bool) -> Result<(), String> {
        let module = self.has("module");
        let negative = self.meta.lines().any(|line| line.starts_with("negative:"));
        let phase = self.field("phase:");
        // A script that must not parse would say so if it ran.
        let early = exact && negative && phase == "parse" && !module;
        // Nothing may go before a raw script: it would end its directive prologue.
        let guard = early && !self.has("raw");
        let mut harness = String::new();
        if !self.has("raw") {
            harness.push_str("function print(s) { console.log(s) }\n");
            let mut includes = vec!["assert.js".to_string(), "sta.js".to_string()];
            if self.has("async") {
                includes.push("doneprintHandle.js".to_string());
            }
            includes.extend(list(&self.meta, "includes:"));
            // The host hooks the engine can honour.
            harness.push_str(
                "var $262 = { detachArrayBuffer: function (b) { b.transfer() }, \
                 evalScript: $evalScript };\n",
            );
            for name in includes {
                let file = self.root.join("harness").join(&name);
                harness
                    .push_str(&std::fs::read_to_string(file).map_err(|e| format!("{name}: {e}"))?);
                harness.push('\n');
            }
        }
        let mut engine = iron_js::Engine::new(iron_js::Limits {
            max_steps: 200_000_000,
            max_memory: 600_000,
            ..iron_js::Limits::default()
        });
        engine.define_native("$evalScript", |engine, _, args| {
            let source = args.first().map(|v| v.to_js_string(engine.heap()));
            engine.eval_script(&source.unwrap_or_default())
        });
        let name = self.path.to_string_lossy();
        engine
            .set_module_loader(load, &name)
            .map_err(|e| e.to_string())?;
        let result = if module {
            engine
                .eval(&harness)
                .and_then(|_| engine.eval_module(&name, &self.source))
        } else {
            let mut code = String::new();
            if strict {
                code.push_str("\"use strict\";\n");
            }
            if guard {
                code.push_str("throw '$DONOTEVALUATE';\n");
            } else {
                code.push_str(&harness);
            }
            code.push_str(&self.source);
            engine.eval(&code).map(|_| ())
        };
        if negative {
            let kind = self.field("type:");
            return match result {
                Ok(()) => Err("negative test did not fail".into()),
                Err(e) if early && e.thrown.is_some() => {
                    Err(format!("not an early error: {}", e.message))
                }
                Err(e)
                    if !early
                        && (phase == "runtime" || (exact && phase == "resolution"))
                        && !e.message.contains(kind)
                        && !class_of(&mut engine, &e).contains(kind) =>
                {
                    Err(format!("wrong error: {}", e.message))
                }
                Err(_) => Ok(()),
            };
        }
        result.map_err(|e| describe(&mut engine, e))?;
        if self.has("async") {
            let logs = engine.take_logs();
            if !logs.iter().any(|l| l.contains("Test262:AsyncTestComplete")) {
                return Err(logs
                    .first()
                    .cloned()
                    .unwrap_or("async never finished".into()));
            }
        }
        Ok(())
    }
}

/// `P`, `F…` or `O…`: passed as the runner used to count (one mode, any
/// early error) but not as INTERPRETING.md asks.
fn run(root: &Path, path: &Path) -> String {
    let Ok(source) = std::fs::read_to_string(path) else {
        return "Funreadable".into();
    };
    let meta = source
        .split_once("/*---")
        .and_then(|(_, rest)| rest.split_once("---*/"))
        .map_or(String::new(), |(meta, _)| meta.to_string());
    let flags = list(&meta, "flags:");
    let test = Test {
        root,
        path,
        source,
        meta,
        flags,
    };
    let first = test.has("onlyStrict");
    let once = first || ["noStrict", "raw", "module"].iter().any(|f| test.has(f));
    let mut honest = test.run(first, true);
    if honest.is_ok() && !once {
        honest = test
            .run(true, true)
            .map_err(|why| format!("strict mode: {why}"));
    }
    match honest {
        Ok(()) => "P".into(),
        Err(why) => {
            let old = !test.has("module") && test.run(first, false).is_ok();
            format!("{}{why}", if old { "O" } else { "F" })
        }
    }
}

fn child(root: &Path, list_file: &str, from: usize) {
    let files = std::fs::read_to_string(list_file).unwrap();
    for (index, file) in files.lines().enumerate().skip(from) {
        let outcome = std::panic::catch_unwind(|| run(root, Path::new(file)));
        let line = outcome.map_or("Fpanic".into(), |line| line.replace('\n', " "));
        println!("\n@{index} {line}");
        std::io::stdout().flush().unwrap();
    }
}

/// Runs one shard, restarting the child after each crash or hang.
fn shard(list_file: &Path, len: usize) -> Vec<String> {
    let mut results: Vec<String> = Vec::with_capacity(len);
    while results.len() < len {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "test262", "--nocapture"])
            .env("TEST262_LIST", list_file)
            .env("TEST262_FROM", results.len().to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let output = BufReader::new(process.stdout.take().unwrap());
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line).into_owned();
                if line.starts_with('@') && send.send(line).is_err() {
                    break;
                }
            }
        });
        let why = loop {
            if results.len() == len {
                break None;
            }
            match receive.recv_timeout(TIMEOUT) {
                Ok(line) => results.push(line.split_once(' ').map_or("F", |p| p.1).to_string()),
                Err(mpsc::RecvTimeoutError::Timeout) => break Some("Ftimeout"),
                Err(mpsc::RecvTimeoutError::Disconnected) => break Some("Fcrash"),
            }
        };
        let _ = process.kill();
        let _ = process.wait();
        results.extend(why.map(String::from));
    }
    results
}

#[test]
#[ignore = "minutes long; needs a test262 checkout"]
fn test262() {
    let root = std::env::var("TEST262_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache/iron-test262")
        });
    if let Ok(list_file) = std::env::var("TEST262_LIST") {
        let from = std::env::var("TEST262_FROM").unwrap().parse().unwrap();
        let worker = std::thread::Builder::new().stack_size(8 << 20);
        worker
            .spawn(move || child(&root, &list_file, from))
            .unwrap()
            .join()
            .unwrap();
        return;
    }
    if !root.join("test").is_dir() {
        println!("test262 not found at {}: skipped", root.display());
        return;
    }
    let filter = std::env::var("TEST262_FILTER").unwrap_or_default();
    let mut files = Vec::new();
    for top in ["language", "built-ins", "annexB"] {
        collect(&root.join("test").join(top), &mut files);
    }
    files.retain(|f| f.to_string_lossy().contains(&filter));
    files.sort();
    // Four at most: the machine is shared, and a loaded one times tests out.
    let jobs = std::thread::available_parallelism().map_or(4, |n| n.get().min(4));
    let work = std::env::temp_dir().join(format!("iron-test262-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    // Dealt like cards: slow tests sit in the same folders, so a shard of
    // consecutive files would keep one core busy long after the rest finish.
    let chunks: Vec<Vec<&PathBuf>> = (0..jobs)
        .map(|i| files.iter().skip(i).step_by(jobs).collect())
        .collect();
    let results: Vec<Vec<String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .iter()
            .enumerate()
            .map(|(i, chunk)| {
                let list_file = work.join(i.to_string());
                let lines: Vec<_> = chunk.iter().map(|f| f.to_string_lossy()).collect();
                std::fs::write(&list_file, lines.join("\n")).unwrap();
                scope.spawn(move || shard(&list_file, chunk.len()))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    std::fs::remove_dir_all(&work).unwrap();

    let mut folders: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut failures = String::new();
    let (mut old_passed, mut old_total) = (0, 0);
    for (index, file) in files.iter().enumerate() {
        let result = &results[index % jobs][index / jobs];
        let relative = file.strip_prefix(root.join("test")).unwrap();
        let folder: PathBuf = relative.components().take(2).collect();
        let count = folders.entry(folder.display().to_string()).or_default();
        count.1 += 1;
        // What the runner counted before: no modules, no annexB, one mode.
        let module = std::fs::read_to_string(file).is_ok_and(|s| {
            s.split_once("---*/")
                .is_some_and(|(meta, _)| list(meta, "flags:").iter().any(|f| f == "module"))
        });
        if !module && !relative.starts_with("annexB") {
            old_total += 1;
            old_passed += usize::from(result == "P" || result.starts_with('O'));
        }
        if result == "P" {
            count.0 += 1;
        } else {
            failures.push_str(&format!("{}\t{}\n", relative.display(), &result[1..]));
            *reasons
                .entry(result.chars().skip(1).take(70).collect())
                .or_default() += 1;
        }
    }
    // Every failing path with its reason: `TEST262_FAILS=file`, or the
    // repository's ignored `build/` directory.
    let path = std::env::var("TEST262_FAILS").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../build/test262-fails.txt"
        )
        .into()
    });
    if let Err(error) = std::fs::write(&path, &failures) {
        println!("failure list not written to {path}: {error}");
    }
    let (mut passed, mut total) = (0, 0);
    for (folder, (p, t)) in &folders {
        println!("{p:6} / {t:<6} {folder}");
        passed += p;
        total += t;
    }
    let mut reasons: Vec<_> = reasons.into_iter().collect();
    reasons.sort_by_key(|r| std::cmp::Reverse(r.1));
    println!("--- most common failures");
    for (why, count) in reasons.iter().take(40) {
        println!("{count:6}  {why}");
    }
    let percent = 100.0 * passed as f64 / total.max(1) as f64;
    println!("test262 all, both modes: {passed} / {total} ({percent:.1}%)");
    let percent = 100.0 * old_passed as f64 / old_total.max(1) as f64;
    println!(
        "test262 old count (language+built-ins, one mode): {old_passed} / {old_total} ({percent:.1}%)"
    );
}
