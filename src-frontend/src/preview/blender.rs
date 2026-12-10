//! The thumbnail Blender saves in `.blend` files (the `TEST` block, written near the start of the file).
//!
//! Files may be gzip compressed (before Blender 3.0) or zstd compressed (3.0 and later); only the start is
//! decompressed, until the thumbnail is found. Both header formats are read: the 12-byte one
//! (`BLENDER-v300`, block headers of 20 or 24 bytes) and the 17-byte one of Blender 5 (`BLENDER17-01v0500`,
//! 32-byte block headers with 64-bit lengths).

use std::io::Read;

use super::Pixels;

/// Most decompressed bytes read while looking for the thumbnail.
const SCAN_LIMIT: usize = 64 * 1024 * 1024;
const GZIP: [u8; 2] = [0x1f, 0x8b];
const ZSTD: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

/// How block headers are laid out.
#[derive(Debug, Clone, Copy)]
struct Layout {
    header: usize,
    /// Where the data length is in a block header, and whether it is 64-bit.
    len_at: usize,
    len_64: bool,
    big_endian: bool,
}

pub fn thumbnail(bytes: &[u8]) -> Result<Pixels, String> {
    if bytes.starts_with(&GZIP) {
        let mut decoder = flate2::read::GzDecoder::new(bytes);
        return scan(|buf| decoder.read(buf));
    }
    if bytes.starts_with(&ZSTD) {
        // One zstd frame after another (Blender writes many, plus a skippable seek table).
        let mut rest = bytes;
        let mut frame: Option<ruzstd::decoding::StreamingDecoder<&[u8], ruzstd::decoding::FrameDecoder>> = None;
        return scan(move |buf| {
            loop {
                if frame.is_none() {
                    if rest.is_empty() {
                        return Ok(0);
                    }
                    match ruzstd::decoding::StreamingDecoder::new(rest) {
                        Ok(f) => frame = Some(f),
                        // A skippable frame (the seek table) or trailing bytes: nothing more to read.
                        Err(_) => return Ok(0),
                    }
                }
                let Some(f) = frame.as_mut() else { return Ok(0) };
                let n = f.read(buf)?;
                if n > 0 {
                    return Ok(n);
                }
                // This frame is done: continue after it.
                if let Some(f) = frame.take() {
                    rest = f.into_inner();
                }
            }
        });
    }
    parse(bytes).unwrap_or_else(|| Err(not_found(bytes)))
}

/// Reads decompressed data through `read` until the thumbnail parses (or the data or the limit runs out).
fn scan(mut read: impl FnMut(&mut [u8]) -> std::io::Result<usize>) -> Result<Pixels, String> {
    let mut data = Vec::new();
    let mut chunk = vec![0u8; 256 * 1024];
    loop {
        let n = read(&mut chunk).map_err(|e| format!("Could not decompress the Blender file: {e}"))?;
        data.extend_from_slice(&chunk[..n]);
        if let Some(result) = parse(&data) {
            return result;
        }
        if n == 0 || data.len() >= SCAN_LIMIT {
            return Err(not_found(&data));
        }
    }
}

fn not_found(data: &[u8]) -> String {
    if data.starts_with(b"BLENDER") {
        "This Blender file has no saved thumbnail (it is only written when the file is saved with one)".into()
    } else {
        "Not a Blender file".into()
    }
}

/// The header's block layout, `None` if `data` is not (yet) a whole Blender header.
fn header(data: &[u8]) -> Option<(Layout, usize)> {
    if !data.starts_with(b"BLENDER") || data.len() < 17 {
        return None;
    }
    if data[7].is_ascii_digit() && data[8].is_ascii_digit() {
        // `BLENDER17-01v0500`: header size, pointer size, format version, endianness, version.
        let size = usize::from(data[7] - b'0') * 10 + usize::from(data[8] - b'0');
        let big_endian = data[12] == b'V';
        let layout = Layout {
            header: 32,
            len_at: 16,
            len_64: true,
            big_endian,
        };
        return Some((layout, size));
    }
    let ptr = if data[7] == b'-' { 8 } else { 4 };
    let layout = Layout {
        header: 16 + ptr,
        len_at: 4,
        len_64: false,
        big_endian: data[8] == b'V',
    };
    Some((layout, 12))
}

