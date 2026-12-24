//! The shader language and the rasteriser, through the context's API.

use iron_gl::{Attributes, Context, Kind};

const FLOAT: u32 = 0x1406;
const ARRAY: u32 = 0x8892;
const ELEMENTS: u32 = 0x8893;
const STATIC: u32 = 0x88E4;
const COLOR_DEPTH: u32 = 0x4100;

const QUAD_VS: &str = "attribute vec2 p; varying vec2 uv;
void main() { uv = p * 0.5 + 0.5; gl_Position = vec4(p, 0.0, 1.0); }";

fn bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn program(c: &mut Context, vs: &str, fs: &str) -> u32 {
    let p = c.create(Kind::Program);
    for (kind, source) in [(Kind::VertexShader, vs), (Kind::FragmentShader, fs)] {
        let s = c.create(kind);
        c.shader_source(s, source);
        c.compile(s);
        assert_eq!(c.shader_log(s), Some(""), "{source}");
        c.attach(p, s, true);
    }
    c.link_program(p);
    assert_eq!(c.program_log(p), Some(""));
    c.use_program(p);
    p
}

fn attribute(c: &mut Context, p: u32, name: &str, size: usize, data: &[f32]) {
    let at = c.attrib_location(p, name);
    assert!(at >= 0, "{name}");
    let b = c.create(Kind::Buffer);
    c.bind_buffer(ARRAY, b);
    c.buffer_data(ARRAY, 0, Some(&bytes(data)), STATIC);
    c.vertex_attrib_pointer(at as usize, size, FLOAT, false, 0, 0);
    c.enable_attribute(at as usize, true);
}

fn pixels(c: &mut Context) -> Vec<[u8; 4]> {
    let (w, h) = c.size();
    let mut out = vec![0; w * h * 4];
    c.read_pixels(0, 0, w, h, &mut out);
    out.as_chunks::<4>().0.to_vec()
}

/// A 4x4 buffer covered by the fragment shader; `body` is all of it.
fn shade(body: &str) -> Vec<[u8; 4]> {
    let mut c = Context::new(4, 4, Attributes::default());
    c.derivatives = true;
    let fs = format!("precision mediump float;\nvarying vec2 uv;\n{body}");
    let p = program(&mut c, QUAD_VS, &fs);
    attribute(&mut c, p, "p", 2, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    c.draw_arrays(4, 0, 3, 1);
    assert_eq!(c.get_error(), 0);
    pixels(&mut c)
}

fn one(body: &str) -> [u8; 4] {
    shade(body)[0]
}

#[test]
fn control_flow_per_lane() {
    let out = shade(
        "void main() {
            float x = floor(gl_FragCoord.x), sum = 0.0;
            for (int i = 0; i < 8; i++) {
                if (float(i) > x) break;
                if (i == 1) continue;
                sum += 1.0;
            }
            int n = 0;
            while (true) { n++; if (n >= 3) break; }
            do { n += 10; } while (n < 20);
            gl_FragColor = vec4(sum / 255.0, float(n) / 255.0, 0.0, 1.0);
        }",
    );
    assert_eq!(
        out[..4].iter().map(|p| p[0]).collect::<Vec<_>>(),
        [1, 1, 2, 3]
    );
    assert!(out.iter().all(|p| p[1] == 23));
}

#[test]
fn functions_structs_arrays_and_matrices() {
    let c = one("#define TWICE(x) ((x) * 2.0)
        #if defined(GL_ES) && __VERSION__ == 100
        const int N = 3;
        #else
        #error wrong
        #endif
        struct Light { vec3 color; float power[N]; };
        uniform float zero;
        float pick(float a) { if (a > 0.5) return 1.0; return 0.25; }
        void bump(inout vec3 v, out float w) { v.zyx = v.xyz; w = 0.5; }
        void main() {
            Light l = Light(vec3(0.0, 0.5, 1.0), float[0]);
        }"
    .replace(
        ", float[0]);\n        }",
        ");
            for (int i = 0; i < N; i++) l.power[i] = float(i) * 0.1;
            int k = int(uv.x * 0.0) + 2;
            float w;
            bump(l.color, w);
            mat3 m = mat3(2.0);
            m[1][0] = 1.0;
            vec3 r = m * vec3(0.0, 0.25, 0.0);
            gl_FragColor = vec4(TWICE(l.power[k]), l.color.x * w, r.x + zero, pick(r.y));
        }",
    )
    .replace(
        "Light l = Light(vec3(0.0, 0.5, 1.0));",
        "Light l; l.color = vec3(0.0, 0.5, 1.0);",
    )
    .as_str());
    assert_eq!(c, [102, 128, 64, 64]);
}

