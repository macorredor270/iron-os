//! Semantics that a real engine must get right: temporal dead zones,
//! per-iteration environments, symbols, iteration of `Map`/`Set`, regular
//! expressions, `finally` around abrupt completions, generators and dates.

use iron_js::{Engine, Limits, Value};

fn eval(source: &str) -> String {
    let mut engine = Engine::new(Limits {
        max_steps: 1_000_000,
        max_memory: 200_000,
        ..Limits::default()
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

/// The same checks `tests/qemu.sh` runs inside IRON OS on every architecture.
#[test]
fn architecture_checks() {
    let mut engine = Engine::new(Limits::default());
    let value = engine.eval(concat!(include_str!("arch.js"), "r"));
    let value = value.map_err(|error| error.message).unwrap();
    assert_eq!(value.to_js_string(engine.heap()).to_string(), "ARCH-OK");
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
        ..Limits::default()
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
        ..Limits::default()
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
        ..Limits::default()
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
        ..Limits::default()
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
        ..Limits::default()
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
        ..Limits::default()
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
        ..Limits::default()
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
        ..Limits::default()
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
        ..Limits::default()
    });
    let value = engine
        .eval(
            "var h = 0xcbf29ce484222325n; h = BigInt.asUintN(64, (h ^ 97n) * 0x100000001b3n);\
             var i = 1n; i++; var bad; try { 1n + 1 } catch (e) { bad = 'mixed' }\
             var big = 2n ** 200n % 1000n;\
             [h.toString(16), typeof i, i, -7n / 2n, -7n % 2n, 1n == 1, 1n === 1, 2n > 1.5,\
              '10' == 10n, BigInt.asIntN(8, 255n), Number(5n), `${1n << 4n}`, !0n, bad, big].join()",
        )
        .unwrap();
    assert_eq!(
        value.to_js_string(engine.heap()),
        "af63dc4c8601ec8c,bigint,2,-3,-1,true,false,true,true,-1,5,16,true,mixed,376"
    );
}

#[test]
fn typed_arrays_share_bytes_and_check_bounds() {
    let mut engine = iron_js::Engine::new(iron_js::Limits {
        max_steps: 100_000,
        max_memory: 100_000,
        ..Limits::default()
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
        ..Limits::default()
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
        ..Limits::default()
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
    assert!((0..2048).any(|_| engine.compile_module("1").is_err()));
}

#[test]
fn proxy_traps_reflect_and_invariants() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let source = "var log='';var t={a:1};\
        var p=new Proxy(t,{get:function(o,k,r){log+='g';return Reflect.get(o,k,r)+1},\
        has:function(){return true},ownKeys:function(){return ['z']}});\
        var a=p.a;log+=a;log+=('q' in p);var r=Proxy.revocable({},{});r.revoke();\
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
        async function f(){log+='a';var v=await gate;log+=v;try{await Promise.reject('c')}catch(e){log+=e}}\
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

#[test]
fn nested_tagged_template() {
    check(&[
        (
            "(()=>{const t=(s,...v)=>s.raw.join('|')+'['+v.join()+']';return t`a${t`b${1}c`}d`})()",
            "a|d[b|c[1]]",
        ),
        (
            "(()=>{const t=s=>s;const f=()=>t`x`;return f()===f()})()",
            "true",
        ),
        (
            "(()=>{const t=(s,v)=>s[0]+v+s[1];return t`<${`(${t`[${2}]`})`}>`})()",
            "<([2])>",
        ),
    ]);
}

#[test]
fn big_big_int() {
    check(&[
        ("(2n**100n).toString()", "1267650600228229401496703205376"),
        (
            "String(123456789012345678901234567890n*987654321098765432109876543210n)",
            "121932631137021795226185032733622923332237463801111263526900",
        ),
        (
            "String((10n**30n)/7n)+','+String((10n**30n)%7n)",
            "142857142857142857142857142857,1",
        ),
        (
            "String(-(10n**30n)/7n)+','+String(-(10n**30n)%7n)",
            "-142857142857142857142857142857,-1",
        ),
        ("(2n**64n).toString(16)", "10000000000000000"),
        (
            "String(BigInt('0x'+'f'.repeat(20))+1n)",
            "1208925819614629174706176",
        ),
    ]);
}

#[test]
fn per_pass_let_captured_in_try_and_switch() {
    check(&[
        (
            "(()=>{let f=[];for(let i=0;i<3;i++){try{f.push(()=>i);if(i==1)throw 0}catch(e){f.push(()=>i*10)}finally{i+=0}}return f.map(g=>g()).join()})()",
            "0,1,10,2",
        ),
        (
            "(()=>{let f=[];for(let i=0;i<4;i++){switch(i%2){case 0:let a=i;f.push(()=>a+':'+i);continue;default:f.push(()=>i)}}return f.map(g=>g()).join()})()",
            "0:0,1,2:2,3",
        ),
        (
            "(()=>{let f=[],n=0;while(n<3){try{let k=n++;f.push(()=>k);continue}finally{}}return f.map(g=>g()).join()})()",
            "0,1,2",
        ),
    ]);
}

#[test]
fn unicode_properties() {
    check(&[
        (r#"'aé1 Ω_'.match(/\p{L}/gu).join('')"#, "aéΩ"),
        (r#"'aé1 Ω_'.replace(/\P{L}/gu,'')"#, "aéΩ"),
        (r#"/^\p{Lu}\p{Ll}+$/u.test('Éclair')"#, "true"),
        (
            r#"/\p{Script=Greek}/u.test('abcΩ')+','+/\p{Script=Greek}/u.test('abc')"#,
            "true,false",
        ),
        (r#"'x٣y'.search(/\p{Nd}/u)"#, "1"),
        (r#"/^[\p{L}\p{N}]+$/u.test('año2')"#, "true"),
    ]);
}

#[test]
fn regex_after_for_and_if() {
    check(&[
        (
            "(()=>{let n=0;for(let i=0;i<2;i++)/a/.test('a')&&n++;return n})()",
            "2",
        ),
        (
            "(()=>{if(true)/b/.exec('b');let r='';if(1)r=/c+/.source;return r})()",
            "c+",
        ),
        (
            "(()=>{let s='';while(s.length<1)/x/.test(s+='x');return s})()",
            "x",
        ),
    ]);
}

#[test]
fn member_division() {
    check(&[
        ("(()=>{const x={default:10};return x.default/2})()", "5"),
        (
            "(()=>{const x={return:12,in:6};return x.return/2/1+x.in /3})()",
            "8",
        ),
        (
            "(()=>{const x={default:10};let g=1;return x.default/2/g})()",
            "5",
        ),
    ]);
}

#[test]
fn var_redeclaration_keeps_value() {
    check(&[
        ("var x=1;var x;x", "1"),
        ("(()=>{var x=2;var x;return x})()", "2"),
        ("(()=>{function f(a){var a;return a}return f(3)})()", "3"),
        ("var y=1;{var y}y", "1"),
        ("var z=4;eval('var z');z", "4"),
    ]);
}

#[test]
fn array_holes() {
    check(&[
        ("[1,,3].length+':'+(1 in [1,,3])", "3:false"),
        ("[1,,3].join()", "1,,3"),
        ("(()=>{let n=0;[1,,3].forEach(()=>n++);return n})()", "2"),
        ("Object.keys([1,,3]).join()", "0,2"),
        ("1 in [1,,3].map(v=>v)", "false"),
        ("[...[1,,3]].map(String).join()", "1,undefined,3"),
        ("[,].length+','+[,,].length", "1,2"),
        (
            "[3,,1,undefined].sort().map(String).join()+':'+(3 in [3,,1,undefined].sort())",
            "1,3,undefined,:false",
        ),
        (
            "(()=>{const a=[1,2,3];delete a[1];return a.indexOf(undefined)+','+a.includes(undefined)})()",
            "-1,true",
        ),
        ("JSON.stringify([1,,3])", "[1,null,3]"),
    ]);
}

#[test]
fn redefinition_with_undefined_get() {
    check(&[
        (
            "(()=>{const o={};Object.defineProperty(o,'a',{get:()=>1,configurable:true});Object.defineProperty(o,'a',{get:undefined});const d=Object.getOwnPropertyDescriptor(o,'a');return String(o.a)+','+String(d.get)+','+('get' in d)+','+('value' in d)})()",
            "undefined,undefined,true,false",
        ),
        (
            "(()=>{const o={a:5};Object.defineProperty(o,'a',{get:undefined});return String(o.a)+','+('value' in Object.getOwnPropertyDescriptor(o,'a'))})()",
            "undefined,false",
        ),
    ]);
}

#[test]
fn error_stack() {
    check(&[
        ("typeof new Error('boom').stack", "string"),
        (
            "(()=>{function inner(){throw new TypeError('bad')}function outer(){inner()}try{outer()}catch(e){return e.stack.includes('bad')+','+e.stack.includes('inner')+','+e.stack.includes('outer')}})()",
            "true,true,true",
        ),
    ]);
}

#[test]
fn int32_and_remainder_edges() {
    check(&[
        ("(2147483647+1)|0", "-2147483648"),
        ("-2147483648/-1|0", "-2147483648"),
        ("2147483647*2147483647", "4611686014132420600"),
        ("Math.imul(2147483647,2147483647)", "1"),
        ("1<<31", "-2147483648"),
        ("1<<32", "1"),
        ("-1>>>0", "4294967295"),
        ("4294967296.5|0", "0"),
        ("(-2147483649)|0", "2147483647"),
        ("~~NaN", "0"),
        ("~Infinity", "-1"),
        ("Object.is(-4%2,-0)", "true"),
        ("Object.is(4%-2,0)", "true"),
        ("5%0", "NaN"),
        ("Infinity%3", "NaN"),
        ("3%Infinity", "3"),
        ("-7%3", "-1"),
        ("7%-3", "1"),
        ("5.5%2", "1.5"),
        ("Object.is((-2147483648)%(-1),-0)", "true"),
        ("2147483648>>0", "-2147483648"),
        ("Object.is(0*-1,-0)", "true"),
    ]);
}

#[test]
fn many_properties_with_removal() {
    check(&[
        (
            "(()=>{const o={};for(let i=0;i<100;i++)o['k'+i]=i;for(let i=0;i<100;i+=2)delete o['k'+i];let s=0;for(const k in o)s+=o[k];return Object.keys(o).length+','+s+','+Object.keys(o).slice(0,3).join()+','+('k0' in o)+','+o.k99})()",
            "50,2500,k1,k3,k5,false,99",
        ),
        (
            "(()=>{const o={};for(let i=0;i<40;i++)o['k'+i]=i;delete o.k5;o.k5='back';const k=Object.keys(o);return k.length+','+k[5]+','+k[39]+','+o.k5+','+o.k39})()",
            "40,k6,k5,back,39",
        ),
    ]);
}

#[test]
fn finally_shadowing_throw_break() {
    check(&[
        (
            "(()=>{let x='o';try{let x='t';throw x}catch(x){return (()=>{try{return x}finally{let x='f'}})()+x}})()",
            "tt",
        ),
        (
            "(()=>{let log='';for(let i=0;i<3;i++){try{if(i==1)throw i;log+=i}catch(i){log+='c'+i}finally{let i='f';log+=i}}return log})()",
            "0fc1f2f",
        ),
        (
            "(()=>{let n=0;a:for(;;){try{try{throw 1}finally{n++}}catch(e){n++}finally{break a}}return n})()",
            "2",
        ),
        (
            "(()=>{for(const v of [1,2]){try{throw v}finally{break}}return 'swallowed'})()",
            "swallowed",
        ),
        (
            "(()=>{try{try{return 1}finally{throw 'f'}}catch(e){return e}})()",
            "f",
        ),
        (
            "(()=>{let r='';do{try{try{throw 'a'}finally{r+='1';continue}}finally{r+='2'}}while(false);return r})()",
            "12",
        ),
    ]);
}

#[test]
fn array_methods_on_proxy_arrays() {
    check(&[
        ("Array.isArray(new Proxy([],{}))", "true"),
        ("new Proxy([1,2,3],{}).map(v=>v*2).join()", "2,4,6"),
        ("[0].concat(new Proxy([1,2],{})).join()", "0,1,2"),
        ("[[0],new Proxy([1],{})].flat().join()", "0,1"),
        ("JSON.stringify(new Proxy([1,[2]],{}))", "[1,[2]]"),
        (
            "Object.prototype.toString.call(new Proxy([],{}))",
            "[object Array]",
        ),
        (
            "(()=>{const t=[1];const p=new Proxy(t,{});p.push(2);p.splice(0,1);return t.join()+':'+p.length})()",
            "2:1",
        ),
        (
            "(()=>{let log=[];const p=new Proxy([5],{get:(t,k,r)=>{log.push(String(k));return Reflect.get(t,k,r)}});for(const v of p);return log.join()})()",
            "Symbol(Symbol.iterator),length,0,length",
        ),
    ]);
}

#[test]
fn proxy_traps_with_symbol_keys() {
    check(&[
        (
            "(()=>{const s=Symbol('s');let seen=[];const p=new Proxy({},{get:(t,k)=>{seen.push(typeof k);return k===s},set:(t,k,v)=>{seen.push(k===s);t[k]=v;return true},has:(t,k)=>k===s,deleteProperty:(t,k)=>{seen.push(k.description);return true}});const g=p[s];p[s]=1;const h=s in p;delete p[s];return g+','+h+','+seen.join()})()",
            "true,true,symbol,true,s",
        ),
        (
            "(()=>{const s=Symbol('d');const t={a:1,[s]:2};const k=Reflect.ownKeys(new Proxy(t,{}));return k.length+','+(k[1]===s)})()",
            "2,true",
        ),
        (
            "(()=>{const s=Symbol('e');let got;const p=new Proxy({},{defineProperty:(t,k,d)=>{got=k===s;return Reflect.defineProperty(t,k,d)},getOwnPropertyDescriptor:(t,k)=>Reflect.getOwnPropertyDescriptor(t,k)});p[s]=3;return got+','+Object.getOwnPropertySymbols(p).length+','+p[s]})()",
            "true,1,3",
        ),
    ]);
}

#[test]
fn closures_share_scopes_across_a_collection() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    engine
        .eval(
            "var make=()=>{let n=0,big={a:[1,2,3]};return {inc:()=>++n,get:()=>n+big.a.length}};\
             var c=make();for(let i=0;i<1000;i++)({i});c.inc()",
        )
        .unwrap();
    engine.collect();
    assert_eq!(
        engine.eval("c.inc()+','+c.get()").unwrap(),
        iron_js::Value::str("2,5")
    );
}

#[test]
fn natives_buffers_and_patched_iteration() {
    let code = "
        function thrown(f) { try { f(); return 'none' } catch (e) { return e.name } }
        var buffer = new ArrayBuffer(4, { maxByteLength: 8 }), view = new Uint8Array(buffer);
        buffer.resize(8);
        var grown = view.length, moved = buffer.transfer(2);
        Array.prototype[Symbol.iterator] = function* () { yield 42 };
        class A { constructor(a) { this.a = a } } class B extends A {}
        var [first] = [1];
        [thrown(() => new Math.max()), grown, view.length, buffer.detached,
         moved.byteLength, first, new B(7).a].join()
    ";
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let value = engine.eval(code).unwrap();
    assert_eq!(
        value.to_js_string(engine.heap()).to_string(),
        "TypeError,8,0,true,2,42,7"
    );
}

#[test]
fn appending_in_place_keeps_other_holders() {
    check(&[(
        "var g = 'a'; let l = 'b';
         function f() { let s = 'c'; const kept = s; s += 'd'; s += s;
             const inner = () => { s += 1 }; inner(); return [kept, s].join() }
         const k = g, m = l; g += 'x'; l += 'y'; g += g;
         var h = '\\ud83d'; h += '\\udca9';
         [k, g, m, l, f(), h.length, h === '\\u{1f4a9}'].join()",
        "a,axax,b,by,c,cdcd1,2,true",
    )]);
}

#[test]
fn iterator_helpers_and_disposal() {
    check(&[(
        "var closed = 0, order = [];
         var source = { __proto__: Iterator.prototype, i: 0,
             next() { return { done: false, value: ++this.i } }, return() { closed++; return {} } };
         var taken = source.map(x => x * 2).filter(x => x > 2).take(2).toArray();
         var found = source.some(x => true);
         var stack = new DisposableStack();
         stack.defer(() => order.push(1)); stack.defer(() => order.push(2)); stack.dispose();
         [taken, closed, found, order, stack.disposed, [...Iterator.concat([1], [2])]].join()",
        "4,6,2,true,2,1,true,1,2",
    )]);
}

#[test]
fn contextual_words_and_using() {
    check(&[(
        "var await = 1, yield = 2, order = [];
         function f(await) { function* g() { yield 3 } return await + g().next().value + yield }
         function h() {
             using a = { [Symbol.dispose]() { order.push('a') } };
             using b = { [Symbol.dispose]() { order.push('b'); throw 'late' } };
             return 'out';
         }
         var caught; try { h() } catch (e) { caught = e }
         [await, f(4), order, caught].join()",
        "1,9,b,a,late",
    )]);
}

#[test]
fn array_length_private_members_and_species() {
    check(&[(
        "function thrown(f) { try { f(); return 'none' } catch (e) { return e.name } }
         'use strict';
         var a = [1, 2]; Object.defineProperty(a, 'length', { writable: false });
         thrown(() => { 'use strict'; a.push(3) }); a[5] = 1; a[0] = 9;
         class C { #x = 1; #m() {} read(o) { return o.#x } write() { this.#m = 1 } put(o) { o.#x = 2 } }
         class U extends Uint8Array {}
         [thrown(() => { a.length = -1 }), a.length, a[0], new C().read(new C()),
          thrown(() => new C().read({})), thrown(() => new C().write()), thrown(() => new C().put({})),
          new U(3).slice(1) instanceof U, new U(3).map(x => x) instanceof U].join()",
        "RangeError,2,9,1,TypeError,TypeError,TypeError,true,true",
    )]);
}

#[test]
fn caches_follow_what_changes() {
    check(&[
        (
            "(()=>{try{var o={a:{}};o.a(Math.abs(1))}catch(e){return e.message.includes('`a`')}})()",
            "true",
        ),
        (
            "function P(){this.x=1} var a=new P(); var b=new P(); var hit=0; \
             Object.defineProperty(P.prototype,'x',{set(v){hit=v+1},configurable:true}); \
             var c=new P(); [a.x,b.x,c.x,hit].join()",
            "1,1,,2",
        ),
        (
            "var a=[1]; var n=a.push(2); var last=a.pop(); var s=Object.freeze([1]); \
             try{s.push(2)}catch(e){} [n,last,a.length,s.length,[].pop()].join()",
            "2,2,1,1,",
        ),
        (
            "var o={n:1}; for(var i=0;i<3;i++){o.n+=2; o.n++} var f=Object.freeze({n:1}); f.n+=1; [o.n,f.n].join()",
            "10,1",
        ),
        (
            "var A={get g(){return this.n}}, o=Object.create(Object.create(Object.create(Object.create(A)))); \
             o.n=1; var r=[]; function f(){return [o.g, o.m].join(':')} r.push(f(),f()); \
             A.m=2; r.push(f()); delete A.g; r.push(f()); Object.setPrototypeOf(o,null); r.push(f()); r.join()",
            "1:,1:,1:2,:2,:",
        ),
        (
            "function F(){} var r=[]; function f(){return [F.x, F.call === Math.max.call].join(':')} \
             r.push(f(),f()); Function.prototype.x=1; r.push(f()); F.x=2; r.push(f()); \
             delete F.x; delete Function.prototype.x; r.push(f()); r.join()",
            ":true,:true,1:true,2:true,:true",
        ),
    ]);
}

#[test]
fn weak_values_live_as_long_as_their_keys() {
    let mut engine = Engine::new(Limits {
        max_steps: 1_000_000,
        max_memory: 200_000,
        ..Limits::default()
    });
    // A chain: each value is the next key, so only the first is held.
    engine
        .eval(
            "var w=new WeakMap(), head={}; var k=head; \
             for(var i=0;i<100;i++){var v={i:i}; w.set(k,v); k=v} k=v=null",
        )
        .unwrap();
    engine.collect();
    let last = engine
        .eval("var k=head,v; while(v=w.get(k))k=v; k.i")
        .unwrap();
    assert_eq!(last.to_js_string(engine.heap()), "99");
}

#[test]
fn a_long_script_collects_its_garbage() {
    let mut engine = Engine::new(Limits {
        max_steps: 1_000_000_000,
        max_memory: 200_000,
        ..Limits::default()
    });
    // Far more temporaries than the limit, some held only by a frame.
    let source = "var keep = []; var n = N; function make(i) { var held = { i: i }; \
        for (var j = 0; j < 3; j++) { [j, { j: j }] } return held } \
        for (var i = 0; i < n; i++) { var o = make(i); if (i % 1000 == 0) keep.push(o) } \
        keep.length + ':' + keep[keep.length - 1].i";
    // Collecting at every step is slow: fewer rounds there.
    let rounds = if cfg!(feature = "gc-stress") {
        "3000"
    } else {
        "300000"
    };
    let source = &source.replace('N', rounds);
    let value = engine
        .eval(source)
        .map(|value| value.to_js_string(engine.heap()));
    assert_eq!(
        value.as_deref(),
        Ok(if cfg!(feature = "gc-stress") {
            "3:2000"
        } else {
            "300:299000"
        })
    );
}

#[test]
fn a_symbol_held_only_as_a_key_survives_a_collection() {
    let mut engine = Engine::new(Limits::default());
    engine
        .eval("var o = {}; (function () { o[Symbol('kept')] = 1 })()")
        .unwrap();
    engine.collect();
    let value = engine
        .eval("Object.getOwnPropertySymbols(o)[0].description")
        .map(|value| value.to_js_string(engine.heap()));
    assert_eq!(value.as_deref(), Ok("kept"));
}

#[test]
fn a_task_of_the_host_keeps_what_it_returns() {
    let mut engine = Engine::new(Limits::default());
    engine
        .eval(
            "function churn() { for (var i = 0; i < 300; i++) ({}) }
             function task() {
                 var kept = [];
                 for (var i = 0; i < 300; i++) kept.push({});
                 Promise.resolve().then(churn);
                 return { n: kept.length };
             }",
        )
        .unwrap();
    let task = engine.global_value("task");
    let Ok(Value::Object(result)) = engine.call_task(task, Vec::new()) else {
        panic!("no result");
    };
    assert_eq!(
        engine
            .heap()
            .get_property(result, "n")
            .to_js_string(engine.heap()),
        "300"
    );
}

/// Parameters from the first default that could look ahead are uninitialised.
#[test]
fn parameter_defaults_cannot_read_later_parameters() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let value = engine
        .eval(
            "const fails = f => { try { f(); return 0 } catch (e) { return e.name === 'ReferenceError' ? 1 : 0 } };
             [fails((x = y, y) => x), fails((x = x) => x), fails((x = Math.abs(y), y) => x),
              fails((x = () => y, y = x()) => x), ((a, b = a * 2) => b)(4)].join()",
        )
        .unwrap();
    assert_eq!(value.to_js_string(engine.heap()), "1,1,1,1,8");
}

/// Names above the last index are not indices, on 32-bit machines either.
#[test]
fn numbers_past_the_last_index_are_names() {
    let mut engine = iron_js::Engine::new(iron_js::Limits::default());
    let out = engine
        .eval(
            "var a = [0]; a[4294967296] = 1; a['4294967297'] = 2; a[4294967295] = 3;
             [a.length, a[0], a[1], a[4294967296], a['4294967297'], a[4294967295]].join()",
        )
        .unwrap();
    assert_eq!(out.to_js_string(engine.heap()), "1,0,,1,2,3");
}
