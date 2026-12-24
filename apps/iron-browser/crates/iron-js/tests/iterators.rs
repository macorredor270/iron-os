//! Generators, iteration protocol and per-iteration loop environments.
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

fn fails(src: &str) -> bool {
    let mut e = Engine::new(Limits {
        max_steps: 200_000,
        max_memory: 200_000,
        ..Limits::default()
    });
    e.eval(src).is_err()
}

#[test]
fn let_loop_environments() {
    assert_eq!(
        run("(()=>{const f=[];for(let i=0;i<3;i++)f.push(()=>i);return f.map(g=>g()).join()})()"),
        "0,1,2"
    );
    // `continue` and `break` keep the right environment too.
    assert_eq!(
        run(
            "(()=>{const f=[];for(let i=0;i<5;i++){if(i==2)continue;if(i==4)break;f.push(()=>i)}return f.map(g=>g()).join()})()"
        ),
        "0,1,3"
    );
    // A closure can still change its own iteration's variable.
    assert_eq!(
        run(
            "(()=>{const f=[];for(let i=0;i<2;i++){f.push(()=>{i+=10;return i})}return f[0]()+','+f[0]()+','+f[1]()})()"
        ),
        "10,20,11"
    );
    // Labelled `continue` out of a nested loop.
    assert_eq!(
        run(
            "(()=>{let n=0;out:for(let i=0;i<3;i++){for(let j=0;j<3;j++){if(j==1)continue out;n++}}return n})()"
        ),
        "3"
    );
    // The head's variable does not leak into the enclosing scope.
    assert_eq!(
        run("(()=>{for(let i=0;i<1;i++){} return typeof i})()"),
        "undefined"
    );
}

#[test]
fn generator_lifecycle() {
    assert_eq!(
        run("(()=>{function* g(){yield 1;yield 2}return [...g()].join()})()"),
        "1,2"
    );
    assert_eq!(
        run(
            "(()=>{function* g(a){yield a+1;return 9}const it=g(1);const first=it.next();const last=it.next();const after=it.next();return [first.value,first.done,last.value,last.done,after.value,after.done].join()})()"
        ),
        "2,false,9,true,,true"
    );
    // Calling a generator does not run its body.
    assert_eq!(
        run("(()=>{let ran=false;function* g(){ran=true;yield 1}g();return ran})()"),
        "false"
    );
    assert_eq!(
        run(
            "(()=>{function* counter(){let i=0;while(i<3){yield i;i++}}let s='';for(const v of counter())s+=v;return s})()"
        ),
        "012"
    );
    // Generators work as object and class methods.
    assert_eq!(
        run("(()=>{const o={*g(){yield 1;yield 2}};return [...o.g()].join()})()"),
        "1,2"
    );
    assert_eq!(
        run("(()=>{class C{*g(){yield 3}};const c=new C();return [...c.g()][0]})()"),
        "3"
    );
    // An infinite generator cannot hang the engine.
    assert!(fails("function* g(){while(true){yield 1}}[...g()]"));
}

#[test]
fn iteration_protocol() {
    assert_eq!(
        run("(()=>{const o={*[Symbol.iterator](){yield 5}};return [...o][0]})()"),
        "5"
    );
    assert_eq!(
        run(
            "(()=>{const o={[Symbol.iterator](){let i=0;return {next:()=>({value:i++,done:i>2})}}};return [...o].join()})()"
        ),
        "0,1"
    );
    assert_eq!(
        run("(()=>{const o={[Symbol.iterator](){return [4,5][Symbol.iterator]()}};return 'x'})()"),
        "x"
    );
    // A non-iterable is an error, not a silent empty list.
    assert!(fails("[...{}]"));
}

#[test]
fn hostile_generator_input() {
    // Yielding huge values is stopped by the memory bound.
    assert!(fails(
        "function* g(){while(true){yield new Array(1000).fill(1)}}[...g()]"
    ));
}
