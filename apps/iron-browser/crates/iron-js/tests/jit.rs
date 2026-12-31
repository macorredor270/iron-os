//! Targeted tests for the native x86-64 baseline JIT: OSR loops, direct calls,
//! inline `idiv` remainder edges, NaN/Inf/`-0` semantics, bitwise `ToInt32`,
//! dense & typed arrays, object fields, `this` in methods, mid-loop
//! deoptimization, side-effect non-duplication, TDZ, and resource limits.

use iron_js::{Engine, Limits, Value};

fn eval(source: &str) -> String {
    let mut engine = Engine::new(Limits {
        max_steps: 5_000_000,
        max_memory: 200_000,
        ..Limits::default()
    });
    match engine.eval(source) {
        Ok(value) => value.to_js_string(engine.heap()),
        Err(err) => format!("ERR: {}", err.message),
    }
}

#[test]
fn osr_numeric_loops_top_level_and_local() {
    let mut expected = 0i64;
    for i in 0..5000 {
        expected = (expected + i * 3) % 1_000_003;
    }
    assert_eq!(
        eval("var s = 0; for (var i = 0; i < 5000; i++) s = (s + i * 3) % 1000003; s"),
        expected.to_string()
    );
    assert_eq!(
        eval(
            "(function(){ var s = 0; for (var i = 0; i < 5000; i++) s = (s + i * 3) % 1000003; return s; })()"
        ),
        expected.to_string()
    );
}

#[test]
fn mod_idiv_preserves_negative_zero_nan_and_fractions() {
    assert_eq!(
        eval(
            "(function() {
                function rem(a, b) { return a % b; }
                for (var i = 0; i < 40; i++) rem(i + 1, 7);
                return [
                    Object.is(rem(-4, 2), -0),
                    Object.is(rem(-0, 2), -0),
                    Object.is(rem(0, -2), 0),
                    rem(-7, 4),
                    rem(7, -4),
                    rem(5.5, 2),
                    Number.isNaN(rem(5, 0)),
                    Number.isNaN(rem(NaN, 3)),
                    Object.is(rem(-2147483648, -1), -0),
                    rem(4294967297, 3)
                ].join(',');
            })()"
        ),
        "true,true,true,-3,3,1.5,true,true,true,2"
    );
}

#[test]
fn bitwise_ops_and_int32_overflow_in_jit() {
    let mut expected = 0i64;
    for i in 0..100i32 {
        let a = i;
        let b = i * 3 + 1;
        let v = i64::from((a & b) | (a ^ b))
            + i64::from(a << 2)
            + i64::from(a >> 1)
            + i64::from((b as u32) >> 1)
            + i64::from(!a);
        expected += v;
    }
    assert_eq!(
        eval(
            "(function() {
                function mix(a, b) {
                    return ((a & b) | (a ^ b)) + (a << 2) + (a >> 1) + (b >>> 1) + (~a);
                }
                var s = 0;
                for (var i = 0; i < 100; i++) s += mix(i, i * 3 + 1);
                var edge = ((-1) >>> 0) + ',' + ((2147483648 | 0)) + ',' + ((4294967297 | 0)) + ',' + ((NaN | 0)) + ',' + ((Infinity | 0));
                return s + '|' + edge;
            })()"
        ),
        format!("{expected}|4294967295,-2147483648,1,0,0")
    );
}

#[test]
fn comparisons_with_nan_neg_zero_and_equality() {
    assert_eq!(
        eval(
            "(function() {
                function cmp(a, b) {
                    return [a < b, a <= b, a > b, a >= b, a === b, a !== b, a == b, a != b].join('');
                }
                for (var i = 0; i < 40; i++) cmp(i, i + 1);
                return [
                    cmp(NaN, 1),
                    cmp(1, NaN),
                    cmp(NaN, NaN),
                    cmp(-0, 0),
                    cmp(null, undefined)
                ].join('|');
            })()"
        ),
        "falsefalsefalsefalsefalsetruefalsetrue|falsefalsefalsefalsefalsetruefalsetrue|falsefalsefalsefalsefalsetruefalsetrue|falsetruefalsetruetruefalsetruefalse|falsefalsefalsefalsefalsetruetruefalse"
    );
}

#[test]
fn recursive_and_method_calls_in_jit() {
    assert_eq!(
        eval(
            "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
             fib(22)"
        ),
        "17711"
    );
    assert_eq!(
        eval(
            "function Counter(v) { this.v = v; }
             Counter.prototype.add = function(x) { this.v = this.v + x; return this.v; };
             var c = new Counter(0), last = 0;
             for (var i = 1; i <= 200; i++) last = c.add(i);
             last"
        ),
        "20100"
    );
}

