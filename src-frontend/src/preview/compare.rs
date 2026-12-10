//! Pixel comparison of two images for the Difference view: every pixel that changed lights up over a dimmed,
//! grey copy of the image. Images of different sizes are centred on each other (as the other views show them);
//! where only one covers a pixel, it counts as changed.

use super::Pixels;

/// Colour of changed pixels (strongest change; smaller changes are blended towards the grey base).
pub const CHANGED: [u8; 3] = [255, 48, 140];

#[derive(Debug, Clone)]
pub struct Comparison {
    /// The difference image, `frame` sized and opaque.
    pub pixels: Pixels,
    pub changed: u64,
    pub total: u64,
    /// Bounding box of the changed pixels: `[x, y, width, height]` in the frame.
    pub bounds: Option<[u32; 4]>,
}

impl Comparison {
    pub fn percent(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.changed as f64 * 100.0 / self.total as f64
        }
    }
}

/// Top-left of an image `size` centred in `frame` (whole pixels, the same rounding the views use).
pub fn centred(frame: [u32; 2], size: [u32; 2]) -> [u32; 2] {
    [(frame[0] - size[0].min(frame[0])) / 2, (frame[1] - size[1].min(frame[1])) / 2]
}

/// Straight RGBA premultiplied by its alpha, so fully transparent pixels compare equal whatever their colour.
fn premultiplied(p: &[u8]) -> [u16; 4] {
    let a = u16::from(p[3]);
    [u16::from(p[0]) * a / 255, u16::from(p[1]) * a / 255, u16::from(p[2]) * a / 255, a]
}

pub fn compare(old: &Pixels, new: &Pixels) -> Comparison {
    let frame = [old.width.max(new.width), old.height.max(new.height)];
    let old_at = centred(frame, [old.width, old.height]);
    let new_at = centred(frame, [new.width, new.height]);
    let sample = |img: &Pixels, at: [u32; 2], x: u32, y: u32| -> Option<[u8; 4]> {
        let (ix, iy) = (x.checked_sub(at[0])?, y.checked_sub(at[1])?);
        if ix >= img.width || iy >= img.height {
            return None;
        }
        let i = (iy as usize * img.width as usize + ix as usize) * 4;
        img.rgba.get(i..i + 4)?.try_into().ok()
    };
    let mut rgba = Vec::with_capacity(frame[0] as usize * frame[1] as usize * 4);
    let mut changed = 0u64;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for y in 0..frame[1] {
        for x in 0..frame[0] {
            let a = sample(old, old_at, x, y);
            let b = sample(new, new_at, x, y);
            let magnitude = match (a, b) {
                (Some(a), Some(b)) => {
                    let (pa, pb) = (premultiplied(&a), premultiplied(&b));
                    (0..4).map(|c| pa[c].abs_diff(pb[c])).max().unwrap_or(0)
                }
                (None, None) => 0,
                _ => 255,
            };
            // Base: the new image (else the old one) in grey over black, dimmed.
            let base = b.or(a).map_or(0.0, |p| {
                let luma = 0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2]);
                luma * f32::from(p[3]) / 255.0 * 0.35 + 12.0
            });
            if magnitude > 0 {
                changed += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                // Even a 1/255 change is clearly visible.
                let t = 0.55 + 0.45 * f32::from(magnitude) / 255.0;
                for c in CHANGED {
                    rgba.push((base + (f32::from(c) - base) * t).round() as u8);
                }
            } else {
                let g = base.round() as u8;
                rgba.extend_from_slice(&[g, g, g]);
            }
            rgba.push(255);
        }
    }
    let bounds = (changed > 0).then(|| [min_x, min_y, max_x - min_x + 1, max_y - min_y + 1]);
    Comparison {
        pixels: Pixels {
            width: frame[0],
            height: frame[1],
            rgba,
        },
        changed,
        total: u64::from(frame[0]) * u64::from(frame[1]),
        bounds,
    }
}
