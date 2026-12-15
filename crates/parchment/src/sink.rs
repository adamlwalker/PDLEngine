//! Raster sinks. PNG, PNM, raw, and BMP share one composited buffer.

use std::io::Write;

use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::error::{io, unsupported, usage, Result};
use crate::graphics::Raster;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Gray,
    Rgb,
    Rgba,
}

impl PixelFormat {
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "gray" => Ok(Self::Gray),
            "rgb" => Ok(Self::Rgb),
            "rgba" => Ok(Self::Rgba),
            "mono" | "mono-diffused" | "indexed" | "gray16" | "cmyk" => Err(unsupported(
                "E-pixel-format",
                format!("pixel format `{name}` is not in this build"),
            )),
            _ => Err(usage("E-pixel-format", format!("unknown pixel format `{name}`"))),
        }
    }
}

pub fn encode(
    sink: &str,
    raster: &Raster,
    format: PixelFormat,
    png_level: u32,
    ascii: bool,
    jpeg_quality: u8,
    jpeg_progressive: bool,
) -> Result<Vec<u8>> {
    match sink {
        "png" => encode_png(raster, format, png_level.clamp(0, 9)),
        "pnm" => encode_pnm(raster, format, ascii),
        "raw" => Ok(encode_raw(raster, format)),
        "bmp" => encode_bmp(raster, format),
        "jpeg" => {
            let gray = format == PixelFormat::Gray;
            crate::jpeg::encode(raster, jpeg_quality, jpeg_progressive, gray)
        }
        "tiff" => crate::tiff::encode_pages(std::slice::from_ref(raster), false, format == PixelFormat::Gray),
        "display" => Ok(encode_raw(raster, PixelFormat::Rgba)),
        other => Err(unsupported(
            "E-sink",
            format!("sink `{other}` is not available in this build"),
        )),
    }
}

pub fn encode_png(raster: &Raster, format: PixelFormat, level: u32) -> Result<Vec<u8>> {
    let (color_type, raw) = pack(raster, format)?;
    let mut filtered = Vec::with_capacity(raw.len() + raster.height as usize);
    let stride = raw.len() / raster.height as usize;
    for row in raw.chunks(stride) {
        filtered.push(0);
        filtered.extend_from_slice(row);
    }
    let mut zlib = ZlibEncoder::new(Vec::new(), Compression::new(level));
    zlib.write_all(&filtered).map_err(|err| io("E-png", err.to_string()))?;
    let idat = zlib.finish().map_err(|err| io("E-png", err.to_string()))?;
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&raster.width.to_be_bytes());
    ihdr.extend_from_slice(&raster.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, color_type, 0, 0, 0]);
    let mut png = Vec::new();
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    png.extend(chunk(b"IHDR", &ihdr));
    png.extend(chunk(b"IDAT", &idat));
    png.extend(chunk(b"IEND", &[]));
    Ok(png)
}

pub fn decode_png(bytes: &[u8]) -> Result<Raster> {
    if bytes.len() < 8 || &bytes[0..8] != [137, 80, 78, 71, 13, 10, 26, 10] {
        return Err(io("E-png", "not a png"));
    }
    let mut i = 8;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut color_type = 0u8;
    let mut idat = Vec::new();
    while i + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        let tag = &bytes[i + 4..i + 8];
        let start = i + 8;
        let end = start + len;
        if end + 4 > bytes.len() {
            return Err(io("E-png", "truncated chunk"));
        }
        let data = &bytes[start..end];
        if tag == b"IHDR" {
            width = u32::from_be_bytes(data[0..4].try_into().unwrap());
            height = u32::from_be_bytes(data[4..8].try_into().unwrap());
            color_type = data[9];
        } else if tag == b"IDAT" {
            idat.extend_from_slice(data);
        } else if tag == b"IEND" {
            break;
        }
        i = end + 4;
    }
    let mut zlib = flate2::read::ZlibDecoder::new(&idat[..]);
    let mut inflated = Vec::new();
    std::io::Read::read_to_end(&mut zlib, &mut inflated).map_err(|err| io("E-png", err.to_string()))?;
    let channels = match color_type {
        0 => 1,
        2 => 3,
        6 => 4,
        _ => return Err(unsupported("E-png", "png color type is not in this build")),
    };
    let stride = width as usize * channels;
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    let mut src = 0;
    for _ in 0..height {
        if inflated.get(src).copied() != Some(0) {
            return Err(unsupported("E-png", "only filter 0 png is decoded"));
        }
        src += 1;
        let row = inflated.get(src..src + stride).ok_or_else(|| io("E-png", "short row"))?;
        for px in row.chunks(channels) {
            match channels {
                1 => rgba.extend_from_slice(&[px[0], px[0], px[0], 255]),
                3 => rgba.extend_from_slice(&[px[0], px[1], px[2], 255]),
                _ => rgba.extend_from_slice(&[px[0], px[1], px[2], px[3]]),
            }
        }
        src += stride;
    }
    Ok(Raster { width, height, rgba })
}

