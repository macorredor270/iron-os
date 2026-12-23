//! Semantics that a real engine must get right: temporal dead zones,
//! per-iteration environments, symbols, iteration of `Map`/`Set`, regular
//! expressions, `finally` around abrupt completions, generators and dates.

use iron_js::{Engine, Limits};

fn eval(source: &str) -> String {
    let mut engine = Engine::new(Limits {
        max_steps: 1_000_000,
        max_memory: 200_000,
    });
    match engine.eval(source) {
        Ok(value) => value.to_js_string(engine.heap()).to_string(),
        Err(error) => format!("ERROR: {}", error.message),
    }
}

fn check(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn temporal_dead_zone() {
    check(&[
        (
            "(()=>{try{x;let x=1}catch(e){return e.name}})()",
            "ReferenceError",
        ),
        (
            "(()=>{try{let x=(()=>x)();}catch(e){return e.name}})()",
            "ReferenceError",
        ),
        ("(()=>{try{typeof x;let x=1}catch(e){return 'no'}})()", "no"),
        ("(()=>{let a=1;{let a=2}return a})()", "1"),
        ("(()=>{return y;var y=3})()", "undefined"),
        (
            "(()=>{return f();function f(){return 'hoisted'}})()",
            "hoisted",
        ),
    ]);
}

#[test]
fn per_iteration_environments() {
    check(&[
        (
            "(()=>{let f=[];for(let i=0;i<3;i++)f.push(()=>i);return f.map(g=>g()).join()})()",
            "0,1,2",
        ),
        (
            "(()=>{let f=[];for(const x of [1,2,3])f.push(()=>x);return f.map(g=>g()).join()})()",
            "1,2,3",
        ),
        (
            "(()=>{let f=[];for(const k in {a:1,b:2})f.push(()=>k);return f.map(g=>g()).join()})()",
            "a,b",
        ),
        (
            "(()=>{let f=[];out:for(const a of [1,2]){for(const b of [1,2]){f.push(()=>a+','+b);if(b==1)continue out}}return f.map(g=>g()).join(';')})()",
            "1,1;2,1",
        ),
        (
            "(()=>{let s=0;for(const x of [1,2,3]){if(x==2)continue;s+=x}return s})()",
            "4",
        ),
    ]);
}

#[test]
fn symbols_are_unique_keys() {
    check(&[
        ("(()=>typeof Symbol('a'))()", "symbol"),
        (
            "(()=>{const s=Symbol('a');const o={[s]:1};return o[s]})()",
            "1",
        ),
        ("(()=>Symbol('x')===Symbol('x'))()", "false"),
        ("(()=>Symbol.for('k')===Symbol.for('k'))()", "true"),
        ("(()=>Symbol.keyFor(Symbol.for('k')))()", "k"),
        (
            "(()=>{const o={[Symbol('s')]:1,a:2};return Object.keys(o).join()})()",
            "a",
        ),
        (
            "(()=>{const o={[Symbol.iterator]:1};return o[Symbol.iterator]})()",
            "1",
        ),
    ]);
}

#[test]
fn map_and_set_are_iterable() {
    check(&[
        (
            "(()=>{const m=new Map([['a',1],['b',2]]);return [...m].map(p=>p.join(':')).join(',')})()",
            "a:1,b:2",
        ),
        (
            "(()=>{const m=new Map([['a',1]]);let out='';m.forEach((v,k)=>out+=k+v);return out})()",
            "a1",
        ),
        (
            "(()=>{const s=new Set([1,2,2]);return [...s].join()+'/'+s.size})()",
            "1,2/2",
        ),
        (
            "(()=>{const m=new Map([['a',1]]);let out='';for(const [k,v] of m)out+=k+v;return out})()",
            "a1",
        ),
        (
            "(()=>{const s=new Set([1,2]);return [...s.entries()].map(p=>p.join()).join('|')})()",
            "1,1|2,2",
        ),
    ]);
}

#[test]
fn regular_expressions() {
    check(&[
        ("/abc/.test('xxabcxx')", "true"),
        ("/^a.c$/.test('axxc')", "false"),
        ("'a1b22c'.match(/\\d+/)[0]", "1"),
        ("'a1b22c'.match(/\\d+/g).join()", "1,22"),
        ("'a1b22c'.replace(/\\d+/g, '#')", "a#b#c"),
        ("'a1b22c'.replace(/(\\d)(\\d)/, '$2$1')", "a1b22c"),
        ("'x=1;y=2'.split(/[;=]/).join('|')", "x|1|y|2"),
        ("'hello'.search(/l+/)", "2"),
        (
            "(()=>{const m=/(\\w+)@(\\w+)/.exec('joe@mail');return m[1]+'/'+m[2]})()",
            "joe/mail",
        ),
        ("/a/i.test('A') && !/a/.test('A')", "true"),
        ("/^b/m.test('a\\nb')", "true"),
        ("/a{2,3}/.exec('aaaa')[0]", "aaa"),
        ("/(?:ab)+/.exec('ababx')[0]", "abab"),
        ("/[^a-c]+/.exec('abcdx')[0]", "dx"),
        ("/\\bcat\\b/.test('a cat!')", "true"),
        ("/(.)\\1/.test('aa')", "true"),
        ("String(/ab/gi)", "/ab/gi"),
        ("new RegExp('a+','g').test('aaa')", "true"),
    ]);
}

#[test]
fn finally_covers_every_completion() {
    check(&[
        (
            "(()=>{let l='';try{l+='a'}finally{l+='b'}return l})()",
            "ab",
        ),
        (
            "(()=>{const f=()=>{try{return 1}finally{return 2}};return f()})()",
            "2",
        ),
        (
            "var l='';(()=>{for(let i=0;i<3;i++){try{if(i==1)continue;l+=i}finally{l+='|'}}})();l",
            "0||2|",
        ),
        (
            "var l='';(()=>{for(let i=0;i<3;i++){try{if(i==1)break;l+=i}finally{l+='|'}}})();l",
            "0||",
        ),
        (
            "(()=>{let l='';try{throw new Error('x')}catch(e){l+='c'+e.message}finally{l+='f'}return l})()",
            "cxf",
        ),
        (
            "(()=>{let l='';try{try{throw 1}finally{l+='i'}}catch(e){l+='o'+e}return l})()",
            "io1",
        ),
    ]);
}

#[test]
fn generators_delegate_and_close() {
    check(&[
        (
            "(()=>{function* g(){yield 1;yield 2}return [...g()].join()})()",
            "1,2",
        ),
        (
            "(()=>{function* g(){yield* [1,2,3]}return [...g()].join()})()",
            "1,2,3",
        ),
        (
            "(()=>{function* a(){yield 1;yield 2}function* b(){yield 0;yield* a();yield 3}return [...b()].join()})()",
            "0,1,2,3",
        ),
        (
            "(()=>{function* g(){const x=yield 1;yield x+1}const it=g();it.next();return it.next(41).value})()",
            "42",
        ),
        (
            "var l='';(()=>{function* g(){try{yield 1;yield 2}finally{l+='f'}}const it=g();it.next();it.return(9);return l})()",
            "f",
        ),
        (
            "var l='';(()=>{function* g(){try{yield 1}finally{l+='f'}}const it=g();it.next();const r=it.return(9);return l+'/'+r.value+'/'+r.done})()",
            "f/9/true",
        ),
        (
            "(()=>{function* g(){try{yield 1}catch(e){yield 'caught:'+e}}const it=g();it.next();return it.throw('boom').value})()",
            "caught:boom",
        ),
        (
            "(()=>{function* g(){try{yield 1}finally{yield 'cleanup'}}const it=g();it.next();return it.return(9).value})()",
            "cleanup",
        ),
    ]);
}

#[test]
fn date_and_boxed_primitives() {
    check(&[
        (
            "(()=>new Date(0).toISOString())()",
            "1970-01-01T00:00:00.000Z",
        ),
        (
            "(()=>new Date(86400000).toISOString())()",
            "1970-01-02T00:00:00.000Z",
        ),
        (
            "(()=>{const d=new Date('2020-03-05T06:07:08.009Z');return d.toISOString()+'/'+d.getFullYear()+'/'+d.getMonth()+'/'+d.getDate()})()",
            "2020-03-05T06:07:08.009Z/2020/2/5",
        ),
        ("(()=>String(new Date(2020,0,1).getDay()))()", "3"),
        (
            "(()=>{const s=new String('hi');return typeof s+'/'+s.length+'/'+s[0]+'/'+s.toUpperCase()})()",
            "object/2/h/HI",
        ),
        (
            "(()=>{const n=new Number(5);return (n+1)+'/'+n.valueOf()})()",
            "6/5",
        ),
        ("(()=>String(new Boolean(false)))()", "false"),
        ("(()=>({}).toString ? 'has' : 'no')()", "has"),
        ("({}) instanceof Object", "true"),
        ("(new Error('x')) instanceof Error", "true"),
    ]);
}

#[test]
fn promise_all_waits_for_every_value() {
    let mut engine = Engine::new(Limits {
        max_steps: 1_000_000,
        max_memory: 200_000,
    });
    engine
        .eval("var out='';Promise.all([Promise.resolve(1),2,Promise.resolve().then(()=>3)]).then(v=>out=v.join());")
        .expect("first script");
    let value = engine.eval("out").expect("second script");
    assert_eq!(value.to_js_string(engine.heap()), "1,2,3");
}

#[test]
fn syntax_that_real_sites_use() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    engine
        .eval(
            "var o = {x: 1}; var has = 'x' in o; if (!has) throw 1;\
             var a, b, c, d = {}; [a, d.q] = [1, 2]; ({y: b, z: c = 3} = {y: 2});\
             if (a + d.q + b + c !== 8) throw 2;\
             var f = async function () {}; class K { async m() {} }\
             var i = 0; do i++; while (i < 2) i++;\
             outer: for (;;) { if (i++ < 5) continue; break; }\
             l: for (var k in o) { break l; }\
             m: for (var j = function () { for (;;) break; }; ; ) { for (;;) break m; }\
             if (i !== 6) throw 3;",
        )
        .unwrap();
}

