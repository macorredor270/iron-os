//! What a `SourceBuffer` holds: the demuxed samples of each track, placed on
//! the presentation timeline.

use crate::{Container, Demuxer, Error, Event, Sample, Track, TrackKind};
use alloc::vec::Vec;

/// Gaps up to this are rounding, not missing media.
const GAP: i64 = 100_000;
/// Samples one buffer may hold, whatever their size.
const MAX_SAMPLES: usize = 200_000;

pub type Stored = Sample;

struct Queue {
    /// In decode order.
    samples: Vec<Stored>,
    /// Frames are dropped until the next keyframe.
    need_key: bool,
}

pub struct Buffer {
    demuxer: Demuxer,
    pub tracks: Vec<Track>,
    queues: Vec<Queue>,
    /// `timestampOffset`.
    pub offset: i64,
    /// `mode = 'sequence'`.
    pub sequence: bool,
    /// Where the next frame of a sequence goes.
    pub group: Option<i64>,
    group_end: i64,
    /// `appendWindowStart` and `appendWindowEnd`.
    pub window: (i64, i64),
    /// Bytes of sample data held.
    pub bytes: usize,
    /// The duration the initialization segment declared.
    pub duration: Option<i64>,
}

fn end_of(sample: &Stored) -> i64 {
    sample.pts.saturating_add(sample.duration)
}

impl Buffer {
    pub fn new(container: Container) -> Buffer {
        Buffer {
            demuxer: Demuxer::new(container),
            tracks: Vec::new(),
            queues: Vec::new(),
            offset: 0,
            sequence: false,
            group: None,
            group_end: 0,
            window: (0, i64::MAX),
            bytes: 0,
            duration: None,
        }
    }

    /// Takes the next piece of the stream; whether it held an initialization
    /// segment.
    pub fn append(&mut self, data: &[u8]) -> Result<bool, Error> {
        let mut events = Vec::new();
        // What was read before an error is kept.
        let result = self.demuxer.push(data, &mut events);
        let mut init = false;
        for event in events {
            match event {
                Event::Init { tracks, duration } => {
                    init = true;
                    self.duration = duration;
                    // A later one (another quality) keeps what is buffered.
                    let same = tracks.len() == self.tracks.len()
                        && tracks
                            .iter()
                            .zip(&self.tracks)
                            .all(|(a, b)| a.kind == b.kind);
                    if !same {
                        if !self.tracks.is_empty() {
                            return Err(Error);
                        }
                        self.queues = tracks
                            .iter()
                            .map(|_| Queue {
                                samples: Vec::new(),
                                need_key: true,
                            })
                            .collect();
                    } else {
                        self.queues.iter_mut().for_each(|q| q.need_key = true);
                    }
                    self.tracks = tracks;
                }
                Event::Sample(sample) => self.add(sample)?,
            }
        }
        result.map(|()| init)
    }

    fn add(&mut self, mut sample: Sample) -> Result<(), Error> {
        let at = self.tracks.iter().position(|t| t.id == sample.track);
        let at = at.ok_or(Error)?;
        if self.sequence
            && let Some(start) = self.group.take()
        {
            self.offset = start.saturating_sub(sample.pts);
        }
        sample.pts = sample.pts.saturating_add(self.offset);
        sample.dts = sample.dts.saturating_add(self.offset);
        let samples: usize = self.queues.iter().map(|q| q.samples.len()).sum();
        let queue = &mut self.queues[at];
        // A little before zero is the decoder's delay, not outside the window.
        if sample.pts < self.window.0.saturating_sub(GAP) || end_of(&sample) > self.window.1 {
            queue.need_key = true;
            return Ok(());
        }
        if queue.need_key && !sample.keyframe {
            return Ok(());
        }
        queue.need_key = false;
        if samples >= MAX_SAMPLES {
            return Err(Error);
        }
        self.group_end = self.group_end.max(end_of(&sample));
        // Frames it replaces go, and those that were decoded from them.
        let cut = sample
            .pts
            .saturating_add(sample.duration - sample.duration / 4);
        let last = queue.samples.last();
        if last.is_some_and(|last| last.dts >= sample.dts || last.pts >= sample.pts) {
            let (mut broken, bytes) = (false, &mut self.bytes);
            let (from, to) = (sample.pts, cut.max(sample.pts.saturating_add(1)));
            queue.samples.retain(|old| {
                let hit = old.pts >= from && old.pts < to;
                broken = hit || broken && !old.keyframe;
                if broken {
                    *bytes -= old.data.len();
                }
                !broken
            });
        }
        let place = queue.samples.partition_point(|old| old.dts <= sample.dts);
        if let Some(previous) = place.checked_sub(1).map(|i| &mut queue.samples[i]) {
            let step = sample.pts.saturating_sub(previous.pts);
            if step > 0 && step < previous.duration.saturating_mul(2).max(GAP) {
                previous.duration = step;
            }
        }
        self.bytes += sample.data.len();
        queue.samples.insert(place, sample);
        Ok(())
    }

