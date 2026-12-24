//! Hand-encoded modules against the public API.

use iron_wasm::*;
use std::rc::Rc;

const I32: u8 = 0x7f;
const I64: u8 = 0x7e;
const F32: u8 = 0x7d;
const F64: u8 = 0x7c;

fn uleb(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        out.push(if v != 0 { b | 0x80 } else { b });
        if v == 0 {
            break;
        }
    }
}

fn vecn(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    uleb(items.len() as u64, &mut out);
    items.iter().for_each(|i| out.extend(i));
    out
}

fn name(s: &str) -> Vec<u8> {
    let mut out = vec![s.len() as u8];
    out.extend(s.bytes());
    out
}

fn module(sections: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    for (id, body) in sections {
        out.push(*id);
        uleb(body.len() as u64, &mut out);
        out.extend(body);
    }
    out
}

/// A function: parameter types, result types, extra locals, body without `end`.
struct F(&'static [u8], &'static [u8], &'static [u8], Vec<u8>);

/// Function `i` is exported as "f{i}"; `extra` sections are merged by id order.
fn build(funcs: &[F], extra: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let types = funcs.iter().map(|f| {
        let mut t = vec![0x60, f.0.len() as u8];
        t.extend(f.0);
        t.push(f.1.len() as u8);
        t.extend(f.1);
        t
    });
    let exports = (0..funcs.len()).map(|i| {
        let mut e = name(&format!("f{i}"));
        e.extend([0, i as u8]);
        e
    });
    let bodies = funcs.iter().map(|f| {
        let mut b = vec![f.2.len() as u8];
        f.2.iter().for_each(|&t| b.extend([1, t]));
        b.extend(&f.3);
        b.push(0x0b);
        let mut out = Vec::new();
        uleb(b.len() as u64, &mut out);
        out.extend(b);
        out
    });
    let mut sections = vec![
        (1, vecn(&types.collect::<Vec<_>>())),
        (
            3,
            vecn(&(0..funcs.len()).map(|i| vec![i as u8]).collect::<Vec<_>>()),
        ),
        (7, vecn(&exports.collect::<Vec<_>>())),
        (10, vecn(&bodies.collect::<Vec<_>>())),
    ];
    sections.extend(extra.iter().cloned());
    sections.sort_by_key(|s| if s.0 == 12 { 19 } else { s.0 * 2 });
    module(&sections)
}

fn load(bytes: &[u8]) -> (Store, Instance) {
    let m = Module::parse(bytes).unwrap_or_else(|e| panic!("{e}"));
    let mut s = Store::default();
    let i = s.instantiate(&m, &[]).unwrap_or_else(|e| panic!("{e}"));
    (s, i)
}

fn func(s: &Store, i: Instance, n: &str) -> Func {
    match s.export(i, n) {
        Some(Extern::Func(f)) => f,
        _ => panic!("no function {n}"),
    }
}

fn run(s: &mut Store, i: Instance, n: &str, args: &[Val]) -> Result<Vec<Val>, Error> {
    let f = func(s, i, n);
    s.call(f, args)
}

fn i(v: i32) -> Val {
    Val::I32(v)
}

fn trap(r: Result<Vec<Val>, Error>) -> String {
    match r {
        Err(Error::Trap(t)) => t.to_string(),
        other => panic!("expected a trap, got {other:?}"),
    }
}

fn int(r: Result<Vec<Val>, Error>) -> i32 {
    match r.unwrap_or_else(|e| panic!("{e}"))[..] {
        [Val::I32(v)] => v,
        ref other => panic!("{other:?}"),
    }
}

/// `n` -> sum of 1..=n with a loop.
fn sum_loop() -> F {
    F(
        &[I32],
        &[I32],
        &[I32],
        vec![
            0x03, 0x40, // loop
            0x20, 1, 0x20, 0, 0x6a, 0x21, 1, // acc += n
            0x20, 0, 0x41, 1, 0x6b, 0x22, 0, // n -= 1
            0x0d, 0, 0x0b, // br_if 0, end
            0x20, 1,
        ],
    )
}

fn fib() -> F {
    F(
        &[I32],
        &[I32],
        &[],
        vec![
            0x20, 0, 0x41, 2, 0x48, 0x04, I32, // if n < 2
            0x20, 0, 0x05, // n else
            0x20, 0, 0x41, 1, 0x6b, 0x10, 0, 0x20, 0, 0x41, 2, 0x6b, 0x10, 0, 0x6a, 0x0b,
        ],
    )
}

#[test]
fn control_flow_and_calls() {
    let (mut s, m) = load(&build(
        &[
            fib(),
            sum_loop(),
            // br_table: 0 -> 10, 1 -> 11, else 12, carrying a value past junk.
            F(
                &[I32],
                &[I32],
                &[],
                vec![
                    0x02, I32, 0x02, I32, 0x02, I32, 0x41, 99, 0x41, 10, 0x20, 0, 0x0e, 2, 0, 1, 2,
                    0x0b, 0x0f, 0x0b, 0x41, 1, 0x6a, 0x0f, 0x0b, 0x41, 2, 0x6a,
                ],
            ),
            // A local read before being overwritten keeps its old value.
            F(
                &[I32],
                &[I32],
                &[],
                vec![0x20, 0, 0x41, 5, 0x21, 0, 0x20, 0, 0x6b],
            ),
            // br_if that has to move its value down.
            F(
                &[I32],
                &[I32],
                &[],
                vec![0x02, I32, 0x41, 1, 0x41, 7, 0x20, 0, 0x0d, 0, 0x6a, 0x0b],
            ),
            // select and unreachable code after return.
            F(
                &[I32],
                &[I32],
                &[],
                vec![0x41, 3, 0x41, 4, 0x20, 0, 0x1b, 0x0f, 0x6a, 0x1a, 0x41, 0],
            ),
        ],
        &[],
    ));
    assert_eq!(int(run(&mut s, m, "f0", &[i(20)])), 6765);
    assert_eq!(int(run(&mut s, m, "f1", &[i(100)])), 5050);
    let table: Vec<i32> = (0..4).map(|n| int(run(&mut s, m, "f2", &[i(n)]))).collect();
    assert_eq!(table, [10, 11, 12, 12]);
    assert_eq!(int(run(&mut s, m, "f3", &[i(12)])), 7);
    assert_eq!(int(run(&mut s, m, "f4", &[i(1)])), 7);
    assert_eq!(int(run(&mut s, m, "f4", &[i(0)])), 8);
    assert_eq!(int(run(&mut s, m, "f5", &[i(1)])), 3);
    assert_eq!(int(run(&mut s, m, "f5", &[i(0)])), 4);
}

#[test]
fn limits_stop_runaway_code() {
    let (mut s, m) = load(&build(
        &[
            F(&[], &[], &[], vec![0x10, 0]),
            F(&[], &[], &[], vec![0x03, 0x40, 0x0c, 0, 0x0b]),
            F(&[], &[], &[], vec![0x00]),
        ],
        &[],
    ));
    assert_eq!(trap(run(&mut s, m, "f0", &[])), "call stack exhausted");
    s.set_fuel(100_000);
    assert_eq!(trap(run(&mut s, m, "f1", &[])), "execution interrupted");
    s.set_fuel(1 << 30);
    s.set_interrupt(Some(Box::new(|| true)));
    assert_eq!(trap(run(&mut s, m, "f1", &[])), "execution interrupted");
    s.set_interrupt(None);
    assert_eq!(trap(run(&mut s, m, "f2", &[])), "unreachable");
}

#[test]
fn integer_edges() {
    let op = |code: u8, t: &'static [u8]| F(t, &t[..1], &[], vec![0x20, 0, 0x20, 1, code]);
    let (mut s, m) = load(&build(
        &[
            op(0x6d, &[I32, I32]),
            op(0x6f, &[I32, I32]),
            op(0x74, &[I32, I32]),
            op(0x7f, &[I64, I64]),
            op(0x81, &[I64, I64]),
            op(0x88, &[I64, I64]),
        ],
        &[],
    ));
    let min = i(i32::MIN);
    assert_eq!(
        trap(run(&mut s, m, "f0", &[i(1), i(0)])),
        "integer divide by zero"
    );
    assert_eq!(
        trap(run(&mut s, m, "f0", &[min, i(-1)])),
        "integer overflow"
    );
    assert_eq!(int(run(&mut s, m, "f0", &[i(-7), i(2)])), -3);
    assert_eq!(int(run(&mut s, m, "f1", &[min, i(-1)])), 0);
    assert_eq!(int(run(&mut s, m, "f2", &[i(1), i(33)])), 2);
    let l = Val::I64;
    let min = l(i64::MIN);
    assert_eq!(
        trap(run(&mut s, m, "f3", &[min, l(-1)])),
        "integer overflow"
    );
    assert_eq!(run(&mut s, m, "f4", &[min, l(-1)]).unwrap(), [l(0)]);
    assert_eq!(
        run(&mut s, m, "f5", &[l(-1), l(65)]).unwrap(),
        [l(i64::MAX)]
    );
}

#[test]
fn float_edges() {
    let un = |code: u8| F(&[F64], &[F64], &[], vec![0x20, 0, code]);
    let bin = |code: u8| F(&[F64, F64], &[F64], &[], vec![0x20, 0, 0x20, 1, code]);
    let (mut s, m) = load(&build(
        &[
            un(0x9b),
            un(0x9c),
            un(0x9d),
            un(0x9e),
            un(0x9f),
            bin(0xa4),
            bin(0xa5),
            F(&[F32], &[I32], &[], vec![0x20, 0, 0xa8]),
            F(&[F32], &[I32], &[], vec![0x20, 0, 0xfc, 0]),
            F(&[F32], &[F32], &[], vec![0x20, 0, 0x91]),
        ],
        &[],
    ));
    let mut f = |n: &str, a: &[f64]| {
        let args: Vec<Val> = a.iter().map(|&v| Val::F64(v)).collect();
        match run(&mut s, m, n, &args).unwrap()[0] {
            Val::F64(v) => v,
            _ => panic!(),
        }
    };
    let mut x = 1u64;
    let mut samples = vec![
        0.0,
        -0.0,
        0.5,
        -0.5,
        1.5,
        -2.5,
        2.0,
        4503599627370497.0,
        1e308,
    ];
    samples.extend([
        f64::MIN_POSITIVE,
        5e-324,
        f64::INFINITY,
        -f64::INFINITY,
        f64::MAX,
    ]);
    for _ in 0..20_000 {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        samples.push(f64::from_bits(x));
        samples.push((x as i64 >> 40) as f64 / 8.0);
    }
    let same = |a: f64, b: f64| a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan());
    for &v in &samples {
        // The host's libm is the reference.
        assert!(same(f("f0", &[v]), v.ceil()), "ceil {v}");
        assert!(same(f("f1", &[v]), v.floor()), "floor {v}");
        assert!(same(f("f2", &[v]), v.trunc()), "trunc {v}");
        assert!(same(f("f3", &[v]), v.round_ties_even()), "nearest {v}");
        assert!(same(f("f4", &[v]), v.sqrt()), "sqrt {v}");
    }
    assert!(f("f5", &[0.0, -0.0]).is_sign_negative());
    assert!(f("f6", &[-0.0, 0.0]).is_sign_positive());
    assert!(f("f5", &[f64::NAN, 1.0]).is_nan() && f("f6", &[1.0, f64::NAN]).is_nan());

    let g = Val::F32;
    assert_eq!(
        trap(run(&mut s, m, "f7", &[g(f32::NAN)])),
        "invalid conversion to integer"
    );
    assert_eq!(
        trap(run(&mut s, m, "f7", &[g(2147483648.0)])),
        "integer overflow"
    );
    assert_eq!(int(run(&mut s, m, "f7", &[g(-2147483648.0)])), i32::MIN);
    assert_eq!(int(run(&mut s, m, "f8", &[g(1e30)])), i32::MAX);
    assert_eq!(int(run(&mut s, m, "f8", &[g(f32::NAN)])), 0);
    for bits in (0..u32::MAX).step_by(65521) {
        let v = f32::from_bits(bits);
        let [Val::F32(r)] = run(&mut s, m, "f9", &[g(v)]).unwrap()[..] else {
            panic!()
        };
        assert!(
            r.to_bits() == v.sqrt().to_bits() || (r.is_nan() && v.sqrt().is_nan()),
            "{v}"
        );
    }
}

