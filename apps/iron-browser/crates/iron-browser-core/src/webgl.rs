//! The host side of `webgl.js`: turns JavaScript arguments into calls on an
//! `iron_gl::Context`, one per canvas.

use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use iron_gl::{Attributes, Context, INVALID_ENUM, INVALID_OPERATION, INVALID_VALUE, Kind};
use iron_image::Image;
use iron_js::typed::Bytes;
use iron_js::{Engine, Object, Value};

use crate::page_dom::{CANVAS_PIXELS, Host, node_of};

/// Contexts a page may hold.
const CONTEXTS: usize = 16;

/// The WebGL context of a canvas and the picture it last showed.
pub(crate) struct Gl {
    context: Context,
    shown: RefCell<Option<Rc<Image>>>,
}

impl Gl {
    pub(crate) fn pixels(&self) -> usize {
        let (w, h) = self.context.size();
        w * h
    }

    pub(crate) fn picture(&self) -> Rc<Image> {
        self.shown
            .borrow_mut()
            .get_or_insert_with(|| {
                let (w, h, rgba) = self.context.snapshot();
                let mut image = Image::new(w, h);
                image.rgba = rgba;
                Rc::new(image)
            })
            .clone()
    }

    /// Takes what was drawn since the last frame; whether there was anything.
    pub(crate) fn present(&mut self) -> bool {
        if !self.context.dirty {
            return false;
        }
        *self.shown.get_mut() = None;
        self.picture();
        self.context.composited();
        true
    }
}

fn number(args: &[Value], i: usize) -> f64 {
    match args.get(i) {
        Some(Value::Number(n)) => *n,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        _ => 0.0,
    }
}

fn text(e: &Engine, args: &[Value], i: usize) -> String {
    args.get(i)
        .map(|v| v.to_js_string(e.heap()))
        .unwrap_or_default()
}

/// The shared bytes of a typed array, `DataView` or `ArrayBuffer`, and the
/// part of them it covers.
fn view(e: &Engine, value: Option<&Value>) -> Option<(Bytes, usize, usize)> {
    let Some(&Value::Object(id)) = value else {
        return None;
    };
    match e.heap().get(id)? {
        Object::Typed(v) => {
            let end = v.offset.checked_add(v.len.checked_mul(v.kind.size())?)?;
            Some((v.data.clone(), v.offset, end))
        }
        Object::Buffer { data, .. } => Some((data.clone(), 0, data.borrow().len())),
        _ => None,
    }
}

fn bytes(e: &Engine, value: Option<&Value>) -> Option<Vec<u8>> {
    let (data, start, end) = view(e, value)?;
    let data = data.borrow();
    data.get(start..end).map(<[u8]>::to_vec)
}

fn array(e: &mut Engine, list: Vec<Value>) -> Value {
    Value::Object(e.heap_mut().alloc_array(list))
}

fn numbers(e: &mut Engine, list: impl IntoIterator<Item = f64>) -> Value {
    let list = list.into_iter().map(Value::Number).collect();
    array(e, list)
}

fn kind(n: f64) -> Option<Kind> {
    Some(match n as i64 {
        0 => Kind::Buffer,
        1 => Kind::Texture,
        2 => Kind::Framebuffer,
        3 => Kind::Renderbuffer,
        4 => Kind::VertexShader,
        5 => Kind::FragmentShader,
        6 => Kind::Program,
        7 => Kind::VertexArray,
        _ => return None,
    })
}

/// `$iron_dom.gl(op, ...)`, on a canvas element.
pub(crate) fn call(e: &mut Engine, this: &Value, args: &[Value]) -> Value {
    let op = text(e, args, 0);
    if op == "source" {
        return Value::str(include_str!("webgl.js"));
    }
    // The other library that is only read when a page asks for it.
    if op == "xpath" {
        return Value::str(include_str!("xpath.js"));
    }
    let Some(node) = node_of(e, this) else {
        return Value::Null;
    };
    let args = &args[1..];
    if op == "open" {
        return open(e, node.0, args);
    }
    // Taken out of the host so that the engine can be borrowed beside it.
    let Some(mut gl) = e.host_mut::<Host>().and_then(|h| h.gl.remove(&node.0)) else {
        return Value::Null;
    };
    let result = run(e, &mut gl, node.0, &op, args);
    if let Some(host) = e.host_mut::<Host>() {
        if gl.context.dirty {
            host.drawn = true;
        }
        host.gl.insert(node.0, gl);
    }
    result
}