    /// `changeType()` to the other container.
    pub fn set_container(&mut self, container: Container) {
        self.demuxer = Demuxer::new(container);
    }

    /// `abort()`: forgets the half-read segment.
    pub fn abort(&mut self) {
        self.demuxer.reset();
        self.queues.iter_mut().for_each(|q| q.need_key = true);
        self.window = (0, i64::MAX);
        if self.sequence {
            self.group = Some(self.group_end);
        }
    }

    pub fn set_sequence(&mut self, sequence: bool) {
        self.sequence = sequence;
        self.group = sequence.then_some(self.group_end);
    }

    /// `remove(start, end)`: also what was decoded from what goes.
    pub fn remove(&mut self, start: i64, end: i64) {
        for queue in &mut self.queues {
            let (mut broken, bytes) = (false, &mut self.bytes);
            queue.samples.retain(|s| {
                let hit = s.pts >= start && s.pts < end;
                broken = hit || broken && !s.keyframe;
                if broken {
                    *bytes -= s.data.len();
                }
                !broken
            });
        }
    }

    /// Frees at least `want` bytes if it can: first what lies well behind
    /// `now`, up to a keyframe, then what lies furthest ahead.
    pub fn evict(&mut self, now: i64, want: usize) {
        let behind = now.saturating_sub(3_000_000);
        let before = self.bytes;
        for queue in &mut self.queues {
            let keep = queue
                .samples
                .iter()
                .rposition(|s| s.keyframe && s.pts <= behind);
            if let Some(keep) = keep {
                for s in queue.samples.drain(..keep) {
                    self.bytes -= s.data.len();
                }
            }
        }
        let far = now.saturating_add(30_000_000);
        while before - self.bytes < want {
            let last = self
                .queues
                .iter_mut()
                .filter(|q| q.samples.last().is_some_and(|s| s.pts > far))
                .max_by_key(|q| q.samples.last().map(|s| s.pts));
            let Some(sample) = last.and_then(|q| q.samples.pop()) else {
                break;
            };
            self.bytes -= sample.data.len();
        }
    }

    /// The samples of the first video track.
    pub fn video(&self) -> Option<(&Track, &[Stored])> {
        let at = self
            .tracks
            .iter()
            .position(|t| t.kind == TrackKind::Video)?;
        Some((&self.tracks[at], &self.queues[at].samples))
    }

    /// `buffered`: what every audio and video track covers. After
    /// `endOfStream` (`ended`) the shorter tracks reach to the end.
    pub fn buffered(&self, ended: bool) -> Vec<(i64, i64)> {
        let highest = self
            .queues
            .iter()
            .flat_map(|q| q.samples.iter().map(end_of))
            .max();
        let mut all: Option<Vec<(i64, i64)>> = None;
        for (track, queue) in self.tracks.iter().zip(&self.queues) {
            if track.kind == TrackKind::Other {
                continue;
            }
            let mut spans: Vec<(i64, i64)> =
                queue.samples.iter().map(|s| (s.pts, end_of(s))).collect();
            spans.sort_unstable();
            let mut ranges: Vec<(i64, i64)> = Vec::new();
            for (start, end) in spans {
                match ranges.last_mut() {
                    Some(last) if start <= last.1.saturating_add(GAP) => last.1 = last.1.max(end),
                    _ => ranges.push((start.max(0), end)),
                }
            }
            if ended && let (Some(last), Some(highest)) = (ranges.last_mut(), highest) {
                last.1 = highest;
            }
            all = Some(match all {
                None => ranges,
                Some(other) => intersect(&other, &ranges),
            });
        }
        all.unwrap_or_default()
    }
}

fn intersect(a: &[(i64, i64)], b: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while let (Some(&x), Some(&y)) = (a.get(i), b.get(j)) {
        let (start, end) = (x.0.max(y.0), x.1.min(y.1));
        if start < end {
            out.push((start, end));
        }
        if x.1 < y.1 { i += 1 } else { j += 1 }
    }
    out
}
