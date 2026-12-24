//! Type checking and code generation, in one pass. Every value is a list of
//! scalar registers, functions are inlined (the language forbids recursion)
//! and operations on constants fold as they are emitted.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::parse::*;
use crate::vm::{self, Bin, Op, Un};

const MAX_CODE: usize = 1 << 16;
const MAX_REGS: u32 = 1 << 16;
const MAX_ARRAY: i64 = 4096;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Base {
    Float,
    Int,
    Bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Type {
    Void,
    Vec(Base, u32),
    Mat(u32),
    Sampler(bool),
    Struct(Rc<Struct>),
    Array(Rc<Type>, u32),
}

#[derive(PartialEq, Debug)]
pub struct Struct {
    name: String,
    fields: Vec<(String, Type)>,
}

const FLOAT: Type = Type::Vec(Base::Float, 1);
const BOOL: Type = Type::Vec(Base::Bool, 1);

impl Type {
    fn size(&self) -> u32 {
        match self {
            Type::Void => 0,
            Type::Vec(_, n) => *n,
            Type::Mat(n) => n * n,
            Type::Sampler(_) => 1,
            Type::Struct(s) => s
                .fields
                .iter()
                .fold(0u32, |sum, f| sum.saturating_add(f.1.size())),
            Type::Array(t, n) => t.size().saturating_mul(*n),
        }
    }

    fn named(name: &str) -> Option<Type> {
        let v = |b, n| Type::Vec(b, n);
        Some(match name {
            "void" => Type::Void,
            "float" => FLOAT,
            "int" => v(Base::Int, 1),
            "bool" => BOOL,
            "vec2" => v(Base::Float, 2),
            "vec3" => v(Base::Float, 3),
            "vec4" => v(Base::Float, 4),
            "ivec2" => v(Base::Int, 2),
            "ivec3" => v(Base::Int, 3),
            "ivec4" => v(Base::Int, 4),
            "bvec2" => v(Base::Bool, 2),
            "bvec3" => v(Base::Bool, 3),
            "bvec4" => v(Base::Bool, 4),
            "mat2" => Type::Mat(2),
            "mat3" => Type::Mat(3),
            "mat4" => Type::Mat(4),
            "sampler2D" => Type::Sampler(false),
            "samplerCube" => Type::Sampler(true),
            _ => return None,
        })
    }

    pub fn name(&self) -> String {
        match self {
            Type::Void => "void".into(),
            Type::Vec(b, 1) => match b {
                Base::Float => "float",
                Base::Int => "int",
                Base::Bool => "bool",
            }
            .into(),
            Type::Vec(b, n) => {
                let p = match b {
                    Base::Float => "",
                    Base::Int => "i",
                    Base::Bool => "b",
                };
                format!("{p}vec{n}")
            }
            Type::Mat(n) => format!("mat{n}"),
            Type::Sampler(cube) => if *cube { "samplerCube" } else { "sampler2D" }.into(),
            Type::Struct(s) => s.name.clone(),
            Type::Array(t, n) => format!("{}[{n}]", t.name()),
        }
    }

    /// The constant `getActiveUniform` reports.
    pub fn gl_enum(&self) -> u32 {
        match self {
            Type::Vec(Base::Float, 1) => 0x1406,
            Type::Vec(Base::Float, n) => 0x8B4E + n,
            Type::Vec(Base::Int, 1) => 0x1404,
            Type::Vec(Base::Int, n) => 0x8B51 + n,
            Type::Vec(Base::Bool, 1) => 0x8B56,
            Type::Vec(Base::Bool, n) => 0x8B55 + n,
            Type::Mat(n) => 0x8B58 + n,
            Type::Sampler(false) => 0x8B5E,
            Type::Sampler(true) => 0x8B60,
            _ => 0,
        }
    }
}

/// A uniform, attribute or varying: `len` elements of `ty` from `reg`.
#[derive(Clone, Debug)]
pub struct Var {
    pub name: String,
    pub ty: Type,
    pub len: u32,
    pub array: bool,
    pub reg: u32,
    /// Read or written by the code.
    pub used: bool,
}

impl Var {
    pub fn components(&self) -> u32 {
        self.ty.size()
    }
}

#[derive(Debug, Default)]
pub struct Shader {
    pub code: Vec<Op>,
    pub consts: Vec<(u32, f32)>,
    pub regs: u32,
    pub uniforms: Vec<Var>,
    pub attributes: Vec<Var>,
    pub varyings: Vec<Var>,
    /// `gl_Position` or `gl_FragColor`: four registers.
    pub output: u32,
    pub point_size: u32,
    /// `gl_FragCoord` (four), `gl_FrontFacing`, `gl_PointCoord` (two).
    pub frag_coord: u32,
    pub front_facing: u32,
    pub point_coord: u32,
    pub discards: bool,
}

/// An expression: registers, and maybe indices only known when it runs.
#[derive(Clone)]
struct Place {
    ty: Type,
    regs: Vec<u32>,
    /// `(index, stride, length)`: `regs` are those of element zero.
    dynamic: Vec<(u32, u32, u32)>,
    writable: bool,
}

fn value(ty: Type, regs: Vec<u32>) -> Place {
    Place {
        ty,
        regs,
        dynamic: Vec::new(),
        writable: false,
    }
}

type Result<T> = core::result::Result<T, String>;

struct Compiler<'a> {
    fragment: bool,
    derivatives: bool,
    functions: Vec<&'a Function>,
    called: BTreeSet<usize>,
    /// The functions being inlined, with where their result goes.
    inlining: Vec<(usize, Place)>,
    scopes: Vec<BTreeMap<String, Place>>,
    structs: Vec<BTreeMap<String, Type>>,
    code: Vec<Op>,
    next: u32,
    consts: BTreeMap<u32, u32>,
    values: BTreeMap<u32, f32>,
    loops: u32,
    line: u32,
    /// The default float precision has been given.
    precise: bool,
    shader: Shader,
}

impl<'a> Compiler<'a> {
    fn error<T>(&self, message: impl core::fmt::Display) -> Result<T> {
        Err(format!("ERROR: 0:{}: {message}\n", self.line))
    }

    // Registers and instructions.

    fn alloc(&mut self, n: u32) -> Result<u32> {
        let at = self.next;
        self.next = at.saturating_add(n);
        if self.next > MAX_REGS {
            return self.error("too many variables");
        }
        Ok(at)
    }

    fn block(&mut self, n: u32) -> Result<Vec<u32>> {
        let at = self.alloc(n)?;
        Ok((at..at + n).collect())
    }

    fn emit(&mut self, op: Op) -> Result<usize> {
        if self.code.len() >= MAX_CODE {
            return self.error("shader too complex");
        }
        self.code.push(op);
        Ok(self.code.len() - 1)
    }

    fn constant(&mut self, v: f32) -> Result<u32> {
        if let Some(&r) = self.consts.get(&v.to_bits()) {
            return Ok(r);
        }
        let r = self.alloc(1)?;
        self.consts.insert(v.to_bits(), r);
        self.values.insert(r, v);
        Ok(r)
    }

    fn bin(&mut self, kind: Bin, a: u32, b: u32) -> Result<u32> {
        if let (Some(&x), Some(&y)) = (self.values.get(&a), self.values.get(&b)) {
            return self.constant(vm::bin(kind, x, y));
        }
        let d = self.alloc(1)?;
        self.emit(Op::Bin(kind, d, a, b))?;
        Ok(d)
    }

