//! What a modern page needs from the engine: `await`, catchable errors,
//! accessors, `??=`, destructuring parameters, `encodeURIComponent`, a mapping
//! `Array.from` and the host-binding surface used by the browser.

use iron_js::{Engine, JsError, Limits, Value};

fn engine() -> Engine {
    Engine::new(Limits {
        max_steps: 1_000_000,
        max_memory: 200_000,
        ..Limits::default()
    })
}

fn text(engine: &mut Engine, source: &str) -> String {
    let value = engine.eval(source).expect(source);
    value.to_js_string(engine.heap())
}

fn number(engine: &mut Engine, source: &str) -> f64 {
    let value = engine.eval(source).expect(source);
    value.to_number(engine.heap()).expect("number")
}

#[test]
fn await_unwraps_promises() {
    let mut engine = engine();
    engine
        .eval(
            "async function f() {
                const a = await Promise.resolve(41);
                return a + 1;
            }
            var result = 0;
            f().then(function (value) { result = value; });",
        )
        .unwrap();
    assert_eq!(number(&mut engine, "result"), 42.0);

    // Two awaits and an awaited rejection caught by the function itself.
    engine
        .eval(
            "async function g() {
                const a = await Promise.resolve(1);
                const b = await Promise.resolve(2);
                try { await Promise.reject(new Error('boom')); } catch (e) { return a + b; }
                return 0;
            }
            var second = 0;
            g().then(function (value) { second = value; });",
        )
        .unwrap();
    assert_eq!(number(&mut engine, "second"), 3.0);
}

#[test]
fn async_functions_reject_instead_of_unwinding() {
    let mut engine = engine();
    engine
        .eval(
            "async function bad() { throw new TypeError('nope'); }
             var name = '';
             var message = '';
             bad().catch(function (error) { name = error.name; message = error.message; });",
        )
        .unwrap();
    assert_eq!(text(&mut engine, "name"), "TypeError");
    assert_eq!(text(&mut engine, "message"), "nope");
}

#[test]
fn engine_failures_are_catchable_errors() {
    let mut engine = engine();
    // A callback that throws used to reach the host as an uncatchable engine
    // error; now the outer `try` receives a real `Error`.
    assert_eq!(
        text(
            &mut engine,
            "var message = '';
             try { [1].map(function () { throw new Error('inner'); }); }
             catch (error) { message = error.message; }
             message"
        ),
        "inner"
    );

    // Too much recursion is a `RangeError`, not an abort.
    assert_eq!(
        text(
            &mut engine,
            "function f() { return f(); }
             var caught = '';
             try { f(); } catch (error) { caught = error.name; }
             caught"
        ),
        "RangeError"
    );
}

#[test]
fn define_property_installs_accessors() {
    let mut engine = engine();
    engine
        .eval(
            "var backing = 1;
             var object = {};
             Object.defineProperty(object, 'value', {
                 get: function () { return backing * 2; },
                 set: function (input) { backing = input + 1; },
                 enumerable: true
             });
             object.value = 4;",
        )
        .unwrap();
    assert_eq!(number(&mut engine, "backing"), 5.0);
    assert_eq!(number(&mut engine, "object.value"), 10.0);
}

#[test]
fn uri_encoding_works() {
    let mut engine = engine();
    assert_eq!(
        text(&mut engine, "encodeURIComponent('a b/c?d=é')"),
        "a%20b%2Fc%3Fd%3D%C3%A9"
    );
    assert_eq!(
        text(&mut engine, "encodeURI('http://a b/é')"),
        "http://a%20b/%C3%A9"
    );
    assert_eq!(
        text(&mut engine, "decodeURIComponent('a%20b%2Fc%3Fd%3D%C3%A9')"),
        "a b/c?d=é"
    );
}

#[test]
fn array_from_maps_every_element() {
    let mut engine = engine();
    assert_eq!(
        text(
            &mut engine,
            "Array.from([1, 2, 3], function (value) { return value * 2; }).join(',')"
        ),
        "2,4,6"
    );
    assert_eq!(
        text(
            &mut engine,
            "Array.from({length: 2}, function (_, index) { return index + 1; }).join(',')"
        ),
        "1,2"
    );
}

#[test]
fn parameters_can_destructure() {
    let mut engine = engine();
    assert_eq!(
        text(
            &mut engine,
            "function swap([a, b]) { return [b, a]; }
             var out = swap([1, 2]).join(','); out"
        ),
        "2,1"
    );
    assert_eq!(
        text(
            &mut engine,
            "function pick({x, y = 4}) { return x + y; } pick({x: 3})"
        ),
        7.0.to_string()
    );
    assert_eq!(
        text(
            &mut engine,
            "const join = ([key, value]) => key + ':' + value; join([1, 2])"
        ),
        "1:2"
    );
}

#[test]
fn logical_assignment_short_circuits() {
    let mut engine = engine();
    assert_eq!(
        text(
            &mut engine,
            "var a = null; a ??= 5;
             var b = 0; b ||= 7;
             var c = 1; c &&= 9;
             var o = {v: null}; o.v ??= 3;
             [a, b, c, o.v].join(',')"
        ),
        "5,7,9,3"
    );
    // The right side must not run when the left one decides.
    assert_eq!(
        number(
            &mut engine,
            "var calls = 0;
             var d = 1;
             d ??= (calls = 1);
             calls"
        ),
        0.0
    );
}

