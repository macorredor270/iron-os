use iron_js::{Engine, Limits};

fn text(source: &str) -> String {
    let mut engine = Engine::new(Limits::default());
    let value = engine.eval(source).expect(source);
    value.to_js_string(engine.heap())
}

#[test]
fn atomics_on_shared_memory() {
    let out = text(
        "var b = new SharedArrayBuffer(8, {maxByteLength: 16}); var a = new Int32Array(b);
         Atomics.add(a, 0, 5); Atomics.compareExchange(a, 0, 5, 9); b.grow(12);
         [Atomics.load(a, 0), a.length, Atomics.wait(a, 0, 1), Atomics.notify(a, 0),
          Object.prototype.toString.call(b)].join()",
    );
    assert_eq!(out, "9,3,not-equal,0,[object SharedArrayBuffer]");
}

#[test]
fn lazy_globals_look_like_data() {
    let out = text(
        "['Atomics','Intl','Temporal'].map(n =>
           'value' in Object.getOwnPropertyDescriptor(globalThis, n)).join()",
    );
    assert_eq!(out, "true,true,true");
}

#[test]
fn half_floats_and_copy_within() {
    let out = text(
        "var h = new Float16Array([1.5, 65520, -0.00006, NaN]);
         var t = new Uint8Array([1,2,3,4,5]).copyWithin(1, 3);
         [h[0], h[1], h[2] < 0, h[3], h.byteLength, t.join('')].join()",
    );
    assert_eq!(out, "1.5,Infinity,true,NaN,8,14545");
}

#[test]
fn symbols_have_wrapper_objects() {
    let out = text(
        "var s = Symbol('d'); var w = Object(s); var o = {}; o[w] = 1;
         [typeof w, w instanceof Symbol, w.valueOf() === s, w == s, o[s], w.description,
          w.toString()].join()",
    );
    assert_eq!(out, "object,true,true,true,1,d,Symbol(d)");
}

#[test]
fn array_holes_set_records_and_big_int_conversion() {
    let out = text(
        "Array.prototype[1] = 'p'; var seen = [, , 3].reduce((a, b) => a + b, '');
         delete Array.prototype[1];
         var s = new Set([1, 2, 3]).intersection({size: 1, has: () => false,
           keys: () => [2].values()});
         [seen, [...s].join(), BigInt({valueOf: () => 7}), Number.prototype.toFixed(1),
          BigInt.asUintN(8, '257')].join()",
    );
    assert_eq!(out, "p3,2,7,0.0,1");
}

#[test]
fn typed_copies_and_new_iterator_helpers() {
    let out = text(
        "var a = new Int8Array([3,1,2]);
         [a.toSorted().join(''), a.toReversed().join(''), a.with(-1, 9).join(''), a.join(''),
          [1,2,3].values().chunks(2).toArray().join('/'), [1,2].values().includes(2),
          [1,null].values().join('-')].join()",
    );
    assert_eq!(out, "123,213,319,312,1,2/3,true,1-");
}

#[test]
fn promise_combinators_zip_and_accessor_length() {
    let out = run_jobs(
        "var out = [], a = [0]; Object.defineProperty(a, '4', {get: () => 1});
         out.push(a.length, Iterator.zip([[1,2,3],[4,5]]).toArray().join('/'));
         class P extends Promise {}
         Promise.all([1, Promise.resolve(2)]).then(v => out.push(v.join('')));
         Promise.any([Promise.reject(3)]).catch(e => out.push(e.errors[0]));
         out.push(P.resolve(1) instanceof P);",
    );
    assert_eq!(out, "5,1,4/2,5,true,12,3");
}

fn run_jobs(source: &str) -> String {
    let mut engine = Engine::new(Limits::default());
    engine.eval(source).expect(source);
    let value = engine.eval("out.join()").expect("out");
    value.to_js_string(engine.heap())
}

#[test]
fn accessor_elements_run_when_copied_and_the_last_index_is_a_name() {
    let out = run_jobs(
        "var a = [0, 1, 2]; Object.defineProperty(a, '0', {get() { a.push(4); return 0 }});
         var b = Object.assign([7], {'4294967295': 1});
         var out = [a.with(1, 4).join(''), b.length, b['4294967295']];",
    );
    assert_eq!(out, "042,1,1");
}