#[test]
fn memory_and_bulk() {
    let bulk = |imm: &[u8]| {
        let mut body = vec![0x20, 0, 0x20, 1, 0x20, 2];
        body.extend(imm);
        F(&[I32, I32, I32], &[], &[], body)
    };
    let data = vecn(&[
        [vec![0, 0x41, 8, 0x0b], name("hello")].concat(),
        [vec![1], name("world")].concat(),
    ]);
    let (mut s, m) = load(&build(
        &[
            F(&[I32], &[I32], &[], vec![0x20, 0, 0x2d, 0, 0]),
            F(&[I32, I64], &[], &[], vec![0x20, 0, 0x20, 1, 0x37, 3, 4]),
            bulk(&[0xfc, 8, 1, 0]),
            bulk(&[0xfc, 10, 0, 0]),
            bulk(&[0xfc, 11, 0]),
            F(&[], &[], &[], vec![0xfc, 9, 1]),
            F(&[I32], &[I32], &[], vec![0x20, 0, 0x40, 0]),
            F(&[], &[I32], &[], vec![0x3f, 0]),
        ],
        &[(5, vecn(&[vec![1, 1, 2]])), (12, vec![2]), (11, data)],
    ));
    assert_eq!(int(run(&mut s, m, "f0", &[i(8)])), i32::from(b'h'));
    run(&mut s, m, "f2", &[i(100), i(1), i(3)]).unwrap();
    assert_eq!(int(run(&mut s, m, "f0", &[i(100)])), i32::from(b'o'));
    run(&mut s, m, "f3", &[i(101), i(100), i(3)]).unwrap();
    assert_eq!(int(run(&mut s, m, "f0", &[i(103)])), i32::from(b'l'));
    run(&mut s, m, "f4", &[i(0), i(7), i(4)]).unwrap();
    assert_eq!(int(run(&mut s, m, "f0", &[i(3)])), 7);
    run(&mut s, m, "f5", &[]).unwrap();
    let oob = "memory access out of bounds";
    assert_eq!(trap(run(&mut s, m, "f2", &[i(0), i(0), i(1)])), oob);
    assert_eq!(trap(run(&mut s, m, "f4", &[i(65535), i(0), i(2)])), oob);
    assert_eq!(trap(run(&mut s, m, "f3", &[i(0), i(-1), i(2)])), oob);
    assert_eq!(trap(run(&mut s, m, "f0", &[i(-1)])), oob);
    assert_eq!(trap(run(&mut s, m, "f1", &[i(65525), Val::I64(1)])), oob);
    run(&mut s, m, "f1", &[i(65524), Val::I64(-1)]).unwrap();
    assert_eq!(int(run(&mut s, m, "f6", &[i(1)])), 1);
    assert_eq!(int(run(&mut s, m, "f6", &[i(1)])), -1);
    assert_eq!(int(run(&mut s, m, "f7", &[])), 2);
    assert_eq!(int(run(&mut s, m, "f0", &[i(131071)])), 0);
}

