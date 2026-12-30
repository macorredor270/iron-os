//! ES modules linked by the engine, and the early errors around them.
use iron_js::{Engine, Limits, Value};

fn load(_: &mut Engine, specifier: &str, _: &str) -> Result<(String, String), String> {
    let source = match specifier {
        "./a" => "import { b } from './b'; export let a = 1; export function f() { return a + b }",
        "./b" => "import { f } from './a'; export var b = 2; export default function () {}",
        "./data" => r#"{ "n": 7 }"#,
        _ => return Err(format!("no module {specifier}")),
    };
    Ok((specifier.to_string(), source.to_string()))
}

#[test]
fn modules_link_cycles_namespaces_json_and_import() {
    let mut engine = Engine::new(Limits::default());
    engine.set_module_loader(load, "main").unwrap();
    engine
        .eval_module(
            "main",
            "import { a, f } from './a';
             import * as ns from './b';
             import data from './data' with { type: 'json' };
             let readonly;
             try { a = 2 } catch (e) { readonly = e.name }
             const again = await import('./a');
             globalThis.out = [f(), ns.default.name, Object.keys(ns).join(), data.n,
                               readonly, again.a, this === undefined].join(' ');",
        )
        .unwrap();
    assert_eq!(
        engine.global_value("out"),
        Value::str("3 default b,default 7 TypeError 1 true")
    );
    let missing = engine.eval_module("other", "import { nope } from './a';");
    assert!(missing.unwrap_err().message.contains("SyntaxError"));
}

/// `import()` resolves against the module it is written in, also in a function
/// long enough to be compiled on its first call.
#[test]
fn import_in_a_deferred_function_knows_its_module() {
    fn tell(_: &mut Engine, _: &str, referrer: &str) -> Result<(String, String), String> {
        let source = format!("export default '{referrer}'");
        Ok((format!("{referrer}/x"), source))
    }
    let mut engine = Engine::new(Limits::default());
    engine.set_module_loader(tell, "page").unwrap();
    let pad = "/* long enough to wait */".repeat(10);
    let source = format!(
        "async function ask() {{ {pad} out = (await import('./x')).default }}
         globalThis.out = 0; await ask();"
    );
    engine.eval_module("dir/module", &source).unwrap();
    assert_eq!(engine.global_value("out"), Value::str("dir/module"));
}

#[test]
fn early_errors() {
    for source in [
        "let a; let a",
        "{ let a; var a }",
        "(a, a) => 1",
        "({ m(a, a) {} })",
        "[...a, b] => 1",
        "class C { #x; #x }",
        "class C { x = arguments }",
        "class C { #x; m() { delete this.#x } }",
        "/(/",
        "new import('x')",
        "var br\\u0065ak",
        "switch (0) { case 0: let a; default: let a }",
    ] {
        let error = Engine::new(Limits::default()).eval(source).unwrap_err();
        assert!(error.thrown.is_none(), "{source}: {}", error.message);
    }
    for source in [
        "{ function f() {} function f() {} }",
        "function f(a, a) {} var x; var x",
        "class C { get #a() { return 1 } set #a(v) {} }",
        "({ br\\u0065ak: 1 })",
    ] {
        Engine::new(Limits::default()).eval(source).expect(source);
    }
}

#[test]
fn functions_in_switch_clauses_reach_the_function() {
    Engine::new(Limits::default())
        .eval(
            "function f(n) { var before = typeof g + typeof h;
               switch (n) { case 1: function g() {} break; default: function h() {} }
               return before + typeof g + typeof h }
             if (f(1) !== 'undefinedundefinedfunctionundefined') throw f(1);
             if (f(2) !== 'undefinedundefinedundefinedfunction') throw f(2);",
        )
        .unwrap();
}

