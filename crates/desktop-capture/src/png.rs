//! PNG evidence validation (`src/desktop/png.ts`): complete chunks, CRCs, zlib data and scanline
//! framing are checked before an image is accepted.
#![allow(clippy::result_large_err)]
use flate2::read::ZlibDecoder;
use pacer_foundation::api::{Code, CoreError};
use std::io::Read;

pub const PNG_MAX_BYTES: usize = 16 * 1024 * 1024;
pub const PNG_MAX_DECODED_BYTES: usize = 128 * 1024 * 1024;
const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const INTERLACE_PASSES: [[usize; 4]; 7] = [
    [0, 0, 8, 8],
    [4, 0, 8, 8],
    [0, 4, 4, 8],
    [2, 0, 4, 4],
    [0, 2, 2, 4],
    [1, 0, 2, 2],
    [0, 1, 1, 2],
];

fn crc_table() -> &'static [u32; 256] {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (value, slot) in table.iter_mut().enumerate() {
            let mut crc = value as u32;
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    0xedb8_8320 ^ (crc >> 1)
                } else {
                    crc >> 1
                };
            }
            *slot = crc;
        }
        table
    })
}

fn crc32(bytes: &[u8]) -> u32 {
    let table = crc_table();
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc = table[((crc ^ u32::from(*byte)) & 255) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

fn bad() -> CoreError {
    CoreError::new(Code::InvalidInput, "Invalid or unsupported capture PNG")
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    let chunk: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(chunk))
}

/// `/^[A-Za-z]{2}[A-Z][A-Za-z]$/`.
fn chunk_type_ok(kind: &[u8]) -> bool {
    kind.len() == 4
        && kind[0].is_ascii_alphabetic()
        && kind[1].is_ascii_alphabetic()
        && kind[2].is_ascii_uppercase()
        && kind[3].is_ascii_alphabetic()
}

fn depth_allowed(color: u8, depth: u8) -> bool {
    match color {
        0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(depth, 8 | 16),
        3 => matches!(depth, 1 | 2 | 4 | 8),
        _ => false,
    }
}

/// Validates `input` and returns its width and height.
pub fn validate_png(input: &[u8]) -> Result<(u32, u32), CoreError> {
    if input.len() > PNG_MAX_BYTES {
        return Err(CoreError::new(Code::TooLarge, "Capture exceeds 16 MiB"));
    }
    if input.len() < 45 || input[..8] != SIGNATURE {
        return Err(bad());
    }
    let (mut width, mut height, mut depth, mut color, mut interlace) =
        (0u32, 0u32, 0u8, 255u8, 0u8);
    let (mut ended, mut seen_data, mut data_ended, mut palette) = (false, false, false, false);
    let mut data: Vec<u8> = Vec::new();
    let mut offset = 8usize;
    while offset < input.len() {
        if offset + 12 > input.len() {
            return Err(bad());
        }
        let length = be32(input, offset).ok_or_else(bad)? as usize;
        let end = offset + 12 + length;
        if end > input.len() {
            return Err(bad());
        }
        let kind = &input[offset + 4..offset + 8];
        if !chunk_type_ok(kind) {
            return Err(bad());
        }
        if crc32(&input[offset + 4..end - 4]) != be32(input, end - 4).ok_or_else(bad)? {
            return Err(bad());
        }
        let payload = &input[offset + 8..end - 4];
        if width == 0 && kind != b"IHDR" {
            return Err(bad());
        }
        match kind {
            b"IHDR" => {
                if offset != 8 || length != 13 || width != 0 {
                    return Err(bad());
                }
                width = be32(payload, 0).ok_or_else(bad)?;
                height = be32(payload, 4).ok_or_else(bad)?;
                (depth, color, interlace) = (payload[8], payload[9], payload[12]);
                if width == 0
                    || height == 0
                    || width > 16384
                    || height > 16384
                    || payload[10] != 0
                    || payload[11] != 0
                    || interlace > 1
                    || !depth_allowed(color, depth)
                {
                    return Err(bad());
                }
            }
            b"PLTE" => {
                if seen_data
                    || palette
                    || length == 0
                    || !length.is_multiple_of(3)
                    || length > 768
                    || color == 0
                    || color == 4
                {
                    return Err(bad());
                }
                palette = true;
            }
            b"IDAT" => {
                if data_ended || (color == 3 && !palette) {
                    return Err(bad());
                }
                seen_data = true;
                data.extend_from_slice(payload);
            }
            b"IEND" => {
                if length != 0 || !seen_data || end != input.len() {
                    return Err(bad());
                }
                ended = true;
            }
            _ => {
                // An unknown critical chunk (uppercase first letter) is refused.
                if kind[0].is_ascii_uppercase() {
                    return Err(bad());
                }
                if seen_data {
                    data_ended = true;
                }
            }
        }
        offset = end;
    }
    if !ended {
        return Err(bad());
    }
    let channels: usize = match color {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        _ => 4,
    };
    let (w, h) = (width as usize, height as usize);
    let passes: &[[usize; 4]] = if interlace == 1 {
        &INTERLACE_PASSES
    } else {
        &[[0, 0, 1, 1]]
    };
    let mut rows: Vec<(usize, usize)> = Vec::new();
    let mut expected = 0usize;
    for [x, y, dx, dy] in passes {
        let columns = w.saturating_sub(*x).div_ceil(*dx);
        let count = h.saturating_sub(*y).div_ceil(*dy);
        if columns == 0 || count == 0 {
            continue;
        }
        let row_bytes = (columns * channels * usize::from(depth)).div_ceil(8);
        rows.push((row_bytes, count));
        expected += (row_bytes + 1) * count;
    }
    if expected > PNG_MAX_DECODED_BYTES {
        return Err(CoreError::new(
            Code::TooLarge,
            "Decoded capture exceeds 128 MiB",
        ));
    }
    // At most one byte past the expected size: a longer stream cannot match.
    let mut decoded = Vec::with_capacity(expected.min(1 << 20));
    ZlibDecoder::new(data.as_slice())
        .take(expected as u64 + 1)
        .read_to_end(&mut decoded)
        .map_err(|_| bad())?;
    if decoded.len() != expected {
        return Err(bad());
    }
    let mut at = 0usize;
    for (row_bytes, count) in rows {
        for _ in 0..count {
            if decoded[at] > 4 {
                return Err(bad());
            }
            at += row_bytes + 1;
        }
    }
    Ok((width, height))
}

/// A valid one-pixel RGBA image (the live-control fixture), for tests.
#[cfg(test)]
pub(crate) const ONE_PIXEL: [u8; 68] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0x0f, 0x04, 0x00,
    0x09, 0xfb, 0x03, 0xfd, 0xfb, 0x5e, 0x6b, 0x2b, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
];

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    use super::ONE_PIXEL;

    #[test]
    fn a_valid_png_reports_its_size() {
        assert_eq!(validate_png(&ONE_PIXEL).unwrap(), (1, 1));
    }

    #[test]
    fn truncation_a_bad_crc_and_trailing_bytes_are_refused() {
        assert!(validate_png(&ONE_PIXEL[..24]).is_err());
        assert!(validate_png(&[1]).is_err());
        let mut flipped = ONE_PIXEL;
        flipped[20] ^= 1;
        assert_eq!(
            validate_png(&flipped).unwrap_err().message,
            "Invalid or unsupported capture PNG"
        );
        let mut trailing = ONE_PIXEL.to_vec();
        trailing.push(0);
        assert!(validate_png(&trailing).is_err());
    }

    #[test]
    fn an_oversize_input_is_too_large() {
        let error = validate_png(&vec![0u8; PNG_MAX_BYTES + 1]).unwrap_err();
        assert_eq!(error.code, Code::TooLarge);
        assert_eq!(error.message, "Capture exceeds 16 MiB");
    }

    #[test]
    fn the_crc_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    fn chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32).to_be_bytes().to_vec();
        let mut body = kind.to_vec();
        body.extend_from_slice(payload);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
        out
    }

    /// An 8-bit grey image of `w` x `h` whose scanline data is `raw`.
    fn grey(w: u32, h: u32, interlace: u8, raw: &[u8]) -> Vec<u8> {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;
        let mut header = w.to_be_bytes().to_vec();
        header.extend_from_slice(&h.to_be_bytes());
        header.extend_from_slice(&[8, 0, 0, 0, interlace]);
        let mut zlib = ZlibEncoder::new(Vec::new(), Compression::default());
        zlib.write_all(raw).unwrap();
        let mut png = SIGNATURE.to_vec();
        png.extend(chunk(b"IHDR", &header));
        png.extend(chunk(b"IDAT", &zlib.finish().unwrap()));
        png.extend(chunk(b"IEND", &[]));
        png
    }

    #[test]
    fn scanline_framing_and_interlacing_are_checked() {
        // 3x2, no interlace: two rows of (filter + 3 bytes).
        assert_eq!(
            validate_png(&grey(3, 2, 0, &[0, 1, 2, 3, 4, 5, 6, 7])).unwrap(),
            (3, 2)
        );
        // A filter byte past 4, and data of the wrong length, are refused.
        assert!(validate_png(&grey(3, 2, 0, &[0, 1, 2, 3, 5, 5, 6, 7])).is_err());
        assert!(validate_png(&grey(3, 2, 0, &[0, 1, 2, 3, 4, 5, 6])).is_err());
        // 3x3 Adam7: passes of 1x1 (x=0,y=0), none at (4,0), none at (0,4), 1x1... summed below.
        let mut rows = Vec::new();
        for [x, y, dx, dy] in INTERLACE_PASSES {
            let columns = 3usize.saturating_sub(x).div_ceil(dx);
            let count = 3usize.saturating_sub(y).div_ceil(dy);
            if columns > 0 && count > 0 {
                for _ in 0..count {
                    rows.push(0);
                    rows.extend(std::iter::repeat_n(9, columns));
                }
            }
        }
        assert_eq!(validate_png(&grey(3, 3, 1, &rows)).unwrap(), (3, 3));
    }

    #[test]
    fn dimensions_past_the_limit_are_refused() {
        assert!(validate_png(&grey(16385, 1, 0, &[0])).is_err());
    }
}
