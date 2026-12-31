//! From source text to bytecode, over a folder of real scripts:
//!
//! `FRONT_JS=dir cargo test --release -p iron-js --test front -- --ignored --nocapture`
//!
//! Every folder in `dir` is a site. `FRONT_DUMP=file` writes a line for each
//! script with a hash of all its bytecode, or its error, instead of timing:
//! two builds that agree on those lines compile the same.
use iron_js::bytecode::{Chunk, Constant, FunctionProto, Op};
use iron_js::compiler::Compiler;
use iron_js::parser;
use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

struct Counting;

static ALLOCS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);

// SAFETY: hands everything on to the system's allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(layout.size() as u64, Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        unsafe { System.dealloc(at, layout) }
    }
    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        BYTES.fetch_add(size as u64, Relaxed);
        unsafe { System.realloc(at, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const STACK: usize = 768 * 1024;

fn floor() -> usize {
    let here = 0u8;
    std::ptr::from_ref(std::hint::black_box(&here)) as usize - STACK
}

fn scripts(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            scripts(&path, out);
        } else if path.extension().is_some_and(|e| e == "js") {
            out.push(path);
        }
    }
}

/// Compiles `source` as a script or else as a module.
fn compile(source: &str) -> Result<Chunk, iron_js::JsError> {
    let failed = match parser::parse(source) {
        Ok(program) => match Compiler::compile_program(&program, floor()) {
            Ok(chunk) => return Ok(chunk),
            Err(error) => error,
        },
        Err(error) => error,
    };
    if !source.contains("import") && !source.contains("export") {
        return Err(failed);
    }
    Compiler::compile_module(parser::parse_module(source)?)
}

/// With `FRONT_TEXT` set, what is hashed is kept, too.
struct Hash(DefaultHasher, Option<String>);

impl std::fmt::Write for Hash {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.0.write(text.as_bytes());
        if let Some(kept) = &mut self.1 {
            kept.push_str(text);
        }
        Ok(())
    }
}

/// An instruction without what depends on the functions inside being compiled
/// already: which locals are registers, and what was fused because of it.
fn plain(op: Op) -> Op {
    match op {
        Op::GetReg(slot)
        | Op::RegConst(slot, _)
        | Op::RegOperand(slot)
        | Op::RegReg(slot, _)
        | Op::Bump(slot, ..) => Op::GetLocal(slot),
        Op::This => Op::GetLocal(0),
        Op::SetReg(slot) | Op::PopReg(slot) => Op::SetLocal(slot),
        Op::ConstOperand(index) | Op::GetField(index) => Op::Const(index),
        other => other,
    }
}

fn dump_chunk(chunk: &Chunk, out: &mut Hash) {
    for op in &chunk.code {
        let _ = write!(out, "{:?},", plain(*op));
    }
    for env in &chunk.loop_envs {
        let mut copy = env.copy.clone();
        copy.sort_unstable();
        let _ = write!(out, "{}/{}/{copy:?}", env.start, env.end);
    }
    let _ = write!(
        out,
        "{}/{}/{}/{:?}/{}{:?}",
        chunk.n_locals, chunk.n_params, chunk.simple, chunk.name, chunk.at, chunk.let_slots,
    );
    for constant in &chunk.constants {
        match constant {
            Constant::Function(proto) => dump_function(proto, out),
            other => {
                let _ = write!(out, "{other:?}");
            }
        }
    }
}

fn dump_function(proto: &FunctionProto, out: &mut Hash) {
    if let Some(lazy) = &proto.lazy {
        // What it says of itself before it is compiled has to be true.
        let said = |p: &FunctionProto| {
            (
                (p.is_arrow, p.is_generator, p.is_async, p.strict),
                (p.length, p.span.clone(), p.chunk.name.clone()),
                (p.chunk.n_params, p.chunk.at),
            )
        };
        match Compiler::compile_deferred(proto, lazy, floor()) {
            Ok(full) => {
                assert_eq!(said(proto), said(&full));
                dump_function(&full, out);
            }
            Err(error) => {
                let _ = write!(out, "{error:?}");
            }
        }
        return;
    }
    let _ = write!(
        out,
        "{:?}{}{}{}{}{}{}{}/{}{:?}{:?}",
        proto.span,
        proto.is_arrow,
        proto.is_generator,
        proto.is_async,
        proto.is_class,
        proto.is_derived,
        proto.strict,
        proto.uses_arguments,
        proto.length,
        proto.rest,
        proto.itself
    );
    dump_chunk(&proto.chunk, out);
}