#[test]
fn block_functions_reach_the_function_only_in_sloppy_mode() {
    let mut engine = Engine::new(Limits::default());
    let out = engine
        .eval(
            "(function () { var r = [typeof f]; { function f() {} f = 1 } r.push(typeof f);
               { let g; { function g() {} } } r.push(typeof g);
               return r.join() })() + ' ' +
             (function () { 'use strict'; { function h() {} } return typeof h })()",
        )
        .unwrap();
    assert_eq!(out, Value::str("undefined,function,undefined undefined"));
}

/// Deep or long source answers in time, and is refused rather than overflowing
/// the stack. IRON OS gives a program 1 MiB.
#[test]
fn nesting_is_linear_and_bounded_on_a_small_stack() {
    let thread = std::thread::Builder::new().stack_size(1 << 20);
    thread.spawn(nested_forms).unwrap().join().unwrap();
}

fn nested_forms() {
    let forms = [
        ("(", "1", ")"),
        ("(a=", "1", ")"),
        ("async(", "1", ")"),
        ("((a=", "1", ")=>a)"),
        ("async(a=", "1", ")"),
        ("(`${", "1", "}`)"),
        ("[a=", "1", "]"),
        ("({a=", "1", "}={})"),
        ("([a,b=", "1", "]=[])"),
        ("[", "1", "]"),
        ("{a:", "1", "}"),
        ("function(){return ", "1", "}"),
        ("!", "1", ""),
        ("new ", "Object", ""),
        ("a=>", "1", ""),
        ("a**", "1", ""),
        ("a?1:", "1", ""),
        ("", "1", "+1"),
        ("", "a", ".a"),
        ("", "a", "()"),
    ];
    let check = |source: String| {
        let start = std::time::Instant::now();
        let caught = format!(
            "try {{ eval({source:?}) }} catch (e) {{ if (!(e instanceof Error)) throw e }}"
        );
        let answer = Engine::new(Limits::default()).eval(&caught);
        assert!(answer.is_ok(), "{answer:?}");
        assert!(start.elapsed().as_secs() < 5);
    };
    for (open, middle, close) in forms {
        for depth in [20, 300, 100_000] {
            let open = open.repeat(depth);
            let close = close.repeat(depth);
            check(format!(
                "var a, b, x, async = y => y; x = {open}{middle}{close}"
            ));
        }
    }
    for (open, middle, close) in [
        ("{", "", "}"),
        ("if(0);else ", ";", ""),
        ("var [", "a", "] = []"),
        ("a:", ";", ""),
        ("for(;0;)", "break", ""),
    ] {
        for depth in [20, 100_000] {
            let open = if open == "var [" {
                format!("var {}", "[".repeat(depth))
            } else {
                open.repeat(depth)
            };
            let close = if close == "] = []" {
                format!("{} = []", "]".repeat(depth))
            } else {
                close.repeat(depth)
            };
            check(format!("{open}{middle}{close}"));
        }
    }
    // Long chains are not nesting. Debug builds take more stack for each link.
    let (long, wrappers) = if cfg!(debug_assertions) {
        (1000, 3)
    } else {
        (4900, 15)
    };
    let chains = format!(
        "var n = 4000, x = 0; {}x = -1; if (x !== -1) throw 1; x = {}-2; if (x !== -2) throw 2;\
         x = 0{}; if (x !== {long}) throw 3;",
        "if (n === 0) x = 0; else ".repeat(long),
        "n === 0 ? 0 : ".repeat(long),
        " + 1".repeat(long),
    );
    Engine::new(Limits::default()).eval(&chains).unwrap();
    // `eval` in a string, a comment or a method costs a function nothing.
    Engine::new(Limits::default())
        .eval("function f(o) { /* eval( */ return o.eval('eval(') } f({ eval: String })")
        .unwrap();
    // What minified bundles do has to be accepted.
    let bundle = format!(
        "var s = {}'x'; if (s.length !== 401) throw 1; var o = {}1{}; {}; var f = 0; {}f = 1;",
        "'x' + ".repeat(400),
        "{a:[".repeat(8),
        "]}".repeat(8),
        "(function(){".repeat(wrappers) + &"})()".repeat(wrappers),
        "if (f) {} else ".repeat(150),
    );
    Engine::new(Limits::default()).eval(&bundle).unwrap();
    // `eval` at the bottom of a recursion has less stack left.
    let deep = "var s = '('.repeat(1e5); function f(n) { if (n) return f.call(null, n - 1); \
                return [0].map(() => eval(s))[0] } \
                for (const n of [0, 20, 50, 1000]) try { f(n) } catch (e) { if (!e) throw 1 }";
    Engine::new(Limits::default()).eval(deep).unwrap();
    // And so has a chain, whose tree is walked and dropped by recursion.
    for chain in [
        "'if(0);else '.repeat(4900) + ';'",
        "'0' + '+1'.repeat(4900)",
        "'0?0:'.repeat(4900) + 0",
    ] {
        let deep = format!(
            "var s = {chain}; function f(n) {{ if (n) return f.call(null, n - 1); \
             return [0].map(() => eval(s))[0] }} \
             for (let n = 0; n < 400; n += 5) try {{ f(n) }} catch (e) {{ if (!e) throw 1 }}"
        );
        Engine::new(Limits::default()).eval(&deep).unwrap();
    }
}