#[test]
fn built_ins() {
    let c = one("void main() {
        vec3 n = normalize(vec3(3.0, 0.0, 4.0));
        float a = dot(cross(vec3(1,0,0).xyz, vec3(0.0, 1.0, 0.0)), vec3(0.0, 0.0, 0.5));
        float b = mix(0.0, 1.0, smoothstep(0.0, 1.0, 0.5)) * step(0.5, 0.6);
        float s = sin(radians(90.0)) * pow(2.0, 3.0) / 10.0 + sqrt(0.0) + mod(5.0, 3.0) * 0.0;
        gl_FragColor = vec4(n.z, a, b, s);
    }"
    .replace("vec3(1,0,0).xyz", "vec3(1.0, 0.0, 0.0)")
    .as_str());
    assert_eq!(c, [204, 128, 128, 204]);
}

#[test]
fn derivatives_and_discard() {
    let out = shade(
        "#extension GL_OES_standard_derivatives : enable
        void main() {
            if (mod(floor(gl_FragCoord.x), 2.0) == 1.0) discard;
            gl_FragColor = vec4(dFdx(uv.x), dFdy(uv.y), fwidth(uv.x), 1.0);
        }",
    );
    assert_eq!(out[0], [64, 64, 64, 255]);
    assert_eq!(out[1], [0; 4]);
}

#[test]
fn errors_name_their_line() {
    let mut c = Context::new(1, 1, Attributes::default());
    let s = c.create(Kind::FragmentShader);
    for (source, expected) in [
        (
            "precision mediump float;\nvoid main() {\n gl_FragColor = 1.0;\n}",
            "0:3:",
        ),
        ("void main() { float x = 1.0; }", "precision"),
        (
            "precision mediump float;\nfloat f(float x) { return f(x); }\nvoid main() { f(1.0); }",
            "recursion",
        ),
        (
            "precision mediump float;\nvoid unused() { nope = 1; }\nvoid main() {}",
            "nope",
        ),
        ("#define A A A\nvoid main() { A }", "ERROR"),
        (
            "precision mediump float; uniform float a[100000]; void main() {}",
            "array",
        ),
    ] {
        c.shader_source(s, source);
        c.compile(s);
        let log = c.shader_log(s).unwrap();
        assert!(log.contains(expected), "{source}: {log}");
    }
}

#[test]
fn hostile_shaders_do_not_panic_or_hang() {
    let mut c = Context::new(64, 64, Attributes::default());
    let s = c.create(Kind::FragmentShader);
    let deep = format!("void main() {{ {} }}", "(".repeat(10_000));
    let chain = format!("void main() {{ int x = 1{}; }}", "+1".repeat(10_000));
    let real = "precision mediump float; struct S { float a[4]; }; uniform S s[2];
        void main() { for (int i = 0; i < 9; ++i) { if (s[i].a[i] > 0.0) discard; } gl_FragColor = vec4(1); }";
    let mut inputs = vec![deep, chain, "#if".into(), "/*".into(), "a\u{e9}".into()];
    // Every prefix and every dropped character of a real shader.
    for i in 0..real.len() {
        inputs.push(real[..i].into());
        inputs.push(format!("{}{}", &real[..i], &real[i + 1..]));
    }
    for source in &inputs {
        c.shader_source(s, source);
        c.compile(s);
    }
    let p = program(
        &mut c,
        QUAD_VS,
        "precision mediump float; void main() { float x = 0.0;
         for (int i = 0; i < 100000000; i++) { x += 1.0; } gl_FragColor = vec4(x); }",
    );
    attribute(&mut c, p, "p", 2, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    c.draw_arrays(4, 0, 3, 1);
    assert_eq!(c.get_error(), 0x0505);
    c.draw_arrays(4, 0, 300, 1);
    assert_eq!(c.get_error(), 0x0502);
}