    fn un(&mut self, kind: Un, a: u32) -> Result<u32> {
        if let Some(&x) = self.values.get(&a) {
            return self.constant(vm::un(kind, x));
        }
        let d = self.alloc(1)?;
        self.emit(Op::Un(kind, d, a))?;
        Ok(d)
    }

    fn map(&mut self, kind: Un, a: &[u32]) -> Result<Vec<u32>> {
        a.iter().map(|&a| self.un(kind, a)).collect()
    }

    /// Component by component; a single register pairs with every one.
    fn zip(&mut self, kind: Bin, a: &[u32], b: &[u32]) -> Result<Vec<u32>> {
        let n = a.len().max(b.len());
        (0..n)
            .map(|i| self.bin(kind, a[i.min(a.len() - 1)], b[i.min(b.len() - 1)]))
            .collect()
    }

    fn dot(&mut self, a: &[u32], b: &[u32]) -> Result<u32> {
        let mut sum = self.bin(Bin::Mul, a[0], b[0])?;
        for i in 1..a.len() {
            let d = self.alloc(1)?;
            self.emit(Op::Mad(d, a[i], b[i], sum))?;
            sum = d;
        }
        Ok(sum)
    }

    /// Writes registers to a place, in the lanes that are running.
    fn store(&mut self, place: &Place, mut from: Vec<u32>) -> Result<()> {
        // `v.xy = v.yx`: read everything before writing anything.
        if from.iter().any(|r| place.regs.contains(r)) {
            from = from
                .into_iter()
                .map(|r| {
                    let d = self.alloc(1)?;
                    self.emit(Op::Store(d, r))?;
                    Ok(d)
                })
                .collect::<Result<_>>()?;
        }
        if place.dynamic.is_empty() {
            for (&d, &a) in place.regs.iter().zip(&from) {
                self.emit(Op::Store(d, a))?;
            }
        } else {
            let at = self.offset(&place.dynamic)?;
            for (&d, &a) in place.regs.iter().zip(&from) {
                self.emit(Op::StoreAt(d, at, a))?;
            }
        }
        Ok(())
    }

    /// The register offset the run-time indices add up to, clamped.
    fn offset(&mut self, dynamic: &[(u32, u32, u32)]) -> Result<u32> {
        let zero = self.constant(0.0)?;
        let mut sum = zero;
        for &(index, stride, len) in dynamic {
            let last = self.constant(len.saturating_sub(1) as f32)?;
            let low = self.bin(Bin::Max, index, zero)?;
            let clamped = self.bin(Bin::Min, low, last)?;
            let stride = self.constant(stride as f32)?;
            let part = self.bin(Bin::Mul, clamped, stride)?;
            sum = self.bin(Bin::Add, sum, part)?;
        }
        Ok(sum)
    }

    fn load(&mut self, place: &Place) -> Result<Vec<u32>> {
        if place.dynamic.is_empty() {
            return Ok(place.regs.clone());
        }
        let at = self.offset(&place.dynamic)?;
        place
            .regs
            .iter()
            .map(|&base| {
                let d = self.alloc(1)?;
                self.emit(Op::Load(d, base, at))?;
                Ok(d)
            })
            .collect()
    }

    /// A fresh variable holding a copy of `from`.
    fn variable(&mut self, ty: Type, from: Option<Vec<u32>>) -> Result<Place> {
        let regs = self.block(ty.size())?;
        let place = Place {
            ty,
            regs,
            dynamic: Vec::new(),
            writable: true,
        };
        let from = match from {
            Some(f) => f,
            None => vec![self.constant(0.0)?; place.regs.len()],
        };
        self.store(&place, from)?;
        Ok(place)
    }

    // Names and types.

    fn lookup(&self, name: &str) -> Result<Place> {
        match self.scopes.iter().rev().find_map(|s| s.get(name)) {
            Some(p) => Ok(p.clone()),
            None => self.error(format!("'{name}' : undeclared identifier")),
        }
    }

    fn bind(&mut self, name: &str, place: Place) -> Result<()> {
        let fresh = self
            .scopes
            .last_mut()
            .is_some_and(|s| s.insert(name.to_string(), place).is_none());
        if fresh {
            Ok(())
        } else {
            self.error(format!("'{name}' : redefinition"))
        }
    }

    fn find_struct(&self, name: &str) -> Option<Type> {
        self.structs.iter().rev().find_map(|s| s.get(name)).cloned()
    }

    fn type_named(&self, name: &str) -> Result<Type> {
        match Type::named(name).or_else(|| self.find_struct(name)) {
            Some(t) => Ok(t),
            None => self.error(format!("'{name}' : unknown type")),
        }
    }

    fn resolve(&mut self, spec: &TypeSpec) -> Result<Type> {
        let Some(fields) = &spec.fields else {
            return self.type_named(&spec.name);
        };
        let mut list: Vec<(String, Type)> = Vec::new();
        for d in fields {
            let base = self.resolve(&d.ty)?;
            for n in &d.names {
                self.line = n.line;
                let ty = self.sized(base.clone(), n.size.as_ref())?;
                if ty == Type::Void || list.iter().any(|f| f.0 == n.name) {
                    return self.error(format!("'{}' : bad field", n.name));
                }
                list.push((n.name.clone(), ty));
            }
        }
        let ty = Type::Struct(Rc::new(Struct {
            name: spec.name.clone(),
            fields: list,
        }));
        if ty.size() > MAX_REGS {
            return self.error("structure too large");
        }
        if let Some(scope) = self.structs.last_mut()
            && !spec.name.is_empty()
        {
            scope.insert(spec.name.clone(), ty.clone());
        }
        Ok(ty)
    }

    fn sized(&mut self, ty: Type, size: Option<&Expr>) -> Result<Type> {
        let Some(size) = size else {
            return Ok(ty);
        };
        let p = self.expr(size)?;
        let n = self.constant_int(&p)?;
        if !(1..=MAX_ARRAY).contains(&n) {
            return self.error("bad array size");
        }
        let ty = Type::Array(Rc::new(ty), n as u32);
        if ty.size() > MAX_REGS {
            return self.error("array too large");
        }
        Ok(ty)
    }

    fn constant_int(&self, p: &Place) -> Result<i64> {
        match (&p.ty, p.regs.first().and_then(|r| self.values.get(r))) {
            (Type::Vec(Base::Int, 1), Some(&v)) if p.dynamic.is_empty() => Ok(v as i64),
            _ => self.error("a constant integer expression is required"),
        }
    }

    // Expressions.

    fn rvalue(&mut self, e: &Expr) -> Result<(Type, Vec<u32>)> {
        let p = self.expr(e)?;
        let regs = self.load(&p)?;
        Ok((p.ty, regs))
    }

    fn condition(&mut self, e: &Expr) -> Result<u32> {
        let (ty, r) = self.rvalue(e)?;
        if ty != BOOL {
            return self.error(format!("boolean expression expected, not {}", ty.name()));
        }
        Ok(r[0])
    }