#[test]
fn direct_eval_sees_its_caller_and_keeps_its_own() {
    Engine::new(Limits::default())
        .eval(
            "var o = { m() { return eval('super.toString') } };
             if (o.m() !== Object.prototype.toString) throw 'super';
             function F() { return eval('new.target') }
             if (new F() !== F) throw 'new.target';
             eval('let a = 1'); (0, eval)('const b = 2');
             if (typeof a !== 'undefined' || typeof b !== 'undefined') throw 'lexical leaked';
             (function () { 'use strict'; var x = 1; eval('var x = 2'); if (x !== 1) throw 'strict var' })();",
        )
        .unwrap();
    for source in [
        "eval('super.x')",
        "eval('new.target')",
        "(0, eval)('return')",
    ] {
        assert!(
            Engine::new(Limits::default()).eval(source).is_err(),
            "{source}"
        );
    }
}

/// Locals may live in registers; these all have to reach the same variable.
#[test]
fn eval_with_arguments_and_closures_share_their_locals() {
    Engine::new(Limits::default())
        .eval(
            "function f(a) { var x = 1, get = () => x + a; eval('x = 2; a = 3'); if (get() !== 5) throw 'eval ' + get();
               if (arguments.length !== 1 || arguments[0] !== 3) throw 'arguments';
               with ({ y: 1 }) { x = y + 6; } if (get() !== 10 || eval('x') !== 7) throw 'with';
               for (let i = 0; i < 2; i++) { eval('x += i') } return x }
             if (f(0) !== 8) throw 'loop';
             function g() { var n = 0; function h() { n++ } h(); return eval('h(), n') }
             if (g() !== 2) throw 'closure';",
        )
        .unwrap();
}

#[test]
fn a_sloppy_eval_var_stays_in_its_function() {
    Engine::new(Limits::default())
        .eval(
            "var x = 'global';
             function f(p) { eval('var x = 1; function g() { return x }; var p = 2');
                 var h = () => eval('x += 1; x'); return [x, g(), h(), x, p].join() }
             if (f(0) !== '1,1,2,2,2') throw f(0);
             if (x !== 'global' || typeof g !== 'undefined') throw 'leaked ' + typeof g;
             eval('var y = 1'); (0, eval)('var z = 1');
             if (y + z !== 2) throw 'global';",
        )
        .unwrap();
}

#[test]
fn a_host_with_more_stack_accepts_more_nesting() {
    let thread = std::thread::Builder::new().stack_size(16 << 20);
    let run = || {
        let limits = Limits {
            stack_bytes: 12 << 20,
            ..Limits::default()
        };
        let source = format!("{}1{}", "(".repeat(400), ")".repeat(400));
        assert!(Engine::new(Limits::default()).eval(&source).is_err());
        Engine::new(limits).eval(&source).unwrap();
    };
    thread.spawn(run).unwrap().join().unwrap();
}

