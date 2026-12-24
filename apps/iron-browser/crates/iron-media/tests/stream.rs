//! The demuxers, the store and the player over small files of `ffmpeg`.

use iron_media::{Buffer, Container, Demuxer, Event, Picture, Player, TrackKind, VideoDecoder};

const WEBM: &[u8] = include_bytes!("data/av.webm");
const MP4: &[u8] = include_bytes!("data/video.mp4");

fn filled(container: Container, data: &[u8], chunk: usize) -> Buffer {
    let mut buffer = Buffer::new(container);
    for piece in data.chunks(chunk) {
        buffer.append(piece).unwrap();
    }
    buffer
}

#[test]
fn both_containers_in_pieces_of_any_size() {
    for (container, data) in [(Container::WebM, WEBM), (Container::Mp4, MP4)] {
        assert_eq!(Container::sniff(data), Some(container));
        for chunk in [1, 7, 4096] {
            let buffer = filled(container, data, chunk);
            let (track, samples) = buffer.video().unwrap();
            assert_eq!((track.width, track.height), (32, 24));
            assert!(track.codec == "vp9" || track.codec.starts_with("vp09.00."));
            assert_eq!(samples.len(), 10, "{container:?} {chunk}");
            assert!(samples[0].keyframe && samples[5].keyframe && !samples[1].keyframe);
            let ranges = buffer.buffered(true);
            assert_eq!(ranges.len(), 1);
            assert!(ranges[0].0 < 50_000 && ranges[0].1 > 900_000, "{ranges:?}");
        }
    }
    let audio = filled(Container::WebM, WEBM, 100);
    assert!(
        audio
            .tracks
            .iter()
            .any(|t| t.kind == TrackKind::Audio && t.codec == "opus")
    );
}

#[test]
fn hostile_input_ends_in_errors_not_panics() {
    for (container, data) in [(Container::WebM, WEBM), (Container::Mp4, MP4)] {
        for i in 0..data.len() {
            let mut bad = data.to_vec();
            bad[i] ^= 0xFF;
            for data in [&bad[..], &data[..i]] {
                let mut out: Vec<Event> = Vec::new();
                let _ = Demuxer::new(container).push(data, &mut out);
            }
        }
    }
}

#[test]
fn remove_append_again_and_offsets() {
    let mut buffer = filled(Container::Mp4, MP4, 4096);
    let bytes = buffer.bytes;
    // Also what hangs from the keyframe that goes.
    buffer.remove(0, 100_000);
    assert_eq!(buffer.video().unwrap().1.len(), 5);
    assert_eq!(buffer.buffered(false)[0].0, 500_000);
    buffer.abort();
    buffer.append(MP4).unwrap();
    assert_eq!((buffer.video().unwrap().1.len(), buffer.bytes), (10, bytes));
    buffer.offset = 1_000_000;
    buffer.append(MP4).unwrap();
    assert_eq!(buffer.buffered(false), [(0, 2_000_000)]);
    buffer.evict(2_000_000 + 3_000_000, usize::MAX);
    assert!(buffer.bytes < bytes);
}

/// Counts what reaches it; `skipped` pictures are not converted.
#[derive(Default)]
struct Fake(u8);

impl VideoDecoder for Fake {
    fn decode(&mut self, _: &[u8]) -> Result<Vec<Picture>, ()> {
        self.0 += 1;
        Ok(vec![Picture {
            width: 1,
            height: 1,
            rgba: vec![self.0, 0, 0, 255],
        }])
    }
    fn reset(&mut self) {
        self.0 = 0;
    }
}

#[test]
fn the_player_follows_the_clock_and_drops_what_is_late() {
    let buffer = filled(Container::Mp4, MP4, 4096);
    let samples = buffer.video().unwrap().1;
    let mut player = Player::new(Box::new(Fake::default()));
    let red = |p: &Option<(Picture, i64)>| p.as_ref().map(|(p, at)| (p.rgba[0], *at));
    let step = player.step(samples, 0, 4);
    assert_eq!(red(&step.picture), Some((1, 0)));
    assert_eq!((step.next, step.more), (Some(100_000), false));
    // Nothing new is due.
    assert!(player.step(samples, 50_000, 4).picture.is_none());
    // Late past a keyframe: it starts again from there.
    let step = player.step(samples, 700_000, 30);
    assert_eq!(red(&step.picture), Some((3, 700_000)));
    // A seek back starts from the keyframe before.
    player.seek();
    let step = player.step(samples, 200_000, 2);
    assert!(step.more);
    let step = player.step(samples, 200_000, 2);
    assert_eq!(red(&step.picture), Some((3, 200_000)));
}