/// Compiles what was left for later, as if every function were called.
fn compile_rest(chunk: &Chunk) {
    for constant in &chunk.constants {
        let Constant::Function(proto) = constant else {
            continue;
        };
        match &proto.lazy {
            None => compile_rest(&proto.chunk),
            Some(lazy) => {
                if let Ok(full) = Compiler::compile_deferred(proto, lazy, floor()) {
                    compile_rest(&full.chunk);
                }
            }
        }
    }
}

fn dump(root: &Path, file: &str) {
    let mut all = Vec::new();
    scripts(root, &mut all);
    let next = AtomicU64::new(0);
    let lines = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(path) = all.get(next.fetch_add(1, Relaxed) as usize) {
                    let Ok(source) = std::fs::read_to_string(path) else {
                        continue;
                    };
                    let mut line = format!("{} ", path.display());
                    match compile(&source) {
                        Ok(chunk) => {
                            let mut hash = Hash(
                                DefaultHasher::new(),
                                std::env::var_os("FRONT_TEXT").map(|_| String::new()),
                            );
                            dump_chunk(&chunk, &mut hash);
                            let _ = write!(line, "{:016x}", hash.0.finish());
                            line.extend(hash.1);
                        }
                        Err(e) => {
                            let _ = write!(line, "{} {} {}", e.message, e.line, e.column);
                        }
                    }
                    lines.lock().unwrap().push(line.replace('\n', " "));
                }
            });
        }
    });
    let mut lines = lines.into_inner().unwrap();
    lines.sort();
    std::fs::write(file, lines.join("\n") + "\n").unwrap();
    println!("{} scripts", lines.len());
}

#[test]
#[ignore = "a benchmark"]
fn front() {
    let Some(root) = std::env::var_os("FRONT_JS").map(PathBuf::from) else {
        return println!("FRONT_JS is not set");
    };
    if let Ok(file) = std::env::var("FRONT_DUMP") {
        return dump(&root, &file);
    }
    let rounds: usize = std::env::var("FRONT_ROUNDS").map_or(3, |n| n.parse().unwrap());
    let only = std::env::var("BENCH_ONLY").ok();
    let parse_only = std::env::var_os("FRONT_PARSE").is_some();
    println!(
        "{:10} {:>6} | {:>8} {:>6} {:>7} | {:>8} {:>7} | {:>8}",
        "site", "MB", "parse ms", "MB/s", "allocs", "comp. ms", "allocs", "rest ms"
    );
    let mut sites: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    sites.sort();
    let mut total = [0.0f64; 6];
    for site in sites {
        let name = site.file_name().unwrap().to_string_lossy().into_owned();
        if only.as_ref().is_some_and(|only| *only != name) {
            continue;
        }
        let mut paths = Vec::new();
        scripts(&site, &mut paths);
        // As the page would: a script, or else a module.
        let sources: Vec<(String, bool)> = paths
            .iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .map(|source| {
                let is_script = parser::parse(&source).is_ok();
                (source, !is_script)
            })
            .collect();
        let bytes: usize = sources.iter().map(|source| source.0.len()).sum();
        let mut best = [f64::MAX; 5];
        for _ in 0..rounds {
            let mut now = [0.0f64; 5];
            for (source, is_module) in &sources {
                let (count, start) = (ALLOCS.load(Relaxed), Instant::now());
                let tree = match is_module {
                    false => parser::parse(source).map(Tree::Script),
                    true => parser::parse_module(source).map(Tree::Module),
                };
                now[0] += start.elapsed().as_secs_f64() * 1e3;
                now[1] += (ALLOCS.load(Relaxed) - count) as f64 / 1e3;
                let Ok(tree) = tree else { continue };
                if parse_only {
                    continue;
                }
                let (count, start) = (ALLOCS.load(Relaxed), Instant::now());
                let chunk = match tree {
                    Tree::Script(program) => Compiler::compile_program(&program, floor()),
                    Tree::Module(module) => Compiler::compile_module(module),
                };
                now[2] += start.elapsed().as_secs_f64() * 1e3;
                now[3] += (ALLOCS.load(Relaxed) - count) as f64 / 1e3;
                let start = Instant::now();
                if let Ok(chunk) = &chunk {
                    compile_rest(chunk);
                }
                now[4] += start.elapsed().as_secs_f64() * 1e3;
            }
            for (best, now) in best.iter_mut().zip(now) {
                *best = best.min(now);
            }
        }
        let mb = bytes as f64 / 1e6;
        for (sum, value) in total.iter_mut().zip([mb].into_iter().chain(best)) {
            *sum += value;
        }
        line(&name, mb, best);
    }
    let [mb, best @ ..] = total;
    line("total", mb, best);
}