#[test]
fn dense_arrays_typed_arrays_and_hole_setter_deopt() {
    let mut expected = 0i64;
    for k in 0..40i64 {
        for i in 0..128i64 {
            expected += i * k + 512;
        }
    }
    assert_eq!(
        eval(
            "var t = new Int32Array(128), s = 0;
             for (var k = 0; k < 40; k++) {
                 for (var i = 0; i < t.length; i++) {
                     t[i] = (i * k) | 0;
                     s += t[i] + t.byteLength;
                 }
             }
             s"
        ),
        expected.to_string()
    );
    // Holey array with a prototype setter must NOT bypass the setter in JIT.
    assert_eq!(
        eval(
            "var log = 0;
             Object.defineProperty(Array.prototype, 2, {
                 set: function(v) { log += v; },
                 configurable: true
             });
             var a = [1, 2, , 4];
             for (var i = 0; i < 40; i++) {
                 a[i & 3] = i;
             }
             delete Array.prototype[2];
             log"
        ),
        "200"
    );
}

#[test]
fn mid_loop_type_change_deopt_and_no_double_side_effects() {
    // Variable changes from Number to String halfway through a JITted loop.
    assert_eq!(
        eval(
            "(function() {
                var x = 0;
                for (var i = 0; i < 100; i++) {
                    if (i === 50) x = 'hi';
                    x = x + 1;
                }
                return x.slice(0, 5) + ':' + x.length;
            })()"
        ),
        "hi111:52"
    );
    // Side effect in callee that deopts midway must run exactly once per call!
    assert_eq!(
        eval(
            "var hits = 0;
             function step(n) {
                 hits = hits + 1;
                 if (n === 30) return 'mid';
                 return n * 2;
             }
             var out = '';
             for (var i = 0; i < 60; i++) {
                 var r = step(i);
                 if (i === 30) out = r;
             }
             hits + ':' + out"
        ),
        "60:mid"
    );
}

#[test]
fn global_this_aliasing_guard_and_step_limit() {
    assert_eq!(
        eval(
            "var x = 0;
             for (var i = 0; i < 50; i++) {
                 x = x + 1;
                 if (i === 30) globalThis.x = 1000;
             }
             x"
        ),
        "1019"
    );
    let mut engine = Engine::new(Limits {
        max_steps: 50_000,
        max_memory: 100_000,
        ..Limits::default()
    });
    let err = engine
        .eval("(function(){ var i = 0; while (true) { i++; } })()")
        .unwrap_err();
    assert!(
        err.message.contains("step limit"),
        "expected step limit, got {:?}",
        err.message
    );
    let _ = Value::Undefined;
}

#[test]
fn const_divisor_mod_and_object_destructuring_in_jit() {
    // Constant-divisor mul64 fast path + negative/zero/fractional/NaN slow fallback.
    let expected_sum: i64 = (0..200i64).map(|i| (i * 12345) % 1_000_003).sum();
    let expected_max = 2_147_483_647i64 % 1_000_003;
    let expected_over = 2_147_483_648i64 % 1_000_003;
    assert_eq!(
        eval(
            "(function() {
                function m(x) { return x % 1000003; }
                var sum = 0;
                for (var i = 0; i < 200; i++) sum += m(i * 12345);
                return [
                    sum,
                    Object.is(m(-0), -0),
                    Object.is(m(-1000003), -0),
                    m(-7),
                    m(5.5),
                    Number.isNaN(m(NaN)),
                    Number.isNaN(m(Infinity)),
                    m(2147483647),
                    m(2147483648)
                ].join(',');
            })()"
        ),
        format!("{expected_sum},true,true,-7,5.5,true,true,{expected_max},{expected_over}")
    );

    // Object literals, __proto__, holes, array destructuring & rest in JIT loops.
    assert_eq!(
        eval(
            "var proto = { tag: 7 };
             var p = [10, 20, 30, 40];
             var s = 0;
             for (var i = 0; i < 60; i++) {
                 var [a, b, ...rest] = p;
                 var o = { __proto__: proto, x: a + i, y: b };
                 var h = [1, , 3];
                 if ('x' in o && !('z' in o) && (o instanceof Object)) {
                     s += o.x + o.y + o.tag + rest.length + h.length;
                     delete o.y;
                     if (!('y' in o)) s += 1;
                 }
             }
             s"
        ),
        "4350"
    );

    // Closures created inside OSR loops & captured outer variables.
    assert_eq!(
        eval(
            "(function() {
                var fns = [];
                for (var i = 0; i < 40; i++) {
                    var k = i;
                    fns.push(function(x) { return x + k; });
                }
                var sum = 0;
                for (var j = 0; j < fns.length; j++) sum += fns[j](j);
                return sum;
            })()"
        ),
        "2340"
    );
}

