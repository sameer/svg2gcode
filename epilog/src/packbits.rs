//! TIFF PackBits compression and decompression used by Epilog PCL raster rows.
//!
//! <https://en.wikipedia.org/wiki/PackBits>

/// Encode a raw byte slice using TIFF PackBits, writing into `out` (which is cleared first).
pub fn encode_into(mut data: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(data.len() + (data.len() / 128) + 1);

    while !data.is_empty() {
        let Some((chunk, _)) = data.split_at_checked(data.len().min(128)) else {
            break;
        };
        let consumed = if let [b0, b1, b2, ..] = chunk
            && b0 == b1
            && b1 == b2
        {
            // Repeat run (3..=128 identical bytes)
            let run = chunk.iter().take_while(|&&b| b == *b0).count();
            out.push(1u8.wrapping_sub(run as u8));
            out.push(*b0);
            run
        } else {
            // Literal run up to the next 3-byte repeat (or end of chunk)
            let lit_len = chunk
                .windows(3)
                .position(|w| matches!(w, [a, b, c] if a == b && b == c))
                .unwrap_or(chunk.len());
            if let Some((lit, _)) = chunk.split_at_checked(lit_len) {
                out.push((lit.len() - 1) as u8);
                out.extend_from_slice(lit);
            }
            lit_len
        };
        data = data.get(consumed..).unwrap_or_default();
    }
}

/// Encode a raw byte slice using TIFF PackBits.
#[cfg(test)]
pub fn encode(data: &[u8]) -> Box<[u8]> {
    let mut result = Vec::new();
    encode_into(data, &mut result);
    result.into_boxed_slice()
}

/// Decode a TIFF PackBits byte stream.
///
/// - `0x80` (−128 as `i8`): no-op.
/// - `0x00–0x7F`: literal run — copy next `n + 1` bytes verbatim.
/// - `0x81–0xFF`: repeat run — repeat next byte `1 − n` times.
pub fn decode(data: &[u8]) -> Box<[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(&raw_n) = data.get(i) {
        let n = raw_n as i8;
        i += 1;
        match n {
            -128 => {}
            0..=127 => {
                let count = n as usize + 1;
                let end = (i + count).min(data.len());
                if let Some(slice) = data.get(i..end) {
                    out.extend_from_slice(slice);
                }
                i += count;
            }
            _ => {
                let count = (1i16 - i16::from(n)) as usize;
                if let Some(&byte) = data.get(i) {
                    i += 1;
                    out.resize(out.len() + count, byte);
                }
            }
        }
    }
    out.into_boxed_slice()
}

#[cfg(test)]
mod tests {
    use hegel::{TestCase, generators as gs};

    use super::*;

    #[test]
    fn decode_primitives() {
        // literal run: 3 bytes
        assert_eq!(&*decode(&[0x02, 0xAA, 0xBB, 0xCC]), [0xAA, 0xBB, 0xCC]);
        // repeat run: 0xFF repeated 3 times (0xFE = -2 as i8 -> count = 3)
        assert_eq!(&*decode(&[0xFE, 0xFF]), [0xFF, 0xFF, 0xFF]);
        // no-op
        assert!(decode(&[0x80]).is_empty());
    }

    #[hegel::test]
    fn encode_decode_roundtrip(tc: TestCase) {
        let mut input = Vec::new();
        let segments = tc.draw(gs::integers::<usize>().min_value(0).max_value(16));
        for _ in 0..segments {
            if tc.draw(gs::booleans()) {
                // Repeat run (including > 128 bytes to exercise chunk splitting)
                let byte = tc.draw(gs::integers::<u8>());
                let count = tc.draw(gs::integers::<usize>().min_value(1).max_value(160));
                input.extend(std::iter::repeat_n(byte, count));
            } else {
                let chunk = tc.draw(gs::vecs(gs::integers::<u8>()).max_size(32));
                input.extend_from_slice(&chunk);
            }
        }

        let encoded = encode(&input);
        assert_eq!(&*decode(&encoded), input.as_slice());
    }
}