#[test]
fn tables_and_indirect_calls() {
    // Table: [f0 (i32), f1 (i64), null, null]; a passive segment holds f0.
    let elems = vecn(&[vec![0, 0x41, 0, 0x0b, 2, 0, 1], vec![1, 0, 1, 0]]);
    let (mut s, m) = load(&build(
        &[
            F(&[], &[I32], &[], vec![0x41, 42]),
            F(&[], &[I64], &[], vec![0x42, 1]),
            F(&[I32], &[I32], &[], vec![0x20, 0, 0x11, 0, 0]),
            // table.init 1 (dst, 0, 1)
            F(
                &[I32],
                &[],
                &[],
                vec![0x20, 0, 0x41, 0, 0x41, 1, 0xfc, 12, 1, 0],
            ),
            // grow by n with ref.func 0, return old size + new size
            F(
                &[I32],
                &[I32],
                &[],
                vec![0xd2, 0, 0x20, 0, 0xfc, 15, 0, 0xfc, 16, 0, 0x6a],
            ),
            F(&[I32], &[I32], &[], vec![0x20, 0, 0x25, 0, 0xd1]),
            // table.copy (dst, 0, 1)
            F(
                &[I32],
                &[],
                &[],
                vec![0x20, 0, 0x41, 0, 0x41, 1, 0xfc, 14, 0, 0],
            ),
        ],
        &[(4, vecn(&[vec![0x70, 0, 4]])), (9, elems)],
    ));
    assert_eq!(int(run(&mut s, m, "f2", &[i(0)])), 42);
    assert_eq!(
        trap(run(&mut s, m, "f2", &[i(1)])),
        "indirect call signature mismatch"
    );
    assert_eq!(
        trap(run(&mut s, m, "f2", &[i(2)])),
        "uninitialized table element"
    );
    assert_eq!(
        trap(run(&mut s, m, "f2", &[i(9)])),
        "table index is out of bounds"
    );
    run(&mut s, m, "f3", &[i(2)]).unwrap();
    assert_eq!(int(run(&mut s, m, "f2", &[i(2)])), 42);
    run(&mut s, m, "f6", &[i(3)]).unwrap();
    assert_eq!(int(run(&mut s, m, "f2", &[i(3)])), 42);
    assert_eq!(int(run(&mut s, m, "f4", &[i(2)])), 10);
    assert_eq!(int(run(&mut s, m, "f5", &[i(5)])), 0);
}

