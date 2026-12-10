//! DirectDraw Surface textures: the first mip level of the first layer, block-compressed (BC1-BC7 / DXT1-5,
//! including the DX10 header) or plain 8-bit RGBA / BGRA / luminance.

use ddsfile::{D3DFormat, Dds, DxgiFormat, FourCC};

use super::Pixels;

/// How the top mip's bytes are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    Block(Codec),
    /// Bytes per pixel and where R, G, B, A are in each pixel (`None` for alpha = opaque).
    Plain {
        bytes: usize,
        r: usize,
        g: usize,
        b: usize,
        a: Option<usize>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Bc1,
    Bc2,
    Bc3,
    Bc4,
    Bc5,
    Bc6U,
    Bc6S,
    Bc7,
}

impl Codec {
    fn block_bytes(self) -> usize {
        match self {
            Codec::Bc1 | Codec::Bc4 => 8,
            _ => 16,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Codec::Bc1 => "BC1 (DXT1)",
            Codec::Bc2 => "BC2 (DXT3)",
            Codec::Bc3 => "BC3 (DXT5)",
            Codec::Bc4 => "BC4",
            Codec::Bc5 => "BC5",
            Codec::Bc6U | Codec::Bc6S => "BC6H",
            Codec::Bc7 => "BC7",
        }
    }
}

const RGBA: Layout = Layout::Plain {
    bytes: 4,
    r: 0,
    g: 1,
    b: 2,
    a: Some(3),
};
const BGRA: Layout = Layout::Plain {
    bytes: 4,
    r: 2,
    g: 1,
    b: 0,
    a: Some(3),
};
const BGRX: Layout = Layout::Plain {
    bytes: 4,
    r: 2,
    g: 1,
    b: 0,
    a: None,
};
const LUMINANCE: Layout = Layout::Plain {
    bytes: 1,
    r: 0,
    g: 0,
    b: 0,
    a: None,
};

fn layout(dds: &Dds) -> Option<(Layout, String)> {
    if let Some(format) = dds.get_dxgi_format() {
        use DxgiFormat as D;
        let layout = match format {
            D::BC1_Typeless | D::BC1_UNorm | D::BC1_UNorm_sRGB => Layout::Block(Codec::Bc1),
            D::BC2_Typeless | D::BC2_UNorm | D::BC2_UNorm_sRGB => Layout::Block(Codec::Bc2),
            D::BC3_Typeless | D::BC3_UNorm | D::BC3_UNorm_sRGB => Layout::Block(Codec::Bc3),
            D::BC4_Typeless | D::BC4_UNorm | D::BC4_SNorm => Layout::Block(Codec::Bc4),
            D::BC5_Typeless | D::BC5_UNorm | D::BC5_SNorm => Layout::Block(Codec::Bc5),
            D::BC6H_Typeless | D::BC6H_UF16 => Layout::Block(Codec::Bc6U),
            D::BC6H_SF16 => Layout::Block(Codec::Bc6S),
            D::BC7_Typeless | D::BC7_UNorm | D::BC7_UNorm_sRGB => Layout::Block(Codec::Bc7),
            D::R8G8B8A8_Typeless | D::R8G8B8A8_UNorm | D::R8G8B8A8_UNorm_sRGB | D::R8G8B8A8_UInt => RGBA,
            D::B8G8R8A8_Typeless | D::B8G8R8A8_UNorm | D::B8G8R8A8_UNorm_sRGB => BGRA,
            D::B8G8R8X8_Typeless | D::B8G8R8X8_UNorm | D::B8G8R8X8_UNorm_sRGB => BGRX,
            D::R8_UNorm | D::R8_Typeless | D::R8_UInt | D::A8_UNorm => LUMINANCE,
            _ => return None,
        };
        return Some((layout, describe(layout, &format!("{format:?}"))));
    }
    if let Some(format) = dds.get_d3d_format() {
        use D3DFormat as D;
        let layout = match format {
            D::DXT1 => Layout::Block(Codec::Bc1),
            D::DXT2 | D::DXT3 => Layout::Block(Codec::Bc2),
            D::DXT4 | D::DXT5 => Layout::Block(Codec::Bc3),
            D::A8B8G8R8 => RGBA,
            D::A8R8G8B8 => BGRA,
            D::X8R8G8B8 => BGRX,
            D::X8B8G8R8 => Layout::Plain {
                bytes: 4,
                r: 0,
                g: 1,
                b: 2,
                a: None,
            },
            D::R8G8B8 => Layout::Plain {
                bytes: 3,
                r: 2,
                g: 1,
                b: 0,
                a: None,
            },
            D::L8 | D::A8 => LUMINANCE,
            _ => return None,
        };
        return Some((layout, describe(layout, &format!("{format:?}"))));
    }
    // FourCCs ddsfile does not map to a format.
    let fourcc = dds.header.spf.fourcc.as_ref()?.0;
    let layout = match fourcc {
        FourCC::ATI1 | FourCC::BC4_UNORM | FourCC::BC4_SNORM => Layout::Block(Codec::Bc4),
        FourCC::ATI2 | FourCC::BC5_SNORM => Layout::Block(Codec::Bc5),
        _ => return None,
    };
    Some((layout, describe(layout, "")))
}