#[test]
fn eval_runs_in_the_global_scope() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    engine
        .eval(
            "var kept = {n: 1}; if (eval('var z = kept.n + 1; z') !== 2) throw 'value';\
             if (z !== 2 || eval(7) !== 7) throw 'global';\
             var ok = false; try { eval('(') } catch (e) { ok = true } if (!ok) throw 'catch';",
        )
        .unwrap();
}

#[test]
fn function_constructor_and_prototype() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    engine
        .eval(
            "if (Function('a', 'b', 'return a + b')(1, 2) !== 3) throw 'ctor';\
             function f() { return this.v }\
             if (Function.prototype.call.call(f, {v: 4}) !== 4) throw 'call';\
             if (Function.prototype.bind.call(f, {v: 5})() !== 5) throw 'bind';\
             if (!(f instanceof Function)) throw 'instanceof';",
        )
        .unwrap();
}

#[test]
fn functions_see_siblings_declared_later() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    engine
        .eval(
            "(function () { function a() { return b() } if (a() !== 1) throw 'a';\
             function b() { return 1 } })();\
             (function () { function f() { return new K().v + g() }\
             class K { constructor() { this.v = 1 } } { function g() { return 1 } }\
             if (f() !== 2) throw 'block'; })();",
        )
        .unwrap();
}