#[test]
fn lazy_prelude_sections_look_like_methods() {
    let out = text(
        "var d = Object.getOwnPropertyDescriptor(Promise, 'all');
         var s = new Set([1]); var u = s.union(new Set([2]));
         Iterator.zip = 5;
         [typeof d.value, d.writable, d.enumerable, u.size, Iterator.zip, typeof globalThis['@@section']].join()",
    );
    assert_eq!(out, "function,true,false,2,5,undefined");
}

#[test]
fn more_lazy_sections_and_own_iterators() {
    let out = text(
        "var s = new DisposableStack(); var n = 0; s.defer(() => n++); s.dispose();
         console.time('t'); var a = [1]; a[Symbol.iterator] = function* () { yield 7 };
         var seen; for (var x of a) seen = x;
         [n, 'a'.big(), typeof console.table, new Uint8Array([255]).toHex(), seen,
          new SuppressedError(1, 2).error].join()",
    );
    assert_eq!(out, "1,<big>a</big>,function,ff,7,1");
}

#[test]
fn typed_elements_take_only_plain_definitions() {
    let out = text(
        "var a = new Uint8Array(2);
         [Reflect.defineProperty(a, '0', {value: 7}), Reflect.defineProperty(a, '2', {value: 1}),
          Reflect.defineProperty(a, '-0', {value: 1}),
          Reflect.defineProperty(a, '1', {value: 1, writable: false}), a[0],
          Map.groupBy([1, 2, 3], x => x % 2).get(1).join('')].join()",
    );
    assert_eq!(out, "true,false,false,false,7,13");
}

#[test]
fn species_stack_and_typed_keys() {
    let out = text(
        "class A extends Array {}
         const a = A.from([1, 2, 3]);
         const t = new Uint8Array(2);
         t['1.5'] = 7; t['-1'] = 7;
         const e = new Error('x');
         [a.map(x => x) instanceof A, a.filter(x => x) instanceof A, a.slice(1) instanceof A,
          a.concat(4).length, Object.keys(t).join(''), e.hasOwnProperty('stack'),
          e.stack.startsWith('Error: x'), ({}).stack === undefined].join()",
    );
    assert_eq!(out, "true,true,true,4,01,false,true,true");
}

#[test]
fn holes_and_redefined_species() {
    let out = text(
        "var a = [1, , 3], seen = [];
         a.forEach((x, i) => { seen.push(i + ':' + x); if (i == 0) Array.prototype[1] = 9 });
         delete Array.prototype[1];
         function B(n) { return { made: n } }
         Object.defineProperty(Array, Symbol.species, { configurable: true, get: () => B });
         [seen.join(), [1, 2].map(x => x).made, [5].indexOf(5)].join()",
    );
    assert_eq!(out, "0:1,1:9,2:3,2,0");
}

#[test]
fn sort_writes_elements_only_and_resolvers_take_one_argument() {
    let out = text(
        "var a = [3, 1, 2];
         Object.defineProperty(a, 'length', { writable: false });
         var n; new Promise(r => { n = r.length });
         [a.sort().join(''), n].join()",
    );
    assert_eq!(out, "123,1");
}

#[test]
fn typed_fields_are_prototype_getters() {
    let out = text(
        "var t = new Uint16Array(4), v = new DataView(t.buffer, 2);
         Object.defineProperty(t, 'length', { value: 9, configurable: true });
         var own = t.length; delete t.length; t.set({ length: 2, 0: 5, 1: 6 }, 1);
         [own, t.length, t.byteLength, v.byteLength, v.byteOffset, t.hasOwnProperty('buffer'), t.join('')].join()",
    );
    assert_eq!(out, "9,4,8,6,2,false,0560");
}

#[test]
fn time_strings_carry_no_date() {
    let out = text(
        "var t = new Temporal.PlainTime(12, 34);
         [t.equals('1976-11-18T12:34'), t.since('12:34[u-ca=iso8601]').toString()].join()",
    );
    assert_eq!(out, "true,PT0S");
}

#[test]
fn typed_fields_follow_redefinitions() {
    let out = text(
        "var buffer = new ArrayBuffer(8), t = new Uint8Array(buffer, 2), seen = [];
         function read() { seen.push(t.length, t.byteOffset, t['byteLength']) }
         read(); buffer.transfer(); read();
         var u = new Int8Array(3), shared = Object.getPrototypeOf(Int8Array.prototype);
         function length() { seen.push(u.length) }
         length();
         Object.defineProperty(Int8Array.prototype, 'length', { value: 7, configurable: true });
         length(); delete Int8Array.prototype.length;
         Object.defineProperty(shared, 'length', { value: 8, configurable: true }); length();
         Object.defineProperty(shared, 'length', { get: () => 9, configurable: true }); length();
         seen.join()",
    );
    assert_eq!(out, "6,2,6,0,0,0,3,7,8,9");
}

