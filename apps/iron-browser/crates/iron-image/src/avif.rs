//! AVIF: pictures coded with AV1 in the boxes of the HEIF container, with
//! transparency, tiles and turns.

use crate::av1::{self, Picture};
use crate::{Image, ImageError, MAX_PIXELS};
use alloc::vec::Vec;

/// Whether the file declares itself as AVIF.
pub fn is_avif(data: &[u8]) -> bool {
    if data.len() < 16 || &data[4..8] != b"ftyp" {
        return false;
    }
    let size = number(&data[..4]).clamp(16, data.len());
    data[8..size]
        .chunks_exact(4)
        .any(|brand| brand == b"avif" || brand == b"avis")
}

fn number(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .fold(0usize, |v, &b| v.wrapping_shl(8) | usize::from(b))
}

/// Reads the fields of a box. Past its end everything is zero.
#[derive(Clone, Copy)]
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn n(&mut self, bytes: usize) -> usize {
        number(self.bytes(bytes))
    }

    fn bytes(&mut self, bytes: usize) -> &'a [u8] {
        let (head, tail) = self.0.split_at(bytes.min(self.0.len()));
        self.0 = tail;
        head
    }

    /// Text up to a zero.
    fn text(&mut self) -> &'a [u8] {
        let end = self.0.iter().position(|&b| b == 0).unwrap_or(self.0.len());
        let text = self.bytes(end);
        self.bytes(1);
        text
    }
}

/// The boxes inside another one.
impl<'a> Iterator for Reader<'a> {
    type Item = (&'a [u8], Reader<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.len() < 8 {
            return None;
        }
        let whole = self.0.len();
        let mut size = self.n(4);
        let name = self.bytes(4);
        let mut head = 8;
        if size == 1 {
            size = self.n(8);
            head = 16;
        } else if size == 0 {
            size = whole;
        }
        let body = self.bytes(size.checked_sub(head)?);
        Some((name, Reader(body)))
    }
}

/// A picture, or part of one, inside the file.
#[derive(Clone, Default)]
struct Item<'a> {
    id: usize,
    kind: &'a [u8],
    /// Where its bytes are: whether in the `idat` box, start and size.
    extents: Vec<(bool, usize, usize)>,
    properties: Vec<usize>,
}

#[derive(Default)]
struct File<'a> {
    data: &'a [u8],
    inline: &'a [u8],
    primary: usize,
    items: Vec<Item<'a>>,
    /// Kind of reference, from and to.
    references: Vec<(&'a [u8], usize, usize)>,
    properties: Vec<(&'a [u8], Reader<'a>)>,
}

