use std::path::Path;

use super::compare::compare;
use super::*;

fn encode(img: &image::RgbaImage, format: image::ImageFormat) -> Vec<u8> {
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), format).unwrap();
    out
}

fn solid(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    Pixels::new(w, h, rgba.repeat((w * h) as usize)).unwrap()
}

#[test]
fn kinds_by_extension() {
    let kind = |p: &str| PreviewKind::of(Path::new(p));
    assert_eq!(kind("a/b.PNG"), Some(PreviewKind::Image { code: false }));
    for p in [
        "x.psd", "x.tga", "x.dds", "x.exr", "x.hdr", "x.blend", "x.uasset", "x.umap", "x.kra", "x.webp",
    ] {
        assert_eq!(kind(p), Some(PreviewKind::Image { code: false }), "{p}");
    }
    assert_eq!(kind("icon.svg"), Some(PreviewKind::Image { code: true }));
    assert_eq!(kind("README.md"), Some(PreviewKind::Markdown));
    // HTML stays a code diff (no web view).
    assert_eq!(kind("index.HTML"), None);
    assert_eq!(kind("main.rs"), None);
    assert_eq!(kind("Makefile"), None);
    assert!(kind("a.svg").unwrap().has_code() && !kind("a.png").unwrap().has_code());
}

#[test]
fn decodes_common_formats() {
    let img = image::RgbaImage::from_fn(3, 2, |x, y| image::Rgba([x as u8 * 50, y as u8 * 90, 7, 255]));
    for (name, format) in [
        ("a.png", image::ImageFormat::Png),
        ("a.tga", image::ImageFormat::Tga),
        ("a.bmp", image::ImageFormat::Bmp),
        ("a.qoi", image::ImageFormat::Qoi),
    ] {
        let decoded = decode_image(Path::new(name), &encode(&img, format)).unwrap();
        assert_eq!(decoded.pixels.rgba, img.as_raw().clone(), "{name}");
        assert_eq!(decoded.original_size, [3, 2]);
    }
    let decoded = decode_image(Path::new("a.png"), &encode(&img, image::ImageFormat::Png)).unwrap();
    assert!(decoded.info.starts_with("PNG"), "{}", decoded.info);
}

#[test]
fn exr_is_tone_mapped_to_srgb() {
    let img = image::Rgba32FImage::from_pixel(2, 2, image::Rgba([0.2158, 1.0, 4.0, 1.0]));
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba32F(img)
        .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::OpenExr)
        .unwrap();
    let decoded = decode_image(Path::new("light.exr"), &bytes).unwrap();
    // Linear 0.2158 is sRGB 128; values over 1 clip.
    assert_eq!(&decoded.pixels.rgba[..4], &[128, 255, 255, 255]);
    assert!(decoded.info.contains("tone mapped"));
}

#[test]
fn svg_is_rendered_and_bad_files_are_errors() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#ff0000"/></svg>"##;
    let decoded = decode_image(Path::new("r.svg"), svg).unwrap();
    // Small SVGs render larger (up to 8x) so they stay sharp when zoomed.
    assert_eq!(decoded.original_size, [128, 64]);
    assert_eq!(&decoded.pixels.rgba[..4], &[255, 0, 0, 255]);

    assert!(decode_image(Path::new("x.png"), b"not a png").is_err());
    assert!(decode_image(Path::new("x.psd"), b"8BPS broken").is_err());
    assert!(decode_image(Path::new("x.dds"), b"DDS broken").is_err());
    assert!(decode_image(Path::new("x.kra"), b"PK broken").is_err());
    assert!(decode_image(Path::new("x.txt"), b"hello").is_err());
}

#[test]
fn krita_and_openraster_use_the_merged_image() {
    let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255]));
    let mut zip_bytes = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
        zip.start_file("mimetype", zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut zip, b"image/openraster").unwrap();
        zip.start_file("mergedimage.png", zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut zip, &encode(&img, image::ImageFormat::Png)).unwrap();
        zip.finish().unwrap();
    }
    let decoded = decode_image(Path::new("art.ora"), &zip_bytes).unwrap();
    assert_eq!(decoded.pixels.rgba, img.into_raw());
}

