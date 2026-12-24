//! Feeds a decoder up to the clock: late pictures are skipped, and a keyframe
//! that is already due is jumped to.

use crate::{Picture, Stored, VideoDecoder};
use alloc::boxed::Box;

/// How far after the clock the first frame may start.
const LEAD: i64 = 500_000;

pub struct Player {
    decoder: Box<dyn VideoDecoder>,
    /// Decode time of the last packet taken.
    taken: Option<i64>,
    need_key: bool,
    /// Packets refused since the last picture.
    pub errors: u32,
}

#[derive(Default)]
pub struct Step {
    /// The picture to show from now, with its time.
    pub picture: Option<(Picture, i64)>,
    /// More is due: call again without waiting.
    pub more: bool,
    /// When the next packet is due.
    pub next: Option<i64>,
}

impl Player {
    pub fn new(decoder: Box<dyn VideoDecoder>) -> Player {
        Player {
            decoder,
            taken: None,
            need_key: false,
            errors: 0,
        }
    }

    pub fn seek(&mut self) {
        self.decoder.reset();
        self.taken = None;
        self.need_key = false;
    }

    /// Brings the picture to time `now`, with at most `budget` packets.
    pub fn step(&mut self, samples: &[Stored], mut now: i64, budget: usize) -> Step {
        let mut step = Step::default();
        let due = samples.partition_point(|s| s.pts <= now);
        let key = match samples[..due].iter().rposition(|s| s.keyframe) {
            Some(key) => key,
            None => match samples.iter().position(|s| s.keyframe) {
                Some(key) if samples[key].pts <= now.saturating_add(LEAD) => {
                    now = samples[key].pts;
                    key
                }
                _ => return step,
            },
        };
        let mut at = match self.taken {
            Some(taken) => samples.partition_point(|s| s.dts <= taken),
            None => key,
        };
        if key > at {
            self.decoder.reset();
            at = key;
        }
        let mut left = budget.max(1);
        while let Some(sample) = samples.get(at).filter(|s| s.pts <= now && left > 0) {
            at += 1;
            left -= 1;
            self.taken = Some(sample.dts);
            if self.need_key && !sample.keyframe {
                continue;
            }
            self.need_key = false;
            let late = left > 0 && samples.get(at).is_some_and(|s| s.pts <= now);
            let result = if late {
                self.decoder.skip(&sample.data)
            } else {
                self.decoder.decode(&sample.data).map(|pictures| {
                    if let Some(picture) = pictures.into_iter().last() {
                        self.errors = 0;
                        step.picture = Some((picture, sample.pts));
                    }
                })
            };
            if result.is_err() {
                self.errors = self.errors.saturating_add(1);
                self.decoder.reset();
                self.need_key = true;
            }
        }
        step.next = samples.get(at).map(|s| s.pts);
        step.more = step.next.is_some_and(|pts| pts <= now);
        step
    }
}
