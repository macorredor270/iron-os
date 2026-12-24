use super::*;

// libvpx-vp9 output (IVF) of synthetic patterns: odd size, and two tile columns.
const SMALL: &[u8] = include_bytes!("../tests/small-65x37.ivf");
const WIDE: &[u8] = include_bytes!("../tests/tiles-530x18.ivf");
// Two passes with alternate reference frames.
const ALTREF: &[u8] = include_bytes!("../tests/altref-66x38.ivf");
const LOSSLESS: &[u8] = include_bytes!("../tests/lossless-34x18.ivf");
// Inter frames that change size every eight frames.
const SCALED: &[u8] = include_bytes!("../tests/scaled-80x48.ivf");
// Segments with their own quantizer, filter level, skip and reference.
const SEGMENTS: &[u8] = include_bytes!("../tests/segments-80x48.ivf");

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

/// FNV-1a of the planes of every shown frame.
fn hash(stream: &[u8]) -> u64 {
    let mut decoder = Decoder::new();
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for packet in packets(stream) {
        for f in decoder.decode(packet).unwrap() {
            for &b in f.y.iter().chain(&f.u).chain(&f.v) {
                h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    h
}

// The expected values hash the raw yuv420p output of libvpx-vp9 (ffmpeg).
#[test]
fn matches_the_reference_output() {
    assert_eq!(hash(SMALL), 0xd511_d647_bd7a_e96c);
    assert_eq!(hash(WIDE), 0x5948_fe2a_2d6b_f730);
    assert_eq!(hash(ALTREF), 0xb9ce_d03c_809d_69ac);
    assert_eq!(hash(LOSSLESS), 0xd570_6b5e_cfb3_5e13);
    assert_eq!(hash(SCALED), 0x084b_e4c6_d840_3c04);
    assert_eq!(hash(SEGMENTS), 0xd0d1_15a2_bff2_f0ac);
}

#[test]
fn damaged_input_never_panics() {
    let mut decoder = Decoder::new();
    for packet in [SMALL, ALTREF, SCALED].into_iter().flat_map(packets) {
        let n = packet.len();
        for end in (0..n.min(48)).chain((48..=n).step_by(41)) {
            let _ = decoder.decode(&packet[..end]);
        }
        let mut bytes = packet.to_vec();
        // Bit flips over the headers, the superframe index and the tile data.
        for i in (0..n.min(48))
            .chain((48..n).step_by(97))
            .chain(n.saturating_sub(34)..n)
        {
            for bit in 0..8 {
                bytes[i] ^= 1 << bit;
                let _ = decoder.decode(&bytes);
                bytes[i] ^= 1 << bit;
            }
        }
        // Carry on with the intact packet, so later ones have references.
        let _ = decoder.decode(packet);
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
