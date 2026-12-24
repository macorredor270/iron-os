//! Fragmented MP4: `moov` describes the tracks, each `moof` places the
//! samples of the `mdat` that follows.
// shortcut: the sample tables of an unfragmented file are not read; add them
// if `<video src>` must play ordinary MP4 files.

use crate::{
    Error, Event, MAX_ELEMENT, MAX_TRACKS, Next, Parse, Sample, Track, TrackKind, be, micros,
};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Samples one fragment may list.
const MAX_SAMPLES: usize = 1 << 16;

#[derive(Default, Clone, Copy)]
struct Defaults {
    duration: u32,
    size: u32,
    flags: u32,
}

struct Known {
    id: u64,
    scale: u64,
    defaults: Defaults,
    /// Decode time that follows the last fragment.
    next: i64,
}

/// A sample whose bytes have not arrived.
struct Placed {
    at: u64,
    size: u32,
    sample: Sample,
}

#[derive(Default)]
pub(crate) struct Mp4 {
    tracks: Vec<Known>,
    placed: Vec<Placed>,
}

/// The boxes inside `data`: type and payload.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    core::iter::from_fn(move || {
        let size = be(data.get(..4)?);
        let kind = data.get(4..8)?;
        let (size, head) = match size {
            0 => (data.len() as u64, 8),
            1 => (be(data.get(8..16)?), 16),
            n => (n, 8),
        };
        let size = usize::try_from(size).ok()?;
        let body = data.get(head..size)?;
        data = &data[size..];
        Some((kind, body))
    })
}

fn child<'a>(data: &'a [u8], kind: &[u8]) -> Option<&'a [u8]> {
    boxes(data).find(|b| b.0 == kind).map(|b| b.1)
}

/// Reads fields off the front of a box; past the end they are zero and the
/// reader says so.
struct Fields<'a>(&'a [u8], bool);

impl Fields<'_> {
    fn take(&mut self, n: usize) -> u64 {
        match self.0.get(..n) {
            Some(bytes) => {
                self.0 = &self.0[n..];
                be(bytes)
            }
            None => {
                self.1 = true;
                0
            }
        }
    }

    fn u32(&mut self) -> u32 {
        self.take(4) as u32
    }
}

impl Parse for Mp4 {
    fn reset(&mut self) {
        self.placed = Vec::new();
    }

    fn parse(&mut self, data: &[u8], at: u64, out: &mut Vec<Event>) -> Result<Next, Error> {
        let mut head = Fields(data, false);
        let mut size = u64::from(head.u32());
        let kind = head.take(4) as u32;
        let mut len = 8;
        if size == 1 {
            size = head.take(8);
            len = 16;
        }
        if head.1 {
            return Ok(Next::Wait);
        }
        let body_size = size.checked_sub(len as u64).ok_or(Error)?;
        let kind = kind.to_be_bytes();
        if !matches!(&kind, b"moov" | b"moof" | b"mdat") {
            return Ok(Next::Took(len, body_size));
        }
        if body_size > MAX_ELEMENT as u64 {
            return Err(Error);
        }
        let end = len + body_size as usize;
        let Some(body) = data.get(len..end) else {
            return Ok(Next::Wait);
        };
        match &kind {
            b"moov" => self.moov(body, out)?,
            b"moof" => self.moof(body, at)?,
            _ => self.mdat(body, at.saturating_add(len as u64), out),
        }
        Ok(Next::Took(end, 0))
    }
}

impl Mp4 {
    fn moov(&mut self, moov: &[u8], out: &mut Vec<Event>) -> Result<(), Error> {
        let mut movie = (1, 0);
        if let Some(header) = child(moov, b"mvhd") {
            let mut f = Fields(header, false);
            let wide = f.take(1) == 1;
            f.take(3);
            let n = if wide { 8 } else { 4 };
            f.take(2 * n);
            movie = (u64::from(f.u32()), f.take(n));
        }
        let mvex = child(moov, b"mvex").unwrap_or_default();
        if let Some(mehd) = child(mvex, b"mehd") {
            let mut f = Fields(mehd, false);
            let wide = f.take(1) == 1;
            f.take(3);
            movie.1 = f.take(if wide { 8 } else { 4 });
        }
        let mut tracks = Vec::new();
        self.tracks.clear();
        self.placed.clear();
        for (_, trak) in boxes(moov).filter(|b| b.0 == b"trak") {
            let (track, scale) = trak_of(trak).ok_or(Error)?;
            if tracks.len() == MAX_TRACKS {
                return Err(Error);
            }
            let mut defaults = Defaults::default();
            for (_, trex) in boxes(mvex).filter(|b| b.0 == b"trex") {
                let mut f = Fields(trex, false);
                f.u32();
                if u64::from(f.u32()) == track.id {
                    f.u32();
                    defaults = Defaults {
                        duration: f.u32(),
                        size: f.u32(),
                        flags: f.u32(),
                    };
                }
            }
            self.tracks.push(Known {
                id: track.id,
                scale,
                defaults,
                next: 0,
            });
            tracks.push(track);
        }
        // All ones means unknown.
        let known = movie.1 > 0 && movie.1 != u64::from(u32::MAX) && movie.1 < 1 << 62;
        let duration = known.then(|| micros(movie.1 as i64, movie.0));
        out.push(Event::Init { tracks, duration });
        Ok(())
    }