fn describe(layout: Layout, raw: &str) -> String {
    match layout {
        Layout::Block(bc) => format!("DDS · {}", bc.name()),
        Layout::Plain { .. } => format!("DDS · {}", raw.replace('_', " ")),
    }
}

pub fn decode(bytes: &[u8]) -> Result<(Pixels, String), String> {
    let dds = Dds::read(bytes).map_err(|e| format!("Could not read the DDS file: {e}"))?;
    let (layout, mut info) = layout(&dds).ok_or("This DDS pixel format is not supported")?;
    let (w, h) = (dds.get_width() as usize, dds.get_height() as usize);
    if w == 0 || h == 0 {
        return Err("The texture is empty".into());
    }
    let data = dds.get_data(0).map_err(|e| format!("Could not read the DDS data: {e}"))?;
    if dds.get_depth() > 1 {
        info.push_str(" · first slice");
    }
    if dds.get_num_array_layers() > 1 {
        info.push_str(" · first layer");
    }
    let rgba = match layout {
        Layout::Block(bc) => {
            let need = w.div_ceil(4) * h.div_ceil(4) * bc.block_bytes();
            let data = data.get(..need).ok_or("The DDS data is shorter than its size says")?;
            let mut out = vec![0u32; w * h];
            let result = match bc {
                Codec::Bc1 => texture2ddecoder::decode_bc1a(data, w, h, &mut out),
                Codec::Bc2 => texture2ddecoder::decode_bc2(data, w, h, &mut out),
                Codec::Bc3 => texture2ddecoder::decode_bc3(data, w, h, &mut out),
                Codec::Bc4 => texture2ddecoder::decode_bc4(data, w, h, &mut out),
                Codec::Bc5 => texture2ddecoder::decode_bc5(data, w, h, &mut out),
                Codec::Bc6U => texture2ddecoder::decode_bc6_unsigned(data, w, h, &mut out),
                Codec::Bc6S => texture2ddecoder::decode_bc6_signed(data, w, h, &mut out),
                Codec::Bc7 => texture2ddecoder::decode_bc7(data, w, h, &mut out),
            };
            result.map_err(|e| format!("Could not decode the texture: {e}"))?;
            // texture2ddecoder writes BGRA as little-endian u32s.
            out.iter()
                .flat_map(|px| {
                    let [b, g, r, a] = px.to_le_bytes();
                    [r, g, b, a]
                })
                .collect()
        }
        Layout::Plain { bytes: n, r, g, b, a } => {
            let pitch = dds.get_pitch().map_or(w * n, |p| p as usize).max(w * n);
            let mut out = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                let row = data
                    .get(y * pitch..y * pitch + w * n)
                    .ok_or("The DDS data is shorter than its size says")?;
                for px in row.chunks_exact(n) {
                    out.extend_from_slice(&[px[r], px[g], px[b], a.map_or(255, |a| px[a])]);
                }
            }
            out
        }
    };
    Ok((Pixels::new(w as u32, h as u32, rgba)?, info))
}
