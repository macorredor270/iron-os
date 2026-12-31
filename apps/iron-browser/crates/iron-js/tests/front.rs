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
        let sources: Vec<String> = paths
            .iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .collect();
        let bytes: usize = sources.iter().map(String::len).sum();
        let mut best = [f64::MAX; 5];
        for _ in 0..rounds {
            let mut now = [0.0f64; 5];
            for source in &sources {
                let (count, start) = (ALLOCS.load(Relaxed), Instant::now());
                let program = parser::parse(source);
                now[0] += start.elapsed().as_secs_f64() * 1e3;
                now[1] += (ALLOCS.load(Relaxed) - count) as f64 / 1e3;
                let (count, start) = (ALLOCS.load(Relaxed), Instant::now());
                let chunk = match program {
                    Ok(program) => Compiler::compile_program(&program, floor()),
                    // A module: all of it counts as compiling.
                    Err(_) => parser::parse_module(source).and_then(Compiler::compile_module),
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

fn line(name: &str, mb: f64, [parse, parse_n, compile, compile_n, rest]: [f64; 5]) {
    println!(
        "{name:10} {mb:6.2} | {parse:8.1} {:6.1} {parse_n:6.0}k | {compile:8.1} {compile_n:6.0}k | {rest:8.1}",
        mb * 1e3 / parse
    );
}