#[test]
fn super_spread_and_object_rest() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    engine
        .eval(
            "class A { constructor(a, b) { this.s = a + b } }\
             class B extends A { constructor(...x) { super(...x) } }\
             if (new B(1, 2).s !== 3) throw 'super';\
             var {a, ...r} = {a: 1, b: 2}; if (r.b !== 2 || 'a' in r) throw 'rest';",
        )
        .unwrap();
}

#[test]
fn object_is() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    engine
        .eval("if (!Object.is(NaN, NaN) || Object.is(0, -0) || !Object.is('a', 'a')) throw 1;")
        .unwrap();
}

#[test]
fn array_likes_and_iterables() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    engine
        .eval(
            "var o = {length: 0}; [].push.call(o, 5); if (o.length !== 1 || o[0] !== 5) throw 1;\
             var r = []; r.push.apply(r, {0: 1, length: 1}); if (r.length !== 1) throw 2;\
             if (Object.prototype.toString.call([]) !== '[object Array]') throw 3;\
             var [p, q] = new Set([1, 2]); if (q !== 2) throw 4;",
        )
        .unwrap();
}

#[test]
fn big_ints_are_their_own_type() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    let value = engine
        .eval(
            "var h = 0xcbf29ce484222325n; h = BigInt.asUintN(64, (h ^ 97n) * 0x100000001b3n);\
             var i = 1n; i++; var bad; try { 1n + 1 } catch (e) { bad = 'mixed' }\
             var big; try { 2n ** 200n } catch (e) { big = 'large' }\
             [h.toString(16), typeof i, i, -7n / 2n, -7n % 2n, 1n == 1, 1n === 1, 2n > 1.5,\
              '10' == 10n, BigInt.asIntN(8, 255n), Number(5n), `${1n << 4n}`, !0n, bad, big].join()",
        )
        .unwrap();
    assert_eq!(
        value.to_js_string(engine.heap()),
        "af63dc4c8601ec8c,bigint,2,-3,-1,true,false,true,true,-1,5,16,true,mixed,large"
    );
}