impl<'a> File<'a> {
    fn parse(data: &'a [u8]) -> Result<Self, ImageError> {
        let mut file = Self {
            data,
            ..Self::default()
        };
        let (_, mut meta) = Reader(data)
            .find(|b| b.0 == b"meta")
            .ok_or(ImageError::Unsupported)?;
        meta.bytes(4);
        for (name, mut body) in meta {
            match name {
                b"pitm" => {
                    let version = body.n(4) >> 24;
                    file.primary = body.n(if version == 0 { 2 } else { 4 });
                }
                b"idat" => file.inline = body.0,
                b"iloc" => file.locations(body),
                b"iinf" => {
                    let version = body.n(4) >> 24;
                    body.bytes(if version == 0 { 2 } else { 4 });
                    for (_, mut entry) in body {
                        let version = entry.n(4) >> 24;
                        let id = entry.n(if version < 3 { 2 } else { 4 });
                        entry.bytes(2);
                        let kind = entry.bytes(4);
                        file.item(id).kind = kind;
                    }
                }
                b"iref" => {
                    let size = if body.n(4) >> 24 == 0 { 2 } else { 4 };
                    for (kind, mut list) in body {
                        let from = list.n(size);
                        for _ in 0..list.n(2) {
                            file.references.push((kind, from, list.n(size)));
                        }
                    }
                }
                b"iprp" => {
                    for (name, body) in body {
                        match name {
                            b"ipco" => file.properties = body.collect(),
                            b"ipma" => file.associations(body),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(file)
    }

    fn item(&mut self, id: usize) -> &mut Item<'a> {
        let at = self.items.iter().position(|i| i.id == id);
        let at = at.unwrap_or_else(|| {
            self.items.push(Item {
                id,
                ..Item::default()
            });
            self.items.len() - 1
        });
        &mut self.items[at]
    }

    fn locations(&mut self, mut body: Reader<'a>) {
        let version = body.n(4) >> 24;
        let sizes = body.n(2);
        let nibble = |i: usize| sizes >> (12 - 4 * i) & 15;
        let index = if version > 0 { nibble(3) } else { 0 };
        let count = body.n(if version < 2 { 2 } else { 4 });
        for _ in 0..count.min(4096) {
            let id = body.n(if version < 2 { 2 } else { 4 });
            let inline = version > 0 && body.n(2) & 15 == 1;
            body.bytes(2);
            let base = body.n(nibble(2));
            let extents = (0..body.n(2).min(4096))
                .map(|_| {
                    body.bytes(index);
                    let start = body.n(nibble(0)).saturating_add(base);
                    (inline, start, body.n(nibble(1)))
                })
                .collect();
            self.item(id).extents = extents;
        }
    }

    fn associations(&mut self, mut body: Reader<'a>) {
        let head = body.n(4);
        let count = body.n(4);
        for _ in 0..count.min(4096) {
            let id = body.n(if head >> 24 == 0 { 2 } else { 4 });
            let list = (0..body.n(1))
                .map(|_| {
                    if head & 1 != 0 {
                        body.n(2) & 0x7fff
                    } else {
                        body.n(1) & 0x7f
                    }
                })
                .collect();
            self.item(id).properties = list;
        }
    }

    fn find(&self, id: usize) -> Result<&Item<'a>, ImageError> {
        self.items
            .iter()
            .find(|i| i.id == id)
            .ok_or(ImageError::Corrupt)
    }

    /// The properties of an item, in the order they apply.
    fn of(&self, item: &Item) -> impl Iterator<Item = (&'a [u8], Reader<'a>)> {
        let list = item
            .properties
            .iter()
            .filter_map(|&i| self.properties.get(i.wrapping_sub(1)).copied());
        list.collect::<Vec<_>>().into_iter()
    }

    fn contents(&self, item: &Item) -> Result<Vec<u8>, ImageError> {
        let mut all = Vec::new();
        for &(inline, start, size) in &item.extents {
            let from = if inline { self.inline } else { self.data };
            let rest = from.get(start..).ok_or(ImageError::Truncated)?;
            let size = if size == 0 { rest.len() } else { size };
            all.extend_from_slice(rest.get(..size).ok_or(ImageError::Truncated)?);
        }
        Ok(all)
    }

    /// The items `id` refers to, or is made of.
    fn referred(&self, kind: &[u8], id: usize) -> impl Iterator<Item = usize> {
        self.references
            .iter()
            .filter(move |r| r.0 == kind && r.1 == id)
            .map(|r| r.2)
    }

    /// The item with the transparency of another.
    fn alpha_of(&self, id: usize) -> Option<&Item<'a>> {
        self.references
            .iter()
            .filter(|r| r.0 == b"auxl" && r.2 == id)
            .filter_map(|r| self.find(r.1).ok())
            .find(|i| {
                self.of(i).any(|(name, mut body)| {
                    body.bytes(4);
                    name == b"auxC" && body.text().ends_with(b"alpha")
                })
            })
    }

    fn picture(&self, item: &Item) -> Result<Picture, ImageError> {
        if item.kind != b"av01" {
            return Err(ImageError::Unsupported);
        }
        let mut stream = Vec::new();
        for (name, mut body) in self.of(item) {
            if name == b"av1C" {
                body.bytes(4);
                stream.extend_from_slice(body.0);
            }
        }
        stream.extend(self.contents(item)?);
        let mut picture = av1::decode(&stream)?;
        for (name, mut body) in self.of(item) {
            if name == b"colr" && body.bytes(4) == b"nclx" {
                picture.primaries = body.n(2) as u32;
                picture.transfer = body.n(2) as u32;
                picture.matrix = body.n(2) as u32;
                picture.full_range = body.n(1) & 0x80 != 0;
            }
        }
        Ok(picture)
    }

    /// Draws an item with `draw`, tile by tile when it is a grid.
    fn draw(
        &self,
        item: &Item,
        draw: &mut dyn FnMut(&Picture, Place, &mut Image),
        into: &mut Option<Image>,
    ) -> Result<(), ImageError> {
        if item.kind != b"grid" {
            let picture = self.picture(item)?;
            let (width, height) = (picture.width, picture.height);
            let image = into.get_or_insert_with(|| Image::new(width, height));
            draw(
                &picture,
                Place {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
                image,
            );
            return Ok(());
        }
        let bytes = self.contents(item)?;
        let mut head = Reader(&bytes);
        head.bytes(1);
        let size = if head.n(1) & 1 != 0 { 4 } else { 2 };
        let (rows, cols) = (head.n(1) + 1, head.n(1) + 1);
        let (width, height) = (head.n(size), head.n(size));
        if width == 0 || height == 0 {
            return Err(ImageError::Corrupt);
        }
        if width.saturating_mul(height) > MAX_PIXELS {
            return Err(ImageError::TooLarge);
        }
        let image = into.get_or_insert_with(|| Image::new(width, height));
        for (i, id) in self
            .referred(b"dimg", item.id)
            .take(rows * cols)
            .enumerate()
        {
            let tile = self.picture(self.find(id)?)?;
            let place = Place {
                x: i % cols * tile.width,
                y: i / cols * tile.height,
                width,
                height,
            };
            draw(&tile, place, image);
        }
        Ok(())
    }
}

/// Where a tile goes and the size of the whole picture.
#[derive(Clone, Copy)]
struct Place {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

/// The main picture as coded, without colour conversion or turns.
pub fn raw(data: &[u8]) -> Result<Picture, ImageError> {
    let file = File::parse(data)?;
    file.picture(file.find(file.primary)?)
}

pub fn decode(data: &[u8]) -> Result<Image, ImageError> {
    let file = File::parse(data)?;
    let item = file.find(file.primary)?;
    let mut image = None;
    file.draw(item, &mut colours, &mut image)?;
    if let Some(alpha) = file.alpha_of(item.id) {
        // A picture whose transparency fails is still worth showing.
        let _ = file.draw(alpha, &mut transparency, &mut image);
    }
    let mut image = image.ok_or(ImageError::Corrupt)?;
    for (name, mut body) in file.of(item) {
        match name {
            b"clap" => image = crop(image, body),
            b"irot" => {
                for _ in 0..body.n(1) & 3 {
                    image = turn(&image);
                }
            }
            b"imir" => mirror(&mut image, body.n(1) & 1 != 0),
            _ => {}
        }
    }
    Ok(image)
}

fn crop(image: Image, mut body: Reader) -> Image {
    let mut ratio = || {
        let (n, d) = (body.n(4) as u32 as i32, body.n(4) as u32 as i32);
        (i64::from(n), i64::from(d.max(1)))
    };
    let (w, h, x, y) = (ratio(), ratio(), ratio(), ratio());
    let (width, height) = ((w.0 / w.1) as usize, (h.0 / h.1) as usize);
    if width == 0 || height == 0 || width > image.width || height > image.height {
        return image;
    }
    let start = |whole: usize, part: usize, offset: (i64, i64)| {
        let v = (whole - part) as i64 / 2 + offset.0 / offset.1;
        v.clamp(0, (whole - part) as i64) as usize
    };
    let (left, top) = (start(image.width, width, x), start(image.height, height, y));
    let mut out = Image::new(width, height);
    for (y, row) in out.rgba.chunks_exact_mut(width * 4).enumerate() {
        let at = ((top + y) * image.width + left) * 4;
        row.copy_from_slice(&image.rgba[at..at + width * 4]);
    }
    out
}

/// A quarter turn to the left.
fn turn(image: &Image) -> Image {
    let mut out = Image::new(image.height, image.width);
    for y in 0..out.height {
        for x in 0..out.width {
            out.set(x, y, image.get(image.width - 1 - y, x));
        }
    }
    out
}

fn mirror(image: &mut Image, sideways: bool) {
    let (width, height) = (image.width, image.height);
    if sideways {
        for row in image.rgba.chunks_exact_mut(width * 4) {
            for x in 0..width / 2 {
                for c in 0..4 {
                    row.swap(x * 4 + c, (width - 1 - x) * 4 + c);
                }
            }
        }
    } else {
        for y in 0..height / 2 {
            let (top, bottom) = image.rgba.split_at_mut((height - 1 - y) * width * 4);
            top[y * width * 4..][..width * 4].swap_with_slice(&mut bottom[..width * 4]);
        }
    }
}

fn transparency(p: &Picture, at: Place, image: &mut Image) {
    let max = (1u32 << p.depth) - 1;
    let (low, size) = if p.full_range {
        (0, max)
    } else {
        (16 << (p.depth - 8), 219 << (p.depth - 8))
    };
    let plane = &p.planes[0];
    // The transparency may be coded at another size.
    let (width, height) = (image.width, image.height);
    let place = |i: usize, whole: usize, part: usize| i * whole / part;
    for y in 0..height {
        let from = place(y, at.height, height);
        if from < at.y || from >= at.y + p.height {
            continue;
        }
        let line = &plane.data[(from - at.y) * plane.stride..][..p.width];
        for x in 0..width {
            let from = place(x, at.width, width);
            if let Some(&v) = from.checked_sub(at.x).and_then(|x| line.get(x)) {
                let v = u32::from(v).saturating_sub(low) * 255 + size / 2;
                image.rgba[(y * width + x) * 4 + 3] = (v / size).min(255) as u8;
            }
        }
    }
}

/// Weights of red and blue in the luma of each colour space.
fn weights(matrix: u32) -> (f32, f32) {
    match matrix {
        1 => (0.2126, 0.0722),
        4 => (0.30, 0.11),
        7 => (0.212, 0.087),
        9 | 10 => (0.2627, 0.0593),
        _ => (0.299, 0.114),
    }
}

/// Stretches a line of colour to `out`, twice as many samples when `double`,
/// from the closest line and, for a quarter, the next one.
fn stretch(near: &[u16], far: &[u16], double: bool, out: &mut [i32]) {
    let mix = |i: usize| i32::from(near[i]) * 3 + i32::from(far[i]);
    if !double {
        for (i, o) in out.iter_mut().enumerate() {
            *o = mix(i) * 4;
        }
        return;
    }
    let last = near.len() - 1;
    let mut before = mix(0);
    let mut here = before;
    for (i, pair) in out.chunks_mut(2).enumerate() {
        let after = mix((i + 1).min(last));
        pair[0] = here * 3 + before;
        if let Some(o) = pair.get_mut(1) {
            *o = here * 3 + after;
        }
        (before, here) = (here, after);
    }
}

/// Converts a picture to red, green and blue.
fn colours(p: &Picture, at: Place, image: &mut Image) {
    let width = p.width.min(image.width.saturating_sub(at.x));
    let height = p.height.min(image.height.saturating_sub(at.y));
    if width == 0 || height == 0 {
        return;
    }
    let up = p.depth - 8;
    let max = ((1u32 << p.depth) - 1) as f32;
    let (low, luma, chroma) = if p.full_range {
        (0, 255.0 / max, 255.0 / max)
    } else {
        let unit = (1u32 << up) as f32;
        (16 << up, 255.0 / (219.0 * unit), 255.0 / (224.0 * unit))
    };
    // Sixteen fractional bits; colour lines come multiplied by sixteen.
    let fixed = |v: f32| (v * 65536.0 + if v < 0.0 { -0.5 } else { 0.5 }) as i32;
    let (red, blue) = weights(p.matrix);
    let green = 1.0 - red - blue;
    let ky = fixed(luma);
    let (rv, bu) = (2.0 * (1.0 - red), 2.0 * (1.0 - blue));
    let kc = [rv, -bu * blue / green, -rv * red / green, bu].map(|v| fixed(v * chroma / 16.0));
    let middle = 16 << (p.depth - 1);
    let grey = p.planes.len() == 1;
    let direct = p.matrix == 0 && !grey && p.sub_x == 0;
    let mut u = alloc::vec![middle; width];
    let mut v = alloc::vec![middle; width];
    let clip = |v: i32| (v >> 16).clamp(0, 255) as u8;
    for y in 0..height {
        if !grey {
            let row = y >> p.sub_y;
            let other = match (p.sub_y, y & 1) {
                (0, _) => row,
                (_, 0) => row.saturating_sub(1),
                _ => (row + 1).min((p.height - 1) >> 1),
            };
            let cols = (p.width + p.sub_x) >> p.sub_x;
            for (plane, out) in [(&p.planes[1], &mut u), (&p.planes[2], &mut v)] {
                let line = |r: usize| &plane.data[r * plane.stride..][..cols];
                stretch(line(row), line(other), p.sub_x == 1, out);
            }
        }
        let line = &p.planes[0].data[y * p.planes[0].stride..][..width];
        let out = &mut image.rgba[((at.y + y) * image.width + at.x) * 4..][..width * 4];
        for (((px, &l), &u), &v) in out.chunks_exact_mut(4).zip(line).zip(&u).zip(&v) {
            let l = (i32::from(l) - low) * ky + 32768;
            let (r, g, b) = if direct {
                let side = |c: i32| (c / 16 - low) * ky + 32768;
                (side(v), l, side(u))
            } else {
                let (u, v) = (u - middle, v - middle);
                (l + v * kc[0], l + u * kc[1] + v * kc[2], l + u * kc[3])
            };
            px.copy_from_slice(&[clip(r), clip(g), clip(b), 255]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: [(&[u8], u64); 5] = [
        (
            include_bytes!("../fixtures/photo.avif"),
            0xe434_cb7e_0735_b29f,
        ),
        (
            include_bytes!("../fixtures/deep.avif"),
            0xaaad_286d_2d4f_22f3,
        ),
        (
            include_bytes!("../fixtures/screen.avif"),
            0x9ef9_26a9_96c8_9d64,
        ),
        (
            include_bytes!("../fixtures/grain.avif"),
            0x5653_d2f9_7cab_bc88,
        ),
        (
            include_bytes!("../fixtures/lossless.avif"),
            0xc301_472d_a30d_cad1,
        ),
    ];
    const GRID: &[u8] = include_bytes!("../fixtures/grid.avif");
    const TURNED: &[u8] = include_bytes!("../fixtures/turned.avif");

    /// The FNV hash of the samples, as another decoder writes them.
    fn hash(p: &Picture) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for (i, plane) in p.planes.iter().enumerate() {
            let (sx, sy) = if i > 0 { (p.sub_x, p.sub_y) } else { (0, 0) };
            for y in 0..(p.height + sy) >> sy {
                for v in &plane.data[y * plane.stride..][..(p.width + sx) >> sx] {
                    for b in &v.to_le_bytes()[..if p.depth > 8 { 2 } else { 1 }] {
                        hash = (hash ^ u64::from(*b)).wrapping_mul(0x100000001b3);
                    }
                }
            }
        }
        hash
    }

    #[test]
    fn samples_match_the_reference_decoder() {
        for (i, (file, expected)) in FILES.into_iter().enumerate() {
            assert!(is_avif(file));
            assert_eq!(hash(&raw(file).unwrap()), expected, "file {i}");
        }
    }

    #[test]
    fn grids_turns_and_transparency_apply() {
        let grid = decode(GRID).unwrap();
        assert_eq!((grid.width, grid.height), (256, 256));
        assert!(grid.rgba.chunks_exact(4).all(|p| p[3] == 255));
        let turned = decode(TURNED).unwrap();
        assert_eq!((turned.width, turned.height), (48, 80));
        let [r, g, b, a] = turned.get(20, 20);
        assert!(r > 250 && g < 5 && b < 5 && a.abs_diff(128) < 3);
    }

    #[test]
    fn damaged_files_never_panic() {
        let mut seed = 1u32;
        let mut random = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as usize % n
        };
        let rounds = option_env!("AVIF_ROUNDS").map_or(60, |n| n.parse().unwrap());
        for file in FILES.map(|f| f.0).into_iter().chain([GRID, TURNED]) {
            for _ in 0..rounds {
                let mut bad = file.to_vec();
                for _ in 0..1 + random(4) {
                    let at = random(bad.len());
                    bad[at] = random(256) as u8;
                }
                if random(4) == 0 {
                    bad.truncate(random(bad.len()));
                }
                let _ = decode(&bad);
            }
        }
    }
}
