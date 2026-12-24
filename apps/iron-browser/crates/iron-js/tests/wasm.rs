//! The `WebAssembly` API as a page sees it.

use iron_js::{Engine, Limits};

/// Builds a module: imports `env.f: i32 -> i32` and exports `memory`, `call`
/// (`f(x) + 1`), `inc64`, `grow`, `boom`, `peek`, `spin`, `f` and `table`.
const MODULE: &str = r#"
function name(s) { return [s.length].concat(Array.from(s, c => c.charCodeAt(0))); }
function vec(items) { return [items.length].concat(...items); }
function section(id, body) { return [id, body.length].concat(body); }
function body(code) { return [code.length + 2, 0].concat(code, 0x0b); }
var bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0].concat(
  section(1, vec([[0x60, 1, 0x7f, 1, 0x7f], [0x60, 1, 0x7e, 1, 0x7e], [0x60, 0, 0]])),
  section(2, vec([[].concat(name('env'), name('f'), 0, 0)])),
  section(3, vec([[0], [1], [0], [2], [0], [2]])),
  section(4, vec([[0x70, 0, 2]])),
  section(5, vec([[1, 1, 4]])),
  section(7, vec([
    name('memory').concat(2, 0), name('call').concat(0, 1), name('inc64').concat(0, 2),
    name('grow').concat(0, 3), name('boom').concat(0, 4), name('peek').concat(0, 5),
    name('spin').concat(0, 6), name('f').concat(0, 0), name('table').concat(1, 0)])),
  section(10, vec([
    body([0x20, 0, 0x10, 0, 0x41, 1, 0x6a]),
    body([0x20, 0, 0x42, 1, 0x7c]),
    body([0x20, 0, 0x40, 0]),
    body([0x00]),
    body([0x20, 0, 0x2d, 0, 0]),
    body([0x03, 0x40, 0x0c, 0, 0x0b])])),
  section(0, name('note').concat(7, 8))));
var out = [];
function make(f) { return new WebAssembly.Instance(new WebAssembly.Module(bytes), { env: { f: f } }).exports; }
function threw(run) { try { run(); return 'no'; } catch (e) { return e.constructor.name + ': ' + e.message; } }
"#;

fn run(script: &str) -> String {
    let mut engine = Engine::new(Limits::default());
    engine.eval(MODULE).expect("setup");
    engine.eval(script).unwrap_or_else(|e| panic!("{e}"));
    engine.collect();
    let out = engine.eval("out.join('|')").expect("result");
    out.to_js_string(engine.heap())
}

#[test]
fn calls_values_and_memory() {
    assert_eq!(
        run(r#"
            var x = make(n => n * 2);
            out.push(x.call(20), x.inc64(9223372036854775807n), x.call('4'));
            var before = x.memory.buffer, view = new Uint8Array(before);
            view[3] = 9;
            out.push(x.peek(3), x.memory.buffer === before, before.byteLength);
            out.push(x.grow(1), before.byteLength, view.length, x.memory.buffer.byteLength);
            out.push(new Uint8Array(x.memory.buffer)[3], x.memory.grow(1), x.grow(9));
            out.push(threw(() => x.memory.buffer.transfer()).split(':')[0]);
        "#),
        "41|-9223372036854775808|9|9|true|65536|1|0|0|131072|9|2|-1|TypeError"
    );
}

#[test]
fn traps_and_exceptions_cross_the_boundary() {
    assert_eq!(
        run(r#"
            var x = make(n => { if (n < 0) throw boom; return x.peek(n); });
            var boom = { tag: 1 };
            out.push(threw(() => x.boom()));
            try { x.call(-1); } catch (e) { out.push(e === boom); }
            out.push(x.call(0), threw(() => x.call(70000)));
            var y = make(n => y.call(n));
            out.push(threw(() => y.call(1)).split(':')[0]);
            out.push(threw(() => x.inc64(1)).split(':')[0]);
            out.push(threw(() => new WebAssembly.Module(new Uint8Array(3))).split(':')[0]);
            out.push(threw(() => make(5)).split(':')[0]);
        "#),
        "RuntimeError: unreachable|true|1|RuntimeError: memory access out of bounds\
         |RangeError|TypeError|CompileError|LinkError"
    );
}

#[test]
fn objects_exports_and_promises() {
    assert_eq!(
        run(r#"
            var x = make(n => n), W = WebAssembly, m = new W.Module(bytes);
            out.push(W.validate(bytes), W.validate(new Uint8Array(4)));
            out.push(W.Module.imports(m)[0].name, W.Module.exports(m).length);
            out.push(new Uint8Array(W.Module.customSections(m, 'note')[0])[1]);
            // Exports passed back as imports, identity kept.
            var z = make(x.call);
            out.push(z.call(1), x.f !== z.f, x.call === x.call, x.call.length);
            x.table.set(0, x.call);
            out.push(x.table.get(0) === x.call, x.table.get(1), x.table.grow(1), x.table.length);
            out.push(threw(() => x.table.set(0, () => 1)).split(':')[0]);
            var g = new W.Global({ value: 'i64', mutable: true }, 5n);
            g.value += 1n;
            var t = new W.Table({ element: 'externref', initial: 1 }), o = {};
            t.set(0, o);
            out.push(g.value, t.get(0) === o, new W.Memory({ initial: 1 }).buffer.byteLength);
            W.instantiate(bytes, { env: { f: n => n } }).then(r => out.push(r.instance.exports.call(1)));
            var response = { ok: true, headers: { get: () => 'application/wasm' },
                             arrayBuffer: () => Promise.resolve(bytes.buffer) };
            W.instantiateStreaming(Promise.resolve(response), { env: { f: n => n } })
              .then(r => out.push('streamed ' + (r.module instanceof W.Module)));
        "#),
        "true|false|f|9|8|3|true|true|1|true||2|3|TypeError|6|true|65536|2|streamed true"
    );
}

#[test]
fn a_loop_cannot_hang_the_page() {
    let mut engine = Engine::new(Limits {
        max_steps: 100_000,
        ..Limits::default()
    });
    engine.eval(MODULE).expect("setup");
    let error = engine
        .eval("try { make(n => n).spin(); } catch (e) { out.push('caught'); }")
        .expect_err("stops");
    assert!(error.message.contains("step limit"), "{error}");
    // The next task has a budget of its own.
    engine.eval("out.push(make(n => n).call(1))").expect("runs");
}