    fn expr(&mut self, e: &Expr) -> Result<Place> {
        self.line = e.line;
        Ok(match &e.node {
            Node::Float(v) => value(FLOAT, vec![self.constant(*v)?]),
            Node::Int(v) => value(Type::Vec(Base::Int, 1), vec![self.constant(*v as f32)?]),
            Node::Bool(v) => value(BOOL, vec![self.constant(f32::from(u8::from(*v)))?]),
            Node::Name(n) => self.lookup(n)?,
            Node::Unary(op, inner) => {
                let (ty, r) = self.rvalue(inner)?;
                let ok = match *op {
                    "!" => ty == BOOL,
                    _ => matches!(ty, Type::Vec(Base::Float | Base::Int, _) | Type::Mat(_)),
                };
                if !ok {
                    return self.error(format!("'{op}' : wrong operand type {}", ty.name()));
                }
                let r = match *op {
                    "!" => self.map(Un::Not, &r)?,
                    "-" => self.map(Un::Neg, &r)?,
                    _ => r,
                };
                value(ty, r)
            }
            Node::Step(by, post, inner) => {
                let place = self.expr(inner)?;
                self.writable(&place)?;
                if !matches!(
                    place.ty,
                    Type::Vec(Base::Float | Base::Int, _) | Type::Mat(_)
                ) {
                    return self.error("'++' : wrong operand type");
                }
                let mut old = self.load(&place)?;
                if *post {
                    let copy = self.variable(place.ty.clone(), Some(old.clone()))?;
                    old = copy.regs;
                }
                let one = self.constant(*by)?;
                let new = self.zip(Bin::Add, &old, &[one])?;
                self.store(&place, new.clone())?;
                value(place.ty, if *post { old } else { new })
            }
            Node::Binary(op, a, b) => self.binary(op, a, b)?,
            Node::Assign(op, a, b) => {
                let place = self.expr(a)?;
                let (ty, mut r) = self.rvalue(b)?;
                self.line = e.line;
                self.writable(&place)?;
                let mut ty = ty;
                if !op.is_empty() {
                    let old = self.load(&place)?;
                    (ty, r) = self.arithmetic(op, (place.ty.clone(), old), (ty, r))?;
                }
                if ty != place.ty || matches!(ty, Type::Array(..) | Type::Sampler(_)) {
                    return self.error(format!(
                        "cannot convert from {} to {}",
                        ty.name(),
                        place.ty.name()
                    ));
                }
                self.store(&place, r.clone())?;
                value(ty, r)
            }
            Node::Cond(c, a, b) => {
                let c = self.condition(c)?;
                let branch = self.emit(Op::If(c, 0))?;
                let (ta, ra) = self.rvalue(a)?;
                let out = self.variable_later(ta.clone())?;
                self.store(&out, ra)?;
                let other = self.emit(Op::Else(0))?;
                let (tb, rb) = self.rvalue(b)?;
                if ta != tb || matches!(ta, Type::Array(..) | Type::Void) {
                    return self.error("'?:' : branches of different types");
                }
                self.store(&out, rb)?;
                let end = self.emit(Op::EndIf)?;
                self.code[branch] = Op::If(c, other as u32);
                self.code[other] = Op::Else(end as u32);
                value(ta, out.regs)
            }
            Node::Comma(a, b) => {
                self.expr(a)?;
                let (ty, r) = self.rvalue(b)?;
                value(ty, r)
            }
            Node::Call(name, args) => self.call(name, args)?,
            Node::Field(inner, field) => {
                let p = self.expr(inner)?;
                self.field(p, field)?
            }
            Node::Index(inner, index) => {
                let p = self.expr(inner)?;
                let i = self.expr(index)?;
                self.line = e.line;
                self.index(p, i)?
            }
        })
    }

    /// Registers for a result that the branches will store.
    fn variable_later(&mut self, ty: Type) -> Result<Place> {
        let regs = self.block(ty.size())?;
        Ok(Place {
            ty,
            regs,
            dynamic: Vec::new(),
            writable: true,
        })
    }

    fn writable(&self, p: &Place) -> Result<()> {
        let distinct = p.regs.iter().collect::<BTreeSet<_>>().len() == p.regs.len();
        if p.writable && distinct {
            Ok(())
        } else {
            self.error("l-value required")
        }
    }

    fn field(&mut self, mut p: Place, field: &str) -> Result<Place> {
        match &p.ty {
            Type::Struct(s) => {
                let s = s.clone();
                let mut at = 0;
                for (name, ty) in &s.fields {
                    let n = ty.size() as usize;
                    if name == field {
                        p.regs = p.regs[at..at + n].to_vec();
                        p.ty = ty.clone();
                        return Ok(p);
                    }
                    at += n;
                }
                self.error(format!("'{field}' : no such field"))
            }
            &Type::Vec(base, n) => {
                let set = ["xyzw", "rgba", "stpq"]
                    .into_iter()
                    .find(|set| field.chars().all(|c| set.contains(c)));
                let regs: Option<Vec<u32>> = set.and_then(|set| {
                    field
                        .chars()
                        .map(|c| set.find(c).filter(|&i| i < n as usize).map(|i| p.regs[i]))
                        .collect()
                });
                match regs {
                    Some(r) if (1..=4).contains(&r.len()) => {
                        p.ty = Type::Vec(base, r.len() as u32);
                        p.regs = r;
                        Ok(p)
                    }
                    _ => self.error(format!("'{field}' : illegal vector field selection")),
                }
            }
            _ => self.error(format!("'{field}' : not a structure or vector")),
        }
    }

    fn index(&mut self, mut p: Place, i: Place) -> Result<Place> {
        if i.ty != Type::Vec(Base::Int, 1) {
            return self.error("integer expression expected as index");
        }
        let (elem, len) = match &p.ty {
            Type::Array(t, n) => ((**t).clone(), *n),
            &Type::Vec(base, n) if n > 1 => (Type::Vec(base, 1), n),
            &Type::Mat(n) => (Type::Vec(Base::Float, n), n),
            _ => return self.error("this cannot be indexed"),
        };
        let stride = elem.size();
        let i = self.load(&i)?[0];
        let count = stride as usize;
        if let Some(&k) = self.values.get(&i) {
            if k < 0.0 || k >= len as f32 {
                return self.error("index out of range");
            }
            let at = k as usize * count;
            p.regs = p.regs[at..at + count].to_vec();
        } else {
            // Run-time indexing needs the elements one after another.
            let ordered = p.regs.windows(2).all(|w| w[0].checked_add(1) == Some(w[1]));
            if !ordered && p.dynamic.is_empty() {
                let copy = self.variable(p.ty.clone(), Some(p.regs.clone()))?;
                p.regs = copy.regs;
                p.writable = false;
            }
            // A swizzle of an indexed element: copy it out first.
            if !ordered && !p.dynamic.is_empty() {
                let loaded = self.load(&p)?;
                let copy = self.variable(p.ty.clone(), Some(loaded))?;
                p = value(p.ty, copy.regs);
            }
            p.regs.truncate(count);
            p.dynamic.push((i, stride, len));
        }
        p.ty = elem;
        Ok(p)
    }

