//! IRON OS text handling: UTF-8, UTF-16 and terminal column widths.
//! Every routine works on caller-provided buffers; no heap is required.

pub mod utf16;
pub mod utf8;
pub mod width;

/// Known-answer self-test, runnable on every architecture at boot.
pub fn self_test() -> bool {
    // "ñ€😀": 2-, 3- and 4-byte UTF-8; the emoji is a UTF-16 surrogate pair.
    const TEXT: &[u8] = b"\xc3\xb1\xe2\x82\xac\xf0\x9f\x98\x80";
    const UNITS: [u16; 4] = [0x00f1, 0x20ac, 0xd83d, 0xde00];

    let mut units = [0u16; 4];
    let Ok(count) = utf16::from_utf8(TEXT, &mut units) else {
        return false;
    };
    if count != 4 || units != UNITS {
        return false;
    }
    let mut bytes = [0u8; 9];
    let Ok(length) = utf16::to_utf8(&units, &mut bytes) else {
        return false;
    };
    if length != TEXT.len() || bytes != *TEXT {
        return false;
    }

    // Malformed input must be rejected.
    let rejects = [
        &b"\xc0\xaf"[..],         // overlong
        &b"\xed\xa0\x80"[..],     // surrogate
        &b"\xf4\x90\x80\x80"[..], // > U+10FFFF
        &b"\xe2\x82"[..],         // truncated
    ];
    if rejects.iter().any(|input| utf8::validate(input).is_ok()) {
        return false;
    }
    if utf16::to_utf8(&[0xd800], &mut bytes).is_ok() {
        return false;
    }

    let Ok(text) = utf8::to_str(TEXT) else {
        return false;
    };
    width::str_width(text) == 4 && width::char_width('日') == 2
}
