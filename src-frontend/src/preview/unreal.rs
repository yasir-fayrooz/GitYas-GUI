//! The thumbnail an Unreal Engine package (`.uasset` / `.umap`) keeps: the editor stores it as an embedded PNG
//! (or JPEG in newer versions) in the package's thumbnail table. Rather than parse every engine version's package
//! summary, the bytes are scanned for embedded images and the largest one that decodes is taken.

use super::Pixels;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG: &[u8] = &[0xff, 0xd8, 0xff];
/// Most embedded images tried (a package with many embedded images, e.g. a texture asset, stops here).
const MAX_CANDIDATES: usize = 16;

pub fn thumbnail(bytes: &[u8]) -> Result<Pixels, String> {
    let mut best: Option<Pixels> = None;
    let mut tried = 0;
    let mut at = 0;
    while tried < MAX_CANDIDATES {
        let Some((start, format)) = next_image(bytes, at) else { break };
        at = start + 1;
        tried += 1;
        let end = match format {
            image::ImageFormat::Png => png_end(bytes, start),
            _ => None,
        }
        .unwrap_or(bytes.len());
        let Ok(img) = image::load_from_memory_with_format(&bytes[start..end], format) else {
            continue;
        };
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        if best
            .as_ref()
            .is_none_or(|b| u64::from(w) * u64::from(h) > u64::from(b.width) * u64::from(b.height))
            && let Ok(px) = Pixels::new(w, h, rgba.into_raw())
        {
            best = Some(px);
        }
    }
    best.ok_or_else(|| "This asset has no saved thumbnail (the editor saves one when the asset is saved)".to_string())
}

/// The next embedded PNG or JPEG signature at or after `from`.
fn next_image(bytes: &[u8], from: usize) -> Option<(usize, image::ImageFormat)> {
    let rest = bytes.get(from..)?;
    let png = find(rest, PNG).map(|i| (from + i, image::ImageFormat::Png));
    let jpeg = find(rest, JPEG).map(|i| (from + i, image::ImageFormat::Jpeg));
    match (png, jpeg) {
        (Some(p), Some(j)) => Some(if p.0 < j.0 { p } else { j }),
        (p, j) => p.or(j),
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The end of the PNG starting at `start`: after its `IEND` chunk (chunks are walked by their lengths).
fn png_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut at = start + PNG.len();
    loop {
        let len = u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize;
        let kind = bytes.get(at + 4..at + 8)?;
        let next = at.checked_add(12)?.checked_add(len)?;
        if kind == b"IEND" {
            return (next <= bytes.len()).then_some(next);
        }
        at = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn takes_the_largest_embedded_image() {
        let mut asset = b"\xc1\x83\x2a\x9e package summary".to_vec();
        asset.extend_from_slice(&png(4, 4));
        asset.extend_from_slice(b"names and exports");
        asset.extend_from_slice(&png(16, 8));
        asset.extend_from_slice(b"\x89PNG\r\n\x1a\n broken");
        let px = thumbnail(&asset).unwrap();
        assert_eq!((px.width, px.height), (16, 8));
        assert_eq!(&px.rgba[..4], &[10, 20, 30, 255]);
        assert!(thumbnail(b"\xc1\x83\x2a\x9e no images").unwrap_err().contains("no saved thumbnail"));
    }
}