    fn binary(&mut self, op: &str, a: &Expr, b: &Expr) -> Result<Place> {
        let line = self.line;
        if matches!(op, "&&" | "||") {
            let left = self.condition(a)?;
            // The right side must not run where the left already decides.
            let out = self.variable(BOOL, Some(vec![left]))?;
            let taken = if op == "&&" {
                out.regs[0]
            } else {
                self.un(Un::Not, out.regs[0])?
            };
            let branch = self.emit(Op::If(taken, 0))?;
            let start = self.code.len();
            let right = self.condition(b)?;
            let pure = self.code.len() == start;
            self.store(&out, vec![right])?;
            let other = self.emit(Op::Else(0))?;
            let end = self.emit(Op::EndIf)?;
            self.code[branch] = Op::If(taken, other as u32);
            self.code[other] = Op::Else(end as u32);
            // Both sides known: keep the result a constant.
            if pure && let (Some(&l), Some(&r)) = (self.values.get(&left), self.values.get(&right))
            {
                let kind = if op == "&&" { Bin::And } else { Bin::Or };
                return Ok(value(BOOL, vec![self.constant(vm::bin(kind, l, r))?]));
            }
            return Ok(value(BOOL, out.regs));
        }
        let (ta, ra) = self.rvalue(a)?;
        let (tb, rb) = self.rvalue(b)?;
        self.line = line;
        let mismatch = format!(
            "'{op}' : wrong operand types, {} and {}",
            ta.name(),
            tb.name()
        );
        Ok(match op {
            "^^" => {
                if ta != BOOL || tb != BOOL {
                    return self.error(mismatch);
                }
                value(BOOL, self.zip(Bin::Xor, &ra, &rb)?)
            }
            "==" | "!=" => {
                if ta != tb || matches!(ta, Type::Array(..) | Type::Sampler(_) | Type::Void) {
                    return self.error(mismatch);
                }
                let each = self.zip(Bin::Eq, &ra, &rb)?;
                let mut all = each[0];
                for &r in &each[1..] {
                    all = self.bin(Bin::And, all, r)?;
                }
                if op == "!=" {
                    all = self.un(Un::Not, all)?;
                }
                value(BOOL, vec![all])
            }
            "<" | ">" | "<=" | ">=" => {
                if ta != tb || !matches!(ta, Type::Vec(Base::Float | Base::Int, 1)) {
                    return self.error(mismatch);
                }
                let (x, y) = (ra[0], rb[0]);
                let r = match op {
                    "<" => self.bin(Bin::Lt, x, y)?,
                    ">" => self.bin(Bin::Lt, y, x)?,
                    "<=" => self.bin(Bin::Le, x, y)?,
                    _ => self.bin(Bin::Le, y, x)?,
                };
                value(BOOL, vec![r])
            }
            _ => {
                let (ty, r) = self.arithmetic(op, (ta, ra), (tb, rb))?;
                value(ty, r)
            }
        })
    }

    fn arithmetic(
        &mut self,
        op: &str,
        (ta, a): (Type, Vec<u32>),
        (tb, b): (Type, Vec<u32>),
    ) -> Result<(Type, Vec<u32>)> {
        use Base::{Float, Int};
        let linear = op == "*"
            && matches!(
                (&ta, &tb),
                (Type::Mat(_), Type::Mat(_))
                    | (Type::Mat(_), Type::Vec(Float, 2..))
                    | (Type::Vec(Float, 2..), Type::Mat(_))
            );
        if linear {
            // Matrices are stored by columns.
            return Ok(match (&ta, &tb) {
                (&Type::Mat(n), &Type::Mat(m)) if n == m => {
                    let n = n as usize;
                    let mut out = Vec::with_capacity(n * n);
                    for c in 0..n {
                        for r in 0..n {
                            let row: Vec<u32> = (0..n).map(|k| a[k * n + r]).collect();
                            out.push(self.dot(&row, &b[c * n..c * n + n])?);
                        }
                    }
                    (ta, out)
                }
                (&Type::Mat(n), &Type::Vec(_, m)) if n == m => {
                    let n = n as usize;
                    let mut out = Vec::with_capacity(n);
                    for r in 0..n {
                        let row: Vec<u32> = (0..n).map(|k| a[k * n + r]).collect();
                        out.push(self.dot(&row, &b)?);
                    }
                    (tb, out)
                }
                (&Type::Vec(_, m), &Type::Mat(n)) if n == m => {
                    let n = n as usize;
                    let mut out = Vec::with_capacity(n);
                    for c in 0..n {
                        out.push(self.dot(&a, &b[c * n..c * n + n])?);
                    }
                    (ta, out)
                }
                _ => return self.error("'*' : sizes do not match"),
            });
        }
        let ty = match (&ta, &tb) {
            (Type::Vec(x, n), Type::Vec(y, m))
                if x == y && matches!(x, Float | Int) && (n == m || *n == 1 || *m == 1) =>
            {
                Type::Vec(*x, *n.max(m))
            }
            (Type::Mat(n), Type::Mat(m)) if n == m => ta.clone(),
            (Type::Mat(_), Type::Vec(Float, 1)) => ta.clone(),
            (Type::Vec(Float, 1), Type::Mat(_)) => tb.clone(),
            _ => {
                return self.error(format!(
                    "'{op}' : wrong operand types, {} and {}",
                    ta.name(),
                    tb.name()
                ));
            }
        };
        let kind = match op {
            "+" => Bin::Add,
            "-" => Bin::Sub,
            "*" => Bin::Mul,
            _ if matches!(ty, Type::Vec(Int, _)) => Bin::Idiv,
            _ => Bin::Div,
        };
        let r = self.zip(kind, &a, &b)?;
        Ok((ty, r))
    }

    // Calls.

    fn call(&mut self, name: &str, args: &[Expr]) -> Result<Place> {
        let line = self.line;
        let mut places = Vec::with_capacity(args.len());
        for a in args {
            places.push(self.expr(a)?);
        }
        self.line = line;
        if let Some(ty) = Type::named(name).or_else(|| self.find_struct(name)) {
            return self.construct(ty, &places);
        }
        let candidates: Vec<usize> = (0..self.functions.len())
            .filter(|&i| self.functions[i].name == name)
            .collect();
        if candidates.is_empty() {
            return self.builtin(name, &places);
        }
        for i in candidates {
            let f: &'a Function = self.functions[i];
            if f.params.len() != places.len() {
                continue;
            }
            let mut types = Vec::new();
            for p in &f.params {
                let ty = self.type_named(&p.ty)?;
                types.push(self.sized(ty, p.size.as_ref())?);
            }
            if types.iter().zip(&places).all(|(t, p)| *t == p.ty) {
                self.line = line;
                return self.inline(i, types, &places);
            }
        }
        self.line = line;
        self.error(format!("'{name}' : no matching overloaded function"))
    }

    fn inline(&mut self, i: usize, types: Vec<Type>, args: &[Place]) -> Result<Place> {
        let f: &'a Function = self.functions[i];
        if self.inlining.iter().any(|c| c.0 == i) || self.inlining.len() >= 24 {
            return self.error(format!("'{}' : recursion is not allowed", f.name));
        }
        self.called.insert(i);
        let mut params = Vec::new();
        for (p, (ty, arg)) in f.params.iter().zip(types.into_iter().zip(args)) {
            if p.copy_out {
                self.writable(arg)?;
            }
            let from = if p.copy_in {
                Some(self.load(arg)?)
            } else {
                None
            };
            params.push(self.variable(ty, from)?);
        }
        let ret = self.type_named(&f.ret)?;
        let result = self.variable(ret.clone(), None)?;
        // The body sees the globals and its parameters, not the caller's.
        let caller: Vec<_> = self.scopes.split_off(2);
        let loops = core::mem::take(&mut self.loops);
        self.scopes.push(BTreeMap::new());
        for (p, place) in f.params.iter().zip(&params) {
            if !p.name.is_empty() {
                self.bind(&p.name, place.clone())?;
            }
        }
        self.inlining.push((i, result.clone()));
        self.emit(Op::Call)?;
        for s in &f.body {
            self.statement(s)?;
        }
        self.emit(Op::EndCall)?;
        self.inlining.pop();
        self.scopes.truncate(2);
        self.scopes.extend(caller);
        self.loops = loops;
        for (p, (place, arg)) in f.params.iter().zip(params.iter().zip(args)) {
            if p.copy_out {
                self.store(arg, place.regs.clone())?;
            }
        }
        Ok(value(ret, result.regs))
    }