    fn moof(&mut self, moof: &[u8], start: u64) -> Result<(), Error> {
        self.placed.clear();
        // Where the data of the previous run ends.
        let mut end = start;
        for (_, traf) in boxes(moof).filter(|b| b.0 == b"traf") {
            let tfhd = child(traf, b"tfhd").ok_or(Error)?;
            let mut f = Fields(tfhd, false);
            let flags = f.u32() & 0xFF_FFFF;
            let id = u64::from(f.u32());
            let Some(track) = self.tracks.iter_mut().find(|t| t.id == id) else {
                continue;
            };
            let mut base = if flags & 0x2_0000 != 0 { start } else { end };
            if flags & 1 != 0 {
                base = f.take(8);
            }
            if flags & 2 != 0 {
                f.u32();
            }
            let mut defaults = track.defaults;
            if flags & 8 != 0 {
                defaults.duration = f.u32();
            }
            if flags & 0x10 != 0 {
                defaults.size = f.u32();
            }
            if flags & 0x20 != 0 {
                defaults.flags = f.u32();
            }
            let mut time = track.next;
            if let Some(tfdt) = child(traf, b"tfdt") {
                let mut f = Fields(tfdt, false);
                let wide = f.take(1) == 1;
                f.take(3);
                time = f.take(if wide { 8 } else { 4 }).min(1 << 60) as i64;
            }
            let mut at = base;
            for (_, trun) in boxes(traf).filter(|b| b.0 == b"trun") {
                let mut f = Fields(trun, false);
                let word = f.u32();
                let flags = word & 0xFF_FFFF;
                let count = f.u32() as usize;
                if count > MAX_SAMPLES - self.placed.len().min(MAX_SAMPLES) {
                    return Err(Error);
                }
                if flags & 1 != 0 {
                    let offset = i64::from(f.u32() as i32);
                    at = base.saturating_add_signed(offset);
                }
                let first = (flags & 4 != 0).then(|| f.u32());
                for i in 0..count {
                    let mut field = |bit, or| if flags & bit != 0 { f.u32() } else { or };
                    let duration = field(0x100, defaults.duration);
                    let size = field(0x200, defaults.size);
                    let given = field(0x400, defaults.flags);
                    let shift = field(0x800, 0) as i32;
                    if f.1 {
                        return Err(Error);
                    }
                    let kind = first.filter(|_| i == 0).unwrap_or(given);
                    let dts = micros(time, track.scale);
                    self.placed.push(Placed {
                        at,
                        size,
                        sample: Sample {
                            track: id,
                            pts: micros(time.saturating_add(i64::from(shift)), track.scale),
                            dts,
                            duration: micros(i64::from(duration), track.scale),
                            keyframe: kind & 0x1_0000 == 0,
                            data: Vec::new(),
                        },
                    });
                    at = at.saturating_add(u64::from(size));
                    time = time.saturating_add(i64::from(duration));
                }
            }
            track.next = time;
            end = at;
        }
        Ok(())
    }

    fn mdat(&mut self, body: &[u8], start: u64, out: &mut Vec<Event>) {
        // Runs may not overlap into more bytes than there are.
        let mut budget = body.len();
        for mut placed in self.placed.drain(..) {
            let from = placed
                .at
                .checked_sub(start)
                .and_then(|n| usize::try_from(n).ok());
            let size = placed.size as usize;
            let Some(data) = from.and_then(|from| body.get(from..from.checked_add(size)?)) else {
                continue;
            };
            let Some(left) = budget.checked_sub(size) else {
                break;
            };
            budget = left;
            placed.sample.data = data.to_vec();
            out.push(Event::Sample(placed.sample));
        }
    }
}

/// A track and its timescale.
fn trak_of(trak: &[u8]) -> Option<(Track, u64)> {
    // Version 1 has 64-bit dates before the fields wanted.
    let after_dates = |data: &[u8]| {
        let at = if *data.first()? == 1 { 20 } else { 12 };
        Some(be(data.get(at..at + 4)?))
    };
    let mdia = child(trak, b"mdia")?;
    let mut track = Track {
        id: after_dates(child(trak, b"tkhd")?)?,
        kind: match child(mdia, b"hdlr")?.get(8..12)? {
            b"vide" => TrackKind::Video,
            b"soun" => TrackKind::Audio,
            _ => TrackKind::Other,
        },
        codec: String::new(),
        width: 0,
        height: 0,
        private: Vec::new(),
        default_duration: 0,
    };
    let scale = after_dates(child(mdia, b"mdhd")?)?;
    let stsd = child(child(child(mdia, b"minf")?, b"stbl")?, b"stsd")?;
    let (kind, entry) = boxes(stsd.get(8..)?).next()?;
    track.codec = String::from_utf8_lossy(kind).into_owned();
    match track.kind {
        TrackKind::Video => {
            track.width = be(entry.get(24..26)?) as u32;
            track.height = be(entry.get(26..28)?) as u32;
            let inner = entry.get(78..).unwrap_or_default();
            if let Some(config) = child(inner, b"vpcC") {
                track.private = config.to_vec();
                if let Some(&[profile, level, depth]) = config.get(4..7) {
                    let name = String::from_utf8_lossy(kind);
                    track.codec = format!("{name}.{profile:02}.{level:02}.{:02}", depth >> 4);
                }
            } else if let Some(config) = child(inner, b"avcC").or_else(|| child(inner, b"av1C")) {
                track.private = config.to_vec();
            }
        }
        TrackKind::Audio => {
            let inner = entry.get(28..).unwrap_or_default();
            if kind == b"Opus" {
                track.codec = String::from("opus");
                track.private = child(inner, b"dOps").unwrap_or_default().to_vec();
            } else if kind == b"mp4a" {
                track.codec = String::from("mp4a.40.2");
                track.private = child(inner, b"esds").unwrap_or_default().to_vec();
            }
        }
        TrackKind::Other => {}
    }
    Some((track, scale))
}
