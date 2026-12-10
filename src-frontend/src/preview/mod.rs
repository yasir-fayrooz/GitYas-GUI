//! File previews for the diff viewer: which files have one ([`PreviewKind`]), decoding them to pixels or
//! Markdown off the UI thread ([`decode`]), and the per-pixel comparison of two images ([`compare`]).
//!
//! No UI here: `ui::diff::preview` shows the results.

mod blender;
pub mod compare;
mod dds;
mod unreal;

use std::io::Read;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Images larger than this on either side are scaled down to fit (GPU texture limit; 8192 is safe everywhere).
pub const MAX_SIDE: u32 = 8192;
/// Largest file the previews load (each side); bigger ones offer "Load anyway".
pub const MAX_PREVIEW_BYTES: u64 = 128 * 1024 * 1024;

/// What kind of preview a path gets, from its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    /// Decoded to pixels; `code` when the file is also readable as text (SVG), so the diff can switch to it.
    Image { code: bool },
    /// Rendered Markdown; the code view is the text diff. (HTML has no preview: GitYas has no web view.)
    Markdown,
}

impl PreviewKind {
    pub fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        let ext = ext.as_str();
        Some(match ext {
            "svg" => PreviewKind::Image { code: true },
            "md" | "markdown" | "mdown" | "mkd" => PreviewKind::Markdown,
            _ if Format::of_ext(ext).is_some() => PreviewKind::Image { code: false },
            _ => return None,
        })
    }

    /// Has a text form to show in the code view (the Preview / Code toggle).
    pub fn has_code(self) -> bool {
        matches!(self, PreviewKind::Image { code: true } | PreviewKind::Markdown)
    }
}

/// Image formats, by how they are decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// Anything the `image` crate reads (it sniffs the exact format from the bytes, falling back to the extension).
    Common(image::ImageFormat),
    Psd,
    Dds,
    Svg,
    Svgz,
    /// Krita / OpenRaster: a zip with `mergedimage.png`.
    ZipMerged,
    Blender,
    Unreal,
}

impl Format {
    fn of_ext(ext: &str) -> Option<Self> {
        use image::ImageFormat as F;
        Some(match ext {
            "png" | "apng" => Format::Common(F::Png),
            "jpg" | "jpeg" | "jpe" | "jfif" => Format::Common(F::Jpeg),
            "gif" => Format::Common(F::Gif),
            "bmp" | "dib" => Format::Common(F::Bmp),
            "ico" | "cur" => Format::Common(F::Ico),
            "tga" | "icb" | "vda" | "vst" => Format::Common(F::Tga),
            "tif" | "tiff" => Format::Common(F::Tiff),
            "webp" => Format::Common(F::WebP),
            "qoi" => Format::Common(F::Qoi),
            "pbm" | "pgm" | "ppm" | "pnm" | "pam" => Format::Common(F::Pnm),
            "ff" | "farbfeld" => Format::Common(F::Farbfeld),
            "hdr" | "rgbe" => Format::Common(F::Hdr),
            "exr" => Format::Common(F::OpenExr),
            "psd" | "psb" => Format::Psd,
            "dds" => Format::Dds,
            "svg" => Format::Svg,
            "svgz" => Format::Svgz,
            "kra" | "krz" | "ora" => Format::ZipMerged,
            "blend" | "blend1" | "blend2" => Format::Blender,
            "uasset" | "umap" => Format::Unreal,
            _ => return None,
        })
    }

    fn of_path(path: &Path) -> Option<Self> {
        Self::of_ext(&path.extension()?.to_str()?.to_ascii_lowercase())
    }
}

