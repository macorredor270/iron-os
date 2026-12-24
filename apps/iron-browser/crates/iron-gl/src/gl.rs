//! The state and objects of one WebGL 1 context.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::compile::{Base, Shader, Type};
use crate::raster::{Fragments, HEADER, Raster, State, Target};
use crate::texture::{self as tex, Level, Texels, Texture, Units};
use crate::vm::{self, LANES, Reg, Stack};

pub const INVALID_ENUM: u32 = 0x0500;
pub const INVALID_VALUE: u32 = 0x0501;
pub const INVALID_OPERATION: u32 = 0x0502;
pub const OUT_OF_MEMORY: u32 = 0x0505;
pub const INVALID_FRAMEBUFFER_OPERATION: u32 = 0x0506;

/// Bytes buffers, textures and renderbuffers may hold together.
const MAX_MEMORY: usize = 256 << 20;
pub const MAX_SIZE: usize = 4096;
/// Vertices of one draw call, over all its instances.
const MAX_VERTICES: usize = 1 << 22;
/// Shader instructions (of eight lanes) between two presented frames: a few
/// seconds of work, after which drawing stops instead of hanging the page.
const FRAME_BUDGET: u64 = 1 << 30;
const ATTRIBUTES: usize = 16;
const UNITS: usize = 32;

#[derive(Clone, Copy, Debug)]
pub struct Attributes {
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub premultiplied: bool,
    pub preserve: bool,
}

impl Default for Attributes {
    fn default() -> Attributes {
        Attributes {
            alpha: true,
            depth: true,
            stencil: false,
            premultiplied: true,
            preserve: false,
        }
    }
}

/// The kinds of object a page creates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Buffer,
    Texture,
    Framebuffer,
    Renderbuffer,
    VertexShader,
    FragmentShader,
    Program,
    VertexArray,
}

#[derive(Default)]
struct Buffer {
    target: u32,
    data: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Attribute {
    enabled: bool,
    size: usize,
    ty: u32,
    normalized: bool,
    stride: usize,
    offset: usize,
    buffer: u32,
    divisor: u32,
}

#[derive(Clone, Copy)]
struct VertexArray {
    attributes: [Attribute; ATTRIBUTES],
    elements: u32,
}

impl Default for VertexArray {
    fn default() -> VertexArray {
        VertexArray {
            attributes: [Attribute {
                enabled: false,
                size: 4,
                ty: tex::FLOAT,
                normalized: false,
                stride: 0,
                offset: 0,
                buffer: 0,
                divisor: 0,
            }; ATTRIBUTES],
            elements: 0,
        }
    }
}

#[derive(Default)]
struct Renderbuffer {
    format: u32,
    width: usize,
    height: usize,
    color: Vec<u8>,
    depth: Vec<f32>,
    stencil: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq)]
enum Attachment {
    None,
    Texture { id: u32, face: usize },
    Renderbuffer(u32),
}

/// Colour, depth, stencil, depth-stencil.
struct Framebuffer {
    attached: [Attachment; 4],
}

struct ShaderObject {
    fragment: bool,
    source: String,
    compiled: Option<Rc<Shader>>,
    log: String,
    deleted: bool,
}

#[derive(Clone)]
struct Uniform {
    name: String,
    ty: Type,
    len: u32,
    array: bool,
    vertex: Option<u32>,
    fragment: Option<u32>,
    /// Where its values start.
    at: usize,
}

struct Linked {
    vertex: Rc<Shader>,
    fragment: Rc<Shader>,
    uniforms: Vec<Uniform>,
    values: Vec<f32>,
    /// Name, type, location, vertex register.
    attributes: Vec<(String, Type, u32, u32)>,
    /// Vertex register, fragment register, components.
    varyings: Vec<(u32, u32, u32)>,
}

#[derive(Default)]
struct Program {
    shaders: Vec<u32>,
    linked: Option<Linked>,
    log: String,
    bound: BTreeMap<String, u32>,
    deleted: bool,
    validated: bool,
}

pub struct Context {
    pub attributes: Attributes,
    pub state: State,
    clear_color: [f32; 4],
    clear_depth: f32,
    clear_stencil: i32,
    screen: Target,
    error: u32,
    last_id: u32,
    buffers: BTreeMap<u32, Buffer>,
    textures: BTreeMap<u32, Texture>,
    framebuffers: BTreeMap<u32, Framebuffer>,
    renderbuffers: BTreeMap<u32, Renderbuffer>,
    shaders: BTreeMap<u32, ShaderObject>,
    programs: BTreeMap<u32, Program>,
    arrays: BTreeMap<u32, VertexArray>,
    /// The bound vertex array, and the default one while another is bound.
    array: VertexArray,
    default_array: VertexArray,
    array_id: u32,
    current: [[f32; 4]; ATTRIBUTES],
    array_buffer: u32,
    framebuffer: u32,
    renderbuffer: u32,
    program: u32,
    active: usize,
    units: [[u32; 2]; UNITS],
    pub unpack_flip: bool,
    pub unpack_premultiply: bool,
    pub unpack_alignment: usize,
    pub pack_alignment: usize,
    pub derivatives: bool,
    pub float_textures: bool,
    pub uint_indices: bool,
    pub minmax: bool,
    budget: u64,
    /// Drawn on since the page was last shown.
    pub dirty: bool,
    /// Without `preserveDrawingBuffer`, the next use starts from a clean one.
    stale: bool,
}

fn attachment_slot(point: u32) -> Option<usize> {
    match point {
        0x8CE0 => Some(0),
        0x8D00 => Some(1),
        0x8D20 => Some(2),
        0x821A => Some(3),
        _ => None,
    }
}

fn valid_compare(f: u32) -> bool {
    (0x0200..=0x0207).contains(&f)
}

fn valid_stencil_op(o: u32) -> bool {
    matches!(o, 0 | 0x1E00..=0x1E03 | 0x150A | 0x8507 | 0x8508)
}

fn valid_face(f: u32) -> bool {
    matches!(f, 0x0404 | 0x0405 | 0x0408)
}

fn type_size(ty: u32) -> Option<usize> {
    match ty {
        0x1400 | 0x1401 => Some(1),
        0x1402 | 0x1403 => Some(2),
        0x1406 => Some(4),
        _ => None,
    }
}

/// One attribute component.
fn component(raw: &[u8], ty: u32, normalized: bool) -> f32 {
    let (v, max) = match ty {
        0x1400 => (f32::from(raw[0] as i8), 127.0),
        0x1401 => (f32::from(raw[0]), 255.0),
        0x1402 => (f32::from(i16::from_le_bytes([raw[0], raw[1]])), 32767.0),
        0x1403 => (f32::from(u16::from_le_bytes([raw[0], raw[1]])), 65535.0),
        _ => return f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
    };
    if normalized { (v / max).max(-1.0) } else { v }
}

fn splat(regs: &mut [Reg], at: u32, v: f32) {
    if let Some(r) = regs.get_mut(at as usize) {
        *r = [v; LANES];
    }
}

/// The registers of a shader with its constants and uniforms loaded.
fn registers(shader: &Shader, linked: &Linked, fragment: bool) -> Vec<Reg> {
    let mut regs = vec![[0.0; LANES]; shader.regs as usize];
    for &(r, v) in &shader.consts {
        splat(&mut regs, r, v);
    }
    for u in &linked.uniforms {
        if let Some(base) = if fragment { u.fragment } else { u.vertex } {
            for i in 0..comps(&u.ty) as u32 * u.len {
                splat(&mut regs, base + i, linked.values[u.at + i as usize]);
            }
        }
    }
    regs
}

fn comps(ty: &Type) -> usize {
    match ty {
        Type::Vec(_, n) => *n as usize,
        Type::Mat(n) => (n * n) as usize,
        _ => 1,
    }
}

