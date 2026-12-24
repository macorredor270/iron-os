//! Video playback without a codec: the WebM and fragmented MP4 demuxers, the
//! sample store behind a `SourceBuffer` and the clocked feeding of a decoder.
//! Times are in microseconds. Input is hostile: nothing here panics, and what
//! is held has a bound.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod buffer;
mod mp4;
mod player;
mod webm;

pub use buffer::{Buffer, Stored};
pub use player::{Player, Step};

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

/// The largest box or EBML element that is gathered before it is read.
const MAX_ELEMENT: usize = 32 << 20;
/// Tracks one stream may declare.
const MAX_TRACKS: usize = 8;

/// A decoded picture, `width * height * 4` bytes of RGBA.
#[derive(Clone, Debug)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub trait VideoDecoder {
    /// Every packet of the stream in order; the pictures it completes.
    #[allow(clippy::result_unit_err)]
    fn decode(&mut self, packet: &[u8]) -> Result<Vec<Picture>, ()>;
    /// A packet whose picture is too late to be shown. Override it to leave
    /// out the conversion to RGBA.
    #[allow(clippy::result_unit_err)]
    fn skip(&mut self, packet: &[u8]) -> Result<(), ()> {
        self.decode(packet).map(|_| ())
    }
    /// Forgets the reference pictures: the next packet is a keyframe.
    fn reset(&mut self);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrackKind {
    Video,
    Audio,
    Other,
}

#[derive(Clone, Debug)]
pub struct Track {
    pub id: u64,
    pub kind: TrackKind,
    /// As in a `codecs=` parameter: `vp9`, `vp09.00.10.08`, `mp4a.40.2`, `opus`.
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub private: Vec<u8>,
    /// Zero when the container does not say.
    pub default_duration: i64,
}

#[derive(Clone, Debug)]
pub struct Sample {
    pub track: u64,
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug)]
pub enum Event {
    /// An initialization segment.
    Init {
        tracks: Vec<Track>,
        duration: Option<i64>,
    },
    Sample(Sample),
}

/// The stream is not what its container says, or is past a limit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Error;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Container {
    WebM,
    Mp4,
}

impl Container {
    /// Tells the two apart by their first bytes.
    pub fn sniff(data: &[u8]) -> Option<Container> {
        if data.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
            return Some(Container::WebM);
        }
        matches!(data.get(4..8), Some(b"ftyp" | b"styp" | b"moov")).then_some(Container::Mp4)
    }
}

/// What one container parser does with the front of the pending bytes.
pub(crate) enum Next {
    /// Not all of it is here yet.
    Wait,
    /// Consumed this many; then drop the second number of bytes unread.
    Took(usize, u64),
}

pub(crate) trait Parse {
    /// `at` is the position of `data` in the whole stream.
    fn parse(&mut self, data: &[u8], at: u64, out: &mut Vec<Event>) -> Result<Next, Error>;
    /// Drops what is half read and keeps the initialization.
    fn reset(&mut self);
}

/// Takes a stream in pieces of any size.
pub struct Demuxer {
    parser: Box<dyn Parse>,
    pending: Vec<u8>,
    skip: u64,
    at: u64,
}

impl Demuxer {
    pub fn new(container: Container) -> Demuxer {
        Demuxer {
            parser: match container {
                Container::WebM => Box::<webm::WebM>::default(),
                Container::Mp4 => Box::<mp4::Mp4>::default(),
            },
            pending: Vec::new(),
            skip: 0,
            at: 0,
        }
    }

    /// Appends to `out` what `data` completes. After an error the stream is
    /// lost until [`Demuxer::reset`].
    pub fn push(&mut self, mut data: &[u8], out: &mut Vec<Event>) -> Result<(), Error> {
        // In pieces, so that what waits stays near one element.
        while !data.is_empty() {
            let drop = self.skip.min(data.len() as u64) as usize;
            self.skip -= drop as u64;
            self.at += drop as u64;
            data = &data[drop..];
            let take = data.len().min(1 << 20);
            self.pending.extend_from_slice(&data[..take]);
            data = &data[take..];
            self.run(out)?;
            if self.pending.len() > MAX_ELEMENT + (1 << 20) {
                return Err(Error);
            }
        }
        Ok(())
    }

    fn run(&mut self, out: &mut Vec<Event>) -> Result<(), Error> {
        let mut used = 0;
        while used < self.pending.len() {
            let drop = self.skip.min((self.pending.len() - used) as u64) as usize;
            if drop > 0 {
                self.skip -= drop as u64;
                used += drop;
                continue;
            }
            let rest = &self.pending[used..];
            match self.parser.parse(rest, self.at + used as u64, out)? {
                Next::Wait => break,
                Next::Took(n, skip) => {
                    if n == 0 && skip == 0 {
                        return Err(Error);
                    }
                    used += n.min(rest.len());
                    self.skip = skip;
                }
            }
        }
        self.pending.drain(..used);
        self.at += used as u64;
        Ok(())
    }

    pub fn reset(&mut self) {
        self.pending = Vec::new();
        self.skip = 0;
        self.parser.reset();
    }
}

/// A big-endian number of up to eight bytes.
pub(crate) fn be(data: &[u8]) -> u64 {
    data.iter().take(8).fold(0, |n, &b| n << 8 | u64::from(b))
}

/// `value` units of `1/scale` seconds, in microseconds.
pub(crate) fn micros(value: i64, scale: u64) -> i64 {
    let us = i128::from(value) * 1_000_000 / i128::from(scale.max(1));
    us.clamp(-(1 << 60), 1 << 60) as i64
}