/// A decoded image, straight (unpremultiplied) RGBA8, row-major.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Pixels {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("The image is empty (0 pixels wide or high)".into());
        }
        if rgba.len() != width as usize * height as usize * 4 {
            return Err("The image data does not match its size".into());
        }
        Ok(Self { width, height, rgba })
    }

    pub fn to_color_image(&self) -> egui::ColorImage {
        egui::ColorImage::from_rgba_unmultiplied([self.width as usize, self.height as usize], &self.rgba)
    }

    /// Scaled down (keeping the aspect ratio) so neither side is over `max`.
    fn fit(self, max: u32) -> Self {
        if self.width <= max && self.height <= max {
            return self;
        }
        let Some(buffer) = image::RgbaImage::from_raw(self.width, self.height, self.rgba.clone()) else {
            return self;
        };
        let scale = f64::from(max) / f64::from(self.width.max(self.height));
        let w = ((f64::from(self.width) * scale).round() as u32).max(1);
        let h = ((f64::from(self.height) * scale).round() as u32).max(1);
        let small = image::imageops::resize(&buffer, w, h, image::imageops::FilterType::Triangle);
        Self {
            width: w,
            height: h,
            rgba: small.into_raw(),
        }
    }
}

/// A decoded image with what to tell about it.
#[derive(Debug, Clone)]
pub struct Decoded {
    pub pixels: Pixels,
    /// Size of the original image (before any scaling down to [`MAX_SIDE`]).
    pub original_size: [u32; 2],
    /// Short description: format and notes ("PNG · RGBA 8-bit", "Blender · embedded thumbnail").
    pub info: String,
}

/// Decodes `bytes` (the contents of `path`) as an image. Never panics: decoder panics on malformed files are
/// caught and reported as errors.
pub fn decode_image(path: &Path, bytes: &[u8]) -> Result<Decoded, String> {
    let format = Format::of_path(path).ok_or_else(|| "Not an image format GitYas can show".to_string())?;
    let decoded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode_format(format, bytes)))
        .unwrap_or_else(|_| Err("The file could not be decoded (it may be damaged or use an unsupported variant)".into()))?;
    let (pixels, info) = decoded;
    let original_size = [pixels.width, pixels.height];
    Ok(Decoded {
        pixels: pixels.fit(MAX_SIDE),
        original_size,
        info,
    })
}

fn decode_format(format: Format, bytes: &[u8]) -> Result<(Pixels, String), String> {
    match format {
        Format::Common(hint) => decode_common(bytes, Some(hint)),
        Format::Psd => {
            let psd = psd::Psd::from_bytes(bytes).map_err(|e| format!("Could not read the Photoshop file: {e}"))?;
            let pixels = Pixels::new(psd.width(), psd.height(), psd.rgba())?;
            Ok((
                pixels,
                format!("Photoshop · {:?} {}-bit · composite", psd.color_mode(), psd.depth() as u8),
            ))
        }
        Format::Dds => dds::decode(bytes),
        Format::Svg => decode_svg(bytes).map(|p| (p, "SVG · rendered".into())),
        Format::Svgz => {
            let mut text = Vec::new();
            flate2::read::GzDecoder::new(bytes)
                .read_to_end(&mut text)
                .map_err(|e| format!("Could not unpack the SVGZ file: {e}"))?;
            decode_svg(&text).map(|p| (p, "SVGZ · rendered".into()))
        }
        Format::ZipMerged => {
            let png = zip_entry(bytes, "mergedimage.png")?;
            let (pixels, _) = decode_common(&png, Some(image::ImageFormat::Png))?;
            Ok((pixels, "Layered image · merged".into()))
        }
        Format::Blender => {
            let pixels = blender::thumbnail(bytes)?;
            Ok((pixels, "Blender · saved thumbnail".into()))
        }
        Format::Unreal => {
            let pixels = unreal::thumbnail(bytes)?;
            Ok((pixels, "Unreal asset · saved thumbnail".into()))
        }
    }
}