fn link(vs: &Rc<Shader>, fs: &Rc<Shader>, bound: &BTreeMap<String, u32>) -> Result<Linked, String> {
    let mut uniforms: Vec<Uniform> = Vec::new();
    let mut size = 0;
    let mut vectors = [0usize; 2];
    let mut units = [0usize; 2];
    for (stage, shader) in [(0, vs), (1, fs)] {
        for u in shader.uniforms.iter().filter(|u| u.used) {
            let slot = if stage == 0 {
                (Some(u.reg), None)
            } else {
                (None, Some(u.reg))
            };
            if matches!(u.ty, Type::Sampler(_)) {
                units[stage] += u.len as usize;
            } else {
                vectors[stage] += u.len as usize * comps(&u.ty).div_ceil(4);
            }
            match uniforms.iter_mut().find(|x| x.name == u.name) {
                Some(x) if x.ty != u.ty || x.array != u.array => {
                    return Err(format!("uniform '{}' has two types\n", u.name));
                }
                Some(x) if x.len != u.len => {
                    return Err(format!("uniform '{}' has two sizes\n", u.name));
                }
                Some(x) => {
                    x.vertex = x.vertex.or(slot.0);
                    x.fragment = x.fragment.or(slot.1);
                }
                None => {
                    uniforms.push(Uniform {
                        name: u.name.clone(),
                        ty: u.ty.clone(),
                        len: u.len,
                        array: u.array,
                        vertex: slot.0,
                        fragment: slot.1,
                        at: size,
                    });
                    size += comps(&u.ty) * u.len as usize;
                }
            }
        }
    }
    if vectors.iter().any(|&v| v > 512) || size > 1 << 14 {
        return Err("too many uniforms\n".into());
    }
    if units.iter().any(|&v| v > 16) {
        return Err("too many samplers\n".into());
    }
    let mut varyings = Vec::new();
    let mut rows = 0;
    for f in fs.varyings.iter().filter(|v| v.used) {
        let Some(v) = vs.varyings.iter().find(|v| v.name == f.name) else {
            return Err(format!(
                "varying '{}' is not declared by the vertex shader\n",
                f.name
            ));
        };
        if v.ty != f.ty || v.len != f.len {
            return Err(format!("varying '{}' has two types\n", f.name));
        }
        let n = f.components() * f.len;
        rows += f.len as usize * comps(&f.ty).div_ceil(4);
        varyings.push((v.reg, f.reg, n));
    }
    if rows > 16 {
        return Err("too many varyings\n".into());
    }
    let mut attributes = Vec::new();
    let mut taken = [false; ATTRIBUTES];
    let slots = |ty: &Type| match ty {
        Type::Mat(n) => *n as usize,
        _ => 1,
    };
    let used: Vec<_> = vs.attributes.iter().filter(|a| a.used).collect();
    // The locations the page chose first, then the lowest free ones.
    for chosen in [true, false] {
        for a in used
            .iter()
            .filter(|a| bound.contains_key(&a.name) == chosen)
        {
            let n = slots(&a.ty);
            let at = bound
                .get(&a.name)
                .map(|&l| l as usize)
                .or_else(|| (0..=ATTRIBUTES - n).find(|&i| taken[i..i + n].iter().all(|t| !t)));
            let Some(at) =
                at.filter(|&i| i + n <= ATTRIBUTES && taken[i..i + n].iter().all(|t| !t))
            else {
                return Err(format!("no location left for attribute '{}'\n", a.name));
            };
            taken[at..at + n].fill(true);
            attributes.push((a.name.clone(), a.ty.clone(), at as u32, a.reg));
        }
    }
    Ok(Linked {
        vertex: vs.clone(),
        fragment: fs.clone(),
        uniforms,
        values: vec![0.0; size],
        attributes,
        varyings,
    })
}

impl Context {
    pub fn new(width: usize, height: usize, attributes: Attributes) -> Context {
        let mut c = Context {
            attributes,
            state: State::default(),
            clear_color: [0.0; 4],
            clear_depth: 1.0,
            clear_stencil: 0,
            screen: Target::default(),
            error: 0,
            last_id: 0,
            buffers: BTreeMap::new(),
            textures: BTreeMap::new(),
            framebuffers: BTreeMap::new(),
            renderbuffers: BTreeMap::new(),
            shaders: BTreeMap::new(),
            programs: BTreeMap::new(),
            arrays: BTreeMap::new(),
            array: VertexArray::default(),
            default_array: VertexArray::default(),
            array_id: 0,
            current: [[0.0, 0.0, 0.0, 1.0]; ATTRIBUTES],
            array_buffer: 0,
            framebuffer: 0,
            renderbuffer: 0,
            program: 0,
            active: 0,
            units: [[0; 2]; UNITS],
            unpack_flip: false,
            unpack_premultiply: false,
            unpack_alignment: 4,
            pack_alignment: 4,
            derivatives: false,
            float_textures: false,
            uint_indices: false,
            minmax: false,
            budget: FRAME_BUDGET,
            dirty: false,
            stale: false,
        };
        c.resize(width, height);
        c.state.viewport = [0, 0, c.screen.width as i32, c.screen.height as i32];
        c.state.scissor = c.state.viewport;
        c
    }

    pub fn size(&self) -> (usize, usize) {
        (self.screen.width, self.screen.height)
    }

    /// A new drawing buffer, as when the canvas changes size.
    pub fn resize(&mut self, width: usize, height: usize) {
        let (w, h) = (width.min(MAX_SIZE), height.min(MAX_SIZE));
        self.screen = Target {
            width: w,
            height: h,
            color: Some(vec![0; w * h * 4]),
            depth: self.attributes.depth.then(|| vec![1.0; w * h]),
            stencil: self.attributes.stencil.then(|| vec![0; w * h]),
            has_alpha: true,
        };
        self.clear_screen();
        self.dirty = true;
        self.stale = false;
    }

    fn clear_screen(&mut self) {
        let alpha = if self.attributes.alpha { 0 } else { 255 };
        if let Some(c) = &mut self.screen.color {
            c.as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(|p| p.copy_from_slice(&[0, 0, 0, alpha]));
        }
        if let Some(d) = &mut self.screen.depth {
            d.fill(1.0);
        }
        if let Some(s) = &mut self.screen.stencil {
            s.fill(0);
        }
    }

    /// The drawing buffer as a picture: top row first, straight alpha.
    pub fn snapshot(&self) -> (usize, usize, Vec<u8>) {
        let (w, h) = (self.screen.width, self.screen.height);
        let Some(color) = &self.screen.color else {
            return (w, h, vec![0; w * h * 4]);
        };
        let mut out = Vec::with_capacity(color.len());
        if w > 0 {
            for row in color.chunks_exact(w * 4).rev() {
                out.extend_from_slice(row);
            }
        }
        for p in out.as_chunks_mut::<4>().0 {
            if !self.attributes.alpha {
                p[3] = 255;
            } else if self.attributes.premultiplied && p[3] > 0 && p[3] < 255 {
                let a = u32::from(p[3]);
                for k in 0..3 {
                    p[k] = (u32::from(p[k]) * 255 / a).min(255) as u8;
                }
            }
        }
        (w, h, out)
    }

    /// The page showed the drawing buffer: a new frame begins.
    pub fn composited(&mut self) {
        self.budget = FRAME_BUDGET;
        self.dirty = false;
        self.stale = !self.attributes.preserve;
    }

    fn touch(&mut self) {
        if self.framebuffer == 0 {
            if self.stale {
                self.stale = false;
                self.clear_screen();
            }
            self.dirty = true;
        }
    }

    pub fn error(&mut self, code: u32) {
        if self.error == 0 {
            self.error = code;
        }
    }

    pub fn get_error(&mut self) -> u32 {
        core::mem::take(&mut self.error)
    }

    fn check(&mut self, ok: bool, code: u32) -> bool {
        if !ok {
            self.error(code);
        }
        ok
    }

    // Objects.

    pub fn create(&mut self, kind: Kind) -> u32 {
        let count = self.buffers.len()
            + self.textures.len()
            + self.framebuffers.len()
            + self.renderbuffers.len()
            + self.shaders.len()
            + self.programs.len()
            + self.arrays.len();
        if count >= 1 << 16 {
            self.error(OUT_OF_MEMORY);
            return 0;
        }
        self.last_id += 1;
        let id = self.last_id;
        match kind {
            Kind::Buffer => {
                self.buffers.insert(id, Buffer::default());
            }
            Kind::Texture => {
                self.textures.insert(id, Texture::default());
            }
            Kind::Framebuffer => {
                self.framebuffers.insert(
                    id,
                    Framebuffer {
                        attached: [Attachment::None; 4],
                    },
                );
            }
            Kind::Renderbuffer => {
                self.renderbuffers.insert(id, Renderbuffer::default());
            }
            Kind::VertexShader | Kind::FragmentShader => {
                self.shaders.insert(
                    id,
                    ShaderObject {
                        fragment: kind == Kind::FragmentShader,
                        source: String::new(),
                        compiled: None,
                        log: String::new(),
                        deleted: false,
                    },
                );
            }
            Kind::Program => {
                self.programs.insert(id, Program::default());
            }
            Kind::VertexArray => {
                self.arrays.insert(id, VertexArray::default());
            }
        }
        id
    }

    pub fn delete(&mut self, kind: Kind, id: u32) {
        let detach = |c: &mut Context, gone: Attachment| {
            if let Some(f) = c.framebuffers.get_mut(&c.framebuffer) {
                for a in &mut f.attached {
                    if *a == gone
                        || matches!((*a, gone), (Attachment::Texture { id: x, .. }, Attachment::Texture { id: y, .. }) if x == y)
                    {
                        *a = Attachment::None;
                    }
                }
            }
        };
        match kind {
            Kind::Buffer => {
                self.buffers.remove(&id);
                if self.array_buffer == id {
                    self.array_buffer = 0;
                }
                if self.array.elements == id {
                    self.array.elements = 0;
                }
                for a in &mut self.array.attributes {
                    if a.buffer == id {
                        a.buffer = 0;
                    }
                }
            }
            Kind::Texture => {
                self.textures.remove(&id);
                for u in self.units.iter_mut().flatten() {
                    if *u == id {
                        *u = 0;
                    }
                }
                detach(self, Attachment::Texture { id, face: 0 });
            }
            Kind::Framebuffer => {
                self.framebuffers.remove(&id);
                if self.framebuffer == id {
                    self.framebuffer = 0;
                }
            }
            Kind::Renderbuffer => {
                self.renderbuffers.remove(&id);
                if self.renderbuffer == id {
                    self.renderbuffer = 0;
                }
                detach(self, Attachment::Renderbuffer(id));
            }
            Kind::VertexShader | Kind::FragmentShader => {
                if let Some(s) = self.shaders.get_mut(&id) {
                    s.deleted = true;
                }
                self.sweep();
            }
            Kind::Program => {
                if let Some(p) = self.programs.get_mut(&id) {
                    p.deleted = true;
                }
                self.sweep();
            }
            Kind::VertexArray => {
                if self.array_id == id {
                    self.bind_vertex_array(0);
                }
                self.arrays.remove(&id);
            }
        }
    }

