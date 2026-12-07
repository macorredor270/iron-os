//! JPEG decoding (ITU T.81): baseline and extended sequential (SOF0/SOF1)
//! and progressive (SOF2) Huffman-coded images, greyscale or YCbCr, any
//! chroma subsampling, restart intervals. All scans are decoded into DCT
//! coefficients, then each block goes through dequantisation and an
//! inverse DCT, and the planes are upsampled and converted to RGB.

use alloc::vec::Vec;

use crate::{Image, ImageError, MAX_PIXELS};

pub fn is_jpeg(data: &[u8]) -> bool {
    data.starts_with(&[0xff, 0xd8, 0xff])
}

/// Zig-zag position → natural (row-major) index.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Clone)]
struct Huffman {
    /// (code length, code, symbol) lookup: max code per length and offsets.
    maxcode: [i32; 18],
    valptr: [i32; 17],
    mincode: [i32; 17],
    values: Vec<u8>,
}

impl Huffman {
    fn new(counts: &[u8; 16], values: &[u8]) -> Self {
        let mut h = Huffman {
            maxcode: [-1; 18],
            valptr: [0; 17],
            mincode: [0; 17],
            values: values.to_vec(),
        };
        let (mut code, mut k) = (0i32, 0i32);
        for len in 1..=16 {
            let n = counts[len - 1] as i32;
            if n > 0 {
                h.valptr[len] = k;
                h.mincode[len] = code;
                code += n;
                k += n;
                h.maxcode[len] = code - 1;
            }
            code <<= 1;
        }
        h.maxcode[17] = i32::MAX;
        h
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u32,
    nbits: u32,
    /// A marker was reached: the scan data is over (pad with 1 bits... as
    /// zeros here, which decoders conventionally do).
    hit_marker: bool,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            acc: 0,
            nbits: 0,
            hit_marker: false,
        }
    }

    fn fill(&mut self) {
        while self.nbits <= 24 {
            let mut byte = 0u8;
            if !self.hit_marker && self.pos < self.data.len() {
                byte = self.data[self.pos];
                if byte == 0xff {
                    let next = self.data.get(self.pos + 1).copied().unwrap_or(0);
                    if next == 0 {
                        self.pos += 2;
                    } else {
                        self.hit_marker = true;
                        byte = 0;
                    }
                } else {
                    self.pos += 1;
                }
            }
            self.acc |= (byte as u32) << (24 - self.nbits);
            self.nbits += 8;
        }
    }

    fn bit(&mut self) -> u32 {
        self.bits(1)
    }

    fn bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        self.fill();
        let v = self.acc >> (32 - n);
        self.acc <<= n;
        self.nbits -= n;
        v
    }

    /// `n` bits as a signed coefficient (JPEG "extend").
    fn receive_extend(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        let v = self.bits(n) as i32;
        if v < 1 << (n - 1) {
            v - (1 << n) + 1
        } else {
            v
        }
    }

    fn decode(&mut self, h: &Huffman) -> Result<u8, ImageError> {
        let mut code = 0i32;
        for len in 1..=16 {
            code = (code << 1) | self.bit() as i32;
            if code <= h.maxcode[len] {
                let i = h.valptr[len] + code - h.mincode[len];
                return h.values.get(i as usize).copied().ok_or(ImageError::Corrupt);
            }
        }
        Err(ImageError::Corrupt)
    }

    /// Skips to after the next RSTn marker.
    fn restart(&mut self) {
        self.acc = 0;
        self.nbits = 0;
        self.hit_marker = false;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xff && (0xd0..=0xd7).contains(&self.data[self.pos + 1]) {
                self.pos += 2;
                return;
            }
            self.pos += 1;
        }
    }
}

struct Component {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    /// Blocks per line / column (padded to whole MCUs).
    bw: usize,
    bh: usize,
    coefs: Vec<i16>,
    dc_pred: i32,
    dc_table: usize,
    ac_table: usize,
}

struct Frame {
    width: usize,
    height: usize,
    progressive: bool,
    hmax: usize,
    vmax: usize,
    mcux: usize,
    mcuy: usize,
    comps: Vec<Component>,
}