/// Decodes with the `image` crate: the format sniffed from the bytes, else `hint`. High dynamic range images are
/// tone mapped to 8 bits.
fn decode_common(bytes: &[u8], hint: Option<image::ImageFormat>) -> Result<(Pixels, String), String> {
    let format = image::guess_format(bytes).ok().or(hint).ok_or("Unknown image format")?;
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    reader.no_limits();
    let img = reader.decode().map_err(|e| format!("Could not decode the image: {e}"))?;
    let color = img.color();
    let depth = color.bits_per_pixel() / u16::from(color.channel_count());
    let mut info = format!("{} · {}", format_name(format), color_name(color, depth));
    let rgba = match img {
        image::DynamicImage::ImageRgb32F(_) | image::DynamicImage::ImageRgba32F(_) => {
            info.push_str(" · tone mapped");
            tone_map(&img.to_rgba32f())
        }
        _ => img.to_rgba8(),
    };
    let (w, h) = rgba.dimensions();
    Ok((Pixels::new(w, h, rgba.into_raw())?, info))
}

fn format_name(format: image::ImageFormat) -> &'static str {
    use image::ImageFormat as F;
    match format {
        F::Png => "PNG",
        F::Jpeg => "JPEG",
        F::Gif => "GIF",
        F::WebP => "WebP",
        F::Pnm => "PNM",
        F::Tiff => "TIFF",
        F::Tga => "TGA",
        F::Dds => "DDS",
        F::Bmp => "BMP",
        F::Ico => "ICO",
        F::Hdr => "Radiance HDR",
        F::OpenExr => "OpenEXR",
        F::Farbfeld => "Farbfeld",
        F::Avif => "AVIF",
        F::Qoi => "QOI",
        _ => "Image",
    }
}

fn color_name(color: image::ColorType, depth: u16) -> String {
    let channels = match color.channel_count() {
        1 => "Grey",
        2 => "Grey + alpha",
        3 => "RGB",
        _ => "RGBA",
    };
    let kind = if matches!(color, image::ColorType::Rgb32F | image::ColorType::Rgba32F) {
        " float"
    } else {
        ""
    };
    format!("{channels} {depth}-bit{kind}")
}

/// Linear float colour to 8-bit sRGB: values clamped to 0‥1 (no exposure change), then the sRGB curve.
fn tone_map(img: &image::Rgba32FImage) -> image::RgbaImage {
    let encode = |v: f32| -> u8 {
        let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        let s = if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (s * 255.0).round() as u8
    };
    image::RgbaImage::from_fn(img.width(), img.height(), |x, y| {
        let p = img.get_pixel(x, y).0;
        let alpha = if p[3].is_finite() {
            (p[3].clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            255
        };
        image::Rgba([encode(p[0]), encode(p[1]), encode(p[2]), alpha])
    })
}

/// System fonts for SVG text, loaded once (the first SVG preview pays for it).
fn fonts() -> Arc<resvg::usvg::fontdb::Database> {
    static FONTS: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = resvg::usvg::fontdb::Database::new();
            db.load_system_fonts();
            Arc::new(db)
        })
        .clone()
}

/// Rasterises an SVG at its own size, scaled up so small icons stay sharp when zoomed (longest side at least
/// 1024 px) and down to [`MAX_SIDE`].
fn decode_svg(bytes: &[u8]) -> Result<Pixels, String> {
    let options = resvg::usvg::Options {
        fontdb: fonts(),
        ..Default::default()
    };
    let tree = resvg::usvg::Tree::from_data(bytes, &options).map_err(|e| format!("Could not read the SVG: {e}"))?;
    let size = tree.size();
    let longest = size.width().max(size.height()).max(1.0);
    let scale = (1024.0 / longest).clamp(1.0, 8.0).min(MAX_SIDE as f32 / longest);
    let w = (size.width() * scale).ceil().max(1.0) as u32;
    let h = (size.height() * scale).ceil().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).ok_or("The SVG has no area to draw")?;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Pixels::new(w, h, rgba)
}

/// The bytes of entry `name` of a zip archive.
fn zip_entry(bytes: &[u8], name: &str) -> Result<Vec<u8>, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| format!("Could not open the archive: {e}"))?;
    let mut entry = archive
        .by_name(name)
        .map_err(|_| format!("The file has no merged image ({name})"))?;
    let mut out = Vec::new();
    entry.read_to_end(&mut out).map_err(|e| format!("Could not read {name}: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests;