    fn construct(&mut self, ty: Type, args: &[Place]) -> Result<Place> {
        let name = ty.name();
        if let Type::Struct(s) = &ty {
            if s.fields.len() != args.len() || s.fields.iter().zip(args).any(|(f, a)| f.1 != a.ty) {
                return self.error(format!("'{name}' : constructor arguments do not match"));
            }
            let mut out = Vec::new();
            for a in args {
                out.extend(self.load(a)?);
            }
            return Ok(value(ty, out));
        }
        let (base, want) = match ty {
            Type::Vec(b, n) => (b, n as usize),
            Type::Mat(n) => (Base::Float, (n * n) as usize),
            _ => return self.error(format!("'{name}' : cannot be constructed")),
        };
        let mut parts: Vec<(Base, u32)> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let b = match a.ty {
                Type::Vec(b, _) => b,
                Type::Mat(_) => Base::Float,
                _ => return self.error(format!("'{name}' : bad constructor argument")),
            };
            // An argument that would be ignored whole is an error.
            if i > 0 && parts.len() >= want {
                return self.error(format!("'{name}' : too many arguments"));
            }
            parts.extend(self.load(a)?.into_iter().map(|r| (b, r)));
        }
        let mut regs = Vec::with_capacity(want);
        let single = args.len() == 1;
        match (&ty, args.first().map(|a| &a.ty)) {
            (&Type::Mat(n), Some(&Type::Mat(m))) if single => {
                let zero = self.constant(0.0)?;
                let one = self.constant(1.0)?;
                for c in 0..n {
                    for r in 0..n {
                        regs.push(if c < m && r < m {
                            parts[(c * m + r) as usize].1
                        } else if c == r {
                            one
                        } else {
                            zero
                        });
                    }
                }
                return Ok(value(ty, regs));
            }
            _ => {}
        }
        if single && parts.len() == 1 && want > 1 {
            let x = self.convert(parts[0], base)?;
            if let Type::Mat(n) = ty {
                let zero = self.constant(0.0)?;
                for i in 0..n * n {
                    regs.push(if i % (n + 1) == 0 { x } else { zero });
                }
            } else {
                regs = vec![x; want];
            }
        } else {
            if parts.len() < want {
                return self.error(format!("'{name}' : not enough data provided"));
            }
            for &p in &parts[..want] {
                regs.push(self.convert(p, base)?);
            }
        }
        Ok(value(ty, regs))
    }

    fn convert(&mut self, (from, r): (Base, u32), to: Base) -> Result<u32> {
        Ok(match (from, to) {
            (Base::Float, Base::Int) => self.un(Un::Trunc, r)?,
            (Base::Float | Base::Int, Base::Bool) => {
                let zero = self.constant(0.0)?;
                self.bin(Bin::Ne, r, zero)?
            }
            _ => r,
        })
    }

    fn texture(&mut self, name: &str, args: &[(Type, Vec<u32>)]) -> Result<Place> {
        let cube = name.starts_with("textureCube");
        let proj = name.contains("Proj");
        let explicit = name.ends_with("Lod");
        let bad = format!("'{name}' : no matching overloaded function");
        let sizes: &[u32] = match (cube, proj) {
            (true, _) => &[3],
            (false, true) => &[3, 4],
            (false, false) => &[2],
        };
        let coords_ok =
            matches!(args.get(1), Some((Type::Vec(Base::Float, n), _)) if sizes.contains(n));
        let extra_ok = match args.get(2) {
            None => !explicit,
            Some((t, _)) => *t == FLOAT && (explicit || self.fragment),
        };
        if args.first().is_none_or(|a| a.0 != Type::Sampler(cube))
            || !coords_ok
            || !extra_ok
            || args.len() > 3
            || (explicit && self.fragment)
        {
            return self.error(bad);
        }
        let zero = self.constant(0.0)?;
        let mut c = args[1].1.clone();
        if proj {
            let q = c[c.len() - 1];
            c = vec![self.bin(Bin::Div, c[0], q)?, self.bin(Bin::Div, c[1], q)?];
        }
        let d = self.alloc(4)?;
        let lod = args.get(2).map_or(zero, |a| a.1[0]);
        self.emit(Op::Tex {
            d,
            unit: args[0].1[0],
            s: c[0],
            t: c[1],
            r: c.get(2).copied().unwrap_or(zero),
            lod,
            cube,
            // A vertex shader has no derivatives to pick a level with.
            explicit: explicit || !self.fragment,
        })?;
        Ok(value(Type::Vec(Base::Float, 4), (d..d + 4).collect()))
    }

    fn builtin(&mut self, name: &str, places: &[Place]) -> Result<Place> {
        let mut args = Vec::new();
        for p in places {
            args.push((p.ty.clone(), self.load(p)?));
        }
        if matches!(
            name,
            "texture2D"
                | "textureCube"
                | "texture2DProj"
                | "texture2DLod"
                | "texture2DProjLod"
                | "textureCubeLod"
        ) {
            return self.texture(name, &args);
        }
        let bad = format!("'{name}' : no matching overloaded function");
        let n = args.len();
        // The relational functions work on any vector.
        let relation = match name {
            "lessThan" => Some((Bin::Lt, false)),
            "lessThanEqual" => Some((Bin::Le, false)),
            "greaterThan" => Some((Bin::Lt, true)),
            "greaterThanEqual" => Some((Bin::Le, true)),
            "equal" => Some((Bin::Eq, false)),
            "notEqual" => Some((Bin::Ne, false)),
            _ => None,
        };
        if let Some((kind, swap)) = relation {
            let equality = matches!(kind, Bin::Eq | Bin::Ne);
            return match args.as_slice() {
                [(Type::Vec(x, a), ra), (Type::Vec(y, b), rb)]
                    if x == y && a == b && *a > 1 && (equality || *x != Base::Bool) =>
                {
                    let (l, r) = if swap { (rb, ra) } else { (ra, rb) };
                    Ok(value(Type::Vec(Base::Bool, *a), self.zip(kind, l, r)?))
                }
                _ => self.error(bad),
            };
        }
        if matches!(name, "any" | "all" | "not") {
            return match args.as_slice() {
                [(Type::Vec(Base::Bool, size), r)] if *size > 1 => {
                    if name == "not" {
                        let r = self.map(Un::Not, r)?;
                        return Ok(value(Type::Vec(Base::Bool, *size), r));
                    }
                    let kind = if name == "any" { Bin::Or } else { Bin::And };
                    let mut all = r[0];
                    for &x in &r[1..] {
                        all = self.bin(kind, all, x)?;
                    }
                    Ok(value(BOOL, vec![all]))
                }
                _ => self.error(bad),
            };
        }
        if name == "matrixCompMult" {
            return match args.as_slice() {
                [(Type::Mat(a), ra), (Type::Mat(b), rb)] if a == b => {
                    Ok(value(Type::Mat(*a), self.zip(Bin::Mul, ra, rb)?))
                }
                _ => self.error(bad),
            };
        }
        // Everything else takes float vectors of one size, or a float.
        let mut sizes = Vec::new();
        for a in &args {
            match a.0 {
                Type::Vec(Base::Float, s) => sizes.push(s),
                _ => return self.error(bad),
            }
        }
        let size = sizes.iter().copied().max().unwrap_or(0);
        // Which arguments may be a single float while the others are vectors.
        let scalars: &[usize] = match name {
            "mod" | "min" | "max" if n == 2 && sizes[0] == size => &[1],
            "clamp" if n == 3 && sizes[0] == size && sizes[1] == sizes[2] => &[1, 2],
            "mix" if n == 3 && sizes[0] == size && sizes[1] == size => &[2],
            "step" if n == 2 && sizes[1] == size => &[0],
            "smoothstep" if n == 3 && sizes[2] == size && sizes[0] == sizes[1] => &[0, 1],
            "refract" if n == 3 && sizes[2] == 1 && sizes[0] == size && sizes[1] == size => &[2],
            _ => &[],
        };
        let fits = sizes
            .iter()
            .enumerate()
            .all(|(i, &s)| s == size || (s == 1 && scalars.contains(&i)));
        if !fits {
            return self.error(bad);
        }
        let r: Vec<Vec<u32>> = args.into_iter().map(|a| a.1).collect();
        let vec = |r: Vec<u32>| value(Type::Vec(Base::Float, r.len() as u32), r);
        let unary = match name {
            "sin" => Some(Un::Sin),
            "cos" => Some(Un::Cos),
            "tan" => Some(Un::Tan),
            "asin" => Some(Un::Asin),
            "acos" => Some(Un::Acos),
            "atan" if n == 1 => Some(Un::Atan),
            "exp" => Some(Un::Exp),
            "log" => Some(Un::Log),
            "exp2" => Some(Un::Exp2),
            "log2" => Some(Un::Log2),
            "sqrt" => Some(Un::Sqrt),
            "inversesqrt" => Some(Un::Isqrt),
            "abs" => Some(Un::Abs),
            "sign" => Some(Un::Sign),
            "floor" => Some(Un::Floor),
            "ceil" => Some(Un::Ceil),
            "fract" => Some(Un::Fract),
            _ => None,
        };
        if let Some(kind) = unary {
            if n != 1 {
                return self.error(bad);
            }
            return Ok(vec(self.map(kind, &r[0])?));
        }
        Ok(match (name, n) {
            ("radians" | "degrees", 1) => {
                let k = if name == "radians" {
                    core::f32::consts::PI / 180.0
                } else {
                    180.0 / core::f32::consts::PI
                };
                let k = self.constant(k)?;
                vec(self.zip(Bin::Mul, &r[0], &[k])?)
            }
            ("pow", 2) => vec(self.zip(Bin::Pow, &r[0], &r[1])?),
            ("atan", 2) => vec(self.zip(Bin::Atan2, &r[0], &r[1])?),
            ("mod", 2) => vec(self.zip(Bin::Mod, &r[0], &r[1])?),
            ("min", 2) => vec(self.zip(Bin::Min, &r[0], &r[1])?),
            ("max", 2) => vec(self.zip(Bin::Max, &r[0], &r[1])?),
            ("clamp", 3) => {
                let low = self.zip(Bin::Max, &r[0], &r[1])?;
                vec(self.zip(Bin::Min, &low, &r[2])?)
            }
            ("mix", 3) => {
                let d = self.zip(Bin::Sub, &r[1], &r[0])?;
                let d = self.zip(Bin::Mul, &d, &r[2])?;
                vec(self.zip(Bin::Add, &r[0], &d)?)
            }
            ("step", 2) => vec(self.zip(Bin::Le, &r[0], &r[1])?),
            ("smoothstep", 3) => {
                let x = self.zip(Bin::Sub, &r[2], &r[0])?;
                let w = self.zip(Bin::Sub, &r[1], &r[0])?;
                let t = self.zip(Bin::Div, &x, &w)?;
                let (zero, one) = (self.constant(0.0)?, self.constant(1.0)?);
                let (two, three) = (self.constant(2.0)?, self.constant(3.0)?);
                let t = self.zip(Bin::Max, &t, &[zero])?;
                let t = self.zip(Bin::Min, &t, &[one])?;
                let a = self.zip(Bin::Mul, &t, &[two])?;
                let a = self.zip(Bin::Sub, &[three], &a)?;
                let a = self.zip(Bin::Mul, &t, &a)?;
                vec(self.zip(Bin::Mul, &t, &a)?)
            }
            ("length", 1) => {
                let d = self.dot(&r[0], &r[0])?;
                vec(vec![self.un(Un::Sqrt, d)?])
            }
            ("distance", 2) => {
                let v = self.zip(Bin::Sub, &r[0], &r[1])?;
                let d = self.dot(&v, &v)?;
                vec(vec![self.un(Un::Sqrt, d)?])
            }
            ("dot", 2) => vec(vec![self.dot(&r[0], &r[1])?]),
            ("cross", 2) if size == 3 => {
                let (a, b) = (&r[0], &r[1]);
                let mut out = Vec::new();
                for (i, j) in [(1, 2), (2, 0), (0, 1)] {
                    let x = self.bin(Bin::Mul, a[i], b[j])?;
                    let y = self.bin(Bin::Mul, a[j], b[i])?;
                    out.push(self.bin(Bin::Sub, x, y)?);
                }
                vec(out)
            }
            ("normalize", 1) => {
                let d = self.dot(&r[0], &r[0])?;
                let k = self.un(Un::Isqrt, d)?;
                vec(self.zip(Bin::Mul, &r[0], &[k])?)
            }
            ("faceforward", 3) => {
                let d = self.dot(&r[2], &r[1])?;
                let zero = self.constant(0.0)?;
                let below = self.bin(Bin::Lt, d, zero)?;
                let two = self.constant(2.0)?;
                let one = self.constant(1.0)?;
                let k = self.bin(Bin::Mul, below, two)?;
                let k = self.bin(Bin::Sub, k, one)?;
                vec(self.zip(Bin::Mul, &r[0], &[k])?)
            }
            ("reflect", 2) => {
                let d = self.dot(&r[1], &r[0])?;
                let two = self.constant(2.0)?;
                let k = self.bin(Bin::Mul, d, two)?;
                let v = self.zip(Bin::Mul, &r[1], &[k])?;
                vec(self.zip(Bin::Sub, &r[0], &v)?)
            }
            ("refract", 3) => {
                let (i, nn, eta) = (&r[0], &r[1], r[2][0]);
                let one = self.constant(1.0)?;
                let zero = self.constant(0.0)?;
                let d = self.dot(nn, i)?;
                let dd = self.bin(Bin::Mul, d, d)?;
                let s = self.bin(Bin::Sub, one, dd)?;
                let ee = self.bin(Bin::Mul, eta, eta)?;
                let s = self.bin(Bin::Mul, ee, s)?;
                let k = self.bin(Bin::Sub, one, s)?;
                let valid = self.bin(Bin::Le, zero, k)?;
                let k = self.bin(Bin::Max, k, zero)?;
                let root = self.un(Un::Sqrt, k)?;
                let ed = self.bin(Bin::Mul, eta, d)?;
                let f = self.bin(Bin::Add, ed, root)?;
                let a = self.zip(Bin::Mul, i, &[eta])?;
                let b = self.zip(Bin::Mul, nn, &[f])?;
                let v = self.zip(Bin::Sub, &a, &b)?;
                vec(self.zip(Bin::Mul, &v, &[valid])?)
            }
            ("dFdx" | "dFdy" | "fwidth", 1) if self.fragment => {
                if !self.derivatives {
                    return self.error(format!(
                        "'{name}' : needs #extension GL_OES_standard_derivatives"
                    ));
                }
                let mut out = Vec::new();
                for &a in &r[0] {
                    let d = self.alloc(2)?;
                    self.emit(Op::Deriv(d, a, name == "dFdy"))?;
                    if name == "fwidth" {
                        self.emit(Op::Deriv(d + 1, a, true))?;
                        let x = self.un(Un::Abs, d)?;
                        let y = self.un(Un::Abs, d + 1)?;
                        out.push(self.bin(Bin::Add, x, y)?);
                    } else {
                        out.push(d);
                    }
                }
                vec(out)
            }
            _ => return self.error(bad),
        })
    }

    // Statements.

    fn scoped(&mut self, s: &'a Stmt) -> Result<()> {
        self.scopes.push(BTreeMap::new());
        self.structs.push(BTreeMap::new());
        let done = self.statement(s);
        self.scopes.pop();
        self.structs.pop();
        done
    }

    fn statement(&mut self, s: &'a Stmt) -> Result<()> {
        match s {
            Stmt::Empty => {}
            Stmt::Expr(e) => {
                self.expr(e)?;
            }
            Stmt::Block(list) => {
                self.scopes.push(BTreeMap::new());
                self.structs.push(BTreeMap::new());
                for s in list {
                    self.statement(s)?;
                }
                self.scopes.pop();
                self.structs.pop();
            }
            Stmt::Declare(d) => self.declare(d)?,
            Stmt::If(c, then, other) => {
                let c = self.condition(c)?;
                let branch = self.emit(Op::If(c, 0))?;
                self.scoped(then)?;
                let middle = self.emit(Op::Else(0))?;
                if let Some(other) = other {
                    self.scoped(other)?;
                }
                let end = self.emit(Op::EndIf)?;
                self.code[branch] = Op::If(c, middle as u32);
                self.code[middle] = Op::Else(end as u32);
            }
            Stmt::Loop(init, cond, step, body, post) => {
                self.scopes.push(BTreeMap::new());
                self.structs.push(BTreeMap::new());
                if let Some(init) = init {
                    self.statement(init)?;
                }
                self.emit(Op::Loop)?;
                let start = self.code.len();
                let mut tests = Vec::new();
                if !post && let Some(c) = cond {
                    let c = self.condition(c)?;
                    tests.push((self.emit(Op::Test(c, 0))?, c));
                }
                self.loops += 1;
                self.scoped(body)?;
                self.loops -= 1;
                self.emit(Op::Join)?;
                if let Some(step) = step {
                    self.expr(step)?;
                }
                if *post && let Some(c) = cond {
                    let c = self.condition(c)?;
                    tests.push((self.emit(Op::Test(c, 0))?, c));
                }
                self.emit(Op::Next(start as u32))?;
                let end = self.emit(Op::EndLoop)?;
                for (at, c) in tests {
                    self.code[at] = Op::Test(c, end as u32);
                }
                self.scopes.pop();
                self.structs.pop();
            }
            Stmt::Break(line) | Stmt::Continue(line) => {
                self.line = *line;
                if self.loops == 0 {
                    return self.error("not inside a loop");
                }
                let op = if matches!(s, Stmt::Break(_)) {
                    Op::Break
                } else {
                    Op::Continue
                };
                self.emit(op)?;
            }
            Stmt::Discard(line) => {
                self.line = *line;
                if !self.fragment {
                    return self.error("'discard' : only in fragment shaders");
                }
                self.shader.discards = true;
                self.emit(Op::Discard)?;
            }
            Stmt::Return(line, e) => {
                self.line = *line;
                let result = match self.inlining.last() {
                    Some(c) => c.1.clone(),
                    None => value(Type::Void, Vec::new()),
                };
                match e {
                    Some(e) => {
                        let (ty, r) = self.rvalue(e)?;
                        if ty != result.ty || ty == Type::Void {
                            return self.error("'return' : wrong type");
                        }
                        self.store(&result, r)?;
                    }
                    None if result.ty != Type::Void => {
                        return self.error("'return' : a value is required");
                    }
                    None => {}
                }
                self.emit(Op::Return)?;
            }
        }
        Ok(())
    }

    /// A local or global variable, or a `const`.
    fn declare(&mut self, d: &'a Declaration) -> Result<()> {
        self.line = d.line;
        let base = self.resolve(&d.ty)?;
        if matches!(
            d.qualifier,
            Qualifier::Attribute | Qualifier::Uniform | Qualifier::Varying
        ) {
            return self.error("this qualifier is only allowed outside functions");
        }
        for n in &d.names {
            self.line = n.line;
            self.check_precision(&base, d)?;
            let ty = self.sized(base.clone(), n.size.as_ref())?;
            if ty == Type::Void {
                return self.error("'void' variable");
            }
            let init = match &n.init {
                Some(e) => {
                    let (t, r) = self.rvalue(e)?;
                    self.line = n.line;
                    if t != ty || matches!(ty, Type::Array(..)) {
                        return self.error(format!(
                            "'=' : cannot convert from {} to {}",
                            t.name(),
                            ty.name()
                        ));
                    }
                    Some(r)
                }
                None => None,
            };
            let place = if d.qualifier == Qualifier::Const {
                let Some(r) = init.filter(|r| r.iter().all(|r| self.values.contains_key(r))) else {
                    return self.error(format!("'{}' : const needs a constant value", n.name));
                };
                value(ty, r)
            } else {
                self.variable(ty, init)?
            };
            self.bind(&n.name, place)?;
        }
        Ok(())
    }

    fn check_precision(&self, ty: &Type, d: &Declaration) -> Result<()> {
        let float = matches!(ty, Type::Vec(Base::Float, _) | Type::Mat(_));
        if self.fragment && float && !d.precise && !self.precise {
            return self.error("no precision specified for (float)");
        }
        Ok(())
    }

    /// One `uniform`, `attribute` or `varying` declaration.
    fn interface(&mut self, d: &'a Declaration) -> Result<()> {
        let base = self.resolve(&d.ty)?;
        for n in &d.names {
            self.line = n.line;
            self.check_precision(&base, d)?;
            if n.init.is_some() {
                return self.error("this variable cannot be initialised");
            }
            let ty = self.sized(base.clone(), n.size.as_ref())?;
            let elem = match &ty {
                Type::Array(t, _) => &**t,
                t => t,
            };
            let floats = matches!(elem, Type::Vec(Base::Float, _) | Type::Mat(_));
            let ok = match d.qualifier {
                Qualifier::Attribute => !self.fragment && floats && !matches!(ty, Type::Array(..)),
                Qualifier::Varying => floats,
                _ => ty != Type::Void,
            };
            if !ok {
                return self.error(format!("'{}' : illegal type for this qualifier", n.name));
            }
            let regs = self.block(ty.size())?;
            let place = Place {
                ty: ty.clone(),
                regs,
                dynamic: Vec::new(),
                // Writable so that the vertex shader can set its varyings.
                writable: d.qualifier == Qualifier::Varying && !self.fragment,
            };
            let reg = place.regs.first().copied().unwrap_or(0);
            match d.qualifier {
                Qualifier::Uniform => self.uniform(n.name.clone(), &ty, reg)?,
                q => {
                    let var = variable_of(n.name.clone(), &ty, reg);
                    if q == Qualifier::Attribute {
                        self.shader.attributes.push(var);
                    } else {
                        if place.writable {
                            self.store(&place, vec![self.consts[&0]; place.regs.len()])?;
                        }
                        self.shader.varyings.push(var);
                    }
                }
            }
            self.bind(&n.name, place)?;
        }
        Ok(())
    }

    /// Structures are reported one leaf at a time, as the API names them.
    fn uniform(&mut self, name: String, ty: &Type, reg: u32) -> Result<()> {
        if self.shader.uniforms.len() > 1024 {
            return self.error("too many uniforms");
        }
        match ty {
            Type::Struct(s) => {
                let mut at = reg;
                for (field, t) in &s.fields {
                    self.uniform(format!("{name}.{field}"), t, at)?;
                    at += t.size();
                }
            }
            Type::Array(t, n) if matches!(**t, Type::Struct(_) | Type::Array(..)) => {
                for i in 0..*n {
                    self.uniform(format!("{name}[{i}]"), t, reg + i * t.size())?;
                }
            }
            _ => self.shader.uniforms.push(variable_of(name, ty, reg)),
        }
        Ok(())
    }

    fn global_names(&mut self) -> Result<()> {
        let float = |n| Type::Vec(Base::Float, n);
        let add = |c: &mut Self, name: &str, ty: Type, writable| -> Result<u32> {
            let regs = c.block(ty.size())?;
            let first = regs[0];
            c.bind(
                name,
                Place {
                    ty,
                    regs,
                    dynamic: Vec::new(),
                    writable,
                },
            )?;
            Ok(first)
        };
        if self.fragment {
            self.shader.output = add(self, "gl_FragColor", float(4), true)?;
            // One draw buffer: `gl_FragData[0]` is the same colour.
            let regs: Vec<u32> = (self.shader.output..self.shader.output + 4).collect();
            let data = Type::Array(Rc::new(float(4)), 1);
            self.bind(
                "gl_FragData",
                Place {
                    ty: data,
                    regs,
                    dynamic: Vec::new(),
                    writable: true,
                },
            )?;
            self.shader.frag_coord = add(self, "gl_FragCoord", float(4), false)?;
            self.shader.front_facing = add(self, "gl_FrontFacing", BOOL, false)?;
            self.shader.point_coord = add(self, "gl_PointCoord", float(2), false)?;
        } else {
            self.shader.output = add(self, "gl_Position", float(4), true)?;
            self.shader.point_size = add(self, "gl_PointSize", FLOAT, true)?;
        }
        for (name, v) in [
            ("gl_MaxVertexAttribs", 16),
            ("gl_MaxVertexUniformVectors", 256),
            ("gl_MaxVaryingVectors", 16),
            ("gl_MaxVertexTextureImageUnits", 16),
            ("gl_MaxCombinedTextureImageUnits", 32),
            ("gl_MaxTextureImageUnits", 16),
            ("gl_MaxFragmentUniformVectors", 256),
            ("gl_MaxDrawBuffers", 1),
        ] {
            let r = self.constant(v as f32)?;
            self.bind(name, value(Type::Vec(Base::Int, 1), vec![r]))?;
        }
        Ok(())
    }

    fn program(&mut self, items: &'a [Item]) -> Result<()> {
        let zero = self.constant(0.0)?;
        self.global_names()?;
        self.scopes.push(BTreeMap::new());
        self.structs.push(BTreeMap::new());
        if !self.fragment {
            let out = (self.shader.output..self.shader.output + 4).chain([self.shader.point_size]);
            for r in out {
                self.emit(Op::Store(r, zero))?;
            }
        } else {
            for r in self.shader.output..self.shader.output + 4 {
                self.emit(Op::Store(r, zero))?;
            }
        }
        self.functions = items
            .iter()
            .filter_map(|i| match i {
                Item::Function(f) => Some(f),
                _ => None,
            })
            .collect();
        for item in items {
            match item {
                Item::Precision(t) => self.precise |= t == "float",
                Item::Global(d) => {
                    self.line = d.line;
                    if matches!(d.qualifier, Qualifier::None | Qualifier::Const) {
                        self.declare(d)?;
                    } else {
                        self.interface(d)?;
                    }
                }
                Item::Function(f) => {
                    self.line = f.line;
                    if Type::named(&f.ret).is_none() && self.find_struct(&f.ret).is_none() {
                        return self.error(format!("'{}' : unknown type", f.ret));
                    }
                }
            }
        }
        let main = (0..self.functions.len()).find(|&i| self.functions[i].name == "main");
        let Some(main) = main
            .filter(|&i| self.functions[i].params.is_empty() && self.functions[i].ret == "void")
        else {
            return self.error("missing main()");
        };
        self.line = self.functions[main].line;
        self.inline(main, Vec::new(), &[])?;
        // Errors in functions nobody calls are errors too; their code is not.
        let end = self.code.len();
        for i in 0..self.functions.len() {
            if self.called.contains(&i) {
                continue;
            }
            let f: &'a Function = self.functions[i];
            let mut types = Vec::new();
            let mut args = Vec::new();
            for p in &f.params {
                self.line = f.line;
                let ty = self.type_named(&p.ty)?;
                let ty = self.sized(ty, p.size.as_ref())?;
                args.push(self.variable(ty.clone(), None)?);
                types.push(ty);
            }
            self.inline(i, types, &args)?;
        }
        self.code.truncate(end);
        Ok(())
    }
}

