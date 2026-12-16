//! VByte(LEB128 꼴) u32 부호화. 바이트마다 아래 7비트에 값을, 맨 위 비트에 "뒤에 더 있음"을 적는다.
//! 작은 값부터(little-endian) 적으므로 0–127 은 1바이트, 2^28 이상은 5바이트다.
//!
//! [`encode`] 는 늘 가장 짧은 꼴을 낸다. [`decode`] 는 5바이트를 넘거나 u32 를 넘치는 꼴, 중간에 끊긴 꼴을
//! 오류로 본다(가장 짧지 않은 꼴 — 예: `[0x80, 0x00]` — 은 받아들인다).

use std::fmt;

/// 디코딩 오류.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// 값이 끝나기 전에 바이트가 떨어졌다.
    Truncated,
    /// 5바이트째가 u32 범위를 넘거나 뒤에 더 있다고 한다.
    Overflow,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "VByte 값이 중간에 끊겼다"),
            Self::Overflow => write!(f, "VByte 값이 u32 를 넘는다"),
        }
    }
}

impl std::error::Error for Error {}

/// `value` 를 `out` 뒤에 붙인다.
#[inline]
pub fn encode(mut value: u32, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// `value` 의 부호화 길이(1–5).
#[inline]
pub fn encoded_len(value: u32) -> usize {
    match value {
        0..0x80 => 1,
        0x80..0x4000 => 2,
        0x4000..0x20_0000 => 3,
        0x20_0000..0x1000_0000 => 4,
        _ => 5,
    }
}

/// `bytes[*pos..]` 에서 값 하나를 읽고 `*pos` 를 그 뒤로 옮긴다. 오류면 `*pos` 는 정해지지 않는다.
///
/// `inline(always)`: 채점 루프([`crate::index::DocReader::next_doc`])의 가장 뜨거운 함수다. 부르는 곳(필드 블록 읽개
/// 등)이 늘자 `#[inline]` 힌트만으로는 컴파일러가 채점 루프 안에 펴 넣지 않아, 판 1 BM25 질의가 약 10% 느려졌다
/// (MIRACL dev, M-mixed p50 13.8 → 15.0 ms). 힌트를 강제로 바꾸면 12.7 ms 다.
#[inline(always)]
pub fn decode(bytes: &[u8], pos: &mut usize) -> Result<u32, Error> {
    let mut value = 0u32;
    let mut shift = 0u32;
    loop {
        let byte = *bytes.get(*pos).ok_or(Error::Truncated)?;
        *pos += 1;
        if shift == 28 && byte > 0x0F {
            return Err(Error::Overflow);
        }
        value |= u32::from(byte & 0x7F) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
        shift += 7;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn known_encodings() {
        let cases: [(u32, &[u8]); 7] = [
            (0, &[0x00]),
            (1, &[0x01]),
            (127, &[0x7F]),
            (128, &[0x80, 0x01]),
            (300, &[0xAC, 0x02]),
            (16_384, &[0x80, 0x80, 0x01]),
            (u32::MAX, &[0xFF, 0xFF, 0xFF, 0xFF, 0x0F]),
        ];
        for (value, bytes) in cases {
            let mut out = Vec::new();
            encode(value, &mut out);
            assert_eq!(out, bytes, "{value}");
            assert_eq!(encoded_len(value), bytes.len(), "{value}");
            let mut pos = 0;
            assert_eq!(decode(bytes, &mut pos), Ok(value));
            assert_eq!(pos, bytes.len());
        }
    }

    #[test]
    fn malformed_input_is_an_error() {
        let mut pos = 0;
        assert_eq!(decode(&[], &mut pos), Err(Error::Truncated));
        let mut pos = 0;
        assert_eq!(decode(&[0x80, 0x80], &mut pos), Err(Error::Truncated));
        // 5바이트째가 4비트를 넘는다(2^32 이상).
        let mut pos = 0;
        assert_eq!(
            decode(&[0xFF, 0xFF, 0xFF, 0xFF, 0x10], &mut pos),
            Err(Error::Overflow)
        );
        // 5바이트째에 이어짐 비트.
        let mut pos = 0;
        assert_eq!(
            decode(&[0xFF, 0xFF, 0xFF, 0xFF, 0x8F, 0x00], &mut pos),
            Err(Error::Overflow)
        );
    }

    proptest! {
        /// decode ∘ encode = 항등(값 열 전체, 이어 붙인 채로).
        #[test]
        fn roundtrip(values in prop::collection::vec(any::<u32>(), 0..64)) {
            let mut bytes = Vec::new();
            for &v in &values {
                encode(v, &mut bytes);
            }
            prop_assert_eq!(bytes.len(), values.iter().map(|&v| encoded_len(v)).sum::<usize>());
            let mut pos = 0;
            let mut decoded = Vec::new();
            while pos < bytes.len() {
                decoded.push(decode(&bytes, &mut pos).unwrap());
            }
            prop_assert_eq!(decoded, values);
        }

        /// 작은 값 쪽에 몰린 분포(실제 간격·tf 꼴)에서도 같다.
        #[test]
        fn roundtrip_small(values in prop::collection::vec(0u32..300, 0..64)) {
            let mut bytes = Vec::new();
            for &v in &values {
                encode(v, &mut bytes);
            }
            let mut pos = 0;
            for &v in &values {
                prop_assert_eq!(decode(&bytes, &mut pos), Ok(v));
            }
            prop_assert_eq!(pos, bytes.len());
        }

        /// 아무 바이트 열이나 넣어도 panic 하지 않고, 읽은 값은 다시 부호화하면 읽은 길이 이하다.
        #[test]
        fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..16)) {
            let mut pos = 0;
            while pos < bytes.len() {
                let start = pos;
                match decode(&bytes, &mut pos) {
                    Ok(v) => prop_assert!(encoded_len(v) <= pos - start),
                    Err(_) => break,
                }
            }
        }
    }
}