fn side(v: f64, room: usize) -> (usize, usize) {
    let side = v.clamp(0.0, iron_gl::MAX_SIZE as f64) as usize;
    (side, room)
}

fn open(e: &mut Engine, node: usize, args: &[Value]) -> Value {
    let Some(host) = e.host_mut::<Host>() else {
        return Value::Null;
    };
    let used: usize = host.gl.values().map(Gl::pixels).sum();
    let (w, h) = (side(number(args, 0), 0).0, side(number(args, 1), 0).0);
    if host.gl.len() >= CONTEXTS || used + w * h > CANVAS_PIXELS {
        return Value::Null;
    }
    let flag = |i| number(args, i) != 0.0;
    let context = Context::new(
        w,
        h,
        Attributes {
            alpha: flag(2),
            depth: flag(3),
            stencil: flag(4),
            premultiplied: flag(5),
            preserve: flag(6),
        },
    );
    host.canvases.remove(&node);
    host.tainted.remove(&node);
    host.drawn = true;
    host.gl.insert(
        node,
        Gl {
            context,
            shown: RefCell::new(None),
        },
    );
    numbers(e, [w as f64, h as f64])
}

/// Uploads a picture's pixels as `texImage2D` or `texSubImage2D` would.
/// `spec` is `[sub, target, level, internal|x, y, format, type]`.
fn upload(gl: &mut Context, spec: &[u32], width: usize, height: usize, rgba: &[u8]) {
    let &[sub, target, level, a, b, format, ty, ..] = spec else {
        return;
    };
    if iron_gl::pixel_size(format, ty).is_none() {
        return gl.error(INVALID_ENUM);
    }
    if rgba.len() < width.saturating_mul(height).saturating_mul(4)
        || width > iron_gl::MAX_SIZE
        || height > iron_gl::MAX_SIZE
    {
        return gl.error(INVALID_VALUE);
    }
    let data = iron_gl::pack(&rgba[..width * height * 4], format, ty);
    let alignment = core::mem::replace(&mut gl.unpack_alignment, 1);
    if sub == 0 {
        gl.tex_image(target, level, a, width, height, format, ty, Some(&data));
    } else {
        let (x, y) = (a as usize, b as usize);
        gl.tex_sub_image(target, level, x, y, width, height, format, ty, &data);
    }
    gl.unpack_alignment = alignment;
}

