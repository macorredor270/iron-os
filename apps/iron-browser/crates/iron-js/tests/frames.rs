//! Calls that reuse frames: what one call leaves must not reach the next.

use iron_js::{Engine, Limits, Value};

fn text(code: &str) -> String {
    let mut engine = Engine::new(Limits::default());
    match engine.eval(code).expect(code) {
        Value::Str(text) => text.to_string(),
        other => panic!("{code}: {other:?}"),
    }
}

#[test]
fn closures_keep_their_scope_through_recursion() {
    assert_eq!(
        text(
            "function make(n){var f=function(){return n}; return n ? [f].concat(make(n-1)) : [f]}
             function add(a,b){return a+b}
             var fs=make(5); add(1,2); fs.map(f=>f()).join()"
        ),
        "5,4,3,2,1,0"
    );
}

#[test]
fn generators_and_exceptions_between_reused_frames() {
    assert_eq!(
        text(
            "function keep(x){return ()=>x}
             function fail(x){var k=keep(x); if(x%2) throw k; return k}
             function* gen(){for(var i=0;i<4;i++){try{yield fail(i)()}catch(k){yield -k()}}}
             [...gen()].join()"
        ),
        "0,-1,2,-3"
    );
}

#[test]
fn missing_and_extra_arguments_and_this() {
    assert_eq!(
        text(
            "function f(a,b){return [a,b,typeof this].join(':')}
             'use strict';
             var o={f:f}; [f(1), o.f(1,2,3), f.call(null,4,5)].join()"
        ),
        "1::object,1:2:object,4:5:object"
    );
}
