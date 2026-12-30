//! `cargo test --release -p iron-js --test bench -- --ignored --nocapture`
//!
//! `BENCH_ONLY=loop` runs one workload.
use iron_js::{Engine, Limits};
use std::time::Instant;

const WORKLOADS: &[(&str, &str)] = &[
    (
        "properties",
        "var o={a:1,b:2,c:3,d:4},s=0; for(var i=0;i<600000;i++){o.a=i; s+=o.a+o.b+o.c+o.d}",
    ),
    (
        "calls",
        "function add(a,b){return a+b} var s=0; for(var i=0;i<600000;i++){s=add(s,i)}",
    ),
    (
        "closures",
        "function mk(n){return function(x){return x+n}} var s=0; for(var i=0;i<150000;i++){s+=mk(i)(1)}",
    ),
    (
        "strings",
        "var s=''; for(var i=0;i<100000;i++){s+='x'+(i%10)} s.length",
    ),
    (
        "string-prop",
        "var o={s:''}; for(var i=0;i<100000;i++){o.s+='x'+(i%10)} o.s.length",
    ),
    (
        "arrays",
        "var a=[]; for(var i=0;i<200000;i++)a.push(i); var s=a.map(x=>x*2).filter(x=>x%3==0).reduce((p,x)=>p+x,0)",
    ),
    (
        "destructuring",
        "var s=0,p=[1,2]; for(var i=0;i<200000;i++){var [a,b]=p; [a,b]=[b,a]; s+=a-b}",
    ),
    (
        "json",
        "var o={list:[]}; for(var i=0;i<2000;i++)o.list.push({id:i,name:'n'+i,ok:true}); for(var k=0;k<10;k++)JSON.parse(JSON.stringify(o))",
    ),
    (
        "regex",
        "var re=/(\\d+)-(\\w+)/,s=0; for(var i=0;i<60000;i++){var m=re.exec('id '+i+'-abc'); s+=m[1].length}",
    ),
    (
        "string-index",
        "var s='abcdefghij'.repeat(5000),h=0; for(var i=0;i<s.length;i++){h=(h+s.charCodeAt(i)+s[i].length+s.slice(i,i+3).length)|0}",
    ),
    (
        "string-unicode",
        "var s='añ😀déf'.repeat(3000),h=0; for(var i=0;i<s.length;i++){h=(h+s.charCodeAt(i))|0} for(var i=0;i<2000;i++)h+=s.indexOf('é',i*7)",
    ),
    (
        "split-replace",
        "var s='alpha, beta, gamma, delta; '.repeat(500),n=0; for(var k=0;k<40;k++){n+=s.split(', ').length+s.replace(/a/g,'A').length+s.replaceAll('beta','B').length+s.split(/[,;] */).join('|').toUpperCase().length}",
    ),
    (
        "regex-long",
        "var s='lorem ipsum dolor sit amet '.repeat(4000)+'key=value42',n=0; for(var k=0;k<50;k++){n+=/(\\w+)=(\\w+\\d)/.exec(s)[0].length+s.search(/\\d+/)}",
    ),
    (
        "classes",
        "class A{#v=1;constructor(x){this.x=x} get v(){return this.#v} sum(){return this.x+this.v}} class B extends A{sum(){return super.sum()+1}} var s=0; for(var i=0;i<100000;i++){s+=new B(i).sum()}",
    ),
    (
        "objects",
        "var keep=[]; for(var i=0;i<300000;i++){var o={x:i,y:i+1,z:[i]}; if(i%10==0)keep.push(o)} keep.length",
    ),
    (
        "methods",
        "function P(x){this.x=x} P.prototype.get=function(){return this.x}; var p=new P(1),s=0; for(var i=0;i<600000;i++){s+=p.get()+p.x}",
    ),
    (
        "indexing",
        "var a=[1,2,3,4,5,6,7,8],s=0; for(var i=0;i<600000;i++){a[i&7]=i; s+=a[(i+1)&7]+a.length}",
    ),
    (
        "typed",
        "var t=new Int32Array(1000),s=0; for(var k=0;k<300;k++){for(var i=0;i<t.length;i++){t[i]=i; s+=t[i]+t.byteLength}}",
    ),
    (
        "loop",
        "var s=0; for(var i=0;i<2000000;i++){s=(s+i*3)%1000003}",
    ),
    (
        "loop-local",
        "(function(){var s=0; for(var i=0;i<2000000;i++){s=(s+i*3)%1000003}})()",
    ),
];

#[test]
#[ignore = "a benchmark"]
fn bench() {
    let limits = || Limits {
        max_steps: u64::MAX,
        max_memory: usize::MAX,
        ..Limits::default()
    };
    let median = |mut t: Vec<f64>| {
        t.sort_by(f64::total_cmp);
        t[t.len() / 2]
    };
    let start = (0..21).map(|_| {
        let t = Instant::now();
        let engine = Engine::new(limits());
        let ms = t.elapsed().as_secs_f64() * 1e3;
        drop(engine);
        ms
    });
    let engine = Engine::new(limits());
    println!(
        "{:12} {:8.3} ms, {} objects",
        "start-up",
        median(start.collect()),
        engine.live_objects()
    );
    let only = std::env::var("BENCH_ONLY").ok();
    for (name, code) in WORKLOADS {
        if only.as_ref().is_some_and(|only| only != name) {
            continue;
        }
        let times = (0..5).map(|_| {
            let mut engine = Engine::new(limits());
            let t = Instant::now();
            engine.eval(code).expect(name);
            t.elapsed().as_secs_f64() * 1e3
        });
        println!("{name:12} {:8.1} ms", median(times.collect()));
    }
    memory();
}

/// Resident bytes, on Linux; elsewhere the memory line is left out.
fn resident() -> Option<usize> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    Some(statm.split(' ').nth(1)?.parse::<usize>().ok()? * 4096)
}

/// What 200 000 small objects held by a script cost each.
fn memory() {
    const COUNT: usize = 200_000;
    let mut engine = Engine::new(Limits {
        max_steps: u64::MAX,
        max_memory: usize::MAX,
        ..Limits::default()
    });
    engine.eval("var keep=new Array(200000).fill(0)").unwrap();
    let Some(before) = resident() else { return };
    engine
        .eval("for(var i=0;i<200000;i++)keep[i]={x:i,y:i,z:i}")
        .unwrap();
    let after = resident().unwrap_or(before);
    println!(
        "small object {:8} bytes",
        after.saturating_sub(before) / COUNT
    );
}
