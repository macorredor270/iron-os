//! SSH wire-format foundation (RFC 4253).
//! This module only parses bounded plaintext packet framing. It does not
//! implement key exchange, authentication, encryption or a network transport.

pub const MAX_PACKET_SIZE: usize = 256 * 1024;
pub const MIN_PADDING: usize = 4;
/// RFC 4253 section 6: packet_length || padding_length || payload || padding
/// must be a multiple of max(8, cipher block size). Without a cipher it is 8.
pub const MIN_BLOCK_SIZE: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PacketError {
    Truncated,
    InvalidLength,
    InvalidPadding,
    PacketTooLarge,
    OutputTooSmall,
}

pub struct PacketView<'a> {
    pub payload: &'a [u8],
    pub padding: &'a [u8],
}

pub fn parse_packet(input: &[u8]) -> Result<PacketView<'_>, PacketError> {
    if input.len() < 5 {
        return Err(PacketError::Truncated);
    }

    let packet_length = u32::from_be_bytes([input[0], input[1], input[2], input[3]]) as usize;
    if packet_length > MAX_PACKET_SIZE {
        return Err(PacketError::PacketTooLarge);
    }
    if packet_length < 1 + MIN_PADDING {
        return Err(PacketError::InvalidLength);
    }
    if input.len() != packet_length + 4 {
        return Err(PacketError::Truncated);
    }
    if !(packet_length + 4).is_multiple_of(MIN_BLOCK_SIZE) {
        return Err(PacketError::InvalidLength);
    }

    let padding_length = input[4] as usize;
    if padding_length < MIN_PADDING || padding_length > packet_length - 1 {
        return Err(PacketError::InvalidPadding);
    }

    let payload_end = 4 + packet_length - padding_length;
    if payload_end < 5 {
        return Err(PacketError::InvalidLength);
    }

    Ok(PacketView {
        payload: &input[5..payload_end],
        padding: &input[payload_end..],
    })
}

pub fn encode_packet(
    payload: &[u8],
    padding: &[u8],
    output: &mut [u8],
) -> Result<usize, PacketError> {
    if padding.len() < MIN_PADDING || padding.len() > u8::MAX as usize {
        return Err(PacketError::InvalidPadding);
    }

    let packet_length = 1usize
        .checked_add(payload.len())
        .and_then(|length| length.checked_add(padding.len()))
        .ok_or(PacketError::PacketTooLarge)?;

    if packet_length > MAX_PACKET_SIZE || packet_length > u32::MAX as usize {
        return Err(PacketError::PacketTooLarge);
    }

    let total = packet_length + 4;
    if !total.is_multiple_of(MIN_BLOCK_SIZE) {
        return Err(PacketError::InvalidPadding);
    }
    if output.len() < total {
        return Err(PacketError::OutputTooSmall);
    }

    output[..4].copy_from_slice(&(packet_length as u32).to_be_bytes());
    output[4] = padding.len() as u8;
    output[5..5 + payload.len()].copy_from_slice(payload);
    output[5 + payload.len()..total].copy_from_slice(padding);
    Ok(total)
}

pub fn self_test() -> bool {
    let payload = [20u8, 0, 0, 0, 12];
    // 4 + 1 + 5 + 6 = 16 bytes: a multiple of the 8-byte minimum block.
    let padding = [0xA5u8; 6];
    let mut encoded = [0u8; 64];

    let Ok(length) = encode_packet(&payload, &padding, &mut encoded) else {
        return false;
    };
    let Ok(decoded) = parse_packet(&encoded[..length]) else {
        return false;
    };

    decoded.payload == payload && decoded.padding == padding
}

#[cfg(test)]
mod tests {
    use super::{PacketError, encode_packet, parse_packet};

    #[test]
    fn rejects_packets_not_aligned_to_the_block_size() {
        let mut output = [0u8; 32];
        // 4 + 1 + 5 + 8 = 18 bytes.
        assert_eq!(
            encode_packet(&[1, 2, 3, 4, 5], &[0; 8], &mut output),
            Err(PacketError::InvalidPadding)
        );
        let misaligned = [0, 0, 0, 14, 8, 1, 2, 3, 4, 5, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            parse_packet(&misaligned).err(),
            Some(PacketError::InvalidLength)
        );
    }

    #[test]
    fn rejects_truncated_oversized_and_bad_padding() {
        assert_eq!(parse_packet(&[0, 0, 0]).err(), Some(PacketError::Truncated));
        assert_eq!(
            parse_packet(&[0, 4, 0, 1, 4]).err(),
            Some(PacketError::PacketTooLarge)
        );
        assert_eq!(
            parse_packet(&[0, 0, 0, 4, 4, 0, 0, 0]).err(),
            Some(PacketError::InvalidLength)
        );
        // padding_length 3 is below the RFC minimum of 4.
        let short_padding = [0, 0, 0, 12, 3, 1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0];
        assert_eq!(
            parse_packet(&short_padding).err(),
            Some(PacketError::InvalidPadding)
        );
        // padding_length larger than the packet itself.
        let long_padding = [0, 0, 0, 12, 200, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            parse_packet(&long_padding).err(),
            Some(PacketError::InvalidPadding)
        );
        // Extra trailing bytes are not silently accepted.
        let mut trailing = [0u8; 17];
        trailing[..4].copy_from_slice(&12u32.to_be_bytes());
        trailing[4] = 4;
        assert_eq!(parse_packet(&trailing).err(), Some(PacketError::Truncated));
    }

    #[test]
    fn encoder_checks_output_capacity() {
        let mut small = [0u8; 15];
        assert_eq!(
            encode_packet(&[1, 2, 3, 4, 5], &[0; 6], &mut small),
            Err(PacketError::OutputTooSmall)
        );
        assert_eq!(
            encode_packet(&[], &[0; 3], &mut small),
            Err(PacketError::InvalidPadding)
        );
    }
}
