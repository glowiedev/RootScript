//! Small text-to-bytes decoders used by IDL values and literals.

/// Decodes a base58 Solana address into its 32 bytes.
pub fn decode_address(text: &str) -> Option<[u8; 32]> {
    // The length check keeps absurdly long strings away from the decoder.
    if !(32..=44).contains(&text.len()) {
        return None;
    }
    let bytes = bs58::decode(text).into_vec().ok()?;
    bytes.try_into().ok()
}

pub fn decode_base58(text: &str) -> Option<Vec<u8>> {
    bs58::decode(text).into_vec().ok()
}

/// Decodes hexadecimal text. An optional `0x` prefix is accepted.
pub fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.strip_prefix("0x").unwrap_or(text);
    if text.len() % 2 != 0 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

/// Decodes standard or URL-safe base64, with or without padding.
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in text.trim_end_matches('=').bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    // Leftover bits must be zero padding, and a single stray character is
    // never valid.
    (buffer == 0 && text.trim_end_matches('=').len() % 4 != 1).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_addresses() {
        assert_eq!(decode_address("11111111111111111111111111111111"), Some([0; 32]));
        let memo = decode_address("MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr").unwrap();
        // The same words the RootBit compiler pins for this address.
        assert_eq!(u64::from_le_bytes(memo[0..8].try_into().unwrap()), 0x62129995a534a05);
        assert_eq!(u64::from_le_bytes(memo[24..32].try_into().unwrap()), 0x8d44054140a81fe4);
        assert_eq!(decode_address("Memo"), None);
        assert_eq!(decode_address("MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcH0"), None);
        assert_eq!(decode_address("MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHrr"), None);
    }

    #[test]
    fn decodes_hex_and_base64() {
        assert_eq!(decode_hex("0xdeadBEEF"), Some(vec![0xde, 0xad, 0xbe, 0xef]));
        assert_eq!(decode_hex("abc"), None);
        assert_eq!(decode_base64("SGVsbG8="), Some(b"Hello".to_vec()));
        assert_eq!(decode_base64("SGVsbG8"), Some(b"Hello".to_vec()));
        assert_eq!(decode_base64("_-8="), Some(vec![0xff, 0xef]));
        assert_eq!(decode_base64("S"), None);
        assert_eq!(decode_base64("SG!s"), None);
    }
}