struct Scan {
    comps: Vec<usize>,
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
}

struct Decoder {
    qt: [[u16; 64]; 4],
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
    restart_interval: usize,
    frame: Option<Frame>,
    eobrun: u32,
    adobe_transform: Option<u8>,
}

fn be16(data: &[u8], i: usize) -> Result<usize, ImageError> {
    let s = data.get(i..i + 2).ok_or(ImageError::Truncated)?;
    Ok(u16::from_be_bytes([s[0], s[1]]) as usize)
}

impl Decoder {
    fn block<'f>(frame: &'f mut Frame, c: usize, row: usize, col: usize) -> &'f mut [i16] {
        let comp = &mut frame.comps[c];
        let i = (row * comp.bw + col) * 64;
        &mut comp.coefs[i..i + 64]
    }

    fn decode_block(
        &mut self,
        r: &mut Reader<'_>,
        scan: &Scan,
        c: usize,
        row: usize,
        col: usize,
    ) -> Result<(), ImageError> {
        let frame = self.frame.as_mut().ok_or(ImageError::Corrupt)?;
        let (dc_t, ac_t) = (frame.comps[c].dc_table, frame.comps[c].ac_table);
        let progressive = frame.progressive;
        if !progressive {
            let dc = self.dc[dc_t].as_ref().ok_or(ImageError::Corrupt)?;
            let ac = self.ac[ac_t].as_ref().ok_or(ImageError::Corrupt)?;
            let t = r.decode(dc)? as u32;
            if t > 16 {
                return Err(ImageError::Corrupt);
            }
            let diff = r.receive_extend(t);
            let comp = &mut frame.comps[c];
            comp.dc_pred += diff;
            let pred = comp.dc_pred;
            let blk = Self::block(frame, c, row, col);
            blk[0] = pred as i16;
            let mut k = 1;
            while k < 64 {
                let rs = r.decode(ac)?;
                let (run, size) = ((rs >> 4) as usize, (rs & 15) as u32);
                if size == 0 {
                    if run == 15 {
                        k += 16;
                        continue;
                    }
                    break;
                }
                k += run;
                if k > 63 {
                    return Err(ImageError::Corrupt);
                }
                blk[ZIGZAG[k]] = r.receive_extend(size) as i16;
                k += 1;
            }
            return Ok(());
        }
        if scan.ss == 0 {
            // DC scans: first pass or one refinement bit.
            if scan.ah == 0 {
                let dc = self.dc[dc_t].as_ref().ok_or(ImageError::Corrupt)?;
                let t = r.decode(dc)? as u32;
                if t > 16 {
                    return Err(ImageError::Corrupt);
                }
                let diff = r.receive_extend(t);
                let comp = &mut frame.comps[c];
                comp.dc_pred += diff;
                let v = comp.dc_pred << scan.al;
                Self::block(frame, c, row, col)[0] = v as i16;
            } else if r.bit() == 1 {
                Self::block(frame, c, row, col)[0] |= 1 << scan.al;
            }
            return Ok(());
        }
        let ac = self.ac[ac_t].as_ref().ok_or(ImageError::Corrupt)?;
        if scan.ah == 0 {
            // AC first pass.
            if self.eobrun > 0 {
                self.eobrun -= 1;
                return Ok(());
            }
            let blk = Self::block(frame, c, row, col);
            let mut k = scan.ss;
            while k <= scan.se {
                let rs = r.decode(ac)?;
                let (run, size) = ((rs >> 4) as u32, (rs & 15) as u32);
                if size == 0 {
                    if run < 15 {
                        self.eobrun = (1 << run) - 1 + r.bits(run);
                        break;
                    }
                    k += 16;
                    continue;
                }
                k += run as usize;
                if k > 63 {
                    return Err(ImageError::Corrupt);
                }
                blk[ZIGZAG[k]] = (r.receive_extend(size) * (1 << scan.al)) as i16;
                k += 1;
            }
            return Ok(());
        }
        // AC refinement.
        let p1 = 1i16 << scan.al;
        let m1 = -1i16 << scan.al;
        let blk = Self::block(frame, c, row, col);
        let mut k = scan.ss;
        let refine = |blk: &mut [i16], z: usize, r: &mut Reader<'_>| {
            let coef = &mut blk[ZIGZAG[z]];
            if r.bit() == 1 && *coef & p1 == 0 {
                *coef += if *coef >= 0 { p1 } else { m1 };
            }
        };
        if self.eobrun == 0 {
            while k <= scan.se {
                let rs = r.decode(ac)?;
                let (mut run, size) = ((rs >> 4) as i32, (rs & 15) as u32);
                let mut value = 0i16;
                if size == 0 {
                    if run < 15 {
                        self.eobrun = (1 << run) + r.bits(run as u32);
                        break;
                    }
                } else {
                    value = if r.bit() == 1 { p1 } else { m1 };
                }
                while k <= scan.se {
                    if blk[ZIGZAG[k]] != 0 {
                        refine(blk, k, r);
                    } else {
                        if run == 0 {
                            if value != 0 {
                                blk[ZIGZAG[k]] = value;
                            }
                            k += 1;
                            break;
                        }
                        run -= 1;
                    }
                    k += 1;
                }
            }
        }
        if self.eobrun > 0 {
            while k <= scan.se {
                if blk[ZIGZAG[k]] != 0 {
                    refine(blk, k, r);
                }
                k += 1;
            }
            self.eobrun -= 1;
        }
        Ok(())
    }

    fn decode_scan(&mut self, data: &[u8], pos: usize, scan: &Scan) -> Result<usize, ImageError> {
        let frame = self.frame.as_ref().ok_or(ImageError::Corrupt)?;
        let mut r = Reader::new(data, pos);
        self.eobrun = 0;
        let single = scan.comps.len() == 1;
        // A single-component scan walks that component's blocks; otherwise
        // the scan is interleaved in MCUs.
        let (units_x, units_y) = if single {
            let c = &frame.comps[scan.comps[0]];
            (
                (frame.width * c.h).div_ceil(8 * frame.hmax),
                (frame.height * c.v).div_ceil(8 * frame.vmax),
            )
        } else {
            (frame.mcux, frame.mcuy)
        };
        let layout: Vec<(usize, usize, usize)> = scan
            .comps
            .iter()
            .map(|&c| (c, frame.comps[c].h, frame.comps[c].v))
            .collect();
        let total = units_x * units_y;
        let mut done = 0;
        for c in &scan.comps {
            self.frame.as_mut().unwrap().comps[*c].dc_pred = 0;
        }
        for uy in 0..units_y {
            for ux in 0..units_x {
                if self.restart_interval > 0 && done > 0 && done % self.restart_interval == 0 {
                    r.restart();
                    self.eobrun = 0;
                    for c in &scan.comps {
                        self.frame.as_mut().unwrap().comps[*c].dc_pred = 0;
                    }
                }
                if single {
                    self.decode_block(&mut r, scan, scan.comps[0], uy, ux)?;
                } else {
                    for &(c, h, v) in &layout {
                        for by in 0..v {
                            for bx in 0..h {
                                self.decode_block(&mut r, scan, c, uy * v + by, ux * h + bx)?;
                            }
                        }
                    }
                }
                done += 1;
            }
        }
        let _ = total;
        // Continue after the scan data: find the next marker.
        let mut p = r.pos;
        while p + 1 < data.len() {
            if data[p] == 0xff && data[p + 1] != 0 && !(0xd0..=0xd7).contains(&data[p + 1]) {
                return Ok(p);
            }
            p += 1;
        }
        Ok(data.len())
    }
}