fn encode_pnm(raster: &Raster, format: PixelFormat, ascii: bool) -> Result<Vec<u8>> {
    let (magic, samples) = match format {
        PixelFormat::Gray => ("P5", 1),
        PixelFormat::Rgb => ("P6", 3),
        PixelFormat::Rgba => ("P7", 4),
    };
    let mut out = Vec::new();
    if format == PixelFormat::Rgba {
        let _ = writeln!(
            out,
            "P7\nWIDTH {}\nHEIGHT {}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR",
            raster.width, raster.height
        );
    } else if ascii {
        let magic = if samples == 1 { "P2" } else { "P3" };
        let _ = writeln!(out, "{magic}\n{} {}\n255", raster.width, raster.height);
        for px in raster.rgba.chunks(4) {
            if samples == 1 {
                let _ = write!(out, "{} ", px[0]);
            } else {
                let _ = write!(out, "{} {} {} ", px[0], px[1], px[2]);
            }
        }
        return Ok(out);
    } else {
        let _ = writeln!(out, "{magic}\n{} {}\n255", raster.width, raster.height);
    }
    for px in raster.rgba.chunks(4) {
        match format {
            PixelFormat::Gray => out.push(px[0]),
            PixelFormat::Rgb => out.extend_from_slice(&px[..3]),
            PixelFormat::Rgba => out.extend_from_slice(px),
        }
    }
    Ok(out)
}

fn encode_raw(raster: &Raster, format: PixelFormat) -> Vec<u8> {
    match format {
        PixelFormat::Gray => raster.rgba.chunks(4).map(|p| p[0]).collect(),
        PixelFormat::Rgb => raster.rgba.chunks(4).flat_map(|p| p[..3].to_vec()).collect(),
        PixelFormat::Rgba => raster.rgba.clone(),
    }
}

fn encode_bmp(raster: &Raster, format: PixelFormat) -> Result<Vec<u8>> {
    if format == PixelFormat::Rgba {
        return encode_bmp_32(raster);
    }
    let row_stride = ((raster.width as usize * 3 + 3) / 4) * 4;
    let pixels = row_stride * raster.height as usize;
    let offset = 14 + 40;
    let mut out = vec![0u8; offset + pixels];
    out[0] = b'B';
    out[1] = b'M';
    out[2..6].copy_from_slice(&((offset + pixels) as u32).to_le_bytes());
    out[10..14].copy_from_slice(&(offset as u32).to_le_bytes());
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&raster.width.to_le_bytes());
    // Negative height is top-down, so the first row is the top of the page.
    out[22..26].copy_from_slice(&(-(raster.height as i32)).cast_unsigned_bits());
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&24u16.to_le_bytes());
    for y in 0..raster.height {
        for x in 0..raster.width {
            let s = raster.pixel(x, y);
            let d = offset + y as usize * row_stride + x as usize * 3;
            out[d] = s[2];
            out[d + 1] = s[1];
            out[d + 2] = s[0];
        }
    }
    Ok(out)
}