#[test]
fn blender_thumbnail_through_decode() {
    let blend = blender::tests::blend(1, 1, &[1, 2, 3, 255]);
    let decoded = decode_image(Path::new("scene.blend"), &blend).unwrap();
    assert_eq!(decoded.pixels.rgba, vec![1, 2, 3, 255]);
    assert!(decoded.info.contains("Blender"));
}

#[test]
fn dds_uncompressed_and_bc1() {
    let header = |fourcc: Option<u32>, flags: u32, bits: u32, masks: [u32; 4], w: u32, h: u32| {
        let mut out = b"DDS ".to_vec();
        let mut put = |v: u32| out.extend_from_slice(&v.to_le_bytes());
        put(124);
        put(0x1 | 0x2 | 0x4 | 0x1000);
        put(h);
        put(w);
        put(0);
        put(0);
        put(1);
        for _ in 0..11 {
            put(0);
        }
        put(32);
        put(flags);
        put(fourcc.unwrap_or(0));
        put(bits);
        for m in masks {
            put(m);
        }
        put(0x1000);
        for _ in 0..4 {
            put(0);
        }
        out
    };
    // 32-bit BGRA (D3DFMT_A8R8G8B8).
    let mut bgra = header(None, 0x40 | 0x1, 32, [0xff_0000, 0xff00, 0xff, 0xff00_0000], 1, 1);
    bgra.extend_from_slice(&[30, 20, 10, 255]);
    let decoded = decode_image(Path::new("t.dds"), &bgra).unwrap();
    assert_eq!(decoded.pixels.rgba, vec![10, 20, 30, 255]);

    // BC1 block: colour 0 = white, colour 1 = black, all indices 0 (white).
    let mut bc1 = header(Some(u32::from_le_bytes(*b"DXT1")), 0x4, 0, [0; 4], 4, 4);
    bc1.extend_from_slice(&[0xff, 0xff, 0x00, 0x00, 0, 0, 0, 0]);
    let decoded = decode_image(Path::new("t.dds"), &bc1).unwrap();
    assert_eq!(&decoded.pixels.rgba[..4], &[255, 255, 255, 255]);
    assert!(decoded.info.contains("BC1"));
}

#[test]
fn large_images_are_scaled_to_fit() {
    let px = solid(MAX_SIDE * 2, 4, [9, 9, 9, 255]).fit(MAX_SIDE);
    assert_eq!((px.width, px.height), (MAX_SIDE, 2));
    assert_eq!(px.rgba.len(), MAX_SIDE as usize * 2 * 4);
}

#[test]
fn comparison_lights_up_changed_pixels_only() {
    let old = solid(2, 2, [10, 10, 10, 255]);
    let mut new = old.clone();
    new.rgba[4..8].copy_from_slice(&[11, 10, 10, 255]);
    let c = compare(&old, &new);
    assert_eq!((c.changed, c.total), (1, 4));
    assert_eq!(c.bounds, Some([1, 0, 1, 1]));
    let changed = &c.pixels.rgba[4..8];
    let same = &c.pixels.rgba[0..4];
    assert!(changed[0] > 128 && changed[0] > changed[1], "{changed:?}");
    assert_eq!(same[0], same[1]);
    assert!(same[0] < 40);
    assert!((c.percent() - 25.0).abs() < 1e-9);

    // Transparent pixels match whatever their colour.
    let a = solid(1, 1, [255, 0, 0, 0]);
    let b = solid(1, 1, [0, 255, 0, 0]);
    assert_eq!(compare(&a, &b).changed, 0);

    // Different sizes: centred, the uncovered border counts as changed.
    let c = compare(&solid(1, 1, [5, 5, 5, 255]), &solid(3, 3, [5, 5, 5, 255]));
    assert_eq!((c.changed, c.total), (8, 9));
    let corner = &c.pixels.rgba[..4];
    assert!(corner[0] > 128 && corner[0] > corner[1], "{corner:?}");
    let centre = &c.pixels.rgba[16..20];
    assert_eq!(
        (centre[0], centre[1], centre[3]),
        (centre[2], centre[2], 255),
        "unchanged centre is grey"
    );
    assert_eq!(compare(&solid(1, 1, [5, 5, 5, 255]), &solid(1, 1, [5, 5, 5, 255])).bounds, None);
}