#[test]
fn strict_resolve_and_immutable_typed_array_in_jit() {
    // Strict mode ResolveGlobal + CheckResolved throws ReferenceError on undeclared write.
    assert_eq!(
        eval(
            "'use strict';
             var ok = 0;
             for (var i = 0; i < 40; i++) {
                 if (i === 30) {
                     try { undeclared_jit_var = 1; } catch (e) { ok = e.name === 'ReferenceError' ? 1 : 0; }
                 }
             }
             ok"
        ),
        "1"
    );
    // Immutable ArrayBuffer write inside JIT loop MUST throw TypeError (never bypass guard!).
    assert_eq!(
        eval(
            "var ab = new ArrayBuffer(16).transferToImmutable();
             var view = new Int32Array(ab);
             var caught = 0;
             for (var i = 0; i < 40; i++) {
                 try { view[i & 3] = i; } catch (e) { if (e instanceof TypeError) caught++; }
             }
             caught + ':' + view[0]"
        ),
        "40:0"
    );
}

/// Closing what destructuring opened stays compiled for arrays, and still
/// calls `return` on a real iterator.
#[test]
fn destructuring_closes_iterators_in_hot_loops() {
    assert_eq!(
        eval(
            "var closed = 0, s = 0, pair = [1, 2];
             var other = { [Symbol.iterator]() {
                 return { next: () => ({ value: 3, done: false }),
                          return: () => (closed++, {}) } } };
             for (var i = 0; i < 4000; i++) {
                 var [a, b] = i % 100 == 99 ? other : pair;
                 s += a + b;
             }
             s + ':' + closed"
        ),
        "12120:40"
    );
}

/// The memory of an argument that is not given is not cleared for nothing:
/// jQuery tells its getters from its setters this way.
#[test]
fn missing_arguments_stay_undefined_once_compiled() {
    let source = "
        const o = { size() { return 1 }, get(a, k) { return k === undefined ? this.size() : k.length } };
        function missing(a, k) { return k === undefined }
        function given(a, k) { return k !== undefined }
        function both(a, k, j) { return k === j && k == null }
        let bad = 0;
        for (let i = 0; i < 2000; i++) {
            if (o.get(1) !== 1 || o.get(1, 'ab') !== 2) bad++;
            if (!missing(i) || missing(i, i) || given(i) || !given(i, i) || !both(i)) bad++;
        }
        bad";
    assert_eq!(eval(source), "0");
}

/// `arguments` and rest parameters, however they are used and handed on.
#[test]
fn calls_with_lists_of_arguments_are_compiled() {
    let source = "
        const seen = [];
        const add = function () { let s = 0; for (let i = 0; i < arguments.length; i++) s += arguments[i]; return s };
        const rest = (first, ...more) => first * 100 + more.length * 10 + (more[1] || 0);
        const all = (...list) => list.join();
        const on = function () { return add.apply(this, arguments) };
        const tail = function () { return Array.prototype.slice.call(arguments, 1).join('') };
        const kind = function () { return Object.prototype.toString.call(arguments) };
        const own = { apply(x, list) { return Array.isArray(list) + ':' + list.length } };
        const other = function () { return own.apply(null, arguments) };
        const text = function (k) { return typeof arguments[k] };
        const spread = function () { return add(...arguments, ...[1, 2]) };
        const inner = function () { return (() => arguments.length + arguments[0])() };
        function sloppy(a) { a = 5; return arguments[0] }
        function kept(a) { const f = () => { a++ }; f(); return arguments[0] }
        function back(a) { arguments[0] = 9; return a }
        function strict(a) { 'use strict'; a = 5; return arguments[0] }
        function named(a) { return arguments.callee === named }
        function given(a, b) { return arguments.length > 1 && arguments[1] !== undefined ? arguments[1] : 'none' }
        class Made { constructor(a, ...b) { this.n = a + b.length + arguments.length } }
        const again = function (arguments) { return arguments.length };
        const once = () => [add(1, 2, 3), add(), rest(1), rest(1, 2, 3, 4), all(), all(1, 'b', null), on(4, 5),
            tail('a', 'b', 'c'), kind(1), other(1, 2), text('slice'), text('length'), text(0),
            spread(1, 2), inner(7, 8), sloppy(1), sloppy(), kept(1), back(1), back(), strict(1), named(),
            given(1), given(1, 2), given(1, undefined), new Made(1, 2, 3).n, again('four')].join('|');
        const first = once();
        for (let i = 0; i < 1500; i++) if (once() !== first) return i + ' ' + once();
        return first";
    assert_eq!(
        eval(&format!("(function () {{ {source} }})()")),
        "6|0|100|133||1,b,|9|bc|[object Arguments]|false:2|undefined|number|number|\
         6|9|5||2|9||1|true|none|2|none|6|4"
    );
}

