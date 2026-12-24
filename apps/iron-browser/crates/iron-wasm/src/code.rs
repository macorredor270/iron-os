//! Internal register code. Every operand is a slot of the current frame:
//! locals first, then one slot per operand stack depth.

use crate::{Trap, ValType, float};

pub(crate) struct Code {
    pub ops: alloc::vec::Vec<Op>,
    pub params: u32,
    pub locals: u32,
    /// Slots the frame needs.
    pub frame: u32,
    /// Some value is a `v128`: the high stack must follow.
    pub simd: bool,
}

pub(crate) trait Slot: Copy {
    fn get(v: u64) -> Self;
    fn put(self) -> u64;
}
macro_rules! slot {
    ($($t:ty: $get:expr, $put:expr;)*) => {$(
        impl Slot for $t {
            #[inline(always)]
            fn get(v: u64) -> Self { let f: fn(u64) -> Self = $get; f(v) }
            #[inline(always)]
            fn put(self) -> u64 { let f: fn(Self) -> u64 = $put; f(self) }
        }
    )*};
}
slot! {
    i32: |v| v as i32, |v| u64::from(v as u32);
    u32: |v| v as u32, u64::from;
    i64: |v| v as i64, |v| v as u64;
    u64: |v| v, |v| v;
    f32: |v| f32::from_bits(v as u32), |v| u64::from(v.to_bits());
    f64: f64::from_bits, f64::to_bits;
    bool: |v| v != 0, u64::from;
}

fn nonzero<T: PartialEq + Default>(v: T) -> Result<T, Trap> {
    if v == T::default() {
        Err(Trap::DivideByZero)
    } else {
        Ok(v)
    }
}

/// Trapping float to integer conversion: `lo < x < hi`, or `lo` itself when
/// `closed`.
fn range(x: f64, lo: f64, hi: f64, closed: bool) -> Result<f64, Trap> {
    if x.is_nan() {
        Err(Trap::InvalidConversion)
    } else if x < hi && (x > lo || (closed && x == lo)) {
        Ok(x)
    } else {
        Err(Trap::IntegerOverflow)
    }
}

const P31: f64 = 2147483648.0;
const P32: f64 = 4294967296.0;
const P63: f64 = 9223372036854775808.0;
const P64: f64 = 18446744073709551616.0;