#[test]
fn multi_value_globals_start_and_customs() {
    let globals = vecn(&[vec![I32, 1, 0x41, 1, 0x0b]]);
    let mut bytes = build(
        &[
            F(&[I32, I32], &[I32, I32], &[], vec![0x20, 1, 0x20, 0]),
            // swap twice through a call and a block of type 0
            F(
                &[I32, I32],
                &[I32],
                &[],
                vec![0x20, 0, 0x20, 1, 0x10, 0, 0x02, 0, 0x0b, 0x6b],
            ),
            F(&[], &[], &[], vec![0x23, 0, 0x41, 9, 0x6a, 0x24, 0]),
            F(&[], &[I32], &[], vec![0x23, 0]),
            // loop with a parameter: count down from n carrying it on the stack
            F(
                &[I32],
                &[I32],
                &[],
                vec![
                    0x20, 0, 0x03, 4, 0x41, 1, 0x6b, 0x22, 0, 0x20, 0, 0x0d, 0, 0x0b,
                ],
            ),
        ],
        &[(6, globals), (8, vec![2])],
    );
    bytes.extend([0, 5, 2, b'h', b'i', 1, 2]);
    let m = Module::parse(&bytes).unwrap();
    assert_eq!(m.custom_sections("hi").next(), Some(&[1u8, 2][..]));
    assert_eq!(m.exports().len(), 5);
    let (mut s, inst) = load(&bytes);
    assert_eq!(
        run(&mut s, inst, "f0", &[i(1), i(2)]).unwrap(),
        [i(2), i(1)]
    );
    assert_eq!(int(run(&mut s, inst, "f1", &[i(10), i(3)])), -7);
    assert_eq!(int(run(&mut s, inst, "f3", &[])), 10);
    assert_eq!(int(run(&mut s, inst, "f4", &[i(3)])), 0);
}