#[test]
fn host_bindings_build_a_document_like_object() {
    fn get_element_by_id(
        engine: &mut Engine,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        Ok(engine.create_object())
    }

    let mut engine = engine();
    let document = engine.create_object();
    engine.define_method(&document, "getElementById", get_element_by_id);
    engine.set_property_value(&document, "title", Value::str("Hola"));
    engine.set_host_handle(&document, 7);
    engine.set_global_value("document", document.clone());

    assert_eq!(text(&mut engine, "document.title"), "Hola");
    assert_eq!(
        text(&mut engine, "typeof document.getElementById"),
        "function"
    );
    assert_eq!(
        text(&mut engine, "typeof document.getElementById('main')"),
        "object"
    );
    // The host handle is hidden from the script.
    assert_eq!(
        text(&mut engine, "Object.keys(document).join(',')"),
        "title"
    );
    assert_eq!(engine.host_handle(&document), Some(7));
}

#[test]
fn resource_limits_are_not_catchable() {
    let mut engine = engine();
    // A `try/catch` must not turn an endless loop into a hang: the step limit
    // still ends the script with an error.
    assert!(
        engine
            .eval("var n = 0; while (true) { try { n = n + 1; } catch (error) { n = n + 1; } }")
            .is_err()
    );
}

#[test]
fn values_survive_between_scripts() {
    let mut engine = engine();
    engine.eval("var kept = {count: 1};").unwrap();
    assert_eq!(number(&mut engine, "kept.count"), 1.0);
    assert_eq!(text(&mut engine, "kept.count = 2; kept.count"), "2");
}

#[test]
fn in_operator_inside_nested_contexts() {
    let mut engine = engine();
    assert_eq!(number(&mut engine, "var c={x:1}; ('x' in c) ? 1 : 0"), 1.0);
    // `in` inside a function body declared in a `for` initialiser: the
    // restriction only applies to the initialiser's top level.
    assert_eq!(
        number(
            &mut engine,
            "for (var f = function(){ var c={x:1}; if(!('x' in c)) return 0; return 1; }; false;) {} 1"
        ),
        1.0
    );
    assert_eq!(
        number(
            &mut engine,
            "for (var g = (('x' in {x:1}) ? 1 : 0); false;) {} g"
        ),
        1.0
    );
}

#[test]
fn vars_declared_in_for_initialiser_survive() {
    let mut engine = engine();
    assert_eq!(number(&mut engine, "for (var g=5; false;) {} g"), 5.0);
    assert_eq!(number(&mut engine, "var h=0; for (h=5; false;) {} h"), 5.0);
}

#[test]
fn var_hoisting_crosses_blocks_without_stealing_parameter_slots() {
    let mut engine = engine();
    // A function compiled before a later `var` in a block must see that var.
    assert_eq!(
        number(
            &mut engine,
            "function f(){ return g; } if (true) { var g = 7; } f()"
        ),
        7.0
    );
    // Hoisted vars are declared after the parameters, not over them.
    assert_eq!(
        number(
            &mut engine,
            "(function(_){ var window = this; return _; })(5)"
        ),
        5.0
    );
    // The shape Google's account bootstrap uses, with a host-provided window.
    let window = engine.create_object();
    engine.set_global_this(window);
    assert_eq!(
        number(
            &mut engine,
            "this.gbar_ = {a:1}; (function(_){ var window = this; _._x = 1; })(this.gbar_); this.gbar_._x"
        ),
        1.0
    );
}

#[test]
fn generator_parameters_run_at_the_call() {
    let code = "var r = []; function* g({a}) { yield a }
        try { g(null) } catch (e) { r.push(e.name) }
        var it = g({a: 1}); r.push(it.next(9).value, it.next().done);
        function* h(x = r.push('p')) { r.push('b') } var i = h(); r.push('c'); i.next(); r.join()";
    assert_eq!(text(&mut engine(), code), "TypeError,1,true,p,c,b");
}

#[test]
fn empty_patterns_refuse_nullish() {
    let code = "var r = [];
        for (var s of ['({} = null) => 1', 'var {} = undefined']) {
            try { var v = eval(s); if (typeof v === 'function') v(); r.push('no') }
            catch (e) { r.push(e.name) }
        }
        r.join()";
    assert_eq!(text(&mut engine(), code), "TypeError,TypeError");
}

#[test]
fn for_of_constants_cannot_be_assigned() {
    let code = "var r = [];
        for (var s of ['for (const k of [1]) k++', 'for (const k in {a: 1}) k = 2',
            'for (const [a] of [[1]]) a = 2']) {
            try { var v = eval(s); if (typeof v === 'function') v(); r.push('no') }
            catch (e) { r.push(e.name) }
        }
        r.join()";
    assert_eq!(text(&mut engine(), code), "TypeError,TypeError,TypeError");
}

#[test]
fn a_descriptor_is_data_or_accessor_not_both() {
    let code = "try { Object.defineProperty({}, 'a', {get() {}, value: 1}) } catch (e) { e.name }";
    assert_eq!(text(&mut engine(), code), "TypeError");
}