    /// Drops what was deleted and is no longer in use.
    fn sweep(&mut self) {
        let current = self.program;
        self.programs.retain(|&id, p| !p.deleted || id == current);
        let programs = &self.programs;
        self.shaders
            .retain(|id, s| !s.deleted || programs.values().any(|p| p.shaders.contains(id)));
    }

    pub fn is(&self, kind: Kind, id: u32) -> bool {
        match kind {
            Kind::Buffer => self.buffers.get(&id).is_some_and(|b| b.target != 0),
            Kind::Texture => self.textures.get(&id).is_some_and(|t| t.target != 0),
            Kind::Framebuffer => self.framebuffers.contains_key(&id),
            Kind::Renderbuffer => self.renderbuffers.contains_key(&id),
            Kind::VertexShader | Kind::FragmentShader => {
                self.shaders.get(&id).is_some_and(|s| !s.deleted)
            }
            Kind::Program => self.programs.get(&id).is_some_and(|p| !p.deleted),
            Kind::VertexArray => self.arrays.contains_key(&id),
        }
    }

    fn memory(&self) -> usize {
        let textures = self.textures.values().flat_map(|t| t.faces.iter());
        self.buffers.values().map(|b| b.data.len()).sum::<usize>()
            + textures
                .flatten()
                .flatten()
                .map(|l| l.data.bytes_len())
                .sum::<usize>()
            + self
                .renderbuffers
                .values()
                .map(|r| r.color.len() + r.depth.len() * 4 + r.stencil.len())
                .sum::<usize>()
    }

    fn room(&mut self, bytes: usize) -> bool {
        let ok = bytes <= MAX_MEMORY && self.memory() + bytes <= MAX_MEMORY;
        self.check(ok, OUT_OF_MEMORY)
    }

    // Buffers and attributes.

    pub fn bind_buffer(&mut self, target: u32, id: u32) {
        if !self.check(matches!(target, 0x8892 | 0x8893), INVALID_ENUM) {
            return;
        }
        if id != 0 {
            let Some(b) = self.buffers.get_mut(&id) else {
                return self.error(INVALID_OPERATION);
            };
            // A buffer keeps the first kind it is bound as.
            if b.target != 0 && b.target != target {
                return self.error(INVALID_OPERATION);
            }
            b.target = target;
        }
        if target == 0x8892 {
            self.array_buffer = id;
        } else {
            self.array.elements = id;
        }
    }

    fn bound_buffer(&mut self, target: u32) -> Option<u32> {
        let id = match target {
            0x8892 => self.array_buffer,
            0x8893 => self.array.elements,
            _ => {
                self.error(INVALID_ENUM);
                return None;
            }
        };
        self.check(id != 0, INVALID_OPERATION).then_some(id)
    }

    /// `data`, or `size` zero bytes.
    pub fn buffer_data(&mut self, target: u32, size: usize, data: Option<&[u8]>, usage: u32) {
        let Some(id) = self.bound_buffer(target) else {
            return;
        };
        if !self.check(matches!(usage, 0x88E0 | 0x88E4 | 0x88E8), INVALID_ENUM) {
            return;
        }
        let size = data.map_or(size, <[u8]>::len);
        if let Some(b) = self.buffers.get_mut(&id) {
            b.data = Vec::new();
        }
        if !self.room(size) {
            return;
        }
        if let Some(b) = self.buffers.get_mut(&id) {
            b.data = match data {
                Some(d) => d.to_vec(),
                None => vec![0; size],
            };
        }
    }

    pub fn buffer_sub_data(&mut self, target: u32, offset: usize, data: &[u8]) {
        let Some(id) = self.bound_buffer(target) else {
            return;
        };
        let slot = self
            .buffers
            .get_mut(&id)
            .and_then(|b| b.data.get_mut(offset..offset.checked_add(data.len())?));
        match slot {
            Some(s) => s.copy_from_slice(data),
            None => self.error(INVALID_VALUE),
        }
    }

    /// `BUFFER_SIZE` or `BUFFER_USAGE` (not kept: `STATIC_DRAW`).
    pub fn buffer_parameter(&mut self, target: u32, name: u32) -> Option<f64> {
        let id = self.bound_buffer(target)?;
        match name {
            0x8764 => self.buffers.get(&id).map(|b| b.data.len() as f64),
            0x8765 => Some(35044.0),
            _ => {
                self.error(INVALID_ENUM);
                None
            }
        }
    }

    pub fn vertex_attrib_pointer(
        &mut self,
        index: usize,
        size: usize,
        ty: u32,
        normalized: bool,
        stride: usize,
        offset: usize,
    ) {
        let Some(bytes) = type_size(ty) else {
            return self.error(INVALID_ENUM);
        };
        if !self.check(
            index < ATTRIBUTES && (1..=4).contains(&size) && stride <= 255,
            INVALID_VALUE,
        ) || !self.check(
            offset.is_multiple_of(bytes)
                && stride.is_multiple_of(bytes)
                && (self.array_buffer != 0 || offset == 0),
            INVALID_OPERATION,
        ) {
            return;
        }
        let a = &mut self.array.attributes[index];
        (a.size, a.ty, a.normalized) = (size, ty, normalized);
        (a.stride, a.offset, a.buffer) = (stride, offset, self.array_buffer);
    }

    pub fn enable_attribute(&mut self, index: usize, on: bool) {
        if self.check(index < ATTRIBUTES, INVALID_VALUE) {
            self.array.attributes[index].enabled = on;
        }
    }

    pub fn vertex_attrib(&mut self, index: usize, v: [f32; 4]) {
        if self.check(index < ATTRIBUTES, INVALID_VALUE) {
            self.current[index] = v;
        }
    }

    pub fn attrib_divisor(&mut self, index: usize, divisor: u32) {
        if self.check(index < ATTRIBUTES, INVALID_VALUE) {
            self.array.attributes[index].divisor = divisor;
        }
    }

    /// `getVertexAttrib` numbers: enabled, size, stride, type, normalised,
    /// buffer, offset, divisor, then the current value.
    pub fn attrib_state(&mut self, index: usize) -> Option<Vec<f64>> {
        if !self.check(index < ATTRIBUTES, INVALID_VALUE) {
            return None;
        }
        let a = &self.array.attributes[index];
        let mut out: Vec<f64> = [
            usize::from(a.enabled),
            a.size,
            a.stride,
            a.ty as usize,
            usize::from(a.normalized),
            a.buffer as usize,
            a.offset,
            a.divisor as usize,
        ]
        .iter()
        .map(|&v| v as f64)
        .collect();
        out.extend(self.current[index].map(f64::from));
        Some(out)
    }

    pub fn bind_vertex_array(&mut self, id: u32) {
        if id != 0 && !self.arrays.contains_key(&id) {
            return self.error(INVALID_OPERATION);
        }
        if self.array_id == 0 {
            self.default_array = self.array;
        } else if let Some(a) = self.arrays.get_mut(&self.array_id) {
            *a = self.array;
        }
        self.array = if id == 0 {
            self.default_array
        } else {
            self.arrays.get(&id).copied().unwrap_or_default()
        };
        self.array_id = id;
    }

    // Shaders and programs.

    pub fn shader_source(&mut self, id: u32, source: &str) {
        match self.shaders.get_mut(&id) {
            Some(s) if source.len() <= 1 << 18 => s.source = source.to_string(),
            _ => self.error(INVALID_VALUE),
        }
    }

    pub fn source(&self, id: u32) -> Option<&str> {
        self.shaders.get(&id).map(|s| s.source.as_str())
    }

    pub fn compile(&mut self, id: u32) {
        let derivatives = self.derivatives;
        let Some(s) = self.shaders.get_mut(&id) else {
            return self.error(INVALID_VALUE);
        };
        match crate::compile_shader(&s.source, s.fragment, derivatives) {
            Ok(c) => (s.compiled, s.log) = (Some(Rc::new(c)), String::new()),
            Err(log) => (s.compiled, s.log) = (None, log),
        }
    }

    pub fn shader_log(&self, id: u32) -> Option<&str> {
        self.shaders.get(&id).map(|s| s.log.as_str())
    }

    /// `SHADER_TYPE`, `DELETE_STATUS` or `COMPILE_STATUS`.
    pub fn shader_parameter(&mut self, id: u32, name: u32) -> Option<f64> {
        let s = self.shaders.get(&id)?;
        match name {
            0x8B4F => Some(if s.fragment { 35632.0 } else { 35633.0 }),
            0x8B80 => Some(f64::from(u8::from(s.deleted))),
            0x8B81 => Some(f64::from(u8::from(s.compiled.is_some()))),
            _ => {
                self.error(INVALID_ENUM);
                None
            }
        }
    }

    pub fn attach(&mut self, program: u32, shader: u32, on: bool) {
        let Some(fragment) = self.shaders.get(&shader).map(|s| s.fragment) else {
            return self.error(INVALID_VALUE);
        };
        let shaders = &self.shaders;
        let Some(p) = self.programs.get_mut(&program) else {
            return self.error(INVALID_VALUE);
        };
        let at = p.shaders.iter().position(|&s| s == shader);
        match at {
            Some(i) if !on => {
                p.shaders.remove(i);
                self.sweep();
            }
            None if on
                && !p
                    .shaders
                    .iter()
                    .any(|s| shaders.get(s).is_some_and(|s| s.fragment == fragment)) =>
            {
                p.shaders.push(shader);
            }
            _ => self.error(INVALID_OPERATION),
        }
    }