#[test]
fn host_functions_reenter_and_fail() {
    // Imports env.h: (i32)->i32. f(n) = h(n) + 1; g(n) = n * 2.
    let bytes = module(&[
        (1, vecn(&[vec![0x60, 1, I32, 1, I32]])),
        (2, vecn(&[[name("env"), name("h"), vec![0, 0]].concat()])),
        (3, vecn(&[vec![0], vec![0]])),
        (
            7,
            vecn(&[
                [name("f"), vec![0, 1]].concat(),
                [name("g"), vec![0, 2]].concat(),
            ]),
        ),
        (
            10,
            vecn(&[
                vec![9, 0, 0x20, 0, 0x10, 0, 0x41, 1, 0x6a, 0x0b],
                vec![7, 0, 0x20, 0, 0x41, 2, 0x6c, 0x0b],
            ]),
        ),
    ]);
    let m = Module::parse(&bytes).unwrap();
    assert_eq!(m.imports()[0].name, "h");
    let mut s = Store::default();
    let slot: Rc<std::cell::Cell<Option<Instance>>> = Rc::default();
    let seen = slot.clone();
    let ty = FuncType {
        params: vec![ValType::I32],
        results: vec![ValType::I32],
    };
    let h = s.func(
        ty,
        Rc::new(move |s, _, args, out| {
            let Val::I32(n) = args[0] else { unreachable!() };
            let inst = seen.get().unwrap();
            if n < 0 {
                return Err(HostError(Box::new("boom")));
            }
            // n == 0 recurses through wasm and the host until the limit.
            let target = if n == 0 { "f" } else { "g" };
            let f = func(s, inst, target);
            match s.call(f, &[i(n)]) {
                Ok(v) => out[0] = v[0],
                Err(Error::Trap(t)) => return Err(HostError(Box::new(t.to_string()))),
                Err(e) => panic!("{e}"),
            }
            Ok(())
        }),
    );
    assert!(matches!(s.instantiate(&m, &[]), Err(Error::Link(_))));
    let inst = s.instantiate(&m, &[Extern::Func(h)]).unwrap();
    slot.set(Some(inst));
    assert_eq!(int(run(&mut s, inst, "f", &[i(20)])), 41);
    let Err(Error::Trap(Trap::Host(e))) = run(&mut s, inst, "f", &[i(-1)]) else {
        panic!()
    };
    assert_eq!(e.0.downcast_ref::<&str>(), Some(&"boom"));
    assert!(run(&mut s, inst, "f", &[i(0)]).is_err());
    assert_eq!(int(run(&mut s, inst, "f", &[i(1)])), 3);
    assert_eq!(int(s.call(h, &[i(4)])), 8);
}