trait CastBits {
    fn cast_unsigned_bits(self) -> [u8; 4];
}
impl CastBits for i32 {
    fn cast_unsigned_bits(self) -> [u8; 4] {
        (self as u32).to_le_bytes()
    }
}

fn encode_bmp_32(raster: &Raster) -> Result<Vec<u8>> {
    let row = raster.width as usize * 4;
    let pixels = row * raster.height as usize;
    let offset = 14 + 40;
    let mut out = vec![0u8; offset + pixels];
    out[0] = b'B';
    out[1] = b'M';
    out[2..6].copy_from_slice(&((offset + pixels) as u32).to_le_bytes());
    out[10..14].copy_from_slice(&(offset as u32).to_le_bytes());
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&raster.width.to_le_bytes());
    out[22..26].copy_from_slice(&(-(raster.height as i32) as u32).to_le_bytes());
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&32u16.to_le_bytes());
    for y in 0..raster.height {
        for x in 0..raster.width {
            let s = raster.pixel(x, y);
            let d = offset + y as usize * row + x as usize * 4;
            out[d] = s[2];
            out[d + 1] = s[1];
            out[d + 2] = s[0];
            out[d + 3] = s[3];
        }
    }
    Ok(out)
}

fn pack(raster: &Raster, format: PixelFormat) -> Result<(u8, Vec<u8>)> {
    let (color_type, channels) = match format {
        PixelFormat::Gray => (0u8, 1usize),
        PixelFormat::Rgb => (2, 3),
        PixelFormat::Rgba => (6, 4),
    };
    let mut raw = Vec::with_capacity(raster.width as usize * raster.height as usize * channels);
    for px in raster.rgba.chunks(4) {
        match format {
            PixelFormat::Gray => raw.push(px[0]),
            PixelFormat::Rgb => raw.extend_from_slice(&px[..3]),
            PixelFormat::Rgba => raw.extend_from_slice(px),
        }
    }
    Ok((color_type, raw))
}

fn chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let mut crc_src = tag.to_vec();
    crc_src.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_src).to_be_bytes());
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = if crc & 1 == 1 { 0xEDB8_8320 } else { 0 };
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::{Canvas, FillRule};

    fn red_page() -> Raster {
        let mut c = Canvas::new(72, 72, 72.0, 72.0, false).unwrap();
        c.set_fill_rgb(1.0, 0.0, 0.0);
        c.rectangle(0.0, 0.0, 72.0, 72.0).unwrap();
        c.fill(FillRule::NonZero).unwrap();
        c.rasterize(0).unwrap()
    }

    #[test]
    fn covers_sinks() {
        crate::covers!("FG15-REQ-001", "FG15-REQ-002", "FG15-REQ-008", "FG15-REQ-010", "FG15-REQ-006", "SHR-010");
    }

    #[test]
    fn png_round_trip_is_stable() {
        let raster = red_page();
        let a = encode_png(&raster, PixelFormat::Rgb, 6).unwrap();
        let b = encode_png(&raster, PixelFormat::Rgb, 6).unwrap();
        assert_eq!(a, b);
        let back = decode_png(&a).unwrap();
        assert_eq!(back.width, 72);
        assert_eq!(back.height, 72);
        assert!(back.rgba.chunks(4).all(|p| p == [255, 0, 0, 255]));
    }

    #[test]
    fn pnm_and_raw_and_bmp_carry_the_square() {
        let raster = red_page();
        let pnm = encode_pnm(&raster, PixelFormat::Rgb, false).unwrap();
        assert!(pnm.starts_with(b"P6\n72 72\n255\n"));
        assert_eq!(pnm[pnm.len() - 3], 255);
        let raw = encode_raw(&raster, PixelFormat::Rgb);
        assert_eq!(raw.len(), 72 * 72 * 3);
        let bmp = encode_bmp(&raster, PixelFormat::Rgb).unwrap();
        assert_eq!(&bmp[0..2], b"BM");
        // First pixel of a top-down 24-bit BMP is B, G, R.
        assert_eq!(&bmp[54..57], &[0, 0, 255]);
    }
}