#[test]
fn for_of_returns_the_iterator_however_it_is_left() {
    let source = "
        var log = [];
        function it(name, bad) {
            var i = 0;
            return { [Symbol.iterator]() { return this; },
                next() { return { done: i > 2, value: i++ }; },
                return() { log.push(name); if (bad) throw 'from return'; return {}; } };
        }
        try { for (const x of it('throw')) throw 'body'; } catch (e) { log.push(e); }
        try { for (let x of it('bad', true)) { (() => x); throw 'wins'; } } catch (e) { log.push(e); }
        for (const x of it('break')) break;
        (function () { for (var x of it('return')) return x; })();
        outer: for (var i = 0; i < 2; i++) for (const x of it('continue')) continue outer;
        for (const x of it('done')) { try { throw 1; } catch (e) {} }
        try { for (const x of it('outer')) for (const y of it('inner')) throw 'deep'; } catch (e) { log.push(e); }
        try { for (const x of it('once', true)) break; } catch (e) { log.push(e); }
        var n = { [Symbol.iterator]() { return this; }, next() { throw 'next'; }, return() { log.push('no'); } };
        try { for (const x of n) ; } catch (e) { log.push(e); }
        try { for (const x of it('destructure')) { const { a } = null; } } catch (e) {}
        var seen = log.join();
        if (seen !== 'throw,body,bad,wins,break,return,continue,continue,inner,outer,deep,once,from return,next,destructure')
            throw seen;
    ";
    Engine::new(Limits::default()).eval(source).unwrap();
}

/// Long enough to be compiled only when first called.
#[test]
fn a_function_compiled_on_its_first_call_sees_what_it_would_have() {
    let pad = "/* ................................................................ \
               ........................................................................ \
               ........................................................................ */";
    let source = "
        var g = 'g';
        (function () {
            let a = 1; const c = 2; var v = 3; let late;
            function outer(x = a) {
                PAD
                var own = function named(n) { PAD return n ? named(n - 1) : [x, c, v, g, late] };
                return own(1);
            }
            late = 'late';
            if (String(outer()) !== '1,2,3,g,late') throw 'captured ' + outer();
            function write() { PAD c = 5 }
            try { write(); throw 'const' } catch (e) { if (!(e instanceof TypeError)) throw e }
            function early() { PAD return tdz }
            try { early(); throw 'tdz' } catch (e) { if (!(e instanceof ReferenceError)) throw e }
            let tdz = 1;
            var fs = [];
            for (let i = 0; i < 3; i++) fs.push(function () { PAD return i + a });
            if (fs.map(f => f()).join() !== '1,2,3') throw 'loop';
            function* gen(p, q = 2, ...r) { PAD yield p + q + r.length + v }
            if (gen.length !== 1 || gen.name !== 'gen' || gen(1).next().value !== 6) throw 'gen';
            function self() { PAD return [this, arguments.length, self] }
            if (self(1, 2)[1] !== 2 || self()[2] !== self || !String(self).startsWith('function self() {')) throw 'self';
        })();
    "
    .replace("PAD", pad);
    Engine::new(Limits::default()).eval(&source).unwrap();
    for bad in [
        "break",
        "continue",
        "1 = 2",
        "let a; let a",
        "a?.b = 1",
        "++1",
        "for (var in x);",
        "x: break y",
        "s: { continue s }",
        "switch (1) { case 1: continue }",
        "for (;;) { (class { static { break } }) }",
        "x: { (class { static { break x } }) }",
        "for (;;) { (class { static { continue } }) }",
    ] {
        let source = alloc_source(bad, pad);
        assert!(
            Engine::new(Limits::default()).eval(&source).is_err(),
            "{bad}"
        );
    }
}

