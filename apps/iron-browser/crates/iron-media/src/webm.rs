//! WebM/Matroska. `Segment` and `Cluster` are walked into and not kept track
//! of, so an unknown size needs nothing special.

use crate::{Error, Event, MAX_ELEMENT, MAX_TRACKS, Next, Parse, Sample, Track, TrackKind, be};
use alloc::string::String;
use alloc::vec::Vec;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const CLUSTER: u32 = 0x1F43_B675;
const TIMESTAMP: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;

pub(crate) struct WebM {
    /// Nanoseconds per timestamp unit.
    scale: u64,
    duration: f64,
    cluster: u64,
    /// Number, kind and the duration of one of its frames.
    tracks: Vec<(u64, i64)>,
}

impl Default for WebM {
    fn default() -> WebM {
        WebM {
            scale: 1_000_000,
            duration: 0.0,
            cluster: 0,
            tracks: Vec::new(),
        }
    }
}

/// A variable-size integer: its value with and without the length marker,
/// and its length.
fn vint(data: &[u8]) -> Result<Option<(u64, u64, usize)>, Error> {
    let Some(&first) = data.first() else {
        return Ok(None);
    };
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(Error);
    }
    Ok(data.get(..len).map(|bytes| {
        let whole = be(bytes);
        (whole, whole & !(1 << (7 * len)), len)
    }))
}

/// Id, size (`None` when unknown) and header length.
fn header(data: &[u8]) -> Result<Option<(u32, Option<u64>, usize)>, Error> {
    let Some((id, _, a)) = vint(data)? else {
        return Ok(None);
    };
    if a > 4 {
        return Err(Error);
    }
    let Some((_, size, b)) = vint(&data[a..])? else {
        return Ok(None);
    };
    let unknown = size == (1 << (7 * b)) - 1;
    Ok(Some((id as u32, (!unknown).then_some(size), a + b)))
}

/// The children of a master element that is wholly here.
fn children(mut data: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    core::iter::from_fn(move || {
        let (id, size, head) = header(data).ok()??;
        let end = head.checked_add(usize::try_from(size?).ok()?)?;
        let body = data.get(head..end)?;
        data = &data[end..];
        Some((id, body))
    })
}

fn float(data: &[u8]) -> f64 {
    match data.len() {
        4 => f64::from(f32::from_bits(be(data) as u32)),
        8 => f64::from_bits(be(data)),
        _ => 0.0,
    }
}

impl Parse for WebM {
    fn reset(&mut self) {
        self.cluster = 0;
    }

    fn parse(&mut self, data: &[u8], _: u64, out: &mut Vec<Event>) -> Result<Next, Error> {
        let Some((id, size, head)) = header(data)? else {
            return Ok(Next::Wait);
        };
        match id {
            SEGMENT | CLUSTER => return Ok(Next::Took(head, 0)),
            // A new initialization segment starts over.
            EBML => *self = WebM::default(),
            _ => {}
        }
        let size = size.ok_or(Error)?;
        if !matches!(id, INFO | TRACKS | TIMESTAMP | SIMPLE_BLOCK | BLOCK_GROUP) {
            return Ok(Next::Took(head, size));
        }
        if size > MAX_ELEMENT as u64 {
            return Err(Error);
        }
        let end = head + size as usize;
        let Some(body) = data.get(head..end) else {
            return Ok(Next::Wait);
        };
        match id {
            INFO => self.info(body),
            TRACKS => self.tracks(body, out)?,
            TIMESTAMP => self.cluster = be(body),
            SIMPLE_BLOCK => self.block(body, None, None, out)?,
            _ => {
                let (mut block, mut key, mut duration) = (None, true, None);
                for (id, body) in children(body) {
                    match id {
                        0xA1 => block = Some(body),
                        0xFB => key = false,
                        0x9B => duration = Some(be(body)),
                        _ => {}
                    }
                }
                if let Some(block) = block {
                    self.block(block, Some(key), duration, out)?;
                }
            }
        }
        Ok(Next::Took(end, 0))
    }
}

impl WebM {
    fn micros(&self, units: i64) -> i64 {
        let ns = i128::from(units) * i128::from(self.scale);
        (ns / 1000).clamp(-(1 << 60), 1 << 60) as i64
    }

    fn info(&mut self, body: &[u8]) {
        for (id, body) in children(body) {
            match id {
                0x2A_D7B1 => self.scale = be(body).max(1),
                0x4489 => self.duration = float(body),
                _ => {}
            }
        }
    }