    pub fn attached(&self, program: u32) -> Vec<u32> {
        self.programs
            .get(&program)
            .map_or_else(Vec::new, |p| p.shaders.clone())
    }

    pub fn bind_attrib_location(&mut self, program: u32, index: u32, name: &str) {
        if !self.check((index as usize) < ATTRIBUTES, INVALID_VALUE)
            || !self.check(!name.starts_with("gl_"), INVALID_OPERATION)
        {
            return;
        }
        match self.programs.get_mut(&program) {
            Some(p) if name.len() <= 256 && p.bound.len() < 64 => {
                p.bound.insert(name.to_string(), index);
            }
            _ => self.error(INVALID_VALUE),
        }
    }

    pub fn link_program(&mut self, id: u32) {
        let Some(p) = self.programs.get(&id) else {
            return self.error(INVALID_VALUE);
        };
        let compiled = |fragment| {
            p.shaders
                .iter()
                .filter_map(|s| self.shaders.get(s))
                .find(|s| s.fragment == fragment)
                .and_then(|s| s.compiled.clone())
        };
        let result = match (compiled(false), compiled(true)) {
            (Some(v), Some(f)) => link(&v, &f, &p.bound),
            _ => Err("a compiled vertex shader and fragment shader are needed\n".into()),
        };
        if let Some(p) = self.programs.get_mut(&id) {
            match result {
                Ok(l) => (p.linked, p.log) = (Some(l), String::new()),
                Err(e) => (p.linked, p.log) = (None, format!("ERROR: {e}")),
            }
        }
    }

    pub fn program_log(&self, id: u32) -> Option<&str> {
        self.programs.get(&id).map(|p| p.log.as_str())
    }

    pub fn validate_program(&mut self, id: u32) {
        if let Some(p) = self.programs.get_mut(&id) {
            p.validated = p.linked.is_some();
        }
    }

    /// `DELETE_STATUS`, `LINK_STATUS`, `VALIDATE_STATUS` and the counts.
    pub fn program_parameter(&mut self, id: u32, name: u32) -> Option<f64> {
        let p = self.programs.get(&id)?;
        let l = p.linked.as_ref();
        Some(match name {
            0x8B80 => f64::from(u8::from(p.deleted)),
            0x8B82 => f64::from(u8::from(l.is_some())),
            0x8B83 => f64::from(u8::from(p.validated)),
            0x8B85 => p.shaders.len() as f64,
            0x8B86 => l.map_or(0, |l| l.uniforms.len()) as f64,
            0x8B89 => l.map_or(0, |l| l.attributes.len()) as f64,
            _ => {
                self.error(INVALID_ENUM);
                return None;
            }
        })
    }

    pub fn use_program(&mut self, id: u32) {
        if id != 0 && !self.programs.get(&id).is_some_and(|p| p.linked.is_some()) {
            return self.error(INVALID_OPERATION);
        }
        self.program = id;
        self.sweep();
    }

    fn linked(&self, program: u32) -> Option<&Linked> {
        self.programs.get(&program)?.linked.as_ref()
    }

    /// Name, type and array size.
    pub fn active_uniform(&mut self, program: u32, index: usize) -> Option<(String, u32, u32)> {
        let u = self.linked(program).and_then(|l| l.uniforms.get(index));
        let found = u.map(|u| {
            let name = if u.array {
                format!("{}[0]", u.name)
            } else {
                u.name.clone()
            };
            (name, u.ty.gl_enum(), u.len)
        });
        self.check(found.is_some(), INVALID_VALUE);
        found
    }

    pub fn active_attribute(&mut self, program: u32, index: usize) -> Option<(String, u32, u32)> {
        let a = self.linked(program).and_then(|l| l.attributes.get(index));
        let found = a.map(|a| (a.0.clone(), a.1.gl_enum(), 1));
        self.check(found.is_some(), INVALID_VALUE);
        found
    }

    pub fn attrib_location(&self, program: u32, name: &str) -> i32 {
        self.linked(program)
            .and_then(|l| l.attributes.iter().find(|a| a.0 == name))
            .map_or(-1, |a| a.2 as i32)
    }

    /// The uniform's index and element, as one number.
    pub fn uniform_location(&self, program: u32, name: &str) -> Option<u32> {
        let l = self.linked(program)?;
        let exact = l.uniforms.iter().position(|u| u.name == name);
        if let Some(i) = exact {
            return Some((i as u32) << 16);
        }
        let (base, element) = name.strip_suffix(']')?.rsplit_once('[')?;
        let element: u32 = element.parse().ok()?;
        let i = l
            .uniforms
            .iter()
            .position(|u| u.array && u.name == base && element < u.len)?;
        Some((i as u32) << 16 | element)
    }

    /// `uniform{1234}{fi}v` and `uniformMatrix{234}fv`: `n` components per
    /// element, `data` as floats.
    pub fn uniform(&mut self, location: u32, n: usize, integers: bool, matrix: bool, data: &[f32]) {
        let program = self.program;
        let Some(l) = self
            .programs
            .get_mut(&program)
            .and_then(|p| p.linked.as_mut())
        else {
            return self.error(INVALID_OPERATION);
        };
        let Some(u) = l.uniforms.get((location >> 16) as usize) else {
            return self.error(INVALID_OPERATION);
        };
        let element = (location & 0xffff) as usize;
        let fits = match u.ty {
            Type::Vec(Base::Float, c) => !matrix && !integers && c as usize == n,
            Type::Vec(Base::Int, c) => !matrix && integers && c as usize == n,
            Type::Vec(Base::Bool, c) => !matrix && c as usize == n,
            Type::Mat(m) => matrix && (m * m) as usize == n,
            Type::Sampler(_) => !matrix && integers && n == 1,
            _ => false,
        };
        let count = data.len() / n.max(1);
        if !fits || element >= u.len as usize || (count > 1 && !u.array) {
            return self.error(INVALID_OPERATION);
        }
        if count == 0 || !data.len().is_multiple_of(n) {
            return self.error(INVALID_VALUE);
        }
        if matches!(u.ty, Type::Sampler(_))
            && data.iter().any(|&v| !(0.0..UNITS as f32).contains(&v))
        {
            return self.error(INVALID_VALUE);
        }
        let boolean = matches!(u.ty, Type::Vec(Base::Bool, _));
        let start = u.at + element * n;
        let end = u.at + u.len as usize * n;
        for (slot, &v) in l.values[start..end].iter_mut().zip(data) {
            *slot = if boolean {
                f32::from(u8::from(v != 0.0))
            } else {
                v
            };
        }
    }

    /// The value and type of a uniform.
    pub fn get_uniform(&self, program: u32, location: u32) -> Option<(u32, Vec<f32>)> {
        let l = self.linked(program)?;
        let u = l.uniforms.get((location >> 16) as usize)?;
        let n = comps(&u.ty);
        let at = u.at + (location & 0xffff) as usize * n;
        Some((u.ty.gl_enum(), l.values.get(at..at + n)?.to_vec()))
    }

    // Textures.

    pub fn active_texture(&mut self, unit: u32) {
        let i = unit.wrapping_sub(0x84C0) as usize;
        if self.check(i < UNITS, INVALID_ENUM) {
            self.active = i;
        }
    }

    pub fn bind_texture(&mut self, target: u32, id: u32) {
        let kind = usize::from(target == 0x8513);
        if !self.check(matches!(target, 0x0DE1 | 0x8513), INVALID_ENUM) {
            return;
        }
        if id != 0 {
            let Some(t) = self.textures.get_mut(&id) else {
                return self.error(INVALID_OPERATION);
            };
            if t.target != 0 && t.target != target {
                return self.error(INVALID_OPERATION);
            }
            t.target = target;
        }
        self.units[self.active][kind] = id;
    }

    /// The texture and face an image target names.
    fn image_target(&mut self, target: u32) -> Option<(u32, usize)> {
        let (kind, face) = match target {
            0x0DE1 => (0, 0),
            0x8515..=0x851A => (1, (target - 0x8515) as usize),
            _ => {
                self.error(INVALID_ENUM);
                return None;
            }
        };
        let id = self.units[self.active][kind];
        self.check(id != 0, INVALID_OPERATION).then_some((id, face))
    }

    fn check_size(&mut self, level: u32, width: usize, height: usize, cube: bool) -> bool {
        let ok = level <= 12
            && width <= MAX_SIZE >> level
            && height <= MAX_SIZE >> level
            && (!cube || width == height)
            && (level == 0 || (width == 0 || width.is_power_of_two()))
            && (level == 0 || (height == 0 || height.is_power_of_two()));
        self.check(ok, INVALID_VALUE)
    }