fn alloc_source(bad: &str, pad: &str) -> String {
    format!("function never_called() {{ {pad} {bad} }}")
}

#[test]
fn source_and_deferred_import_calls_parse() {
    let mut engine = Engine::new(Limits::default());
    assert!(
        engine
            .eval("() => { import.source('a'); import.defer('a') }")
            .is_ok()
    );
    assert!(engine.eval("new import.defer('a')").is_err());
    assert!(engine.eval("import.other('a')").is_err());
}

#[test]
fn yield_is_no_operand_and_eval_needs_a_declared_private_name() {
    let mut engine = Engine::new(Limits::default());
    assert!(engine.eval("({ *g() { void yield } })").is_err());
    assert!(engine.eval("(function* () { a ? yield : yield })").is_ok());
    let ok = "new class { #a = 1; b = eval('this.#a'); static c = eval('1') }().b";
    assert!(engine.eval(ok).is_ok());
    assert!(engine.eval("new class { b = eval('this.#x') }").is_err());
}

#[test]
fn a_loop_body_is_no_declaration() {
    for source in [
        "while (0) let x = 1",
        "do const x = 1; while (0)",
        "for (;0;) class A {}",
    ] {
        assert!(
            Engine::new(Limits::default()).eval(source).is_err(),
            "{source}"
        );
    }
    let asi = "while (0) let\nx = 1";
    assert!(Engine::new(Limits::default()).eval(asi).is_ok());
}

#[test]
fn array_patterns_step_and_close() {
    let mut engine = Engine::new(Limits::default());
    let source = r#"
        let log = '', it = { [Symbol.iterator]() { return this },
            next() { log += 'n'; return { value: 1, done: false } },
            return() { log += 'r'; return {} } };
        const o = {};
        [o[(log += 'k', 'a')], , ...[]] = [1, 2];
        const [x, y] = it;
        try { const [z = (() => { throw 1 })()] = { [Symbol.iterator]: () => ({
            next: () => ({ done: false }), return: () => (log += 't', {}) }) }; } catch {}
        function* g() { const [a = yield] = { [Symbol.iterator]: () => ({
            next: () => ({ done: false }), return: () => (log += 'g', {}) }) }; }
        const paused = g(); paused.next(); paused.return();
        const [first, ...others] = [1, 2, 3];
        if (log !== 'knnrtg' || o.a !== 1 || first + others.length !== 3) throw new Error(log);
    "#;
    engine.eval(source).unwrap();
}

#[test]
fn generator_prototypes_and_derived_returns() {
    let mut engine = Engine::new(Limits::default());
    let source = r#"
        const proto = (f) => Object.getPrototypeOf(f).prototype;
        function* g() {} async function* a() {}
        if (typeof proto(g).return !== 'function' || typeof proto(a).next !== 'function'
            || Object.getPrototypeOf(g.prototype) !== proto(g)) throw new Error('chain');
        class A extends Object { constructor() { super(); return 1 } }
        class B { constructor() { return 1 } }
        new B();
        try { new A() } catch (e) { if (e instanceof TypeError) 'ok'; else throw e }
    "#;
    engine.eval(source).unwrap();
}

#[test]
fn a_function_as_an_if_clause_has_its_own_block() {
    let source = "eval('let f = 1; if (true) function f() {}; if (f !== 1) throw 0')";
    Engine::new(Limits::default()).eval(source).unwrap();
}

#[test]
fn computed_method_names_are_read_only_and_objects_have_no_private_names() {
    let mut engine = Engine::new(Limits::default());
    let source = "const s = Symbol('s'); const o = { [s]() {} }; \
        if (Object.getOwnPropertyDescriptor(o[s], 'name').writable) throw 0";
    engine.eval(source).unwrap();
    assert!(engine.eval("({ #m() {} })").is_err());
    assert!(engine.eval("({ *#m() {} })").is_err());
}