    fn tracks(&mut self, body: &[u8], out: &mut Vec<Event>) -> Result<(), Error> {
        let mut tracks = Vec::new();
        self.tracks.clear();
        for (_, entry) in children(body).filter(|c| c.0 == 0xAE) {
            let mut track = Track {
                id: 0,
                kind: TrackKind::Other,
                codec: String::new(),
                width: 0,
                height: 0,
                private: Vec::new(),
                default_duration: 0,
            };
            for (id, body) in children(entry) {
                match id {
                    0xD7 => track.id = be(body),
                    0x83 => {
                        track.kind = match be(body) {
                            1 => TrackKind::Video,
                            2 => TrackKind::Audio,
                            _ => TrackKind::Other,
                        }
                    }
                    0x86 => {
                        track.codec = String::from(match body {
                            b"V_VP9" => "vp9",
                            b"V_VP8" => "vp8",
                            b"V_AV1" => "av01",
                            b"A_OPUS" => "opus",
                            b"A_VORBIS" => "vorbis",
                            b"A_AAC" => "mp4a.40.2",
                            _ => "",
                        })
                    }
                    0x63A2 => track.private = body.to_vec(),
                    0x23_E383 => track.default_duration = (be(body) / 1000).min(1 << 40) as i64,
                    0xE0 => {
                        for (id, body) in children(body) {
                            match id {
                                0xB0 => track.width = be(body).min(1 << 16) as u32,
                                0xBA => track.height = be(body).min(1 << 16) as u32,
                                _ => {}
                            }
                        }
                    }
                    // Compressed or encrypted frames are not undone.
                    0x6D80 => return Err(Error),
                    _ => {}
                }
            }
            if tracks.len() == MAX_TRACKS {
                return Err(Error);
            }
            self.tracks.push((track.id, track.default_duration));
            tracks.push(track);
        }
        let duration = (self.duration > 0.0 && self.duration.is_finite())
            .then(|| self.micros(self.duration as i64));
        out.push(Event::Init { tracks, duration });
        Ok(())
    }

    fn block(
        &mut self,
        data: &[u8],
        key: Option<bool>,
        duration: Option<u64>,
        out: &mut Vec<Event>,
    ) -> Result<(), Error> {
        let (_, number, len) = vint(data)?.ok_or(Error)?;
        let Some(&[a, b, flags]) = data.get(len..len + 3) else {
            return Err(Error);
        };
        let Some(&(_, default)) = self.tracks.iter().find(|t| t.0 == number) else {
            return Ok(());
        };
        let mut rest = &data[len + 3..];
        let time = (self.cluster.min(1 << 60) as i64) + i64::from(i16::from_be_bytes([a, b]));
        let pts = self.micros(time);
        let sizes = lace(flags, &mut rest)?;
        let each = match duration {
            Some(d) => self.micros(d.min(1 << 40) as i64) / sizes.len().max(1) as i64,
            None => default,
        };
        // Without a say from the container, a frame of audio or video; the
        // store corrects it when the next one arrives.
        let each = if each > 0 { each } else { 20_000 };
        for (i, size) in sizes.into_iter().enumerate() {
            let frame = rest.get(..size).ok_or(Error)?;
            rest = &rest[size..];
            let pts = pts.saturating_add(i as i64 * each);
            out.push(Event::Sample(Sample {
                track: number,
                pts,
                dts: pts,
                duration: each,
                keyframe: key.unwrap_or(flags & 0x80 != 0),
                data: frame.to_vec(),
            }));
        }
        Ok(())
    }
}

/// The frame sizes of a block; `rest` is left at the first frame.
fn lace(flags: u8, rest: &mut &[u8]) -> Result<Vec<usize>, Error> {
    let kind = flags >> 1 & 3;
    if kind == 0 {
        return Ok(alloc::vec![rest.len()]);
    }
    let mut byte = || -> Result<u8, Error> {
        let (&first, tail) = rest.split_first().ok_or(Error)?;
        *rest = tail;
        Ok(first)
    };
    let count = usize::from(byte()?) + 1;
    let mut sizes = Vec::with_capacity(count);
    match kind {
        // Xiph: each size is a run of 255 and a remainder.
        1 => {
            for _ in 1..count {
                let mut size = 0usize;
                loop {
                    let b = byte()?;
                    size += usize::from(b);
                    if b < 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
        // EBML: the first size, then signed differences.
        3 => {
            let mut size = 0i64;
            for i in 1..count {
                let (_, value, len) = vint(rest)?.ok_or(Error)?;
                *rest = &rest[len..];
                let value = value as i64;
                size += match i {
                    1 => value,
                    _ => value - ((1i64 << (7 * len - 1)) - 1),
                };
                if !(0..=MAX_ELEMENT as i64).contains(&size) {
                    return Err(Error);
                }
                sizes.push(size as usize);
            }
        }
        _ => {
            if !rest.len().is_multiple_of(count) {
                return Err(Error);
            }
            return Ok(alloc::vec![rest.len() / count; count]);
        }
    }
    let used: usize = sizes.iter().sum();
    sizes.push(rest.len().checked_sub(used).ok_or(Error)?);
    Ok(sizes)
}