fn variable_of(name: String, ty: &Type, reg: u32) -> Var {
    let (ty, len, array) = match ty {
        Type::Array(t, n) => ((**t).clone(), *n, true),
        t => (t.clone(), 1, false),
    };
    Var {
        name,
        ty,
        len,
        array,
        reg,
        used: false,
    }
}

/// Compiles the parsed shader, or gives the lines of its info log.
pub fn compile(items: &[Item], fragment: bool, derivatives: bool) -> Result<Shader> {
    let mut c = Compiler {
        fragment,
        derivatives,
        functions: Vec::new(),
        called: BTreeSet::new(),
        inlining: Vec::new(),
        scopes: vec![BTreeMap::new()],
        structs: vec![BTreeMap::new()],
        code: Vec::new(),
        next: 0,
        consts: BTreeMap::new(),
        values: BTreeMap::new(),
        loops: 0,
        line: 1,
        precise: false,
        shader: Shader::default(),
    };
    c.program(items)?;
    let mut read = BTreeSet::new();
    for op in &c.code {
        match *op {
            Op::Bin(_, _, a, b) => read.extend([a, b]),
            Op::Un(_, _, a) | Op::Store(_, a) | Op::Deriv(_, a, _) => {
                read.insert(a);
            }
            Op::Mad(_, a, b, x) => read.extend([a, b, x]),
            // Any element of an indexed block may be read.
            Op::Load(_, base, _) => {
                read.insert(base);
            }
            Op::Tex {
                unit, s, t, r, lod, ..
            } => read.extend([unit, s, t, r, lod]),
            Op::If(x, _) | Op::Test(x, _) => {
                read.insert(x);
            }
            Op::StoreAt(_, _, a) => {
                read.insert(a);
            }
            _ => {}
        }
    }
    let used = |v: &mut Var| {
        let end = v.reg + v.ty.size() * v.len;
        v.used = read.range(v.reg..end).next().is_some();
    };
    c.shader.uniforms.iter_mut().for_each(used);
    c.shader.attributes.iter_mut().for_each(used);
    c.shader.varyings.iter_mut().for_each(used);
    c.shader.consts = c.values.iter().map(|(&r, &v)| (r, v)).collect();
    c.shader.regs = c.next;
    c.shader.code = c.code;
    Ok(c.shader)
}