fn run(e: &mut Engine, gl: &mut Gl, node: usize, op: &str, args: &[Value]) -> Value {
    let n = |i: usize| number(args, i);
    let u = |i: usize| number(args, i) as i64 as u32;
    let i = |i: usize| number(args, i) as i32;
    let z = |i: usize| number(args, i).max(0.0) as usize;
    let l = |i: usize| number(args, i) as i64;
    let f = |i: usize| number(args, i) as f32;
    let b = |i: usize| number(args, i) != 0.0;
    let spec = |e: &Engine, i: usize| -> Vec<i64> {
        text(e, args, i)
            .split(' ')
            .map(|v| v.parse::<f64>().map_or(0, |v| v as i64))
            .collect()
    };
    let flag = |v: bool| Value::Bool(v);
    let num = |v: f64| Value::Number(v);
    let c = &mut gl.context;
    match op {
        "drawArrays" => c.draw_arrays(u(0), l(1), l(2), l(3)),
        "drawElements" => c.draw_elements(u(0), l(1), u(2), l(3), l(4)),
        "uniform" => {
            // program, location, components, integers, matrix, values.
            let current = c.parameter(0x8B8D).and_then(|v| v.first().copied());
            if current != Some(n(0)) {
                c.error(INVALID_OPERATION);
            } else if let Some(raw) = bytes(e, args.get(5)) {
                let data: Vec<f32> = raw
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&v| f32::from_le_bytes(v))
                    .collect();
                c.uniform(u(1), z(2), b(3), b(4), &data);
            }
        }
        "clear" => c.clear(u(0)),
        "useProgram" => c.use_program(u(0)),
        "bindBuffer" => c.bind_buffer(u(0), u(1)),
        "bindTexture" => c.bind_texture(u(0), u(1)),
        "activeTexture" => c.active_texture(u(0)),
        "pointer" => c.vertex_attrib_pointer(z(0), z(1), u(2), b(3), z(4), z(5)),
        "enableArray" => c.enable_attribute(z(0), b(1)),
        "attrib" => c.vertex_attrib(z(0), [f(1), f(2), f(3), f(4)]),
        "attribState" => {
            if let Some(v) = c.attrib_state(z(0)) {
                return numbers(e, v);
            }
        }
        "divisor" => c.attrib_divisor(z(0), u(1)),
        "bindVertexArray" => c.bind_vertex_array(u(0)),
        "bufferData" => {
            let data = bytes(e, args.get(1));
            let size = match args.get(1) {
                Some(Value::Number(n)) if *n >= 0.0 => *n as usize,
                Some(Value::Number(_)) => {
                    c.error(INVALID_VALUE);
                    return Value::Null;
                }
                _ => 0,
            };
            c.buffer_data(u(0), size, data.as_deref(), u(2));
        }
        "bufferSubData" => {
            if n(1) < 0.0 {
                c.error(INVALID_VALUE);
            } else if let Some(data) = bytes(e, args.get(2)) {
                c.buffer_sub_data(u(0), z(1), &data);
            }
        }
        "getBufferParameter" => return c.buffer_parameter(u(0), u(1)).map_or(Value::Null, num),
        "setError" => c.error(u(0)),
        "getError" => return num(f64::from(c.get_error())),
        "resize" => {
            let (w, h) = (z(0), z(1));
            if w.saturating_mul(h) <= CANVAS_PIXELS {
                c.resize(w, h);
                *gl.shown.get_mut() = None;
                if let Some(host) = e.host_mut::<Host>() {
                    host.drawn = true;
                }
            }
            let (w, h) = gl.context.size();
            return numbers(e, [w as f64, h as f64]);
        }
        "extension" => match text(e, args, 0).as_str() {
            "OES_texture_float" => c.float_textures = true,
            "OES_element_index_uint" => c.uint_indices = true,
            "OES_standard_derivatives" => c.derivatives = true,
            "EXT_blend_minmax" => c.minmax = true,
            _ => {}
        },
        "create" => {
            let id = kind(n(0)).map_or(0, |k| c.create(k));
            return num(f64::from(id));
        }
        "delete" => {
            if let Some(k) = kind(n(0)) {
                c.delete(k, u(1));
            }
        }
        "is" => return flag(kind(n(0)).is_some_and(|k| c.is(k, u(1)))),

        "shaderSource" => {
            let source = text(e, args, 1);
            c.shader_source(u(0), &source);
        }
        "getShaderSource" => {
            return c.source(u(0)).map_or(Value::Null, Value::str);
        }
        "compile" => c.compile(u(0)),
        "shaderLog" => return c.shader_log(u(0)).map_or(Value::Null, Value::str),
        "shaderParameter" => return c.shader_parameter(u(0), u(1)).map_or(Value::Null, num),
        "attach" => c.attach(u(0), u(1), b(2)),
        "attached" => {
            let list = c.attached(u(0));
            return numbers(e, list.into_iter().map(f64::from));
        }
        "bindAttrib" => {
            let name = text(e, args, 2);
            c.bind_attrib_location(u(0), u(1), &name);
        }
        "link" => c.link_program(u(0)),
        "validate" => c.validate_program(u(0)),
        "programLog" => return c.program_log(u(0)).map_or(Value::Null, Value::str),
        "programParameter" => return c.program_parameter(u(0), u(1)).map_or(Value::Null, num),
        "activeUniform" | "activeAttrib" => {
            let found = if op == "activeUniform" {
                c.active_uniform(u(0), z(1))
            } else {
                c.active_attribute(u(0), z(1))
            };
            if let Some((name, ty, size)) = found {
                let list = Vec::from([
                    Value::str(name.as_str()),
                    num(f64::from(ty)),
                    num(f64::from(size)),
                ]);
                return array(e, list);
            }
        }
        "attribLocation" => {
            return num(f64::from(c.attrib_location(u(0), &text(e, args, 1))));
        }
        "uniformLocation" => {
            let found = c.uniform_location(u(0), &text(e, args, 1));
            return found.map_or(Value::Null, |v| num(f64::from(v)));
        }
        "getUniform" => {
            if let Some((ty, values)) = c.get_uniform(u(0), u(1)) {
                let list = core::iter::once(f64::from(ty))
                    .chain(values.into_iter().map(f64::from))
                    .collect::<Vec<_>>();
                return numbers(e, list);
            }
        }

        "texImage" => {
            let data = bytes(e, args.get(7));
            if i(3) < 0 || i(4) < 0 {
                c.error(INVALID_VALUE);
            } else {
                c.tex_image(u(0), u(1), u(2), z(3), z(4), u(5), u(6), data.as_deref());
            }
        }
        "texSubImage" => {
            if i(2) < 0 || i(3) < 0 || i(4) < 0 || i(5) < 0 {
                c.error(INVALID_VALUE);
            } else if let Some(data) = bytes(e, args.get(8)) {
                c.tex_sub_image(u(0), u(1), z(2), z(3), z(4), z(5), u(6), u(7), &data);
            }
        }
        "texData" => {
            let s = spec(e, 1);
            let words: Vec<u32> = s.iter().map(|&v| v as u32).collect();
            if let (Some(data), &[.., w, h]) = (bytes(e, args.first()), s.as_slice()) {
                let (w, h) = (w.max(0) as usize, h.max(0) as usize);
                upload(c, &words, w, h, &data);
            }
        }
        "texElement" => {
            let words: Vec<u32> = spec(e, 1).iter().map(|&v| v as u32).collect();
            let Some(source) = args.first().and_then(|v| node_of(e, v)) else {
                return Value::Null;
            };
            // The canvas of this very context is out of the map.
            let own = (source.0 == node).then(|| gl.picture());
            let found = own
                .map(|image| (image, false))
                .or_else(|| e.host::<Host>()?.source(source.0));
            match found {
                // Pixels scripts may not read cannot become a texture.
                Some((_, true)) => return flag(false),
                Some((image, false)) => {
                    upload(
                        &mut gl.context,
                        &words,
                        image.width,
                        image.height,
                        &image.rgba,
                    );
                }
                None => gl.context.error(INVALID_VALUE),
            }
        }
        "texParameter" => c.tex_parameter(u(0), u(1), u(2)),
        "getTexParameter" => {
            return c
                .get_tex_parameter(u(0), u(1))
                .map_or(Value::Null, |v| num(f64::from(v)));
        }
        "mipmap" => c.generate_mipmap(u(0)),
        "pixelStore" => match u(0) {
            0x9240 => c.unpack_flip = b(1),
            0x9241 => c.unpack_premultiply = b(1),
            0x9243 => {}
            name @ (0x0CF5 | 0x0D05) => {
                if !matches!(u(1), 1 | 2 | 4 | 8) {
                    c.error(INVALID_VALUE);
                } else if name == 0x0CF5 {
                    c.unpack_alignment = z(1);
                } else {
                    c.pack_alignment = z(1);
                }
            }
            _ => c.error(INVALID_ENUM),
        },
        "copyTex" => {
            let s = spec(e, 0);
            if let &[target, level, format, dx, dy, x, y, w, h] = s.as_slice() {
                if dx < 0 || dy < 0 || w < 0 || h < 0 {
                    c.error(INVALID_VALUE);
                } else {
                    let format = (format != 0).then_some(format as u32);
                    let at = [dx as usize, dy as usize];
                    let (w, h) = (w as usize, h as usize);
                    c.copy_tex_image(
                        target as u32,
                        level as u32,
                        format,
                        at,
                        x as i32,
                        y as i32,
                        w,
                        h,
                    );
                }
            }
        }

        "bindFramebuffer" => c.bind_framebuffer(u(0), u(1)),
        "bindRenderbuffer" => c.bind_renderbuffer(u(0), u(1)),
        "storage" => c.renderbuffer_storage(u(0), u(1), z(2), z(3)),
        "renderbufferParameter" => return c.renderbuffer_parameter(u(0)).map_or(Value::Null, num),
        "framebufferTexture" => c.framebuffer_texture(u(0), u(1), u(2), u(3)),
        "framebufferRenderbuffer" => c.framebuffer_renderbuffer(u(0), u(1)),
        "attachment" => {
            if let Some((kind, id)) = c.attachment(u(0)) {
                return numbers(e, [f64::from(kind), f64::from(id)]);
            }
        }
        "status" => return num(f64::from(c.framebuffer_status())),
        "readPixels" => {
            let Some((data, start, end)) = view(e, args.get(4)) else {
                c.error(INVALID_VALUE);
                return Value::Null;
            };
            if i(2) < 0 || i(3) < 0 {
                c.error(INVALID_VALUE);
            } else if let Some(out) = data.borrow_mut().get_mut(start..end) {
                c.read_pixels(i(0), i(1), z(2), z(3), out);
            }
        }

        "clearColor" => c.clear_values(Some([f(0), f(1), f(2), f(3)]), None, None),
        "clearDepth" => c.clear_values(None, Some(f(0)), None),
        "clearStencil" => c.clear_values(None, None, Some(i(0))),
        "colorMask" => c.state.color_mask = [b(0), b(1), b(2), b(3)],
        "depthMask" => c.state.depth_mask = b(0),
        "depthFunc" => c.depth_func(u(0)),
        "depthRange" => c.state.depth_range = [f(0).clamp(0.0, 1.0), f(1).clamp(0.0, 1.0)],
        "enable" => c.enable(u(0), b(1)),
        "isEnabled" => return flag(c.is_enabled(u(0))),
        "viewport" => c.viewport([i(0), i(1), i(2), i(3)], false),
        "scissor" => c.viewport([i(0), i(1), i(2), i(3)], true),
        "cullFace" => match u(0) {
            face @ (0x0404 | 0x0405 | 0x0408) => c.state.cull_face = face,
            _ => c.error(INVALID_ENUM),
        },
        "frontFace" => match u(0) {
            mode @ (0x0900 | 0x0901) => c.state.front_face = mode,
            _ => c.error(INVALID_ENUM),
        },
        "lineWidth" => {
            if f(0) > 0.0 {
                c.state.line_width = f(0);
            } else {
                c.error(INVALID_VALUE);
            }
        }
        "polygonOffset" => c.state.offset = [f(0), f(1)],
        "stencilFunc" => c.stencil_func(u(0), u(1), i(2), u(3)),
        "stencilOp" => c.stencil_op(u(0), u(1), u(2), u(3)),
        "stencilMask" => c.stencil_mask(u(0), u(1)),
        "blendColor" => c.state.blend_color = [f(0), f(1), f(2), f(3)].map(|v| v.clamp(0.0, 1.0)),
        "blendEquation" => c.blend_equation(u(0), u(1)),
        "blendFunc" => c.blend_func([u(0), u(1), u(2), u(3)]),
        "parameter" => {
            if let Some(v) = c.parameter(u(0)) {
                return numbers(e, v);
            }
        }
        _ => {
            let unknown = "webgl: unknown call ".to_string() + op;
            debug_assert!(false, "{unknown}");
        }
    }
    Value::Null
}
