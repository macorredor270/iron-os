use super::*;

// libvpx-vp9 output (IVF) of synthetic patterns: odd size, and two tile columns.
const SMALL: &[u8] = include_bytes!("../tests/small-65x37.ivf");
const WIDE: &[u8] = include_bytes!("../tests/tiles-530x18.ivf");

fn packets(ivf: &[u8]) -> Vec<&[u8]> {
    let mut rest = &ivf[32..];
    let mut out = Vec::new();
    while rest.len() >= 12 {
        let n = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        out.push(&rest[12..12 + n]);
        rest = &rest[12 + n..];
    }
    out
}

#[test]
fn parses_every_header_of_real_streams() {
    let mut superframes = 0;
    for (stream, size) in [(SMALL, (65, 37)), (WIDE, (530, 18))] {
        let mut refs: [Option<header::Reference>; 8] = Default::default();
        for packet in packets(stream) {
            let frames = superframe(packet).unwrap();
            superframes += usize::from(frames.len() > 1);
            for data in frames {
                // A one-byte frame is show_existing_frame.
                if data.len() == 1 {
                    continue;
                }
                let h = header::parse(data, &refs).unwrap();
                assert_eq!((h.reference.width, h.reference.height), size);
                for (i, slot) in refs.iter_mut().enumerate() {
                    if h.refresh & (1 << i) != 0 {
                        *slot = Some(h.reference);
                    }
                }
            }
        }
    }
    assert!(superframes > 0, "no superframe in the test streams");
}

#[test]
fn damaged_input_never_panics() {
    let mut decoder = Decoder::new();
    for packet in packets(SMALL) {
        for end in 0..=packet.len() {
            let _ = decoder.decode(&packet[..end]);
        }
        let mut bytes = packet.to_vec();
        // The headers and the superframe index are all that is read.
        let n = bytes.len();
        for i in (0..n.min(32)).chain(n.saturating_sub(34)..n) {
            for bit in 0..8 {
                bytes[i] ^= 1 << bit;
                let _ = decoder.decode(&bytes);
                bytes[i] ^= 1 << bit;
            }
        }
        decoder.reset();
    }
}

#[test]
fn converts_by_range_and_rejects_short_planes() {
    let mut frame = Frame {
        width: 3,
        height: 1,
        y: alloc::vec![16, 235, 126],
        u: alloc::vec![128; 2],
        v: alloc::vec![128; 2],
        y_stride: 3,
        uv_stride: 2,
        color: header::Color {
            space: 2,
            full_range: false,
        },
    };
    let mut out = Vec::new();
    frame.to_rgba(&mut out);
    assert_eq!(out, [0, 0, 0, 255, 255, 255, 255, 255, 128, 128, 128, 255]);
    frame.color.full_range = true;
    frame.to_rgba(&mut out);
    assert_eq!(out[..4], [16, 16, 16, 255]);
    frame.u.pop();
    frame.to_rgba(&mut out);
    assert!(out.is_empty());
}