#[test]
fn calls_across_instances() {
    let (mut s, a) = load(&build(&[fib()], &[]));
    // Imports a.f and returns f(n) + f(n).
    let b = module(&[
        (1, vecn(&[vec![0x60, 1, I32, 1, I32]])),
        (2, vecn(&[[name("a"), name("f"), vec![0, 0]].concat()])),
        (3, vecn(&[vec![0]])),
        (7, vecn(&[[name("g"), vec![0, 1]].concat()])),
        (
            10,
            vecn(&[vec![11, 0, 0x20, 0, 0x10, 0, 0x20, 0, 0x10, 0, 0x6a, 0x0b]]),
        ),
    ]);
    let m = Module::parse(&b).unwrap();
    let f = s.export(a, "f0").unwrap();
    let inst = s.instantiate(&m, &[f]).unwrap();
    assert_eq!(int(run(&mut s, inst, "g", &[i(10)])), 110);
}

#[test]
fn invalid_modules_are_rejected() {
    for body in [
        vec![0x41, 0],                   // value left over
        vec![0x6a],                      // underflow
        vec![0x42, 0, 0x45, 0x1a],       // type mismatch
        vec![0x0c, 5],                   // unknown label
        vec![0x41, 0, 0x28, 2, 0, 0x1a], // no memory
        vec![0x20, 0],                   // unknown local
        vec![0xfd, 0],                   // SIMD
        vec![0x05],                      // else without if
    ] {
        let bytes = build(&[F(&[], &[], &[], body.clone())], &[]);
        assert!(Module::parse(&bytes).is_err(), "{body:x?}");
    }
    assert!(Module::parse(b"\0asm\x02\0\0\0").is_err());
}

