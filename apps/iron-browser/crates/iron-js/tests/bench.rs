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
        "map-numbers",
        "var m=new Map(),s=0; for(var i=0;i<100000;i++)m.set(i*7,i); for(var i=0;i<200000;i++){var v=m.get(i*7); if(v!==undefined)s+=v} for(var [k,v] of m)s+=k-v; for(var i=0;i<50000;i++)m.delete(i*14); s+=m.size",
    ),
    (
        "map-objects",
        "var ks=[]; for(var i=0;i<20000;i++)ks.push({i}); var w=new WeakMap(),m=new Map(),s=0; ks.forEach(k=>{w.set(k,k.i);m.set(k,k.i)}); for(var j=0;j<5;j++)for(var i=0;i<20000;i++)s+=w.get(ks[i])+m.get(ks[i])",
    ),
    (
        "set-strings",
        "var t=new Set(),n=0; for(var i=0;i<60000;i++)t.add('key-'+(i%5000)); for(var i=0;i<60000;i++)if(t.has('key-'+(i%9000)))n++; t.forEach(x=>n+=x.length)",
    ),
    (
        "dictionary",
        "var d={},n=0; for(var i=0;i<100000;i++){var k='w'+(i%3000); d[k]=(d[k]||0)+1} for(var k in d)n+=d[k]; for(var i=0;i<3000;i++)delete d['w'+i]",
    ),
    (
        "keys-assign",
        "var s=0; for(var i=0;i<30000;i++){var o={a:1,b:2,c:3,d:4,e:5},p=Object.assign({},o,{f:i}),q={...p,g:1}; s+=Object.keys(q).length+Object.entries(p).length}",
    ),
    (
        "sort",
        "var a=[],x=1; for(var i=0;i<30000;i++){x=(x*16807)%2147483647;a.push(x)} var b=a.slice().sort((p,q)=>p-q),c=a.slice().sort(),d=a.map(v=>({v})).sort((p,q)=>p.v-q.v); b[0]+c.length+d[0].v",
    ),
    (
        "spread",
        "var f=(...r)=>r.length,s=0,a=[1,2,3,4,5]; for(var i=0;i<60000;i++){s+=f(...a,i); var b=[...a,...a]; s+=b.length}",
    ),
    (
        "array-methods",
        "var a=Array.from({length:200},(_,i)=>i),s=0; for(var i=0;i<2000;i++){a.forEach(x=>{s+=x}); s+=a.indexOf(150)+a.findIndex(x=>x==120)+a.slice(20,90).length+a.concat([1,2]).length+(a.some(x=>x>150)?1:0)+(a.includes(199)?1:0); a.push(a.shift()); a.splice(50,1,a[50])}",
    ),
    (
        "hierarchy",
        "class A{constructor(){this.a=1} get g(){return this.a} set g(v){this.a=v} m(){return 1}} class B extends A{constructor(){super();this.b=2} m(){return super.m()+1}} class C extends B{m(){return super.m()+this.g}} class D extends C{static make(){return new D}} var s=0; for(var i=0;i<60000;i++){var d=D.make(); d.g=i; s+=d.m()+(d instanceof A?1:0)}",
    ),
    (
        "regex-real",
        r##"var src='const el = document.querySelector("#main .item"), url = `https://example.com/a/b?x=${n}&y=2`; // note\nfunction fooBar(a, b) { return a.b.c + 0x1f * 3.14e-2; }\n'.repeat(40),n=0; for(var k=0;k<10;k++){ var re=/\s+|\/\/[^\n]*|[A-Za-z_$][\w$]*|0x[\da-f]+|\d+(?:\.\d+)?(?:e[+-]?\d+)?|"(?:[^"\\]|\\.)*"|`(?:[^`\\]|\\.)*`|[-+*\/=(){};,.<>!&|?:\[\]]/gi,m; while(m=re.exec(src))n+=m[0].length; n+=src.replace(/([a-z])([A-Z])/g,(_,a,b)=>a+'-'+b.toLowerCase()).length+src.replace(/[&<>"']/g,'').length+src.split(/\r?\n/).length+(src.match(/\bfunction\b/g)||[]).length; n+=/(?:firefox|chrome|safari)\/(\d+)/i.test(src)?1:0 }"##,
    ),
    (
        "regex-small",
        r##"var n=0,u=['https://www.example.com:8080/path/to/page?x=1#top','someClassName--modifier active','  padded text  ','2024-05-17T10:20:30Z']; for(var i=0;i<8000;i++){ n+=/^(https?):\/\/([^\/:]+)(?::(\d+))?(\/[^?#]*)?(\?[^#]*)?(#.*)?$/.exec(u[0]).length; n+=u[1].replace(/--/g,'_').length+u[2].replace(/^\s+|\s+$/g,'').length+(/^\d{4}-\d\d-\d\dT/.test(u[3])?1:0)+(/(^|\s)active(\s|$)/.test(u[1])?1:0) }"##,
    ),
    (
        "templates",
        "var s=0; for(var i=0;i<60000;i++){var c=`item-${i%50} ${i&1?'on':'off'}`; s+=c.length+c.toUpperCase().length+c.indexOf('o'); if(c==='item-3 on')s++; s+=c.split(' ').length}",
    ),
    (
        "join",
        "var s=0; for(var k=0;k<30;k++){var p=[]; for(var i=0;i<3000;i++)p.push('<li class=\"x\">'+i+'</li>'); s+=p.join('').length}",
    ),
    (
        "churn",
        "var keep=[]; for(var i=0;i<100000;i++)keep.push({i,n:{v:i}}); var s=0; for(var i=0;i<600000;i++){var o={x:i,y:[i]}; s+=o.y[0]} s",
    ),
    (
        "generators",
        "function* g(n){for(var i=0;i<n;i++)yield i} var s=0; for(var k=0;k<100;k++)for(var x of g(300))s+=x",
    ),
    (
        "promises",
        "var s=0; async function f(i){await null; s+=i; return i} for(var i=0;i<8000;i++)f(i).then(x=>{s+=x})",
    ),
    (
        "trigonometry",
        "var s=0; for(var i=0;i<200000;i++){var x=i*0.37; s+=Math.sin(x)*Math.cos(x)+Math.sqrt(i)+Math.atan2(i,1000)}",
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
    // `BENCH_FILES`: scripts instead, a path after another.
    if let Ok(files) = std::env::var("BENCH_FILES") {
        for file in files.split_whitespace() {
            let code = std::fs::read_to_string(file).expect(file);
            let times = (0..5).map(|_| {
                let mut engine = Engine::new(limits());
                let t = Instant::now();
                engine.eval(&code).expect(file);
                t.elapsed().as_secs_f64() * 1e3
            });
            println!("{file} {:8.1} ms", median(times.collect()));
        }
        return;
    }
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