enum Tree {
    Script(iron_js::ast::Program),
    Module(parser::Module),
}

fn line(name: &str, mb: f64, [parse, parse_n, compile, compile_n, rest]: [f64; 5]) {
    println!(
        "{name:10} {mb:6.2} | {parse:8.1} {:6.1} {parse_n:6.0}k | {compile:8.1} {compile_n:6.0}k | {rest:8.1}",
        mb * 1e3 / parse
    );
}

/// `body` padded so that the function around it waits for its first call.
fn long(body: &str) -> String {
    format!("/* {} */ {body}", ".".repeat(220))
}

fn run(source: &str) -> String {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    match engine.eval(source) {
        Ok(value) => value.to_js_string(engine.heap()).to_string(),
        Err(error) => error.message,
    }
}

#[test]
fn what_waits_sees_what_is_around_it() {
    let cases = [
        // An arrow has `this`, `arguments`, `super` and `new.target` from outside.
        (
            "function F() { this.a = 1; this.f = () => { L return this.a } } new F().f()",
            "1",
        ),
        (
            "(function () { return (() => { L return arguments[1] })(8) })(5, 6)",
            "6",
        ),
        (
            "(function () { var f = () => { L return arguments[1] }; return f(8) })(5, 6)",
            "6",
        ),
        (
            "function G() { var f = () => { L return new.target === G }; return { r: f() } } new G().r",
            "true",
        ),
        (
            "class A { m() { return 'a' } } class B extends A { m() { L var f = () => { L return super.m() + 'b' }; return f() } } new B().m()",
            "ab",
        ),
        (
            "class A { constructor(x) { this.x = x } } class B extends A { constructor() { var f = () => { L super(7) }; f() } } new B().x",
            "7",
        ),
        (
            "class C { #p = 3; get(o) { L return (() => { L return this.#p + o.#p })() } } new C().get(new C())",
            "6",
        ),
        (
            "class C { #p = 3; f() { L class D { #p = 4; g() { L return this.#p } } return new D().g() + this.#p } } new C().f()",
            "7",
        ),
        (
            "class C { static s() { L return 's' } get g() { L return 'g' } static async *h() { L } } C.s() + new C().g + typeof C.h",
            "sgfunction",
        ),
        // Methods of an object, their names and their texts.
        (
            "var o = { get v() { L return 4 }, ['k' + 1](a, b = 2) { L return a + b } }; o.v + o.k1(1) + o.k1.name + o.k1.length",
            "7k11",
        ),
        (
            "var o = { async m(a) { L } }; '' + (o.m.toString().indexOf('async m(a)') === 0)",
            "true",
        ),
        (
            "var f = async x => { L return x }; f.toString().slice(0, 10) + f.name + f.length",
            "async x =>f1",
        ),
        // Constants, the TDZ and variables of each pass of a loop.
        (
            "const k = 1; var f = () => { L k = 2 }; try { f() } catch (e) { e.name }",
            "TypeError",
        ),
        (
            "(function () { var f = () => { L return z }; try { f() } catch (e) { return e.name } let z = 1 })()",
            "ReferenceError",
        ),
        (
            "var fs = []; for (let i = 0; i < 3; i++) fs.push(() => { L return i }); fs.map(f => f()).join()",
            "0,1,2",
        ),
        // Functions inside functions that wait, read again one by one.
        (
            "function a(x) { L return function b(y) { L var s = '}'; return z => { L return `${x}{${y}}` + z + s } } } a(1)(2)(3)",
            "1{2}3}",
        ),
        (
            "function a() { L return `${(() => { L return `{${1}` })()}}` } a()",
            "{1}",
        ),
        (
            "function a(x) { L var r = /[}/]\\/`/; return (() => { L return r.test('}/`') + x })() } a('!')",
            "true!",
        ),
        // `eval` keeps a function, and those around it, from waiting.
        (
            "(function () { var q = 5; function f() { L var w = 1; return eval('q + w') } return f() })()",
            "6",
        ),
        (
            "with ({ y: 3 }) { var f = function () { L return (() => { L return y })() } } f()",
            "3",
        ),
        (
            "function s() { 'use strict'; L return (() => { L return this })() } '' + s()",
            "undefined",
        ),
        (
            "function* g() { var f = a => { L return a }; yield f(1); yield* [2] } [...g()].join()",
            "1,2",
        ),
        (
            "new Function('a', 'return (b => { L return a + b })(2)')(1)",
            "3",
        ),
    ];
    for (source, expected) in cases {
        let source = source.replace(" L ", &format!(" {} ", long("")));
        assert_eq!(run(&source), expected, "{source}");
    }
}

