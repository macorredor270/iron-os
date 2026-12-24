//! Fixed-width SIMD with hand-encoded bodies.

use iron_wasm::*;

fn leb(mut v: u32, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// `0xFD n` followed by its immediates.
fn op(n: u32, imm: &[u8]) -> Vec<u8> {
    let mut out = vec![0xfd];
    leb(n, &mut out);
    out.extend(imm);
    out
}

fn v(x: u128) -> Vec<u8> {
    op(12, &x.to_le_bytes())
}

fn lanes32(a: [u32; 4]) -> u128 {
    (0..4).fold(0, |v, i| v | u128::from(a[i]) << (32 * i))
}

fn bytes(a: [u8; 16]) -> u128 {
    u128::from_le_bytes(a)
}

const V: u8 = 0x7b;

type Body = (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>);

/// A module of one page of memory, a mutable `v128` global holding 7, and the
/// given functions `(params, results, locals, body)`, exported as "f0", "f1"...
fn module(funcs: &[Body]) -> Vec<u8> {
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    let mut section = |id: u8, items: Vec<Vec<u8>>| {
        let mut body = Vec::new();
        leb(items.len() as u32, &mut body);
        items.iter().for_each(|i| body.extend(i));
        out.push(id);
        leb(body.len() as u32, &mut out);
        out.extend(body);
    };
    let types = funcs.iter().map(|f| {
        let mut t = vec![0x60, f.0.len() as u8];
        t.extend(&f.0);
        t.push(f.1.len() as u8);
        t.extend(&f.1);
        t
    });
    section(1, types.collect());
    section(3, (0..funcs.len()).map(|i| vec![i as u8]).collect());
    section(4, vec![vec![0x70, 0, 1]]);
    section(5, vec![vec![0, 1]]);
    let mut global = vec![V, 1];
    global.extend(v(7));
    global.push(0x0b);
    section(6, vec![global]);
    let exports = (0..funcs.len()).map(|i| {
        let name = format!("f{i}");
        let mut e = vec![name.len() as u8];
        e.extend(name.bytes());
        e.extend([0, i as u8]);
        e
    });
    section(7, exports.collect());
    // Element 0 of the table is the last function.
    section(9, vec![vec![0, 0x41, 0, 0x0b, 1, funcs.len() as u8 - 1]]);
    let bodies = funcs.iter().map(|f| {
        let mut b = vec![f.2.len() as u8];
        f.2.iter().for_each(|&t| b.extend([1, t]));
        b.extend(&f.3);
        b.push(0x0b);
        let mut out = Vec::new();
        leb(b.len() as u32, &mut out);
        out.extend(b);
        out
    });
    section(10, bodies.collect());
    out
}

fn call(bytes: &[u8], name: &str, args: &[Val]) -> Result<Vec<Val>, Error> {
    let mut s = Store::default();
    let inst = s.instantiate(&Module::parse(bytes)?, &[])?;
    let Some(Extern::Func(f)) = s.export(inst, name) else {
        panic!("no function");
    };
    s.call(f, args)
}

/// Splits the `v128` that `expr` leaves into the two halves a host can read.
fn unpack(mut expr: Vec<u8>) -> Vec<u8> {
    expr.extend([0x21, 0, 0x20, 0]);
    expr.extend(op(29, &[0]));
    expr.extend([0x20, 0]);
    expr.extend(op(29, &[1]));
    expr
}

fn halves(r: Result<Vec<Val>, Error>) -> u128 {
    match r.unwrap_or_else(|e| panic!("{e}"))[..] {
        [Val::I64(lo), Val::I64(hi)] => u128::from(lo as u64) | u128::from(hi as u64) << 64,
        ref other => panic!("{other:?}"),
    }
}

fn eval(parts: &[Vec<u8>]) -> u128 {
    let body = unpack(parts.concat());
    halves(call(
        &module(&[(vec![], vec![0x7e, 0x7e], vec![V], body)]),
        "f0",
        &[],
    ))
}

/// Every instruction of the specification validates in some form and runs.
#[test]
fn every_opcode() {
    let i = |n: u8| vec![0x41, n];
    let x = v(u128::MAX / 3);
    let operands = [
        vec![],
        x.clone(),
        [x.clone(), x.clone()].concat(),
        [x.clone(), x.clone(), x.clone()].concat(),
        i(0),
        [i(0), x.clone()].concat(),
        [x.clone(), i(1)].concat(),
        vec![0x42, 1],
        [x.clone(), vec![0x42, 1]].concat(),
        vec![0x43, 0, 0, 128, 63],
        [x.clone(), vec![0x43, 0, 0, 128, 63]].concat(),
        vec![0x44, 0, 0, 0, 0, 0, 0, 240, 63],
        [x.clone(), vec![0x44, 0, 0, 0, 0, 0, 0, 240, 63]].concat(),
    ];
    let immediates: [&[u8]; 5] = [&[], &[0, 0], &[0], &[0, 0, 0], &[1; 16]];
    let mut count = 0;
    for n in 0..300 {
        let found = operands.iter().any(|operands| {
            immediates.iter().any(|imm| {
                [false, true].iter().any(|&drop| {
                    let mut body = [operands.clone(), op(n, imm)].concat();
                    if drop {
                        body.push(0x1a);
                    }
                    let bytes = module(&[(vec![], vec![], vec![], body)]);
                    let ok = Module::parse(&bytes).is_ok();
                    if ok {
                        // Traps are fine; a panic is not.
                        let _ = call(&bytes, "f0", &[]);
                    }
                    ok
                })
            })
        });
        count += u32::from(found);
    }
    assert_eq!(count, 236);
}

#[test]
fn lanes() {
    let a = bytes([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    let b = bytes([
        100, 101, 102, 103, 104, 105, 106, 107, 0, 0, 0, 0, 0, 0, 0, 255,
    ]);
    let mask = [31, 16, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
    let shuffled = bytes([255, 100, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]);
    assert_eq!(eval(&[v(a), v(b), op(13, &mask)]), shuffled);
    let swizzled = bytes([16, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]);
    let pick = bytes([15, 99, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(eval(&[v(a), v(pick), op(14, &[])]), swizzled);
    let max = lanes32([0x7f7f_7f7f; 4]);
    assert_eq!(eval(&[v(max), v(max), op(111, &[])]), max, "add_sat_s");
    assert_eq!(
        eval(&[v(max), v(max), op(110, &[])]),
        lanes32([0xfefe_fefe; 4])
    );
    let s = lanes32([0x8000_8000, 0x0002_0003, 0, 0]);
    assert_eq!(
        eval(&[v(s), v(s), op(186, &[])]),
        lanes32([0x8000_0000, 13, 0, 0]),
        "dot"
    );
    assert_eq!(
        eval(&[v(s), v(s), op(130, &[])]),
        lanes32([0x7fff_7fff, 0, 0, 0]),
        "q15"
    );
    assert_eq!(
        eval(&[v(s), op(126, &[])]),
        lanes32([0xffff_0000, 5, 0, 0]),
        "extadd"
    );
    assert_eq!(
        eval(&[v(s), v(s), op(134, &[])]),
        bytes_of_u16([0, 65535, 0, 0, 0, 65535, 0, 0])
    );
    assert_eq!(eval(&[v(a), v(b), v(u128::from(u64::MAX)), op(82, &[])]), {
        a & u128::from(u64::MAX) | b & !u128::from(u64::MAX)
    });
    assert_eq!(
        eval(&[v(a), vec![0x41, 33], op(171, &[])]),
        a << 1 & !lanes32([1; 4])
    );
    let f = |x: [f32; 4]| lanes32(x.map(f32::to_bits));
    let weird = f([f32::NAN, -1.5, 3e9, -0.0]);
    assert_eq!(
        eval(&[v(weird), op(248, &[])]),
        lanes32([0, -1i32 as u32, i32::MAX as u32, 0])
    );
    let pmin = eval(&[
        v(f([0.0, 1.0, 5.0, 2.0])),
        v(f([-0.0, f32::NAN, 4.0, 3.0])),
        op(234, &[]),
    ]);
    assert_eq!(pmin, f([0.0, 1.0, 4.0, 2.0]));
    let narrow = bytes([0xff, 0, 0x7f, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(eval(&[vec![0x41, 0], op(1, &[0, 0])]), 0);
    assert_eq!(eval(&[v(a), v(narrow), op(78, &[])]), a & narrow);
    let bitmask = [v(narrow), op(100, &[]), op(17, &[])].concat();
    assert_eq!(eval(&[bitmask]), lanes32([0b1001; 4]));
}

fn bytes_of_u16(a: [u16; 8]) -> u128 {
    (0..8).fold(0, |v, i| v | u128::from(a[i]) << (16 * i))
}

#[test]
fn memory_lanes_and_bounds() {
    let at = |n: u8| vec![0x41, n];
    let a = lanes32([0x8081_8283, 2, 3, 4]);
    // Store, then reload in several shapes.
    let store = [at(0), v(a), op(11, &[4, 0])].concat();
    let signed = bytes_of_u16([0xff83, 0xff82, 0xff81, 0xff80, 2, 0, 0, 0]);
    assert_eq!(eval(&[store.clone(), at(0), op(1, &[3, 0])]), signed);
    assert_eq!(eval(&[store.clone(), at(4), op(92, &[2, 0])]), 2);
    assert_eq!(
        eval(&[store.clone(), at(8), op(9, &[2, 0])]),
        lanes32([3; 4])
    );
    let lane = [at(12), v(lanes32([9; 4])), op(86, &[2, 0, 1])].concat();
    assert_eq!(eval(&[store.clone(), lane]), lanes32([9, 4, 9, 9]));
    let out = [at(32), v(a), op(90, &[2, 0, 3]), at(32), op(0, &[4, 0])].concat();
    assert_eq!(eval(&[out]), 4);
    for body in [
        [vec![0x41, 0x7f], op(0, &[4, 0]), vec![0x1a]].concat(),
        [vec![0x41, 0xf1, 0xff, 0x03], v(a), op(11, &[4, 0])].concat(),
        [at(0), v(a), op(91, &[3, 0xf9, 0xff, 0x03, 1])].concat(),
    ] {
        let e = call(&module(&[(vec![], vec![], vec![], body)]), "f0", &[]);
        assert!(
            matches!(e, Err(Error::Trap(Trap::MemoryOutOfBounds))),
            "{e:?}"
        );
    }
    for bad in [
        op(21, &[16]),
        op(13, &[32; 16]),
        op(0, &[5, 0]),
        op(154, &[]),
        op(256, &[]),
    ] {
        let body = [at(0), bad].concat();
        assert!(Module::parse(&module(&[(vec![], vec![], vec![], body)])).is_err());
    }
}

/// Vectors through locals, parameters, results, blocks, branches, select,
/// globals, direct and indirect calls.
#[test]
fn vectors_move_whole() {
    let a = lanes32([1, 2, 3, 4]) | 1 << 127;
    let b = lanes32([5, 6, 7, 8]);
    // f1(x, y, c) = select(x, y, c), reached by call and call_indirect.
    let pick = vec![0x20, 0, 0x20, 1, 0x20, 2, 0x1b];
    let direct = |c: u8| [v(a), v(b), vec![0x41, c, 0x10, 1]].concat();
    let indirect = [v(a), v(b), vec![0x41, 1, 0x41, 0, 0x11, 1, 0]].concat();
    let run = |expr: Vec<u8>| {
        let m = module(&[
            (vec![], vec![0x7e, 0x7e], vec![V], unpack(expr)),
            (vec![V, V, 0x7f], vec![V], vec![], pick.clone()),
        ]);
        halves(call(&m, "f0", &[]))
    };
    assert_eq!(run(direct(1)), a);
    assert_eq!(run(direct(0)), b);
    assert_eq!(run(indirect), a);
    // A branch carries a vector over a value below it.
    let branch = [
        vec![0x02, V],
        v(b),
        v(a),
        vec![0x41, 1, 0x0d, 0, 0x1a, 0x0b],
    ]
    .concat();
    assert_eq!(run(branch), a);
    assert_eq!(run(vec![0x23, 0]), 7);
    assert_eq!(run([v(a), vec![0x24, 0, 0x23, 0]].concat()), a);
    // A second local starts at zero even after the stack was used.
    assert_eq!(run([direct(1), vec![0x22, 0]].concat()), a);
    let host = module(&[(vec![V], vec![], vec![], vec![])]);
    assert!(matches!(
        call(&host, "f0", &[Val::V128(0)]),
        Err(Error::Trap(Trap::VectorBoundary) | Error::Link(_))
    ));
}