    /// `texImage2D` from bytes. `None` leaves the level zeroed.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image(
        &mut self,
        target: u32,
        level: u32,
        internal: u32,
        width: usize,
        height: usize,
        format: u32,
        ty: u32,
        data: Option<&[u8]>,
    ) {
        let Some((id, face)) = self.image_target(target) else {
            return;
        };
        let Some(size) =
            tex::pixel_size(format, ty).filter(|_| ty != tex::FLOAT || self.float_textures)
        else {
            return self.error(INVALID_ENUM);
        };
        if !self.check(internal == format, INVALID_OPERATION)
            || !self.check_size(level, width, height, target != 0x0DE1)
        {
            return;
        }
        if let Some(t) = self.textures.get_mut(&id)
            && let Some(Some(l)) = t.faces[face].get_mut(level as usize)
        {
            l.data = Texels::Bytes(Vec::new());
        }
        let texels = width * height;
        if !self.room(texels * if ty == tex::FLOAT { 16 } else { 4 }) {
            return;
        }
        let mut store = if ty == tex::FLOAT {
            Texels::Floats(vec![0.0; texels * 4])
        } else {
            Texels::Bytes(vec![0; texels * 4])
        };
        if let Some(data) = data
            && !self.fill(
                &mut store,
                data,
                (width, size, format, ty),
                [0, 0, width, height],
            )
        {
            return;
        }
        let Some(t) = self.textures.get_mut(&id) else {
            return;
        };
        let chain = &mut t.faces[face];
        if chain.len() <= level as usize {
            chain.resize_with(level as usize + 1, || None);
        }
        chain[level as usize] = Some(Level {
            width,
            height,
            format,
            ty,
            data: store,
        });
    }

    /// Unpacks a rectangle of page pixels into a level `stride` wide.
    fn fill(
        &mut self,
        store: &mut Texels,
        data: &[u8],
        (stride, size, format, ty): (usize, usize, u32, u32),
        [x, y, w, h]: [usize; 4],
    ) -> bool {
        if w == 0 || h == 0 {
            return true;
        }
        let row = (w * size).next_multiple_of(self.unpack_alignment);
        if !self.check(data.len() >= row * (h - 1) + w * size, INVALID_OPERATION) {
            return false;
        }
        for j in 0..h {
            let from = if self.unpack_flip { h - 1 - j } else { j };
            let line = &data[from * row..from * row + w * size];
            for (i, p) in line.chunks_exact(size).enumerate() {
                let mut c = tex::unpack(p, format, ty);
                if self.unpack_premultiply {
                    for k in 0..3 {
                        c[k] *= c[3];
                    }
                    if format == tex::ALPHA {
                        c = [0.0, 0.0, 0.0, c[3]];
                    }
                }
                store.set((y + j) * stride + x + i, c);
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image(
        &mut self,
        target: u32,
        level: u32,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        format: u32,
        ty: u32,
        data: &[u8],
    ) {
        let Some((id, face)) = self.image_target(target) else {
            return;
        };
        let Some(size) = tex::pixel_size(format, ty) else {
            return self.error(INVALID_ENUM);
        };
        let taken = self
            .textures
            .get_mut(&id)
            .and_then(|t| t.faces[face].get_mut(level as usize))
            .and_then(Option::take);
        let Some(mut l) = taken else {
            return self.error(INVALID_OPERATION);
        };
        if self.check(l.format == format && l.ty == ty, INVALID_OPERATION)
            && self.check(
                x.saturating_add(width) <= l.width && y.saturating_add(height) <= l.height,
                INVALID_VALUE,
            )
        {
            let stride = l.width;
            self.fill(
                &mut l.data,
                data,
                (stride, size, format, ty),
                [x, y, width, height],
            );
        }
        if let Some(t) = self.textures.get_mut(&id) {
            t.faces[face][level as usize] = Some(l);
        }
    }

    pub fn tex_parameter(&mut self, target: u32, name: u32, value: u32) {
        let kind = usize::from(target == 0x8513);
        if !self.check(matches!(target, 0x0DE1 | 0x8513), INVALID_ENUM) {
            return;
        }
        let id = self.units[self.active][kind];
        let Some(t) = self.textures.get_mut(&id) else {
            return self.error(INVALID_OPERATION);
        };
        let wraps = matches!(
            value,
            tex::REPEAT | tex::CLAMP_TO_EDGE | tex::MIRRORED_REPEAT
        );
        let filter = matches!(value, tex::NEAREST | tex::LINEAR);
        match name {
            0x2800 if filter => t.mag = value,
            0x2801 if filter || (0x2700..=0x2703).contains(&value) => t.min = value,
            0x2802 if wraps => t.wrap_s = value,
            0x2803 if wraps => t.wrap_t = value,
            _ => self.error(INVALID_ENUM),
        }
    }

    pub fn get_tex_parameter(&mut self, target: u32, name: u32) -> Option<u32> {
        let id = self.units[self.active][usize::from(target == 0x8513)];
        let t = self.textures.get(&id)?;
        match name {
            0x2800 => Some(t.mag),
            0x2801 => Some(t.min),
            0x2802 => Some(t.wrap_s),
            0x2803 => Some(t.wrap_t),
            _ => {
                self.error(INVALID_ENUM);
                None
            }
        }
    }

    pub fn generate_mipmap(&mut self, target: u32) {
        let kind = usize::from(target == 0x8513);
        if !self.check(matches!(target, 0x0DE1 | 0x8513), INVALID_ENUM) {
            return;
        }
        let id = self.units[self.active][kind];
        let Some(t) = self.textures.get(&id) else {
            return self.error(INVALID_OPERATION);
        };
        let faces = t.face_count();
        let Some(base) = t.level(0, 0) else {
            return self.error(INVALID_OPERATION);
        };
        let (w, h) = (base.width, base.height);
        let float = base_is_float(t);
        if !self.check(
            w.is_power_of_two() && h.is_power_of_two(),
            INVALID_OPERATION,
        ) || !self.room(w * h * faces * if float { 8 } else { 2 })
        {
            return;
        }
        let Some(t) = self.textures.get_mut(&id) else {
            return;
        };
        for face in 0..faces {
            t.faces[face].truncate(1);
            while let Some(Some(last)) = t.faces[face].last()
                && (last.width > 1 || last.height > 1)
            {
                let (w, h) = ((last.width / 2).max(1), (last.height / 2).max(1));
                let mut data = match last.data {
                    Texels::Bytes(_) => Texels::Bytes(vec![0; w * h * 4]),
                    Texels::Floats(_) => Texels::Floats(vec![0.0; w * h * 4]),
                };
                for y in 0..h {
                    for x in 0..w {
                        let (x1, y1) = (
                            (2 * x + 1).min(last.width - 1),
                            (2 * y + 1).min(last.height - 1),
                        );
                        let four = [(2 * x, 2 * y), (x1, 2 * y), (2 * x, y1), (x1, y1)]
                            .map(|(x, y)| last.data.get(y * last.width + x));
                        data.set(
                            y * w + x,
                            core::array::from_fn(|k| four.iter().map(|c| c[k]).sum::<f32>() * 0.25),
                        );
                    }
                }
                let next = Level {
                    width: w,
                    height: h,
                    format: last.format,
                    ty: last.ty,
                    data,
                };
                t.faces[face].push(Some(next));
            }
        }
    }

    /// `copyTexImage2D` (with `internal`) and `copyTexSubImage2D` (without).
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_image(
        &mut self,
        target: u32,
        level: u32,
        internal: Option<u32>,
        [dx, dy]: [usize; 2],
        x: i32,
        y: i32,
        width: usize,
        height: usize,
    ) {
        if !self.check(width <= MAX_SIZE && height <= MAX_SIZE, INVALID_VALUE) {
            return;
        }
        let Some((id, face)) = self.image_target(target) else {
            return;
        };
        let format = match internal {
            Some(f) => f,
            None => match self
                .textures
                .get(&id)
                .and_then(|t| t.level(face, level as usize))
            {
                Some(l) => l.format,
                None => return self.error(INVALID_OPERATION),
            },
        };
        let mut pixels = vec![0; width * height * 4];
        if !self.read(x, y, width, height, &mut pixels, 4) {
            return;
        }
        let data = tex::pack(&pixels, format, tex::UNSIGNED_BYTE);
        // Framebuffer rows are already in texture order.
        let saved = (
            self.unpack_flip,
            self.unpack_premultiply,
            self.unpack_alignment,
        );
        (
            self.unpack_flip,
            self.unpack_premultiply,
            self.unpack_alignment,
        ) = (false, false, 1);
        match internal {
            Some(f) => self.tex_image(
                target,
                level,
                f,
                width,
                height,
                f,
                tex::UNSIGNED_BYTE,
                Some(&data),
            ),
            None => self.tex_sub_image(
                target,
                level,
                dx,
                dy,
                width,
                height,
                format,
                tex::UNSIGNED_BYTE,
                &data,
            ),
        }
        (
            self.unpack_flip,
            self.unpack_premultiply,
            self.unpack_alignment,
        ) = saved;
    }

    // Framebuffers.

    pub fn bind_framebuffer(&mut self, target: u32, id: u32) {
        if !self.check(target == 0x8D40, INVALID_ENUM)
            || !self.check(
                id == 0 || self.framebuffers.contains_key(&id),
                INVALID_OPERATION,
            )
        {
            return;
        }
        self.framebuffer = id;
    }

    pub fn bind_renderbuffer(&mut self, target: u32, id: u32) {
        if !self.check(target == 0x8D41, INVALID_ENUM)
            || !self.check(
                id == 0 || self.renderbuffers.contains_key(&id),
                INVALID_OPERATION,
            )
        {
            return;
        }
        self.renderbuffer = id;
    }

    pub fn renderbuffer_storage(&mut self, target: u32, format: u32, width: usize, height: usize) {
        let color = matches!(format, 0x8056 | 0x8057 | 0x8D62);
        let depth = matches!(format, 0x81A5 | 0x84F9);
        let stencil = matches!(format, 0x8D48 | 0x84F9);
        if !self.check(
            target == 0x8D41 && (color || depth || stencil),
            INVALID_ENUM,
        ) || !self.check(width <= MAX_SIZE && height <= MAX_SIZE, INVALID_VALUE)
        {
            return;
        }
        let id = self.renderbuffer;
        if !self.check(id != 0, INVALID_OPERATION) {
            return;
        }
        self.renderbuffers.insert(id, Renderbuffer::default());
        let n = width * height;
        if !self.room(n * 5) {
            return;
        }
        let r = Renderbuffer {
            format,
            width,
            height,
            color: vec![0; if color { n * 4 } else { 0 }],
            depth: vec![1.0; if depth { n } else { 0 }],
            stencil: vec![0; if stencil { n } else { 0 }],
        };
        self.renderbuffers.insert(id, r);
    }

    /// Width, height or internal format of the bound renderbuffer.
    pub fn renderbuffer_parameter(&mut self, name: u32) -> Option<f64> {
        let r = self.renderbuffers.get(&self.renderbuffer)?;
        let has = |bits: f64, on: bool| if on { bits } else { 0.0 };
        Some(match name {
            0x8D42 => r.width as f64,
            0x8D43 => r.height as f64,
            0x8D44 => f64::from(r.format),
            0x8D50..=0x8D53 => has(8.0, !r.color.is_empty()),
            0x8D54 => has(16.0, !r.depth.is_empty()),
            0x8D55 => has(8.0, !r.stencil.is_empty()),
            _ => {
                self.error(INVALID_ENUM);
                return None;
            }
        })
    }

    fn attach_to_framebuffer(&mut self, point: u32, what: Attachment) {
        let Some(slot) = attachment_slot(point) else {
            return self.error(INVALID_ENUM);
        };
        match self.framebuffers.get_mut(&self.framebuffer) {
            Some(f) => f.attached[slot] = what,
            None => self.error(INVALID_OPERATION),
        }
    }

    pub fn framebuffer_texture(&mut self, point: u32, target: u32, id: u32, level: u32) {
        if !self.check(level == 0, INVALID_VALUE) {
            return;
        }
        let what = match target {
            _ if id == 0 => Attachment::None,
            0x0DE1 => Attachment::Texture { id, face: 0 },
            0x8515..=0x851A => Attachment::Texture {
                id,
                face: (target - 0x8515) as usize,
            },
            _ => return self.error(INVALID_ENUM),
        };
        if id == 0 || self.check(self.textures.contains_key(&id), INVALID_OPERATION) {
            self.attach_to_framebuffer(point, what);
        }
    }

    pub fn framebuffer_renderbuffer(&mut self, point: u32, id: u32) {
        let what = if id == 0 {
            Attachment::None
        } else if self.renderbuffers.contains_key(&id) {
            Attachment::Renderbuffer(id)
        } else {
            return self.error(INVALID_OPERATION);
        };
        self.attach_to_framebuffer(point, what);
    }

    /// The object type and name attached to a point of the bound framebuffer.
    pub fn attachment(&mut self, point: u32) -> Option<(u32, u32)> {
        let slot = attachment_slot(point)?;
        let f = self.framebuffers.get(&self.framebuffer)?;
        Some(match f.attached[slot] {
            Attachment::None => (0, 0),
            Attachment::Texture { id, .. } => (0x1702, id),
            Attachment::Renderbuffer(id) => (0x8D41, id),
        })
    }

    pub fn framebuffer_status(&self) -> u32 {
        let Some(f) = self.framebuffers.get(&self.framebuffer) else {
            return 0x8CD5;
        };
        let mut size = None;
        for (slot, &a) in f.attached.iter().enumerate() {
            let found = match a {
                Attachment::None => continue,
                Attachment::Texture { id, face } => {
                    let l = self.textures.get(&id).and_then(|t| t.level(face, 0));
                    l.filter(|l| {
                        slot == 0 && matches!(l.format, tex::RGB | tex::RGBA) && l.ty != tex::FLOAT
                    })
                    .map(|l| (l.width, l.height))
                }
                Attachment::Renderbuffer(id) => self
                    .renderbuffers
                    .get(&id)
                    .filter(|r| match slot {
                        0 => !r.color.is_empty(),
                        1 => r.format == 0x81A5,
                        2 => r.format == 0x8D48,
                        _ => r.format == 0x84F9,
                    })
                    .map(|r| (r.width, r.height)),
            };
            match found {
                Some((w, h)) if w > 0 && h > 0 => {
                    if size.is_some_and(|s| s != (w, h)) {
                        return 0x8CD9;
                    }
                    size = Some((w, h));
                }
                _ => return 0x8CD6,
            }
        }
        let depths = f.attached[1..].iter().filter(|a| **a != Attachment::None);
        if depths.count() > 1 {
            0x8CDD
        } else if size.is_none() {
            0x8CD7
        } else {
            0x8CD5
        }
    }

    /// Takes the pixels being drawn on out of their objects.
    fn take_target(&mut self) -> Option<Target> {
        if self.framebuffer == 0 {
            return Some(core::mem::take(&mut self.screen));
        }
        if self.framebuffer_status() != 0x8CD5 {
            self.error(INVALID_FRAMEBUFFER_OPERATION);
            return None;
        }
        let attached = self.framebuffers.get(&self.framebuffer)?.attached;
        let mut t = Target::default();
        match attached[0] {
            Attachment::Texture { id, face } => {
                let l = self.textures.get_mut(&id)?.faces[face]
                    .get_mut(0)?
                    .as_mut()?;
                (t.width, t.height, t.has_alpha) = (l.width, l.height, l.format == tex::RGBA);
                if let Texels::Bytes(b) = &mut l.data {
                    t.color = Some(core::mem::take(b));
                }
            }
            Attachment::Renderbuffer(id) => {
                let r = self.renderbuffers.get_mut(&id)?;
                (t.width, t.height, t.has_alpha) = (r.width, r.height, r.format != 0x8D62);
                t.color = Some(core::mem::take(&mut r.color));
            }
            Attachment::None => {}
        }
        for a in &attached[1..] {
            if let Attachment::Renderbuffer(id) = a
                && let Some(r) = self.renderbuffers.get_mut(id)
            {
                (t.width, t.height) = (r.width, r.height);
                t.depth = (!r.depth.is_empty()).then(|| core::mem::take(&mut r.depth));
                t.stencil = (!r.stencil.is_empty()).then(|| core::mem::take(&mut r.stencil));
            }
        }
        Some(t)
    }

    fn put_target(&mut self, t: Target) {
        if self.framebuffer == 0 {
            self.screen = t;
            return;
        }
        let Some(attached) = self.framebuffers.get(&self.framebuffer).map(|f| f.attached) else {
            return;
        };
        if let Some(color) = t.color {
            match attached[0] {
                Attachment::Texture { id, face } => {
                    if let Some(t) = self.textures.get_mut(&id)
                        && let Some(Some(l)) = t.faces[face].get_mut(0)
                    {
                        l.data = Texels::Bytes(color);
                    }
                }
                Attachment::Renderbuffer(id) => {
                    if let Some(r) = self.renderbuffers.get_mut(&id) {
                        r.color = color;
                    }
                }
                Attachment::None => {}
            }
        }
        let (mut depth, mut stencil) = (t.depth, t.stencil);
        for a in &attached[1..] {
            if let Attachment::Renderbuffer(id) = a
                && let Some(r) = self.renderbuffers.get_mut(id)
            {
                if let Some(d) = depth.take() {
                    r.depth = d;
                }
                if let Some(s) = stencil.take() {
                    r.stencil = s;
                }
            }
        }
    }

    // Clearing and reading.

    pub fn clear_values(
        &mut self,
        color: Option<[f32; 4]>,
        depth: Option<f32>,
        stencil: Option<i32>,
    ) {
        if let Some(c) = color {
            self.clear_color = c.map(|v| v.clamp(0.0, 1.0));
        }
        if let Some(d) = depth {
            self.clear_depth = d.clamp(0.0, 1.0);
        }
        if let Some(s) = stencil {
            self.clear_stencil = s;
        }
    }

    pub fn clear(&mut self, mask: u32) {
        if !self.check(mask & !0x4500 == 0, INVALID_VALUE) {
            return;
        }
        self.touch();
        let Some(mut t) = self.take_target() else {
            return;
        };
        let [x0, y0, x1, y1] = t.bounds(&self.state);
        let width = t.width;
        let rows = |f: &mut dyn FnMut(usize, usize)| {
            for y in y0..y1.max(y0) {
                if x1 > x0 {
                    f(y as usize * width + x0 as usize, (x1 - x0) as usize);
                }
            }
        };
        let s = &self.state;
        if mask & 0x4000 != 0
            && let Some(color) = &mut t.color
        {
            let value = self.clear_color.map(tex::byte);
            let writes = [
                s.color_mask[0],
                s.color_mask[1],
                s.color_mask[2],
                s.color_mask[3] && t.has_alpha,
            ];
            rows(&mut |at, n| {
                for p in color[at * 4..(at + n) * 4].as_chunks_mut::<4>().0 {
                    for k in 0..4 {
                        if writes[k] {
                            p[k] = value[k];
                        }
                    }
                }
            });
        }
        if mask & 0x0100 != 0
            && s.depth_mask
            && let Some(depth) = &mut t.depth
        {
            rows(&mut |at, n| depth[at..at + n].fill(self.clear_depth));
        }
        if mask & 0x0400 != 0
            && let Some(stencil) = &mut t.stencil
        {
            let w = s.stencil[0].write_mask as u8;
            let v = self.clear_stencil as u8 & w;
            rows(&mut |at, n| {
                stencil[at..at + n]
                    .iter_mut()
                    .for_each(|p| *p = (*p & !w) | v);
            });
        }
        self.put_target(t);
    }

    /// RGBA bytes of a rectangle; what lies outside is left alone.
    fn read(&mut self, x: i32, y: i32, w: usize, h: usize, out: &mut [u8], align: usize) -> bool {
        // A preserved-or-not buffer is still readable until it is drawn on.
        let Some(t) = self.take_target() else {
            return false;
        };
        let row = (w * 4).next_multiple_of(align);
        let fits = w == 0 || h == 0 || out.len() >= row * (h - 1) + w * 4;
        if fits && let Some(color) = &t.color {
            for j in 0..h {
                let sy = i64::from(y) + j as i64;
                if sy < 0 || sy >= t.height as i64 {
                    continue;
                }
                for i in 0..w {
                    let sx = i64::from(x) + i as i64;
                    if sx < 0 || sx >= t.width as i64 {
                        continue;
                    }
                    let at = (sy as usize * t.width + sx as usize) * 4;
                    if let Some(p) = color.get(at..at + 4) {
                        out[j * row + i * 4..j * row + i * 4 + 4].copy_from_slice(p);
                        if self.framebuffer == 0 && !self.attributes.alpha {
                            out[j * row + i * 4 + 3] = 255;
                        }
                    }
                }
            }
        }
        self.put_target(t);
        self.check(fits, INVALID_OPERATION)
    }

    /// `readPixels` of `RGBA`, `UNSIGNED_BYTE`.
    pub fn read_pixels(&mut self, x: i32, y: i32, w: usize, h: usize, out: &mut [u8]) {
        if self.check(w <= 1 << 14 && h <= 1 << 14, INVALID_VALUE) {
            let align = self.pack_alignment;
            self.read(x, y, w, h, out, align);
        }
    }

    // Fixed-function state.

    pub fn enable(&mut self, cap: u32, on: bool) {
        match cap {
            0x0B44 => self.state.cull = on,
            0x0B71 => self.state.depth_test = on,
            0x0B90 => self.state.stencil_test = on,
            0x0BE2 => self.state.blend = on,
            0x0C11 => self.state.scissor_test = on,
            0x8037 => self.state.offset_fill = on,
            // Dithering and multisampling change nothing here.
            0x0BD0 | 0x809E | 0x80A0 => {}
            _ => self.error(INVALID_ENUM),
        }
    }

    pub fn is_enabled(&mut self, cap: u32) -> bool {
        match cap {
            0x0B44 => self.state.cull,
            0x0B71 => self.state.depth_test,
            0x0B90 => self.state.stencil_test,
            0x0BE2 => self.state.blend,
            0x0C11 => self.state.scissor_test,
            0x8037 => self.state.offset_fill,
            0x0BD0 => true,
            0x809E | 0x80A0 => false,
            _ => {
                self.error(INVALID_ENUM);
                false
            }
        }
    }

    pub fn viewport(&mut self, rect: [i32; 4], scissor: bool) {
        if self.check(rect[2] >= 0 && rect[3] >= 0, INVALID_VALUE) {
            let big = MAX_SIZE as i32;
            let r = [
                rect[0].clamp(-big, big),
                rect[1].clamp(-big, big),
                rect[2].min(big),
                rect[3].min(big),
            ];
            if scissor {
                self.state.scissor = r;
            } else {
                self.state.viewport = r;
            }
        }
    }

    pub fn depth_func(&mut self, f: u32) {
        if self.check(valid_compare(f), INVALID_ENUM) {
            self.state.depth_func = f;
        }
    }

    fn faces(&mut self, face: u32, f: impl Fn(&mut crate::raster::Stencil)) {
        if !self.check(valid_face(face), INVALID_ENUM) {
            return;
        }
        if face != 0x0405 {
            f(&mut self.state.stencil[0]);
        }
        if face != 0x0404 {
            f(&mut self.state.stencil[1]);
        }
    }

    pub fn stencil_func(&mut self, face: u32, func: u32, reference: i32, mask: u32) {
        if self.check(valid_compare(func), INVALID_ENUM) {
            self.faces(face, |s| {
                (s.func, s.reference, s.value_mask) = (func, reference, mask);
            });
        }
    }

    pub fn stencil_op(&mut self, face: u32, fail: u32, depth_fail: u32, pass: u32) {
        let ok = [fail, depth_fail, pass].into_iter().all(valid_stencil_op);
        if self.check(ok, INVALID_ENUM) {
            self.faces(face, |s| {
                (s.fail, s.depth_fail, s.pass) = (fail, depth_fail, pass);
            });
        }
    }

    pub fn stencil_mask(&mut self, face: u32, mask: u32) {
        self.faces(face, |s| s.write_mask = mask);
    }

    pub fn blend_equation(&mut self, rgb: u32, alpha: u32) {
        let minmax = self.minmax;
        let ok =
            |e| matches!(e, 0x8006 | 0x800A | 0x800B) || (minmax && matches!(e, 0x8007 | 0x8008));
        if self.check(ok(rgb) && ok(alpha), INVALID_ENUM) {
            self.state.equation = [rgb, alpha];
        }
    }

    pub fn blend_func(&mut self, factors: [u32; 4]) {
        let ok = |f| matches!(f, 0 | 1 | 0x0300..=0x0308 | 0x8001..=0x8004);
        if self.check(factors.into_iter().all(ok), INVALID_ENUM) {
            self.state.factors = factors;
        }
    }

    /// The state `getParameter` reports as numbers.
    pub fn parameter(&self, name: u32) -> Option<Vec<f64>> {
        let s = &self.state;
        let n = |v: u32| vec![f64::from(v)];
        let i = |v: i32| vec![f64::from(v)];
        let b = |v: bool| vec![f64::from(u8::from(v))];
        let list = |v: &[f32]| v.iter().map(|&v| f64::from(v)).collect::<Vec<_>>();
        let bound = |v: u32| vec![f64::from(v)];
        let stencil = |back: bool| &s.stencil[usize::from(back)];
        Some(match name {
            0x0BA2 => s.viewport.map(f64::from).to_vec(),
            0x0C10 => s.scissor.map(f64::from).to_vec(),
            0x0C22 => list(&self.clear_color),
            0x0C23 => s.color_mask.map(|v| f64::from(u8::from(v))).to_vec(),
            0x0B73 => list(&[self.clear_depth]),
            0x0B91 => i(self.clear_stencil),
            0x0B72 => b(s.depth_mask),
            0x0B74 => n(s.depth_func),
            0x0B70 => list(&s.depth_range),
            0x8005 => list(&s.blend_color),
            0x8009 => n(s.equation[0]),
            0x883D => n(s.equation[1]),
            0x80C9 => n(s.factors[0]),
            0x80C8 => n(s.factors[1]),
            0x80CB => n(s.factors[2]),
            0x80CA => n(s.factors[3]),
            0x0B45 => n(s.cull_face),
            0x0B46 => n(s.front_face),
            0x8038 => list(&s.offset[..1]),
            0x2A00 => list(&s.offset[1..]),
            0x0B21 => list(&[s.line_width]),
            0x0B92 => n(stencil(false).func),
            0x0B97 => i(stencil(false).reference),
            0x0B93 => n(stencil(false).value_mask),
            0x0B98 => n(stencil(false).write_mask),
            0x0B94 => n(stencil(false).fail),
            0x0B95 => n(stencil(false).depth_fail),
            0x0B96 => n(stencil(false).pass),
            0x8800 => n(stencil(true).func),
            0x8CA3 => i(stencil(true).reference),
            0x8CA4 => n(stencil(true).value_mask),
            0x8CA5 => n(stencil(true).write_mask),
            0x8801 => n(stencil(true).fail),
            0x8802 => n(stencil(true).depth_fail),
            0x8803 => n(stencil(true).pass),
            0x84E0 => n(0x84C0 + self.active as u32),
            0x0CF5 => vec![self.unpack_alignment as f64],
            0x0D05 => vec![self.pack_alignment as f64],
            0x9240 => b(self.unpack_flip),
            0x9241 => b(self.unpack_premultiply),
            0x8894 => bound(self.array_buffer),
            0x8895 => bound(self.array.elements),
            0x8CA6 => bound(self.framebuffer),
            0x8CA7 => bound(self.renderbuffer),
            0x8B8D => bound(self.program),
            0x8069 => bound(self.units[self.active][0]),
            0x8514 => bound(self.units[self.active][1]),
            0x85B5 => bound(self.array_id),
            _ => return None,
        })
    }

    // Drawing.

    pub fn draw_arrays(&mut self, mode: u32, first: i64, count: i64, instances: i64) {
        if !self.check(first >= 0 && count >= 0 && instances >= 0, INVALID_VALUE) {
            return;
        }
        let total = (count as u64).saturating_mul(instances as u64);
        if !self.check(
            total <= MAX_VERTICES as u64 && first.saturating_add(count) <= i64::from(u32::MAX),
            OUT_OF_MEMORY,
        ) {
            return;
        }
        let ids: Vec<u32> = (first as u32..(first + count) as u32).collect();
        self.draw(mode, &ids, instances as usize);
    }

    pub fn draw_elements(&mut self, mode: u32, count: i64, ty: u32, offset: i64, instances: i64) {
        let size = match ty {
            0x1401 => 1,
            0x1403 => 2,
            0x1405 if self.uint_indices => 4,
            _ => return self.error(INVALID_ENUM),
        };
        if !self.check(count >= 0 && offset >= 0 && instances >= 0, INVALID_VALUE)
            || !self.check(offset % size as i64 == 0, INVALID_OPERATION)
        {
            return;
        }
        let total = (count as u64).saturating_mul(instances as u64);
        if !self.check(total <= MAX_VERTICES as u64, OUT_OF_MEMORY) {
            return;
        }
        let range = (offset as usize)..(offset as usize).saturating_add(count as usize * size);
        let Some(raw) = self
            .buffers
            .get(&self.array.elements)
            .and_then(|b| b.data.get(range))
        else {
            return self.error(INVALID_OPERATION);
        };
        let ids: Vec<u32> = raw
            .chunks_exact(size)
            .map(|c| c.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b)))
            .collect();
        self.draw(mode, &ids, instances as usize);
    }

    fn draw(&mut self, mode: u32, ids: &[u32], instances: usize) {
        if !self.check(mode <= 6, INVALID_ENUM) {
            return;
        }
        let program = self.program;
        if self.framebuffer_status() != 0x8CD5 {
            return self.error(INVALID_FRAMEBUFFER_OPERATION);
        }
        let Some(linked) = self.linked(program) else {
            return self.error(INVALID_OPERATION);
        };
        let (Some(&low), Some(&high)) = (ids.iter().min(), ids.iter().max()) else {
            return;
        };
        if instances == 0 {
            return;
        }
        // Every enabled array must be long enough for what will be fetched.
        for &(_, ref ty, location, _) in &linked.attributes {
            let columns = if let Type::Mat(n) = ty { *n } else { 1 };
            for a in &self.array.attributes[location as usize..(location + columns) as usize] {
                if !a.enabled {
                    continue;
                }
                let element = a.size * type_size(a.ty).unwrap_or(4);
                let stride = if a.stride == 0 { element } else { a.stride };
                let last = match a.divisor {
                    0 => high as usize,
                    d => (instances - 1) / d as usize,
                };
                let need = last
                    .checked_mul(stride)
                    .and_then(|n| n.checked_add(a.offset + element));
                let have = self.buffers.get(&a.buffer).map_or(0, |b| b.data.len());
                if need.is_none_or(|n| n > have) {
                    return self.error(INVALID_OPERATION);
                }
            }
        }
        // Sampling what is being drawn on is an error.
        let attached = self
            .framebuffers
            .get(&self.framebuffer)
            .map(|f| f.attached[0]);
        if let Some(Attachment::Texture { id, .. }) = attached {
            let feeds = linked.uniforms.iter().any(|u| {
                let Type::Sampler(cube) = u.ty else {
                    return false;
                };
                (0..u.len as usize).any(|i| {
                    let unit = linked.values[u.at + i] as usize;
                    self.units
                        .get(unit)
                        .is_some_and(|x| x[usize::from(cube)] == id)
                })
            });
            if feeds {
                return self.error(INVALID_OPERATION);
            }
        }
        // Shared vertices are shaded once.
        let span = (high - low) as usize + 1;
        let shared = span <= ids.len().saturating_mul(2) + 64;
        let vertices = if shared { span } else { ids.len() };
        let stride = HEADER + linked.varyings.iter().map(|v| v.2 as usize).sum::<usize>();
        if vertices.saturating_mul(stride) > 1 << 23 {
            return self.error(OUT_OF_MEMORY);
        }
        self.touch();
        let Some(mut target) = self.take_target() else {
            return;
        };
        let mut budget = self.budget;
        if let Some(linked) = self.linked(program) {
            let unit = |i: usize, kind: usize| tex::usable(self.textures.get(&self.units[i][kind]));
            let textures = Units {
                flat: core::array::from_fn(|i| unit(i, 0)),
                cube: core::array::from_fn(|i| unit(i, 1)),
            };
            let fs = &linked.fragment;
            let fragments = Fragments {
                code: &fs.code,
                regs: registers(fs, linked, true),
                stack: Stack::default(),
                textures: &textures,
                output: fs.output as usize,
                frag_coord: fs.frag_coord as usize,
                front_facing: fs.front_facing as usize,
                point_coord: fs.point_coord as usize,
                inputs: linked
                    .varyings
                    .iter()
                    .flat_map(|&(_, f, n)| (f..f + n).map(|r| r as usize))
                    .collect(),
                discards: fs.discards,
            };
            let mut raster = Raster::new(&self.state, &mut target, fragments, &mut budget);
            let vs = &linked.vertex;
            let mut regs = registers(vs, linked, false);
            let mut stack = Stack::default();
            let mut out = vec![0.0f32; vertices * stride];
            for instance in 0..instances {
                for start in (0..vertices).step_by(LANES) {
                    let lanes = LANES.min(vertices - start);
                    let ids: [usize; LANES] = core::array::from_fn(|i| {
                        let i = start + i.min(lanes - 1);
                        if shared {
                            low as usize + i
                        } else {
                            ids[i] as usize
                        }
                    });
                    self.fetch(linked, &ids, instance, &mut regs);
                    let mask = (0xffu16 >> (LANES - lanes)) as u8;
                    let cost = vs.code.len() as u64 + 16;
                    if *raster.budget < cost {
                        *raster.budget = 0;
                        break;
                    }
                    *raster.budget -= cost;
                    if vm::run(
                        &vs.code,
                        &mut regs,
                        &mut stack,
                        mask,
                        &textures,
                        raster.budget,
                    )
                    .is_none()
                    {
                        break;
                    }
                    for i in 0..lanes {
                        let v = &mut out[(start + i) * stride..(start + i + 1) * stride];
                        for k in 0..4 {
                            v[k] = regs[vs.output as usize + k][i];
                        }
                        v[4] = regs[vs.point_size as usize][i];
                        let sources = linked.varyings.iter().flat_map(|&(r, _, n)| r..r + n);
                        for (v, r) in v[HEADER..].iter_mut().zip(sources) {
                            *v = regs[r as usize][i];
                        }
                    }
                }
                if *raster.budget == 0 {
                    break;
                }
                assemble(&mut raster, mode, ids, |i| {
                    let slot = if shared { (ids[i] - low) as usize } else { i };
                    &out[slot * stride..(slot + 1) * stride]
                });
                raster.flush();
            }
        }
        if budget == 0 {
            self.error(OUT_OF_MEMORY);
        }
        self.budget = budget;
        self.put_target(target);
    }

    /// Loads the attributes of eight vertices into the vertex registers.
    fn fetch(&self, linked: &Linked, ids: &[usize; LANES], instance: usize, regs: &mut [Reg]) {
        for &(_, ref ty, location, reg) in &linked.attributes {
            let (columns, rows) = match ty {
                Type::Mat(n) => (*n as usize, *n as usize),
                t => (1, comps(t)),
            };
            for column in 0..columns {
                let index = location as usize + column;
                let a = &self.array.attributes[index];
                let data = a
                    .enabled
                    .then(|| self.buffers.get(&a.buffer))
                    .flatten()
                    .map(|b| b.data.as_slice());
                let bytes = type_size(a.ty).unwrap_or(4);
                let stride = if a.stride == 0 {
                    a.size * bytes
                } else {
                    a.stride
                };
                for k in 0..rows {
                    let out = &mut regs[reg as usize + column * rows + k];
                    let default = if k == 3 { 1.0 } else { 0.0 };
                    for i in 0..LANES {
                        out[i] = match data {
                            None => self.current[index][k],
                            Some(_) if k >= a.size => default,
                            Some(data) => {
                                let n = match a.divisor {
                                    0 => ids[i],
                                    d => instance / d as usize,
                                };
                                let at = a.offset + n * stride + k * bytes;
                                data.get(at..at + bytes)
                                    .map_or(default, |r| component(r, a.ty, a.normalized))
                            }
                        };
                    }
                }
            }
        }
    }
}