#[test]
fn strict_code_creates_no_global_by_writing() {
    for source in [
        "'use strict'; nope = 1",
        "'use strict'; late = (globalThis.late = 1)",
        "(function () { 'use strict'; [nope] = [1] })()",
        "(class { static x = (nope += 1) })",
    ] {
        assert!(
            Engine::new(Limits::default()).eval(source).is_err(),
            "{source}"
        );
    }
    let fine =
        "'use strict'; var a; a = 1; a = a + 1; globalThis.b = 1; b = 2; if (b !== 2) throw 0";
    Engine::new(Limits::default()).eval(fine).unwrap();
}

#[test]
fn statement_positions_and_strict_literals_are_early_errors() {
    for source in [
        "if (1) class A {}",
        "label: let x = 1",
        "with (o) function f() {}",
        "'use strict'; with ({}) {}",
        "'use strict'; 010",
        "'use strict'; '\\1'",
        "`\\x1`",
        "0_1",
    ] {
        assert!(
            Engine::new(Limits::default()).eval(source).is_err(),
            "{source}"
        );
    }
    let fine = "'use strict'; '\\u0041\\0'; `\\u{41}\\x41`; if (0) {} l: for (;0;) ;";
    Engine::new(Limits::default()).eval(fine).unwrap();
}

#[test]
fn parameters_cannot_pause() {
    for source in [
        "async function f(x = await 1) {}",
        "function* g(x = yield) {}",
    ] {
        assert!(
            Engine::new(Limits::default()).eval(source).is_err(),
            "{source}"
        );
    }
}