/// IRON OS gives a program 1 MiB of stack: compiled calls with many variables
/// and operands, one inside another, also through natives, end in an error.
#[cfg(not(feature = "gc-stress"))] // Collecting all the way down takes minutes.
#[test]
fn deep_recursion_of_big_functions_fits_a_small_stack() {
    let vars: String = (0..80).map(|i| format!("var v{i} = n + {i};")).collect();
    let sum: String = (0..80).map(|i| format!(" + v{i}")).collect();
    let args: String = (0..70).map(|i| format!("v{i}, ")).collect();
    let source = format!(
        "(function () {{
            function big(n) {{ {vars} return n <= 0 ? 0 : [{args} big(n - 1)].length + (0{sum}) * 0 }}
            function through(n) {{ {vars} return n <= 0 ? 0 : [{args} [n].map(k => through(k - 1))[0]].length + (0{sum}) * 0 }}
            function plain(n) {{ return n <= 0 ? 0 : 1 + plain(n - 1) }}
            const out = [];
            for (let i = 0; i < 40; i++) {{ big(3); through(3); plain(3) }}
            for (const f of [big, through, plain]) {{
                out.push(f(12));
                try {{ f(1e9); out.push('no error') }} catch (error) {{ out.push(error.name) }}
                out.push(f(12));
            }}
            return out.join();
        }})()"
    );
    let thread = std::thread::Builder::new().stack_size(1 << 20);
    let out = thread.spawn(move || eval(&source)).unwrap().join().unwrap();
    assert_eq!(out, "71,RangeError,71,71,RangeError,71,12,RangeError,12");
}

#[test]
fn this_is_there_after_a_loop_with_scopes_of_its_own() {
    let mut engine = Engine::new(Limits::default());
    let out = engine
        .eval(
            "class C { constructor(list) {
                 this.seen = [];
                 for (let c of list) { let f = () => c; this.seen.push(f()); }
                 this.done = list.length;
             } }
             const list = Array.from({ length: 60 }, (_, i) => i);
             let bad = 0;
             for (let i = 0; i < 40; i++) {
                 const c = new C(list);
                 if (c.done !== 60 || c.seen.length !== 60) bad++;
             }
             bad",
        )
        .unwrap();
    assert_eq!(out, iron_js::Value::Number(0.0));
}

#[test]
fn a_text_added_to_itself_is_whole_on_both_sides() {
    assert_eq!(
        eval(
            "(function () {
                var a = 's';
                for (var i = 0; i < 24; i++) {
                    a += i;
                    if (a.length > 4000) a = 's';
                    a += a;
                }
                return a.length + a.includes('undefined') + a.slice(-6);
            })()"
        ),
        eval(
            "var a = 's';
             for (var i = 0; i < 24; i++) {
                a = [a, i].join('');
                if (a.length > 4000) a = 's';
                a = [a, a].join('');
             }
             a.length + a.includes('undefined') + a.slice(-6)"
        )
    );
}

/// Garbage is collected below compiled code: it has to stop for a function that
/// is not compiled yet, or never is, and allocates in a loop.
#[test]
fn garbage_of_functions_called_once_by_compiled_ones_is_collected() {
    let body = "var s = 0; for (var i = 0; i < 90000; i++) { var o = { i: [i] }; s += o.i[0]; }
                return s";
    let many: String = (0..260).map(|i| format!("var _{i};")).collect();
    let calls = "var last; for (var q = 0; q < 40; q++) last = b(q == 39); last";
    for source in [
        format!("function w() {{ {body} }} function b(z) {{ return z ? w() : 1 }} {calls}"),
        format!("function w() {{ {many} {body} }} function b(z) {{ return z ? w() : 1 }} {calls}"),
        format!("function b(z) {{ return z ? new Function('{many}' + `{body}`)() : 1 }} {calls}"),
        format!(
            "function W() {{ {many} this.s = (() => {{ {body} }})() }}
                 function b(z) {{ return z ? new W().s : 1 }} {calls}"
        ),
    ] {
        let mut engine = Engine::new(Limits {
            max_memory: 60_000,
            ..Limits::default()
        });
        let value = engine.eval(&source).map_err(|error| error.message);
        assert_eq!(value, Ok(Value::Number(4_049_955_000.0)), "{source}");
    }
}