#[test]
fn collections_leave_an_endless_iterator_at_the_first_bad_entry() {
    let out = text(
        "var closed = 0;
         var it = { [Symbol.iterator]() { return { next() { return { value: 1, done: false } }, return() { closed++; return {} } } } };
         var sym = { [Symbol.iterator]() { return { next() { return { value: Symbol(), done: false } } } } };
         try { new Map(sym) } catch (e) { closed += e instanceof TypeError ? 0 : 1000 }
         for (const make of [() => new Map(it), () => new WeakMap(it), () => new WeakSet(it), () => Object.fromEntries(it)]) {
           try { make() } catch (e) { closed += 10 }
         }
         [closed, new Set([1, 1, 2]).size, Object.fromEntries(new Map([['a', 2]])).a].join()",
    );
    assert_eq!(out, "44,2,2");
}

#[test]
fn base64_into_an_array_and_month_strings() {
    let out = text(
        "var t = new Uint8Array(4), r = t.setFromBase64('Zm9v YmFy'), h = t.setFromHex('0102');
         [r.read, r.written, h.written, t.join(' '), Uint8Array.fromBase64('Zm8').toBase64(),
          new Temporal.PlainYearMonth(1976, 11).equals('1976-11-18'),
          new Uint8Array([1,2,3]).subarray(-1.5)[0]].join()",
    );
    assert_eq!(out, "4,3,2,1 2 111 0,Zm8=,true,3");
}

#[test]
fn array_methods_box_the_receiver_and_from_async_builds_with_its_constructor() {
    let out = run_jobs(
        "var out = [Array.prototype.map.call('ab', (c, i, o) => typeof o).join(), Array.prototype.keys.length];
         function C() { this.made = true }
         Array.fromAsync.call(C, [1, Promise.resolve(2)]).then(a => out.push(a.made, a.length, a[1]))",
    );
    assert_eq!(out, "object,object,0,true,2,2");
}

#[test]
fn typed_array_methods_refuse_a_data_view() {
    let out = text(
        "var v = new DataView(new ArrayBuffer(4)); var P = Object.getPrototypeOf(Int8Array.prototype);
        [P.fill, P.join, P.reverse, P.set].map(function (m) {
            try { m.call(v, []); return 'ran'; } catch (e) { return e.name; }
        }).join() + ',' + v.getUint8(0)",
    );
    assert_eq!(out, "TypeError,TypeError,TypeError,TypeError,0");
}

#[test]
fn define_property_follows_the_array_length_rules() {
    let out = text(
        "var a = [0, 1]; Object.defineProperty(a, 1, { configurable: false });
        var r = [Reflect.defineProperty(a, 'length', { value: 0 }), a.length];
        var b = []; Object.defineProperty(b, 'length', { value: true, writable: false });
        r.push(b.length, Reflect.defineProperty(b, 3, { value: 1 }),
            Reflect.defineProperty(b, 'length', { value: '1' }));
        function g() {} var o = Object.defineProperty({}, 'x', { get: g });
        r.push(Reflect.defineProperty(o, 'x', { get: g }), Reflect.defineProperty(o, 'x', { get: function () {} }));
        r.join()",
    );
    assert_eq!(out, "false,2,1,false,true,true,false");
}

#[test]
fn array_iterators_need_an_object() {
    let out = text(
        "[].keys, ['keys', 'values', 'entries'].map(function (n) {
            try { Array.prototype[n].call(null); return 'ran'; } catch (e) { return e.name; }
        }).join()",
    );
    assert_eq!(out, "TypeError,TypeError,TypeError");
}

#[test]
fn date_to_primitive_sloppy_this_and_typed_has() {
    let out = text(
        "var p = Date.prototype[Symbol.toPrimitive];
        var o = { toString: function () { return 's' }, valueOf: function () { return 1 } };
        var t = new Int8Array(1); Object.getPrototypeOf(t)['-1'] = 0;
        [p.name, p.call(o, 'default'), p.call(o, 'number'), new Date(0) - 1,
         typeof (function () { return this }).apply(1),
         typeof (function () { 'use strict'; return this }).apply(1),
         '-1' in t, '0' in t].join()",
    );
    assert_eq!(out, "[Symbol.toPrimitive],s,1,-1,object,number,false,true");
}

