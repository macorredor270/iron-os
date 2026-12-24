//! Independent acceptance exam: JavaScript as real web pages use it.
//! Expected values are what a real browser prints.
use iron_js::{Engine, Limits, Value};

fn run(src: &str) -> String {
    let mut e = Engine::new(Limits {
        max_steps: 2_000_000,
        max_memory: 200_000,
        ..Limits::default()
    });
    match e.eval(&format!("'' + ({src})")) {
        Ok(Value::Str(s)) => s.to_string(),
        Ok(v) => format!("<{v:?}>"),
        Err(err) => format!("ERROR: {}", err.message),
    }
}

const CASES: &[(&str, &str, &str)] = &[
    (
        "let closures per iteration",
        "(()=>{var f=[];for(let i=0;i<3;i++)f.push(()=>i);return f.map(g=>g()).join()})()",
        "0,1,2",
    ),
    (
        "var closures",
        "(()=>{var f=[];for(var i=0;i<3;i++)f.push(()=>i);return f.map(g=>g()).join()})()",
        "3,3,3",
    ),
    (
        "destructuring",
        "(()=>{const {a, b:[c,...d], e=5} = {a:1, b:[2,3,4]}; return [a,c,d.length,e].join()})()",
        "1,2,2,5",
    ),
    (
        "object spread",
        "JSON.stringify({...{x:1,y:2}, y:3})",
        "{\"x\":1,\"y\":3}",
    ),
    ("templates", "`a${1+1}b${'c'.toUpperCase()}`", "a2bC"),
    (
        "classes",
        "(()=>{class A{constructor(x){this.x=x} get dbl(){return this.x*2} static k(){return 'k'}} class B extends A{constructor(){super(4)} m(){return super.dbl+1}} return new B().m()+A.k()})()",
        "9k",
    ),
    (
        "getters and setters",
        "(()=>{let o={_v:1,get v(){return this._v},set v(x){this._v=x*10}};o.v=2;return o.v})()",
        "20",
    ),
    (
        "typeof",
        "[typeof null, typeof undefined, typeof (()=>1), typeof 'x'].join()",
        "object,undefined,function,string",
    ),
    (
        "loose equality",
        "[0=='', null==undefined, '1'==1, NaN==NaN, [1]=='1'].join()",
        "true,true,true,false,true",
    ),
    (
        "optional chaining",
        "(()=>{const o={a:{b:0}}; return [o?.a?.b ?? 7, o.x?.y ?? 7, o.f?.()].join()})()",
        "0,7,",
    ),
    (
        "try/finally",
        "(()=>{let s='';try{try{throw new Error('e')}finally{s+='f'}}catch(e){s+=e.message}return s})()",
        "fe",
    ),
    (
        "labels",
        "(()=>{let n=0;out:for(let i=0;i<5;i++){for(let j=0;j<5;j++){if(j==2)continue out;if(i==3)break out;n++}}return n})()",
        "6",
    ),
    (
        "named function expression",
        "(function f(n){return n<2?n:f(n-1)+f(n-2)})(15)",
        "610",
    ),
    (
        "numeric sort",
        "[10,9,1,100,25].sort((a,b)=>a-b).join()",
        "1,9,10,25,100",
    ),
    (
        "default sort",
        "[10,9,1,100,25].sort().join()",
        "1,10,100,25,9",
    ),
    (
        "filter/map/reduce",
        "[1,2,3,4].filter(x=>x%2).map(x=>x*3).reduce((a,b)=>a+b,0)",
        "12",
    ),
    (
        "JSON round trip",
        "JSON.stringify(JSON.parse('{\"a\":[1,\"x\",{\"b\":null}],\"c\":true}'))",
        "{\"a\":[1,\"x\",{\"b\":null}],\"c\":true}",
    ),
    (
        "string methods",
        "'  Hola Mundo '.trim().split(' ').map(s=>s.slice(0,2)).join('-').padStart(8,'*')",
        "***Ho-Mu",
    ),
    (
        "for...of and entries",
        "(()=>{let s=0;for(const x of [1,2,3])s+=x;for(const [k,v] of Object.entries({a:4}))s+=v;return s})()",
        "10",
    ),
    (
        "for...in",
        "(()=>{let k=[];for(const p in {a:1,b:2})k.push(p);return k.join()})()",
        "a,b",
    ),
    (
        "arguments",
        "(function(){return arguments.length})(1,2,3)",
        "3",
    ),
    (
        "this in methods",
        "(()=>{const o={n:'x',f(){return this.n}}; return o.f()})()",
        "x",
    ),
    (
        "call/apply/bind",
        "(()=>{function f(a,b){return this.v+a+b} return f.call({v:1},2,3)+f.apply({v:1},[2,3])+f.bind({v:1},2)(3)})()",
        "18",
    ),
    (
        "manual prototypes",
        "(()=>{function P(){this.a=1} P.prototype.b=2; const p=new P(); return p.a+p.b})()",
        "3",
    ),
    (
        "numbers",
        "(()=>{return [0.1+0.2, (255).toString(16), (3.14159).toFixed(2), parseInt('08'), 1/0, -0 === 0].join()})()",
        "0.30000000000000004,ff,3.14,8,Infinity,true",
    ),
    (
        "Math",
        "[Math.max(1,5,3), Math.floor(-1.5), Math.round(2.5), Math.abs(-3)].join()",
        "5,-2,3,3",
    ),
    ("Date", "typeof Date.now()", "number"),
    (
        "async function",
        "(()=>{let r='';(async()=>{r+=await Promise.resolve('a')})();return 'sync'})()",
        "sync",
    ),
    (
        "generators",
        "(()=>{function* g(){yield 1;yield 2} return [...g()].join()})()",
        "1,2",
    ),
    (
        "Symbol.iterator",
        "(()=>{const o={*[Symbol.iterator](){yield 5}};return [...o][0]})()",
        "5",
    ),
    (
        "frozen object (strict)",
        "(()=>{'use strict';const o=Object.freeze({a:1});try{o.a=2}catch(e){return 'TypeError'}return o.a})()",
        "TypeError",
    ),
    (
        "function hoisting",
        "(()=>{return f(); function f(){return 'h'}})()",
        "h",
    ),
    (
        "global constructors",
        "String(12) + Number('3') + Boolean(0)",
        "123false",
    ),
    ("comma and ternary", "(1,2,3) > 2 ? 'si' : 'no'", "si"),
    (
        "Map and Set",
        "(()=>{const m=new Map();m.set('a',1);m.set('b',2);return m.size + new Set([1,1,2]).size})()",
        "4",
    ),
    (
        "instanceof",
        "(()=>{class A{};class B extends A{};const b=new B();return [b instanceof B, b instanceof A, [] instanceof Array].join()})()",
        "true,true,true",
    ),
    ("Promise.all type", "typeof Promise.all", "function"),
    (
        "strict equality of objects",
        "(()=>{const a={};return [a===a, a=={}, '5'===5].join()})()",
        "true,false,false",
    ),
    (
        "spread into call",
        "(()=>{const a=[1,2];return Math.max(...a)})()",
        "2",
    ),
];

#[test]
fn web_javascript_exam() {
    let failed: Vec<String> = CASES
        .iter()
        .filter_map(|(name, src, want)| {
            let got = run(src);
            (got != *want).then(|| format!("{name}: expected {want:?}, got {got:?}"))
        })
        .collect();
    assert!(
        failed.is_empty(),
        "{} of {} failed:\n{}",
        failed.len(),
        CASES.len(),
        failed.join("\n")
    );
}

#[test]
fn endless_loop_is_cut() {
    assert!(run("(()=>{while(true){}})()").starts_with("ERROR"));
}
