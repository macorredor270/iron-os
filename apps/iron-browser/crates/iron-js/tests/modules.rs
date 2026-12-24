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

/// Minified sites nest these; a parser that tries twice per level never ends.
#[test]
fn nesting_parses_in_linear_time() {
    // The parser recurses per level; the point here is time, not stack.
    let thread = std::thread::Builder::new().stack_size(64 << 20);
    thread.spawn(nested_forms).unwrap().join().unwrap();
}

fn nested_forms() {
    let forms = [
        ("(a=", "1", ")"),
        ("async(", "1", ")"),
        ("((a=", "1", ")=>a)"),
        ("async(a=", "1", ")"),
        ("(`${", "1", "}`)"),
        ("(/[(]/,", "1", ")"),
        ("[a=", "1", "]"),
        ("({a=", "1", "}={})"),
        ("([a,b=", "1", "]=[])"),
    ];
    for (open, middle, close) in forms {
        let source = format!(
            "var a, b, async = x => x; x = {}{middle}{}",
            open.repeat(300),
            close.repeat(300)
        );
        let start = std::time::Instant::now();
        // What matters is that it answers; deep code may be refused.
        let _ = Engine::new(Limits::default()).eval(&source);
        assert!(start.elapsed().as_secs() < 5, "{open}");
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
               if (arguments.length !== 1 || arguments[0] !== 0) throw 'arguments';
               with ({ y: 1 }) { x = y + 6; } if (get() !== 10 || eval('x') !== 7) throw 'with';
               for (let i = 0; i < 2; i++) { eval('x += i') } return x }
             if (f(0) !== 8) throw 'loop';
             function g() { var n = 0; function h() { n++ } h(); return eval('h(), n') }
             if (g() !== 2) throw 'closure';",
        )
        .unwrap();
}