#[test]
fn iterator_helpers_see_a_primitive_this() {
    let out = text("try { Iterator.prototype.every.call(1, Boolean); 'ran' } catch (e) { e.name }");
    assert_eq!(out, "TypeError");
}

#[test]
fn then_follows_species_and_replaced_then() {
    let out = run_jobs(
        "var out=[]; class P extends Promise {}
        var q = P.resolve(1).then(function (v) { return v + 1 });
        q.then(function (v) { out.push(q instanceof P, v, Promise.prototype.then.length) });
        var t = Promise.resolve(); t.then = function (r) { r('own') };
        new Promise(function (r) { r(t) }).then(function (v) { out.push(v) });
        var p = Promise.resolve(); p.constructor = null;
        try { p.then() } catch (e) { out.push(e.name) }",
    );
    assert_eq!(out, "TypeError,own,true,2,2");
}

#[test]
fn zone_annotations_are_names_and_symbols_are_no_big_ints() {
    let out = text(
        "['1976-11[?]', '1976-11[Bad/IANA/00]', '1976-11[America/Sao_Paulo]', '1976-11[Etc/GMT+5]']
        .map(function (s) {
            try { return String(Temporal.PlainYearMonth.from(s)) } catch (e) { return e.name }
        }).join() + ',' + (function () {
            try { BigInt.asIntN(8, Symbol()) } catch (e) { return e.name }
        })()",
    );
    assert_eq!(out, "RangeError,RangeError,1976-11,1976-11,TypeError");
}

#[test]
fn built_in_lengths() {
    let out = text(
        "[Map, Set, Reflect.apply, Reflect.get, Map.prototype.get, [].keys().next,
          (function* () {})().next, Object.hasOwn, AggregateError, Date.parse]
        .map(function (f) { return f.length }).join()",
    );
    assert_eq!(out, "0,0,3,2,1,0,1,2,2,1");
}

#[test]
fn legacy_accessor_methods_use_the_internal_methods() {
    let out = text(
        "var p = new Proxy({}, { defineProperty: function () { throw new RangeError() },
            getPrototypeOf: function () { return { get x() { return 1 } } } });
        var r = [p.__lookupGetter__('x').call()];
        try { p.__defineGetter__('y', Math.abs) } catch (e) { r.push(e.name) }
        try { Object.freeze({}).__defineSetter__('y', Math.abs) } catch (e) { r.push(e.name) }
        r.join()",
    );
    assert_eq!(out, "1,RangeError,TypeError");
}

#[test]
fn bind_length_name_and_restricted_caller() {
    let out = text(
        "function f(a, b) {} var g = f.bind(null, 1);
        Object.defineProperty(f, 'name', { value: 5 });
        var r = [g.length, f.bind().name, f.caller, f.arguments];
        try { g.caller } catch (e) { r.push(e.name) }
        r.join()",
    );
    assert_eq!(out, "1,bound ,,,TypeError");
}

#[test]
fn array_methods_on_long_array_likes() {
    let out = text(
        "var o = { length: 9007199254740990, 9007199254740989: 'x' }, A = Array.prototype;
        var r = [A.push.call(o, 1), A.pop.call(o), o.length, A.at.call(o, -1),
            A.indexOf.call(o, 'x', -5), A.lastIndexOf.call(o, 'x'), A.includes.call(o, 'x', -5),
            A.some.call({ length: 2 ** 60, 0: 1 }, function () { return true }) ];
        try { A.map.call(o, String) } catch (e) { r.push(e.name) }
        r.join()",
    );
    assert_eq!(
        out,
        "9007199254740991,1,9007199254740990,x,9007199254740989,9007199254740989,true,true,RangeError"
    );
}

#[test]
fn a_second_script_shares_the_global_declarations() {
    let mut engine = Engine::new(Limits::default());
    engine.define_native("script", |engine, _, args| {
        let source = args[0].to_js_string(engine.heap());
        engine.eval_script(&source)
    });
    let value = engine
        .eval("let a = 1; script('a = 2; let b = 3'); [a, b].join()")
        .unwrap();
    assert_eq!(value.to_js_string(engine.heap()), "2,3");
}