/// The thumbnail in `data`: `None` while more data is needed, `Some(Err)` when it can't be there.
fn parse(data: &[u8]) -> Option<Result<Pixels, String>> {
    let (layout, mut at) = header(data)?;
    let u32_at = |at: usize| -> Option<u32> {
        let b: [u8; 4] = data.get(at..at + 4)?.try_into().ok()?;
        Some(if layout.big_endian {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    };
    let u64_at = |at: usize| -> Option<u64> {
        let b: [u8; 8] = data.get(at..at + 8)?.try_into().ok()?;
        Some(if layout.big_endian {
            u64::from_be_bytes(b)
        } else {
            u64::from_le_bytes(b)
        })
    };
    loop {
        let code = data.get(at..at + 4)?;
        let len = if layout.len_64 {
            u64_at(at + layout.len_at)?
        } else {
            u64::from(u32_at(at + layout.len_at)?)
        };
        let Ok(len) = usize::try_from(len) else {
            return Some(Err("The Blender file is damaged".into()));
        };
        let start = at + layout.header;
        if code == b"TEST" {
            let block = data.get(start..start.checked_add(len)?)?;
            return Some(test_block(block, layout.big_endian));
        }
        if code == b"ENDB" || code == b"DNA1" {
            return Some(Err(not_found(data)));
        }
        at = start.checked_add(len)?;
    }
}

/// `TEST` block: width, height, then RGBA rows from the bottom up.
fn test_block(block: &[u8], big_endian: bool) -> Result<Pixels, String> {
    let int = |at: usize| -> Option<u32> {
        let b: [u8; 4] = block.get(at..at + 4)?.try_into().ok()?;
        Some(if big_endian { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    };
    let (Some(w), Some(h)) = (int(0), int(4)) else {
        return Err("The Blender thumbnail is damaged".into());
    };
    let row = w as usize * 4;
    let pixels = block.get(8..8 + row * h as usize).ok_or("The Blender thumbnail is damaged")?;
    let rgba = pixels.chunks_exact(row.max(1)).rev().flatten().copied().collect();
    Pixels::new(w, h, rgba)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A minimal `.blend`: header, a `REND` block, the `TEST` thumbnail (`rows` bottom-up) and `ENDB`.
    pub fn blend(w: u32, h: u32, rows_bottom_up: &[u8]) -> Vec<u8> {
        let mut out = b"BLENDER-v300".to_vec();
        let block = |out: &mut Vec<u8>, code: &[u8; 4], data: &[u8]| {
            out.extend_from_slice(code);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&[0; 8]); // old pointer
            out.extend_from_slice(&[0; 8]); // SDNA index, count
            out.extend_from_slice(data);
        };
        block(&mut out, b"REND", &[1; 72]);
        let mut test = w.to_le_bytes().to_vec();
        test.extend_from_slice(&h.to_le_bytes());
        test.extend_from_slice(rows_bottom_up);
        block(&mut out, b"TEST", &test);
        block(&mut out, b"ENDB", &[]);
        out
    }

    #[test]
    fn reads_the_thumbnail_top_row_first() {
        let rows = [[1, 1, 1, 255, 2, 2, 2, 255], [3, 3, 3, 255, 4, 4, 4, 255]].concat();
        let px = thumbnail(&blend(2, 2, &rows)).unwrap();
        assert_eq!((px.width, px.height), (2, 2));
        assert_eq!(&px.rgba[..8], &[3, 3, 3, 255, 4, 4, 4, 255]);
    }

    #[test]
    fn gzip_compressed_and_missing_thumbnail() {
        let raw = blend(1, 1, &[9, 8, 7, 255]);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &raw).unwrap();
        let px = thumbnail(&gz.finish().unwrap()).unwrap();
        assert_eq!(px.rgba, vec![9, 8, 7, 255]);

        let mut none = b"BLENDER-v300".to_vec();
        none.extend_from_slice(b"ENDB");
        none.extend_from_slice(&[0; 20]);
        assert!(thumbnail(&none).unwrap_err().contains("no saved thumbnail"));
        assert_eq!(thumbnail(b"not a blend file").unwrap_err(), "Not a Blender file");
    }

    #[test]
    fn large_block_headers() {
        let mut out = b"BLENDER17-01v0500".to_vec();
        let mut test = 1u32.to_le_bytes().to_vec();
        test.extend_from_slice(&1u32.to_le_bytes());
        test.extend_from_slice(&[5, 6, 7, 255]);
        out.extend_from_slice(b"TEST");
        out.extend_from_slice(&[0; 4]); // SDNA index
        out.extend_from_slice(&[0; 8]); // old pointer
        out.extend_from_slice(&(test.len() as u64).to_le_bytes());
        out.extend_from_slice(&1u64.to_le_bytes());
        out.extend_from_slice(&test);
        assert_eq!(thumbnail(&out).unwrap().rgba, vec![5, 6, 7, 255]);
    }
}