fn base_is_float(t: &Texture) -> bool {
    t.level(0, 0).is_some_and(|l| l.ty == tex::FLOAT)
}

/// Turns the vertices of a draw into triangles, lines or points.
fn assemble<'v>(raster: &mut Raster, mode: u32, ids: &[u32], v: impl Fn(usize) -> &'v [f32]) {
    let n = ids.len();
    match mode {
        0 => (0..n).for_each(|i| raster.point(v(i))),
        1 => (0..n / 2).for_each(|i| raster.line(v(2 * i), v(2 * i + 1))),
        2 | 3 => {
            (1..n).for_each(|i| raster.line(v(i - 1), v(i)));
            if mode == 2 && n > 2 {
                raster.line(v(n - 1), v(0));
            }
        }
        4 => (0..n / 3).for_each(|i| raster.triangle(v(3 * i), v(3 * i + 1), v(3 * i + 2))),
        5 => {
            for i in 2..n {
                // Every other triangle is turned to keep the winding.
                let (a, b) = if i % 2 == 0 {
                    (i - 2, i - 1)
                } else {
                    (i - 1, i - 2)
                };
                raster.triangle(v(a), v(b), v(i));
            }
        }
        _ => (2..n).for_each(|i| raster.triangle(v(0), v(i - 1), v(i))),
    }
}