#[test]
fn typed_arrays_share_bytes_and_check_bounds() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    let value = engine
        .eval(
            "var b = new ArrayBuffer(8); var a = new Uint8Array(b); var v = new DataView(b);\
             v.setUint16(0, 0x1234); a[9] = 1; a[2] = 257; var sub = a.subarray(2, 4); sub[1] = 9;\
             var out = 0; try { v.getUint32(5) } catch (e) { out = 'range' }\
             var big = new BigUint64Array(1); big[0] = -1n;\
             var sum = 0; for (var x of sub) sum += x;\
             [a[0], a[1], a[2], a[3], a[9], a.length, sum, out, big[0],\
              new Int8Array([255]).join(), new Uint8Array(b.slice(0, 2)).join('-'),\
              ArrayBuffer.isView(v), new Uint8Array([3, 1, 2]).sort().join('')].join()",
        )
        .unwrap();
    assert_eq!(
        value.to_js_string(engine.heap()),
        "18,52,1,9,,8,10,range,18446744073709551615,-1,18-52,true,123"
    );
}

#[test]
fn private_fields_and_small_built_ins() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    engine
        .eval(
            "class C { #n = 1; #twice() { return this.#n * 2 } get v() { return this.#twice() } }\
             var c = new C(), w = new WeakMap(); w.set(c, 'w');\
             var out = [c.v, Object.keys(c).length, w.get(c), Reflect.has(c, 'v')].join();\
             Promise.allSettled([1, Promise.reject(2)]).then(function (r) {\
             out += '|' + r[0].status + ',' + r[1].reason })",
        )
        .unwrap();
    let value = engine.eval("out").unwrap();
    assert_eq!(value.to_js_string(engine.heap()), "2,0,w,true|fulfilled,2");
}

#[test]
fn array_iterators_and_to_string_tags() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
    });
    let value = engine
        .eval(
            "var it = ['a', 'b'].entries(); var first = it.next().value.join();\
             var t = Object.prototype.toString;\
             [first, it.next().done, Array.from([7, 8].keys()).join(), [...[5].values()][0],\
              t.call(null), t.call(undefined), t.call(1), t.call('s')].join('|')",
        )
        .unwrap();
    assert_eq!(
        value.to_js_string(engine.heap()),
        "0,a|false|0,1|5|[object Null]|[object Undefined]|[object Number]|[object String]"
    );
}

#[test]
fn module_records_its_requests() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let source = "import d,{a as b}from'x';import*as n from'y';export*from'z';\
                  export{b as c,d};export default class{}export const{p,q:r}={}";
    let (_, requests, _) = engine.compile_module(source).unwrap();
    assert_eq!(requests, ["x", "y", "z"]);
}

#[test]
fn module_attributes_and_limits() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let (_, requests, _) = engine
        .compile_module("import a from'a'with{type:'json'}")
        .unwrap();
    assert_eq!(requests, ["a\0json"]);
    assert!(
        engine
            .compile_module("import a from'a'with{type:'css'}")
            .is_err()
    );
    assert!((0..64).any(|_| engine.compile_module("1").is_err()));
}

#[test]
fn proxy_traps_reflect_and_invariants() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let source = "var log='';var t={a:1};\
        var p=new Proxy(t,{get:function(o,k,r){log+='g';return Reflect.get(o,k,r)+1},\
        has:function(){return true},ownKeys:function(){return ['z']}});\
        log+=p.a;log+=('q' in p);var r=Proxy.revocable({},{});r.revoke();\
        try{r.proxy.x}catch(e){log+='R'}\
        Object.defineProperty(t,'f',{value:1});\
        try{Reflect.ownKeys(p)}catch(e){log+='I'}log";
    assert_eq!(
        engine.eval(source).unwrap(),
        iron_js::Value::str("g2trueRI")
    );
}

#[test]
fn async_functions_pause_and_iterate() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let source = "var log='',go;var gate=new Promise(function(r){go=r});\
        async function f(){log+='a';log+=await gate;try{await Promise.reject('c')}catch(e){log+=e}}\
        async function* g(){yield 'd';yield 'e'}\
        class C{#x; static has(o){return #x in o}}\
        f().then(async function(){for await(const v of g())log+=v;\
        for await(let n of [Promise.resolve(1)])log+=n;log+=C.has(new C)+''+C.has({})});\
        log+='-';go('b')";
    engine.eval(source).unwrap();
    assert_eq!(
        engine.eval("log").unwrap(),
        iron_js::Value::str("a-bcde1truefalse")
    );
}