/// Opcode (0x100 + n for the 0xFC prefix), name, operand and result types.
macro_rules! numeric {
    ($m:ident) => { $m! {
    un {
        0x45 I32Eqz I32 I32 |a: i32| a == 0;
        0x50 I64Eqz I64 I32 |a: i64| a == 0;
        0x67 I32Clz I32 I32 |a: u32| a.leading_zeros();
        0x68 I32Ctz I32 I32 |a: u32| a.trailing_zeros();
        0x69 I32Popcnt I32 I32 |a: u32| a.count_ones();
        0x79 I64Clz I64 I64 |a: u64| u64::from(a.leading_zeros());
        0x7a I64Ctz I64 I64 |a: u64| u64::from(a.trailing_zeros());
        0x7b I64Popcnt I64 I64 |a: u64| u64::from(a.count_ones());
        0x8b F32Abs F32 F32 |a: u32| a & 0x7fff_ffff;
        0x8c F32Neg F32 F32 |a: u32| a ^ 0x8000_0000;
        0x8d F32Ceil F32 F32 |a: f32| float::ceil(f64::from(a)) as f32;
        0x8e F32Floor F32 F32 |a: f32| float::floor(f64::from(a)) as f32;
        0x8f F32Trunc F32 F32 |a: f32| float::trunc(f64::from(a)) as f32;
        0x90 F32Nearest F32 F32 |a: f32| float::nearest(f64::from(a)) as f32;
        0x91 F32Sqrt F32 F32 |a: f32| float::sqrt(f64::from(a)) as f32;
        0x99 F64Abs F64 F64 |a: u64| a & (u64::MAX >> 1);
        0x9a F64Neg F64 F64 |a: u64| a ^ (1 << 63);
        0x9b F64Ceil F64 F64 |a: f64| float::ceil(a);
        0x9c F64Floor F64 F64 |a: f64| float::floor(a);
        0x9d F64Trunc F64 F64 |a: f64| float::trunc(a);
        0x9e F64Nearest F64 F64 |a: f64| float::nearest(a);
        0x9f F64Sqrt F64 F64 |a: f64| float::sqrt(a);
        0xa7 I32WrapI64 I64 I32 |a: u64| a as u32;
        0xa8 I32TruncF32S F32 I32 |a: f32| range(a.into(), -P31 - 1.0, P31, false)? as i32;
        0xa9 I32TruncF32U F32 I32 |a: f32| range(a.into(), -1.0, P32, false)? as u32;
        0xaa I32TruncF64S F64 I32 |a: f64| range(a, -P31 - 1.0, P31, false)? as i32;
        0xab I32TruncF64U F64 I32 |a: f64| range(a, -1.0, P32, false)? as u32;
        0xac I64ExtendI32S I32 I64 |a: i32| i64::from(a);
        0xad I64ExtendI32U I32 I64 |a: u32| u64::from(a);
        0xae I64TruncF32S F32 I64 |a: f32| range(a.into(), -P63, P63, true)? as i64;
        0xaf I64TruncF32U F32 I64 |a: f32| range(a.into(), -1.0, P64, false)? as u64;
        0xb0 I64TruncF64S F64 I64 |a: f64| range(a, -P63, P63, true)? as i64;
        0xb1 I64TruncF64U F64 I64 |a: f64| range(a, -1.0, P64, false)? as u64;
        0xb2 F32ConvertI32S I32 F32 |a: i32| a as f32;
        0xb3 F32ConvertI32U I32 F32 |a: u32| a as f32;
        0xb4 F32ConvertI64S I64 F32 |a: i64| a as f32;
        0xb5 F32ConvertI64U I64 F32 |a: u64| a as f32;
        0xb6 F32DemoteF64 F64 F32 |a: f64| a as f32;
        0xb7 F64ConvertI32S I32 F64 |a: i32| f64::from(a);
        0xb8 F64ConvertI32U I32 F64 |a: u32| f64::from(a);
        0xb9 F64ConvertI64S I64 F64 |a: i64| a as f64;
        0xba F64ConvertI64U I64 F64 |a: u64| a as f64;
        0xbb F64PromoteF32 F32 F64 |a: f32| f64::from(a);
        0xbc I32ReinterpretF32 F32 I32 |a: u32| a;
        0xbd I64ReinterpretF64 F64 I64 |a: u64| a;
        0xbe F32ReinterpretI32 I32 F32 |a: u32| a;
        0xbf F64ReinterpretI64 I64 F64 |a: u64| a;
        0xc0 I32Extend8S I32 I32 |a: i32| i32::from(a as i8);
        0xc1 I32Extend16S I32 I32 |a: i32| i32::from(a as i16);
        0xc2 I64Extend8S I64 I64 |a: i64| i64::from(a as i8);
        0xc3 I64Extend16S I64 I64 |a: i64| i64::from(a as i16);
        0xc4 I64Extend32S I64 I64 |a: i64| i64::from(a as i32);
        0x100 I32TruncSatF32S F32 I32 |a: f32| a as i32;
        0x101 I32TruncSatF32U F32 I32 |a: f32| a as u32;
        0x102 I32TruncSatF64S F64 I32 |a: f64| a as i32;
        0x103 I32TruncSatF64U F64 I32 |a: f64| a as u32;
        0x104 I64TruncSatF32S F32 I64 |a: f32| a as i64;
        0x105 I64TruncSatF32U F32 I64 |a: f32| a as u64;
        0x106 I64TruncSatF64S F64 I64 |a: f64| a as i64;
        0x107 I64TruncSatF64U F64 I64 |a: f64| a as u64;
    }
    bin {
        0x46 I32Eq I32 I32 |a: u32, b: u32| a == b;
        0x47 I32Ne I32 I32 |a: u32, b: u32| a != b;
        0x48 I32LtS I32 I32 |a: i32, b: i32| a < b;
        0x49 I32LtU I32 I32 |a: u32, b: u32| a < b;
        0x4a I32GtS I32 I32 |a: i32, b: i32| a > b;
        0x4b I32GtU I32 I32 |a: u32, b: u32| a > b;
        0x4c I32LeS I32 I32 |a: i32, b: i32| a <= b;
        0x4d I32LeU I32 I32 |a: u32, b: u32| a <= b;
        0x4e I32GeS I32 I32 |a: i32, b: i32| a >= b;
        0x4f I32GeU I32 I32 |a: u32, b: u32| a >= b;
        0x51 I64Eq I64 I32 |a: u64, b: u64| a == b;
        0x52 I64Ne I64 I32 |a: u64, b: u64| a != b;
        0x53 I64LtS I64 I32 |a: i64, b: i64| a < b;
        0x54 I64LtU I64 I32 |a: u64, b: u64| a < b;
        0x55 I64GtS I64 I32 |a: i64, b: i64| a > b;
        0x56 I64GtU I64 I32 |a: u64, b: u64| a > b;
        0x57 I64LeS I64 I32 |a: i64, b: i64| a <= b;
        0x58 I64LeU I64 I32 |a: u64, b: u64| a <= b;
        0x59 I64GeS I64 I32 |a: i64, b: i64| a >= b;
        0x5a I64GeU I64 I32 |a: u64, b: u64| a >= b;
        0x5b F32Eq F32 I32 |a: f32, b: f32| a == b;
        0x5c F32Ne F32 I32 |a: f32, b: f32| a != b;
        0x5d F32Lt F32 I32 |a: f32, b: f32| a < b;
        0x5e F32Gt F32 I32 |a: f32, b: f32| a > b;
        0x5f F32Le F32 I32 |a: f32, b: f32| a <= b;
        0x60 F32Ge F32 I32 |a: f32, b: f32| a >= b;
        0x61 F64Eq F64 I32 |a: f64, b: f64| a == b;
        0x62 F64Ne F64 I32 |a: f64, b: f64| a != b;
        0x63 F64Lt F64 I32 |a: f64, b: f64| a < b;
        0x64 F64Gt F64 I32 |a: f64, b: f64| a > b;
        0x65 F64Le F64 I32 |a: f64, b: f64| a <= b;
        0x66 F64Ge F64 I32 |a: f64, b: f64| a >= b;
        0x6a I32Add I32 I32 |a: u32, b: u32| a.wrapping_add(b);
        0x6b I32Sub I32 I32 |a: u32, b: u32| a.wrapping_sub(b);
        0x6c I32Mul I32 I32 |a: u32, b: u32| a.wrapping_mul(b);
        0x6d I32DivS I32 I32 |a: i32, b: i32| a.checked_div(nonzero(b)?).ok_or(Trap::IntegerOverflow)?;
        0x6e I32DivU I32 I32 |a: u32, b: u32| a / nonzero(b)?;
        0x6f I32RemS I32 I32 |a: i32, b: i32| a.wrapping_rem(nonzero(b)?);
        0x70 I32RemU I32 I32 |a: u32, b: u32| a % nonzero(b)?;
        0x71 I32And I32 I32 |a: u32, b: u32| a & b;
        0x72 I32Or I32 I32 |a: u32, b: u32| a | b;
        0x73 I32Xor I32 I32 |a: u32, b: u32| a ^ b;
        0x74 I32Shl I32 I32 |a: u32, b: u32| a.wrapping_shl(b);
        0x75 I32ShrS I32 I32 |a: i32, b: u32| a.wrapping_shr(b);
        0x76 I32ShrU I32 I32 |a: u32, b: u32| a.wrapping_shr(b);
        0x77 I32Rotl I32 I32 |a: u32, b: u32| a.rotate_left(b & 31);
        0x78 I32Rotr I32 I32 |a: u32, b: u32| a.rotate_right(b & 31);
        0x7c I64Add I64 I64 |a: u64, b: u64| a.wrapping_add(b);
        0x7d I64Sub I64 I64 |a: u64, b: u64| a.wrapping_sub(b);
        0x7e I64Mul I64 I64 |a: u64, b: u64| a.wrapping_mul(b);
        0x7f I64DivS I64 I64 |a: i64, b: i64| a.checked_div(nonzero(b)?).ok_or(Trap::IntegerOverflow)?;
        0x80 I64DivU I64 I64 |a: u64, b: u64| a / nonzero(b)?;
        0x81 I64RemS I64 I64 |a: i64, b: i64| a.wrapping_rem(nonzero(b)?);
        0x82 I64RemU I64 I64 |a: u64, b: u64| a % nonzero(b)?;
        0x83 I64And I64 I64 |a: u64, b: u64| a & b;
        0x84 I64Or I64 I64 |a: u64, b: u64| a | b;
        0x85 I64Xor I64 I64 |a: u64, b: u64| a ^ b;
        0x86 I64Shl I64 I64 |a: u64, b: u64| a.wrapping_shl(b as u32);
        0x87 I64ShrS I64 I64 |a: i64, b: u64| a.wrapping_shr(b as u32);
        0x88 I64ShrU I64 I64 |a: u64, b: u64| a.wrapping_shr(b as u32);
        0x89 I64Rotl I64 I64 |a: u64, b: u64| a.rotate_left((b & 63) as u32);
        0x8a I64Rotr I64 I64 |a: u64, b: u64| a.rotate_right((b & 63) as u32);
        0x92 F32Add F32 F32 |a: f32, b: f32| a + b;
        0x93 F32Sub F32 F32 |a: f32, b: f32| a - b;
        0x94 F32Mul F32 F32 |a: f32, b: f32| a * b;
        0x95 F32Div F32 F32 |a: f32, b: f32| a / b;
        0x96 F32Min F32 F32 |a: f32, b: f32| float::min32(a, b);
        0x97 F32Max F32 F32 |a: f32, b: f32| float::max32(a, b);
        0x98 F32Copysign F32 F32 |a: u32, b: u32| (a & 0x7fff_ffff) | (b & 0x8000_0000);
        0xa0 F64Add F64 F64 |a: f64, b: f64| a + b;
        0xa1 F64Sub F64 F64 |a: f64, b: f64| a - b;
        0xa2 F64Mul F64 F64 |a: f64, b: f64| a * b;
        0xa3 F64Div F64 F64 |a: f64, b: f64| a / b;
        0xa4 F64Min F64 F64 |a: f64, b: f64| float::min64(a, b);
        0xa5 F64Max F64 F64 |a: f64, b: f64| float::max64(a, b);
        0xa6 F64Copysign F64 F64 |a: u64, b: u64| (a & (u64::MAX >> 1)) | (b & (1 << 63));
    }
    load {
        0x28 I32Load I32 u32 u32; 0x29 I64Load I64 u64 u64;
        0x2a F32Load F32 u32 u32; 0x2b F64Load F64 u64 u64;
        0x2c I32Load8S I32 i8 i32; 0x2d I32Load8U I32 u8 u32;
        0x2e I32Load16S I32 i16 i32; 0x2f I32Load16U I32 u16 u32;
        0x30 I64Load8S I64 i8 i64; 0x31 I64Load8U I64 u8 u64;
        0x32 I64Load16S I64 i16 i64; 0x33 I64Load16U I64 u16 u64;
        0x34 I64Load32S I64 i32 i64; 0x35 I64Load32U I64 u32 u64;
    }
    store {
        0x36 I32Store I32 u32; 0x37 I64Store I64 u64;
        0x38 F32Store F32 u32; 0x39 F64Store F64 u64;
        0x3a I32Store8 I32 u8; 0x3b I32Store16 I32 u16;
        0x3c I64Store8 I64 u8; 0x3d I64Store16 I64 u16; 0x3e I64Store32 I64 u32;
    }
    }};
}