/// Mutates valid modules and random bytes: nothing may panic, and whatever
/// still validates must run without panicking.
#[test]
fn fuzz_never_panics() {
    let seed = build(
        &[fib(), sum_loop()],
        &[(4, vecn(&[vec![0x70, 0, 4]])), (5, vecn(&[vec![0, 1]]))],
    );
    let rich = build(
        &[F(
            &[I32],
            &[I32],
            &[I32],
            vec![
                0x02, I32, 0x03, 0x40, 0x20, 0, 0x04, I32, 0x41, 1, 0x05, 0x41, 2, 0x0b, 0x21, 1,
                0x41, 5, 0x20, 1, 0x0d, 1, 0x20, 0, 0x0e, 1, 1, 1, 0x0b, 0x41, 0, 0x0b,
            ],
        )],
        &[],
    );
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let mut rand = move |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n as u64) as usize
    };
    let mut accepted = 0;
    for round in 0..200_000 {
        let mut bytes = if round & 1 == 0 {
            seed.clone()
        } else {
            rich.clone()
        };
        for _ in 0..1 + rand(4) {
            let at = 8 + rand(bytes.len() - 8);
            match rand(4) {
                0 => bytes[at] = rand(256) as u8,
                1 => bytes.insert(at, rand(256) as u8),
                2 => {
                    bytes.remove(at);
                }
                _ => bytes[at] ^= 1 << rand(8),
            }
        }
        let Ok(m) = Module::parse(&bytes) else {
            continue;
        };
        accepted += 1;
        let mut s = Store::new(Limits {
            memory_pages: 4,
            stack_slots: 4096,
            ..Limits::default()
        });
        s.set_fuel(200);
        let Ok(inst) = s.instantiate(&m, &[]) else {
            continue;
        };
        let funcs: Vec<Func> = s
            .exports(inst)
            .filter_map(|e| match e.1 {
                Extern::Func(f) => Some(f),
                _ => None,
            })
            .collect();
        for f in funcs {
            let args: Vec<Val> = s
                .func_type(f)
                .params
                .iter()
                .map(|t| match t {
                    ValType::I64 => Val::I64(3),
                    ValType::F32 => Val::F32(3.0),
                    ValType::F64 => Val::F64(3.0),
                    _ => i(3),
                })
                .collect();
            let _ = s.call(f, &args);
        }
    }
    assert!(accepted > 1000, "{accepted}");
}

#[test]
#[ignore = "benchmark: cargo test --release -p iron-wasm -- --ignored --nocapture"]
fn bench() {
    let (mut s, m) = load(&build(&[fib(), sum_loop()], &[]));
    s.set_fuel(u64::MAX);
    // Wasm instructions executed, counted from the bodies above: 12 per loop
    // turn; 6 per fib leaf and 16 per inner call.
    let n = 100_000_000i32;
    let t = std::time::Instant::now();
    run(&mut s, m, "f1", &[i(n)]).unwrap();
    let secs = t.elapsed().as_secs_f64();
    println!(
        "loop: {:.0} M wasm instr/s",
        12.0 * f64::from(n) / secs / 1e6
    );
    let t = std::time::Instant::now();
    let r = int(run(&mut s, m, "f0", &[i(32)]));
    let secs = t.elapsed().as_secs_f64();
    let leaves = 3_524_578.0; // fib(33)
    println!(
        "fib(32)={r}: {:.0} M wasm instr/s",
        (6.0 * leaves + 16.0 * (leaves - 1.0)) / secs / 1e6
    );
}