#[test]
fn shift_unshift_and_splice_write_array_likes_in_place() {
    let out = text(
        "var A = Array.prototype, o = { length: 2 ** 53 - 1 };
        o[2 ** 53 - 2] = 'z';
        var r = [A.splice.call(o, -1, 1, 'y').join(), o[2 ** 53 - 2]];
        var p = { length: 3, 0: 'a', 2: 'c' }; r.push(A.shift.call(p), p.length, 1 in p, 0 in p);
        A.unshift.call(p, 'u'); r.push(p[0], p[2], p.length);
        var q = Object.defineProperty([1, 2], 'length', { writable: false });
        try { q.shift() } catch (e) { r.push(e.name) }
        r.join()",
    );
    assert_eq!(out, "z,y,a,2,true,false,u,c,3,TypeError");
}

#[test]
fn copy_within_fill_and_reverse_on_array_likes() {
    let out = text(
        "var A = Array.prototype, o = { length: 2 ** 53 - 1 };
        o[2 ** 53 - 3] = 'a';
        A.copyWithin.call(o, -1, -2); A.fill.call(o, 'f', -1);
        var r = [o[2 ** 53 - 2], A.reverse.call({ length: 3, 0: 1 })[2]];
        var b = new ArrayBuffer(4, { maxByteLength: 4 }), t = new Uint8Array(b), seen = [];
        A.forEach.call(t, function (v, i) { seen.push(i); b.resize(2) });
        r.push(seen.join(''));
        r.join()",
    );
    assert_eq!(out, "f,1,01");
}

#[test]
fn temporal_bags_read_strings_as_strings_and_month_days_take_any_year() {
    let out = text(
        "var code = { toString: function () { return 'M07' }, valueOf: function () { return 0 } };
        [Temporal.PlainDate.from({ year: 2000, monthCode: code, day: 3 }),
         Temporal.PlainMonthDay.from({ month: 2, day: 29 }),
         Temporal.PlainMonthDay.from({ year: -999999, month: 2, day: 29 })].join()",
    );
    assert_eq!(out, "2000-07-03,02-29,02-28");
}

#[test]
fn array_iterators_are_live() {
    assert_eq!(
        text(
            "const a = [1]; const k = a.keys(), e = a.entries(); a.push(2); \
             const t = new Uint8Array([7]).entries().next().value; \
             [...k] + '|' + [...e].join(';') + '|' + t + '|' + [...Array.prototype.entries.call('ab')].join(';')"
        ),
        "0,1|0,1;1,2|0,7|0,a;1,b"
    );
}

#[test]
fn a_script_declares_no_name_twice() {
    let mut engine = Engine::new(Limits::default());
    engine
        .eval("let a = 1; var b = 2; Object.defineProperty(globalThis, 'q', { value: 1 })")
        .expect("first");
    for clash in ["let a", "var a", "let b", "function a() {}", "var d; let q"] {
        assert!(engine.eval(clash).is_err(), "{clash}");
    }
    engine
        .eval("var b; let c; { function a() {} } var d = 1")
        .expect("no clash");
}

#[test]
fn a_strict_callee_throws() {
    assert_eq!(
        text(
            "function f() { 'use strict'; return arguments } const a = f(1), b = f(); \
             const d = Object.getOwnPropertyDescriptor(a, 'callee'); \
             const t = d.get; let r; try { a.callee; r = 'read' } catch (e) { r = e.name } \
             [r, t === d.set, t === Object.getOwnPropertyDescriptor(b, 'callee').get, \
              Object.isFrozen(t), t.name.length, t.length, d.configurable].join()"
        ),
        "TypeError,true,true,true,0,0,false"
    );
}

#[test]
fn instanceof_asks_has_instance() {
    assert_eq!(
        text(
            "const even = { [Symbol.hasInstance]: (n) => n % 2 === 0 }; class A {} \
             const B = A.bind().bind(); \
             [2 instanceof even, new A() instanceof B, A[Symbol.hasInstance](new A()), \
              ({}) instanceof A, Function.prototype[Symbol.hasInstance].call({}, {})].join()"
        ),
        "true,true,true,false,false"
    );
}

#[test]
fn concat_keeps_holes_and_filter_reads_live() {
    assert_eq!(
        text(
            "const c = [0].concat({ length: 2, 1: 'b', [Symbol.isConcatSpreadable]: true }); \
             const t = new Uint8Array([1, 2]); \
             const f = t.filter((x, i) => { t[1] = 9; return true }); \
             [c.length, 1 in c, c[2], Array.prototype.concat.call(true)[0] instanceof Boolean, f].join('|')"
        ),
        "3|false|b|true|1,9"
    );
}