/// Cosine table of the inverse DCT: `t[x][u] = C(u) cos((2x + 1) u π / 16) / 2`.
fn idct_table() -> [[f32; 8]; 8] {
    let mut t = [[0f32; 8]; 8];
    for (x, row) in t.iter_mut().enumerate() {
        for (u, v) in row.iter_mut().enumerate() {
            let cu = if u == 0 {
                core::f32::consts::FRAC_1_SQRT_2
            } else {
                1.0
            };
            *v = cu * cos(((2 * x + 1) * u) as f32 * core::f32::consts::PI / 16.0) / 2.0;
        }
    }
    t
}

/// 8x8 inverse DCT (separable, floating point) of dequantised coefficients;
/// writes clamped samples.
fn idct(coefs: &[i16], q: &[u16; 64], table: &[[f32; 8]; 8], out: &mut [u8; 64]) {
    let mut f = [0f32; 64];
    for i in 0..64 {
        f[i] = coefs[i] as f32 * q[i] as f32;
    }
    let mut tmp = [0f32; 64];
    for v in 0..8 {
        for x in 0..8 {
            let mut s = 0.0;
            for u in 0..8 {
                s += table[x][u] * f[v * 8 + u];
            }
            tmp[v * 8 + x] = s;
        }
    }
    for x in 0..8 {
        for y in 0..8 {
            let mut s = 0.0;
            for v in 0..8 {
                s += table[y][v] * tmp[v * 8 + x];
            }
            out[y * 8 + x] = (s + 128.5).clamp(0.0, 255.0) as u8;
        }
    }
}