#[test]
fn built_ins_call_compiled_functions_many_times() {
    let mut engine = Engine::new(Limits::default());
    let out = engine
        .eval(
            "const list = Array.from({ length: 200 }, (_, i) => i), out = [];
             // What it is given changes type half way: it is compiled again.
             out.push([...list, ...list.map(String)].map(x => x + x).slice(198, 202).join());
             out.push(list.reduce((a, x) => a + x));
             // Texts go in and come out.
             out.push(list.map(x => 'n' + x).filter(x => x.length < 3).map(x => x + '!').at(-1));
             // One that throws, inside of one that catches.
             let caught = 0;
             list.forEach(x => {
                 try { [x].forEach(y => { if (y % 3 == 0) throw new Error('at ' + y) }) }
                 catch (e) { caught += e.message.length }
             });
             out.push(caught);
             try { list.forEach(function late(x) { if (x == 150) throw new Error('late') }) }
             catch (e) { out.push(e.message, e.stack.split('late').length) }
             // `this` of each kind, and functions that keep their variables.
             const seen = new Set;
             list.forEach(function () { seen.add(typeof this) }, 'text');
             list.forEach(function () { 'use strict'; seen.add(typeof this) }, 'text');
             list.forEach(function () { seen.add(this === globalThis) });
             out.push([...seen].join());
             out.push(list.map(x => () => x).reduce((a, f) => a + f(), 0));
             // With arguments, a rest, a default, a name of its own.
             out.push(list.map(function () { return arguments.length }).at(-1));
             out.push(list.map((x, ...rest) => rest.length).at(-1));
             out.push(list.map(function me(x, i, all, more = 7) { return x && me ? more : 0 }).at(-1));
             // Sorting, replacing, and going over a map that grows.
             out.push(list.slice().sort((a, b) => b % 7 - a % 7 || a - b).slice(0, 3).join());
             out.push('a1b2c3'.repeat(20).replace(/[a-z](\\d)/g, (all, d, at, text) =>
                 d * 2 + (at + text.length) % 2).slice(-6));
             const map = new Map([[0, 0]]);
             map.forEach((v, k) => { if (k < 100) map.set(k + 1, v + k) });
             out.push(map.size, map.get(100));
             // Recursion through a built-in.
             const depth = n => n ? [n].map(x => depth(x - 1))[0] + 1 : 0;
             for (let i = 0; i < 40; i++) depth(5);
             out.push(depth(60));
             class P { constructor(x) { this.x = x } }
             out.push(list.map(x => new P(x)).filter(p => p instanceof P).length);
             out.push(list.map(x => Reflect.construct(P, [x]).x).at(-1));
             out.join('|')",
        )
        .unwrap();
    let expected = "396,398,00,11|19900|n9!|364|late|3|object,string,true|19900|3|2|7|6,13,20|\
                    246246|101|4950|60|200|199";
    assert_eq!(out, iron_js::Value::str(expected));
}

#[test]
fn objects_say_their_number_to_typed_arrays() {
    let mut engine = Engine::new(Limits::default());
    let out = engine
        .eval(
            "(function () {
                 const bytes = new Int8Array(1), seven = { valueOf() { return 7 } };
                 let sum = 0;
                 for (let i = 0; i < 100; i++) { bytes[0] = i % 2 ? seven : '3'; sum += bytes[0]; }
                 return sum;
             })()",
        )
        .unwrap();
    assert_eq!(out, iron_js::Value::Number(500.0));
}

#[test]
fn texts_from_getters_reach_built_ins() {
    let mut engine = Engine::new(Limits::default());
    let out = engine
        .eval(
            "const o = { n: 0, get text() { return 'a' + this.n++ } };
             let sum = 0;
             for (let i = 0; i < 100; i++) sum += Reflect.get(o, 'text').length + { ...o }.text.length;
             sum + Object.entries(o)[1][1]",
        )
        .unwrap();
    assert_eq!(out, iron_js::Value::str("690a200"));
}