#[test]
fn a_triangle_covers_these_pixels() {
    let mut c = Context::new(4, 4, Attributes::default());
    let p = program(
        &mut c,
        QUAD_VS,
        "precision mediump float; void main() { gl_FragColor = vec4(1.0); }",
    );
    // Lower left half; the shared diagonal belongs to one triangle only.
    attribute(
        &mut c,
        p,
        "p",
        2,
        &[-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0],
    );
    let grid = |c: &mut Context| -> Vec<u8> { pixels(c).iter().map(|p| p[0] / 255).collect() };
    c.draw_arrays(4, 0, 3, 1);
    let lower = grid(&mut c);
    c.clear(COLOR_DEPTH);
    c.draw_arrays(4, 1, 3, 1);
    let upper = grid(&mut c);
    assert!(
        lower.iter().zip(&upper).all(|(a, b)| a + b == 1),
        "{lower:?} {upper:?}"
    );
    #[rustfmt::skip]
    assert_eq!(lower, [
        1, 1, 1, 0,
        1, 1, 0, 0,
        1, 0, 0, 0,
        0, 0, 0, 0,
    ]);
}

#[test]
fn depth_blend_scissor_and_stencil() {
    let mut c = Context::new(
        2,
        2,
        Attributes {
            stencil: true,
            ..Attributes::default()
        },
    );
    let p = program(
        &mut c,
        "attribute vec2 p; uniform float z; void main() { gl_Position = vec4(p, z, 1.0); }",
        "precision mediump float; uniform vec4 color; void main() { gl_FragColor = color; }",
    );
    attribute(&mut c, p, "p", 2, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    let (z, color) = (
        c.uniform_location(p, "z").unwrap(),
        c.uniform_location(p, "color").unwrap(),
    );
    let draw = |c: &mut Context, depth: f32, rgba: [f32; 4]| {
        c.uniform(z, 1, false, false, &[depth]);
        c.uniform(color, 4, false, false, &rgba);
        c.draw_arrays(4, 0, 3, 1);
    };
    c.enable(0x0B71, true);
    draw(&mut c, 0.0, [1.0, 0.0, 0.0, 1.0]);
    draw(&mut c, 0.5, [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(pixels(&mut c)[0], [255, 0, 0, 255]);
    c.enable(0x0B71, false);
    c.enable(0x0BE2, true);
    c.blend_func([0x0302, 0x0303, 1, 0x0303]);
    c.enable(0x0C11, true);
    c.viewport([0, 0, 1, 2], true);
    draw(&mut c, 0.0, [0.0, 0.0, 1.0, 0.5]);
    let out = pixels(&mut c);
    assert_eq!((out[0], out[1]), ([128, 0, 128, 255], [255, 0, 0, 255]));
    // Mark the left column, then draw only where it is not marked.
    c.enable(0x0B90, true);
    c.stencil_func(0x0408, 0x0207, 1, 0xff);
    c.stencil_op(0x0408, 0x1E00, 0x1E00, 0x1E01);
    draw(&mut c, 0.0, [0.0; 4]);
    c.enable(0x0C11, false);
    c.stencil_func(0x0408, 0x0205, 1, 0xff);
    draw(&mut c, 0.0, [0.0, 1.0, 0.0, 1.0]);
    let out = pixels(&mut c);
    assert_eq!((out[0], out[1]), ([128, 0, 128, 255], [0, 255, 0, 255]));
    assert_eq!(c.get_error(), 0);
}

#[test]
fn textures_and_a_framebuffer() {
    let mut c = Context::new(2, 2, Attributes::default());
    let p = program(
        &mut c,
        QUAD_VS,
        "precision mediump float; varying vec2 uv; uniform sampler2D s;
         void main() { gl_FragColor = texture2D(s, uv); }",
    );
    attribute(&mut c, p, "p", 2, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
    let texture = c.create(Kind::Texture);
    c.bind_texture(0x0DE1, texture);
    let data = [255, 0, 0, 0, 255, 0, 0, 0, 0, 0, 255, 0, 9, 9, 9, 0];
    c.tex_image(0x0DE1, 0, 0x1907, 2, 2, 0x1907, 0x1401, Some(&data[..]));
    // Rows of three bytes per pixel, padded to four.
    c.unpack_alignment = 1;
    let data = [255, 0, 0, 0, 255, 0, 0, 0, 255, 9, 9, 9];
    c.tex_image(0x0DE1, 0, 0x1907, 2, 2, 0x1907, 0x1401, Some(&data));
    c.tex_parameter(0x0DE1, 0x2801, 0x2600);
    c.tex_parameter(0x0DE1, 0x2800, 0x2600);
    // Into another texture, then that one onto the screen.
    let target = c.create(Kind::Texture);
    c.bind_texture(0x0DE1, target);
    c.tex_image(0x0DE1, 0, 0x1908, 2, 2, 0x1908, 0x1401, None);
    c.tex_parameter(0x0DE1, 0x2801, 0x2600);
    let frame = c.create(Kind::Framebuffer);
    c.bind_framebuffer(0x8D40, frame);
    c.framebuffer_texture(0x8CE0, 0x0DE1, target, 0);
    c.bind_texture(0x0DE1, texture);
    c.draw_arrays(4, 0, 3, 1);
    c.bind_framebuffer(0x8D40, 0);
    c.bind_texture(0x0DE1, target);
    c.draw_arrays(4, 0, 3, 1);
    assert_eq!(c.get_error(), 0);
    let out = pixels(&mut c);
    assert_eq!(
        out,
        [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [9, 9, 9, 255]
        ]
    );
}

/// `cargo test --release -p iron-gl -- --ignored --nocapture`
#[test]
#[ignore]
fn benchmark_cube() {
    let mut c = Context::new(300, 300, Attributes::default());
    let p = program(
        &mut c,
        "attribute vec3 p, n; attribute vec2 t; uniform mat4 m; varying vec3 vn; varying vec2 vt;
         void main() { vn = mat3(m) * n; vt = t; gl_Position = m * vec4(p, 1.0);
           gl_Position.w = 1.0; gl_Position.z *= 0.5; }",
        "precision mediump float; varying vec3 vn; varying vec2 vt; uniform sampler2D s;
         void main() { float l = max(dot(normalize(vn), normalize(vec3(0.3, 0.5, 1.0))), 0.0);
           gl_FragColor = vec4(texture2D(s, vt).rgb * (0.2 + 0.8 * l), 1.0); }",
    );
    let (mut positions, mut normals, mut coords, mut indices) = (vec![], vec![], vec![], vec![]);
    for face in 0..6 {
        let (axis, side) = (face / 2, if face % 2 == 0 { 1.0f32 } else { -1.0 });
        for (i, (a, b)) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
            .into_iter()
            .enumerate()
        {
            let mut v = [0.0f32; 3];
            v[axis] = side;
            v[(axis + 1) % 3] = a * side;
            v[(axis + 2) % 3] = b;
            positions.extend(v);
            let mut n = [0.0f32; 3];
            n[axis] = side;
            normals.extend(n);
            coords.extend([(i == 1 || i == 2) as u8 as f32, (i > 1) as u8 as f32]);
        }
        for i in [0u16, 1, 2, 0, 2, 3] {
            indices.extend((face as u16 * 4 + i).to_le_bytes());
        }
    }
    attribute(&mut c, p, "p", 3, &positions);
    attribute(&mut c, p, "n", 3, &normals);
    attribute(&mut c, p, "t", 2, &coords);
    let e = c.create(Kind::Buffer);
    c.bind_buffer(ELEMENTS, e);
    c.buffer_data(ELEMENTS, 0, Some(&indices), STATIC);
    let texture = c.create(Kind::Texture);
    c.bind_texture(0x0DE1, texture);
    let checker: Vec<u8> = (0..64 * 64)
        .flat_map(|i| {
            if (i / 8 + i / 512) % 2 == 0 {
                [255, 200, 60, 255]
            } else {
                [60, 90, 255, 255]
            }
        })
        .collect();
    c.tex_image(0x0DE1, 0, 0x1908, 64, 64, 0x1908, 0x1401, Some(&checker));
    c.generate_mipmap(0x0DE1);
    c.enable(0x0B71, true);
    c.enable(0x0B44, true);
    let m = c.uniform_location(p, "m").unwrap();
    let frames = 100;
    let start = std::time::Instant::now();
    for frame in 0..frames {
        let (s, co) = (frame as f32 * 0.05).sin_cos();
        let (s2, c2) = 0.6f32.sin_cos();
        let k = 0.55;
        // Turn about y, then tip about x.
        #[rustfmt::skip]
        let matrix = [
            co * k, s * s2 * k, -s * c2 * k, 0.0,
            0.0, c2 * k, s2 * k, 0.0,
            s * k, -co * s2 * k, co * c2 * k, 0.0,
            0.0, 0.0, 0.0, 1.0,
        ];
        c.uniform(m, 16, false, true, &matrix);
        c.clear(COLOR_DEPTH);
        c.draw_elements(4, 36, 0x1403, 0, 1);
        std::hint::black_box(c.snapshot());
        c.composited();
    }
    println!(
        "{:.2} ms per frame",
        start.elapsed().as_secs_f64() * 1000.0 / f64::from(frames)
    );
    assert_eq!(c.get_error(), 0);
    let covered = pixels(&mut c).iter().filter(|p| p[3] == 255).count();
    println!("{covered} of 90000 pixels covered");
}