/// cos for `no_std` (range-reduced Taylor series; enough for the table).
fn cos(x: f32) -> f32 {
    let tau = 2.0 * core::f32::consts::PI;
    let mut x = x % tau;
    if x > core::f32::consts::PI {
        x -= tau;
    }
    let x2 = (x as f64) * (x as f64);
    let mut term = 1.0f64;
    let mut sum = 1.0f64;
    for n in 1..12 {
        term *= -x2 / ((2 * n - 1) * (2 * n)) as f64;
        sum += term;
    }
    sum as f32
}

pub fn decode(data: &[u8]) -> Result<Image, ImageError> {
    if !is_jpeg(data) {
        return Err(ImageError::Unsupported);
    }
    let mut d = Decoder {
        qt: [[1; 64]; 4],
        dc: [None, None, None, None],
        ac: [None, None, None, None],
        restart_interval: 0,
        frame: None,
        eobrun: 0,
        adobe_transform: None,
    };
    let mut p = 2;
    let mut scans = 0;
    loop {
        // Find the next marker (skipping fill bytes).
        while p < data.len() && data[p] != 0xff {
            p += 1;
        }
        while p < data.len() && data[p] == 0xff {
            p += 1;
        }
        let Some(&marker) = data.get(p) else { break };
        p += 1;
        match marker {
            0xd8 | 0x01 | 0xd0..=0xd7 => continue,
            0xd9 => break,
            _ => {}
        }
        let len = be16(data, p)?;
        let seg = data.get(p + 2..p + len).ok_or(ImageError::Truncated)?;
        match marker {
            0xdb => {
                let mut i = 0;
                while i < seg.len() {
                    let (pq, tq) = (seg[i] >> 4, (seg[i] & 3) as usize);
                    i += 1;
                    for k in 0..64 {
                        let v = if pq == 0 {
                            *seg.get(i + k).ok_or(ImageError::Truncated)? as u16
                        } else {
                            be16(seg, i + 2 * k)? as u16
                        };
                        d.qt[tq][ZIGZAG[k]] = v;
                    }
                    i += if pq == 0 { 64 } else { 128 };
                }
            }
            0xc4 => {
                let mut i = 0;
                while i + 17 <= seg.len() {
                    let (tc, th) = (seg[i] >> 4, (seg[i] & 3) as usize);
                    let counts: [u8; 16] = seg[i + 1..i + 17].try_into().unwrap();
                    let n: usize = counts.iter().map(|&c| c as usize).sum();
                    let values = seg.get(i + 17..i + 17 + n).ok_or(ImageError::Truncated)?;
                    let h = Some(Huffman::new(&counts, values));
                    if tc == 0 {
                        d.dc[th] = h;
                    } else {
                        d.ac[th] = h;
                    }
                    i += 17 + n;
                }
            }
            0xdd => d.restart_interval = be16(seg, 0)?,
            0xee if seg.starts_with(b"Adobe") && seg.len() >= 12 => {
                d.adobe_transform = Some(seg[11]);
            }
            0xc0..=0xc2 => {
                let height = be16(seg, 1)?;
                let width = be16(seg, 3)?;
                let n = *seg.get(5).ok_or(ImageError::Truncated)? as usize;
                if seg[0] != 8 || !(n == 1 || n == 3) {
                    return Err(ImageError::Unsupported);
                }
                if width == 0 || height == 0 || width.saturating_mul(height) > MAX_PIXELS {
                    return Err(ImageError::TooLarge);
                }
                let mut comps = Vec::new();
                for c in 0..n {
                    let b = seg.get(6 + c * 3..9 + c * 3).ok_or(ImageError::Truncated)?;
                    let (h, v) = ((b[1] >> 4) as usize, (b[1] & 15) as usize);
                    if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                        return Err(ImageError::Corrupt);
                    }
                    comps.push(Component {
                        id: b[0],
                        h,
                        v,
                        tq: (b[2] & 3) as usize,
                        bw: 0,
                        bh: 0,
                        coefs: Vec::new(),
                        dc_pred: 0,
                        dc_table: 0,
                        ac_table: 0,
                    });
                }
                let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
                let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
                let mcux = width.div_ceil(8 * hmax);
                let mcuy = height.div_ceil(8 * vmax);
                for c in &mut comps {
                    c.bw = mcux * c.h;
                    c.bh = mcuy * c.v;
                    c.coefs = alloc::vec![0; c.bw * c.bh * 64];
                }
                d.frame = Some(Frame {
                    width,
                    height,
                    progressive: marker == 0xc2,
                    hmax,
                    vmax,
                    mcux,
                    mcuy,
                    comps,
                });
            }
            0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => return Err(ImageError::Unsupported),
            0xda => {
                let frame = d.frame.as_mut().ok_or(ImageError::Corrupt)?;
                let n = *seg.first().ok_or(ImageError::Truncated)? as usize;
                let mut comps = Vec::new();
                for i in 0..n {
                    let b = seg.get(1 + i * 2..3 + i * 2).ok_or(ImageError::Truncated)?;
                    let c = frame
                        .comps
                        .iter()
                        .position(|c| c.id == b[0])
                        .ok_or(ImageError::Corrupt)?;
                    frame.comps[c].dc_table = (b[1] >> 4) as usize & 3;
                    frame.comps[c].ac_table = (b[1] & 15) as usize & 3;
                    comps.push(c);
                }
                let tail = seg.get(1 + n * 2..4 + n * 2).ok_or(ImageError::Truncated)?;
                let scan = Scan {
                    comps,
                    ss: tail[0] as usize,
                    se: (tail[1] as usize).min(63),
                    ah: (tail[2] >> 4) as u32,
                    al: (tail[2] & 15) as u32,
                };
                if scan.ss > scan.se {
                    return Err(ImageError::Corrupt);
                }
                match d.decode_scan(data, p + len, &scan) {
                    Ok(next) => {
                        p = next;
                        scans += 1;
                        continue;
                    }
                    // A broken later scan still leaves a usable image.
                    Err(_) if scans > 0 => break,
                    Err(e) => return Err(e),
                }
            }
            _ => {}
        }
        p += len;
    }
    let frame = d.frame.as_ref().ok_or(ImageError::Corrupt)?;
    if scans == 0 {
        return Err(ImageError::Truncated);
    }
    // Inverse DCT of every block into sample planes.
    let mut planes: Vec<(Vec<u8>, usize)> = Vec::new();
    for c in &frame.comps {
        let pw = c.bw * 8;
        let mut plane = alloc::vec![0u8; pw * c.bh * 8];
        let mut out = [0u8; 64];
        let table = idct_table();
        for by in 0..c.bh {
            for bx in 0..c.bw {
                let i = (by * c.bw + bx) * 64;
                idct(&c.coefs[i..i + 64], &d.qt[c.tq], &table, &mut out);
                for y in 0..8 {
                    let row = (by * 8 + y) * pw + bx * 8;
                    plane[row..row + 8].copy_from_slice(&out[y * 8..y * 8 + 8]);
                }
            }
        }
        planes.push((plane, pw));
    }
    let mut image = Image::new(frame.width, frame.height);
    let sample = |c: usize, x: usize, y: usize| -> f32 {
        let comp = &frame.comps[c];
        let (plane, pw) = &planes[c];
        let sx = x * comp.h / frame.hmax;
        let sy = y * comp.v / frame.vmax;
        plane[sy * pw + sx] as f32
    };
    // Adobe transform 0 means RGB stored as is.
    let ycc = frame.comps.len() == 3 && d.adobe_transform != Some(0);
    for y in 0..frame.height {
        for x in 0..frame.width {
            let px = if frame.comps.len() == 1 {
                let g = sample(0, x, y) as u8;
                [g, g, g, 255]
            } else if ycc {
                let (yy, cb, cr) = (
                    sample(0, x, y),
                    sample(1, x, y) - 128.0,
                    sample(2, x, y) - 128.0,
                );
                let r = yy + 1.402 * cr;
                let g = yy - 0.344_136 * cb - 0.714_136 * cr;
                let b = yy + 1.772 * cb;
                let to8 = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u8;
                [to8(r), to8(g), to8(b), 255]
            } else {
                [
                    sample(0, x, y) as u8,
                    sample(1, x, y) as u8,
                    sample(2, x, y) as u8,
                    255,
                ]
            };
            image.set(x, y, px);
        }
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    // `fixtures/make.py` writes each JPEG with ImageMagick and the reference
    // RGB that ImageMagick decodes from it.
    fn check(jpeg: &[u8], reference: &[u8], w: usize, h: usize) {
        let img = decode(jpeg).unwrap();
        assert_eq!((img.width, img.height), (w, h));
        let mut worst = 0;
        let mut total = 0u64;
        for i in 0..w * h {
            for c in 0..3 {
                let d = (img.rgba[i * 4 + c] as i32 - reference[i * 3 + c] as i32).abs();
                worst = worst.max(d);
                total += d as u64;
            }
        }
        let mean = total as f64 / (w * h * 3) as f64;
        // The reference is decoded without "fancy" chroma interpolation, as
        // here; only IDCT rounding differs (measured: mean 0.04, worst 3).
        assert!(mean < 0.2, "mean difference {mean}");
        assert!(worst <= 4, "worst difference {worst}");
    }

    #[test]
    fn baseline_420() {
        check(
            include_bytes!("../fixtures/photo-420.jpg"),
            include_bytes!("../fixtures/photo-420.rgb"),
            61,
            45,
        );
    }

    #[test]
    fn baseline_444_with_restarts() {
        check(
            include_bytes!("../fixtures/photo-444-rst.jpg"),
            include_bytes!("../fixtures/photo-444-rst.rgb"),
            61,
            45,
        );
    }

    #[test]
    fn progressive() {
        check(
            include_bytes!("../fixtures/photo-progressive.jpg"),
            include_bytes!("../fixtures/photo-progressive.rgb"),
            61,
            45,
        );
    }

    #[test]
    fn greyscale() {
        let img = decode(include_bytes!("../fixtures/grey.jpg")).unwrap();
        let reference = include_bytes!("../fixtures/grey.rgb");
        for i in 0..img.width * img.height {
            assert!((img.rgba[i * 4] as i32 - reference[i * 3] as i32).abs() < 12);
        }
    }

    #[test]
    fn damaged_files_are_errors_not_panics() {
        let jpeg = include_bytes!("../fixtures/photo-progressive.jpg");
        for n in (0..jpeg.len()).step_by(7) {
            let _ = decode(&jpeg[..n]);
        }
        let mut bad = jpeg.to_vec();
        for i in (200..bad.len()).step_by(13) {
            bad[i] ^= 0x5a;
        }
        let _ = decode(&bad);
    }
}