#[test]
fn proxies_forward_no_private_member() {
    let source = "class B { constructor() { return new Proxy(this, {}); } }
        class C extends B { #f = 3; read() { return this.#f; } }
        if (new C().read() !== 3) throw new Error('field on the proxy');
        class D { #f = 1; static read(o) { return o.#f; } }
        let threw = false;
        try { D.read(new Proxy(new D(), {})); } catch (e) { threw = e instanceof TypeError; }
        if (!threw) throw new Error('forwarded');";
    Engine::new(Limits::default()).eval(source).unwrap();
}

#[test]
fn using_in_loop_heads() {
    let source = "const log = [];
        const r = n => ({ name: n, [Symbol.dispose]() { log.push('-' + n) } });
        for (using x of [r('a'), r('b')]) log.push(x.name);
        for (using y = r('c'), i = { n: 0, [Symbol.dispose]() {} }; i.n < 2; i.n++) log.push(i.n);
        { using f = Object.assign(() => {}, { [Symbol.dispose]() {} }); log.push(f.name); }
        for (const using of ['u']) log.push(using);
        if (log.join() !== 'a,-a,b,-b,0,1,-c,,u') throw new Error(log.join());";
    Engine::new(Limits::default()).eval(source).unwrap();
}

#[test]
fn proxies_keep_no_ordinary_property() {
    // A property kept on the proxy itself would be read ahead of the target's.
    let source = "const t = {}, p = new Proxy(t, {}), child = Object.create(p);
        p.a = 1; Reflect.set({}, 'b', 1, p); Object.defineProperty(p, 'c', { value: 1, writable: true, configurable: true });
        p[0] = 1; child.d = 1; p.__proto__ = null;
        t.a = t.b = t.c = t[0] = 2;
        if ([p.a, p.b, p.c, p[0], p.d].join() !== '2,2,2,2,') throw new Error([p.a, p.b, p.c, p[0], p.d].join());
        class W { #x; set y(v) {} get #g() { return 0 } set #s(v) {} static read(o) { return o.#s } }
        let threw = false;
        try { W.read(new W()) } catch (e) { threw = e instanceof TypeError }
        if (!threw) throw new Error('read a private setter');";
    Engine::new(Limits::default()).eval(source).unwrap();
}

#[test]
fn yield_around_generators() {
    Engine::new(Limits::default())
        .eval("function* g() { (function yield() {}); } g().next();")
        .unwrap();
    for source in [
        "function* g() { yield\n* 1 }",
        "function* g() { ({ *m(x = yield) {} }) }",
    ] {
        assert!(
            Engine::new(Limits::default()).eval(source).is_err(),
            "{source}"
        );
    }
}

#[test]
fn loop_heads_shadow_from_the_start() {
    for head in [
        "for (const x of [x]);",
        "for (let x in { x });",
        "for (using x of [x]);",
        "for (let x of [() => x]) x(); for (const x of x);",
    ] {
        let source = format!(
            "{{ let x = 1; let t; try {{ {head} }} catch (e) {{ t = e.name }} if (t !== 'ReferenceError') throw new Error(t); }}"
        );
        Engine::new(Limits::default()).eval(&source).expect(head);
    }
    for source in [
        "for (const x of []) { var x }",
        "for (let [a, a] of []);",
        "for (let x = 1 of []);",
        r"{ \u0075sing x = null; }",
    ] {
        assert!(
            Engine::new(Limits::default()).eval(source).is_err(),
            "{source}"
        );
    }
}

#[test]
fn private_methods_are_each_objects_own() {
    let source = "class A { #m() { return 1 } a() { return this.#m() } }
        class B extends A { #m() { return 2 } b() { return this.#m() } }
        const b = new B();
        if (b.b() !== 2) throw new Error('shadowed');
        let threw = 0;
        for (const o of [A.prototype, new Proxy(new A(), {})])
            try { o.a() } catch (e) { threw += e instanceof TypeError }
        if (threw !== 2) throw new Error('borrowed ' + threw);
        class P { constructor(o) { return o } }
        class Q extends P { #q() {} }
        const o = {}; new Q(o);
        try { new Q(o); threw = 0 } catch (e) {}
        if (!threw) throw new Error('twice');";
    Engine::new(Limits::default()).eval(source).unwrap();
}

#[test]
fn delete_of_a_name() {
    let source = "var kept = 1; implicit = 2;
        const o = { p: 1 };
        with (o) { if (!delete p) throw new Error('with') }
        const got = [delete kept, delete implicit, delete missing, 'p' in o, (function (a) { return delete a })(1)];
        eval('var made = 1'); got.push(delete made, typeof made);
        if (got.join() !== 'false,true,true,false,false,true,undefined') throw new Error(got.join());";
    Engine::new(Limits::default()).eval(source).unwrap();
    assert!(
        Engine::new(Limits::default())
            .eval("'use strict'; var x; delete x;")
            .is_err()
    );
}

/// The contract a host with its own linker relies on: the factory runs the
/// linking prologue at once and returns a promise that waits for the gate.
#[test]
fn compile_module_factory_returns_a_promise() {
    let mut engine = Engine::new(Limits::default());
    let (factory, _, is_async) = engine
        .compile_module("export let a = 1; globalThis.ran = true;")
        .unwrap();
    assert!(!is_async);
    engine.set_global_value("factory", factory);
    let value = engine
        .eval(
            "let log = [];
             const done = factory((name) => log.push(name), () => Promise.resolve(), () => {},
                                  {}, () => {}, []);
             done.then(() => log.push(globalThis.ran));
             log",
        )
        .unwrap();
    engine.run_microtasks().unwrap();
    assert_eq!(value.to_js_string(engine.heap()), "a,true");
}

/// Long functions are parsed again on their first call, and names declared
/// inside a block count as declared.
#[test]
fn import_meta_works_in_long_functions_and_nested_vars_export() {
    let mut engine = Engine::new(Limits::default());
    engine.set_module_loader(load, "main").unwrap();
    let source = format!(
        "const f = () => {{ /* {} */ return typeof import.meta }};
         for (var i = 0; i < 2; i++) {{ var deep = i }}
         export {{ i, deep }};
         globalThis.out = f() + deep;",
        "-".repeat(400)
    );
    engine.eval_module("main", &source).unwrap();
    assert_eq!(engine.global_value("out"), Value::str("object1"));
}