macro_rules! ops {
    (
        un { $($uc:literal $un:ident $ui:ident $uo:ident |$ua:ident: $uat:ty| $ub:expr;)* }
        bin { $($bc:literal $bn:ident $bi:ident $bo:ident |$ba:ident: $bat:ty, $bb:ident: $bbt:ty| $be:expr;)* }
        load { $($lc:literal $ln:ident $lt:ident $lm:ident $lr:ident;)* }
        store { $($sc:literal $sn:ident $st:ident $sm:ident;)* }
    ) => {
        /// Fields: `d` destination slot, `a`/`b`/`c`/`s` source slots, `base`
        /// first of consecutive operand slots, `to` jump target.
        #[derive(Clone, Copy)]
        pub(crate) enum Op {
            Unreachable,
            Jump { to: u32 },
            JumpIf { c: u32, to: u32 },
            JumpIfNot { c: u32, to: u32 },
            /// Followed by `n + 1` jumps.
            BrTable { c: u32, n: u32 },
            Return { s: u32, n: u32 },
            Call { f: u32, base: u32 },
            /// The table index follows the arguments at `base`.
            CallIndirect { ty: u32, table: u32, base: u32 },
            Copy { d: u32, s: u32 },
            CopyN { d: u32, s: u32, n: u32 },
            Const { d: u32, v: u64 },
            I32AddImm { d: u32, a: u32, imm: u32 },
            /// `d` already holds the first operand.
            Select { d: u32, b: u32, c: u32 },
            GlobalGet { d: u32, g: u32 },
            GlobalSet { g: u32, s: u32 },
            RefFunc { d: u32, f: u32 },
            MemorySize { d: u32 },
            MemoryGrow { d: u32 },
            MemoryFill { base: u32 },
            MemoryCopy { base: u32 },
            MemoryInit { seg: u32, base: u32 },
            DataDrop { seg: u32 },
            TableGet { t: u32, d: u32 },
            TableSet { t: u32, base: u32 },
            TableSize { t: u32, d: u32 },
            TableGrow { t: u32, base: u32 },
            TableFill { t: u32, base: u32 },
            TableCopy { dt: u32, st: u32, base: u32 },
            TableInit { seg: u32, t: u32, base: u32 },
            ElemDrop { seg: u32 },
            /// `0xFD n`; the compiler gives `d`, `a` and `b` their meaning.
            V { n: u8, d: u32, a: u32, b: u32 },
            /// The high half of a `v128` constant or global, after its low one.
            ConstHi { d: u32, v: u64 },
            GlobalGetHi { d: u32, g: u32 },
            GlobalSetHi { g: u32, s: u32 },
            // The forms of the moves in functions that hold vectors.
            VCopy { d: u32, s: u32 },
            VCopyN { d: u32, s: u32, n: u32 },
            VReturn { s: u32, n: u32 },
            VSelect { d: u32, b: u32, c: u32 },
            $($un { d: u32, a: u32 },)*
            $($bn { d: u32, a: u32, b: u32 },)*
            $($ln { d: u32, a: u32, off: u32 },)*
            $($sn { a: u32, b: u32, off: u32 },)*
        }

        /// How the validator types a plain instruction and builds its op.
        pub(crate) enum Simple {
            Un(ValType, ValType, fn(u32, u32) -> Op),
            Bin(ValType, ValType, fn(u32, u32, u32) -> Op),
            /// Result type, access width, constructor.
            Load(ValType, u32, fn(u32, u32, u32) -> Op),
            Store(ValType, u32, fn(u32, u32, u32) -> Op),
        }

        pub(crate) fn simple(code: u32) -> Option<Simple> {
            Some(match code {
                $($uc => Simple::Un(ValType::$ui, ValType::$uo, |d, a| Op::$un { d, a }),)*
                $($bc => Simple::Bin(ValType::$bi, ValType::$bo, |d, a, b| Op::$bn { d, a, b }),)*
                $($lc => Simple::Load(ValType::$lt, size_of::<$lm>() as u32, |d, a, off| Op::$ln { d, a, off }),)*
                $($sc => Simple::Store(ValType::$st, size_of::<$sm>() as u32, |a, b, off| Op::$sn { a, b, off }),)*
                _ => return None,
            })
        }

        impl Op {
            /// The destination of an op that only computes a value.
            pub fn dest_mut(&mut self) -> Option<&mut u32> {
                match self {
                    Op::Const { d, .. } | Op::I32AddImm { d, .. } | Op::GlobalGet { d, .. } => Some(d),
                    $(Op::$un { d, .. })|* => Some(d),
                    $(Op::$bn { d, .. })|* => Some(d),
                    $(Op::$ln { d, .. })|* => Some(d),
                    _ => None,
                }
            }
        }

        /// Runs a numeric or memory op.
        #[inline(always)]
        pub(crate) fn run_simple(op: Op, r: &mut [u64], mem: &mut [u8]) -> Result<(), Trap> {
            match op {
                $(Op::$un { d, a } => {
                    let $ua = <$uat as Slot>::get(r[a as usize]);
                    r[d as usize] = Slot::put($ub);
                })*
                $(Op::$bn { d, a, b } => {
                    let $ba = <$bat as Slot>::get(r[a as usize]);
                    let $bb = <$bbt as Slot>::get(r[b as usize]);
                    r[d as usize] = Slot::put($be);
                })*
                $(Op::$ln { d, a, off } => {
                    let raw = <$lm>::from_le_bytes(load(mem, r[a as usize], off)?);
                    r[d as usize] = Slot::put(raw as $lr);
                })*
                $(Op::$sn { a, b, off } => {
                    let v = r[b as usize] as $sm;
                    store(mem, r[a as usize], off, v.to_le_bytes())?;
                })*
                _ => unreachable!("control ops are handled by the interpreter"),
            }
            Ok(())
        }
    };
}
numeric!(ops);

#[inline(always)]
pub(crate) fn load<const N: usize>(mem: &[u8], addr: u64, off: u32) -> Result<[u8; N], Trap> {
    let at = u64::from(addr as u32) + u64::from(off);
    usize::try_from(at)
        .ok()
        .and_then(|at| mem.get(at..)?.first_chunk::<N>())
        .copied()
        .ok_or(Trap::MemoryOutOfBounds)
}

#[inline(always)]
pub(crate) fn store<const N: usize>(
    mem: &mut [u8],
    addr: u64,
    off: u32,
    v: [u8; N],
) -> Result<(), Trap> {
    let at = u64::from(addr as u32) + u64::from(off);
    let slot = usize::try_from(at)
        .ok()
        .and_then(|at| mem.get_mut(at..)?.first_chunk_mut::<N>())
        .ok_or(Trap::MemoryOutOfBounds)?;
    *slot = v;
    Ok(())
}