#[test]
fn what_waits_is_checked_at_once() {
    let wrong = [
        "let a; let a",
        "return { __proto__: 1, '__proto__': 2 }",
        "f({ a = 1 })",
        "var x = [{ a = 1 }]",
        "break",
        "super.x",
        "for (let i of []) { var i }",
        "'use strict'; with (a) {}",
        "`\\u{`",
        "/(/",
        "a ?? b || c",
        "({ a: 1 } = 1) = 2",
        "[...a, b] = c",
        "class A { constructor() {} constructor() {} }",
        "class A { m() { this.#no } }",
        "function g(a) { let a }",
    ];
    for body in wrong {
        for function in [
            "function f() { L }",
            "var f = () => { L }",
            "var o = { m() { L } }",
            "class C { m() { L } }",
            "function o() { return () => { L } }",
        ] {
            let source = function.replace('L', &long(body));
            if (function.contains("m()")) && body == "super.x" {
                continue;
            }
            let error = compile(&source).map(|_| ()).expect_err(&source);
            assert!(!error.message.contains("only right as"), "{source}");
        }
    }
    let right = [
        "({ a = 1 } = {})",
        "[{ a = 1 }, ...b.c] = []",
        "for ({ a = 1 } of []) ;",
        "({ __proto__: a, __proto__: b } = {})",
        "({ b: { a = 1 } } = {})",
        "var f = ({ a = 1 }, [b = 2] = []) => a",
        "x: for (;;) { switch (1) { case 1: continue x } }",
        "function let1() {} function let1() {}",
        "{ function a() {} function a() {} }",
        "tag`\\u{`",
    ];
    for body in right {
        let source = format!("function f() {{ {} }}", long(body));
        assert!(compile(&source).is_ok(), "{source}");
    }
}

#[test]
fn errors_say_where() {
    let at = |source: &str| {
        let error = parser::parse(source).unwrap_err();
        (error.message, error.line, error.column)
    };
    let pad = long("");
    let line = |source: &str| at(source).1;
    assert_eq!(
        line(&format!("function f() {{ {pad}\n\n let a; let a }}\n x y")),
        4
    );
    // What is no token comes before everything else.
    assert_eq!(
        at("a b;\n  \"x\n"),
        ("unterminated string literal".into(), 2, 5)
    );
    assert_eq!(at("(1) => x"), ("expected a binding pattern".into(), 1, 2));
}

#[test]
fn imports_are_live_in_what_waits() {
    let source = "import { a, b as c } from 'm'; import * as n from 'm'; export default () => { L return a + c + n.d }; export const f = () => { L a = 1 }".replace(" L ", &format!(" {} ", long("")));
    let module = parser::parse_module(&source).unwrap();
    let chunk = Compiler::compile_module(module).unwrap();
    let mut hash = Hash(DefaultHasher::new(), Some(String::new()));
    dump_chunk(&chunk, &mut hash);
    let text = hash.1.unwrap();
    // No import is taken for a global, and assigning one is refused.
    assert!(!text.contains("GetGlobal(") && !text.contains("SetGlobal"));
    assert!(text.contains("ConstAssign") && text.contains("default"));
}
